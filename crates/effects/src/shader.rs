//! The Shader effect: a user's own fragment program as an effect.
//!
//! The program is written in the SkSL dialect (`half4 main(float2 coord)`,
//! premultiplied output, top-left origin) or as an image shader written around `mainImage`
//! (`void mainImage(out vec4, in vec2)`, opaque output, bottom-left origin).
//! Both are translated to WGSL with naga, so a program that does not compile is
//! refused when it is set, not skipped at render time.
//!
//! * `uniform float|float2|float3|float4|int name;` becomes a property of the
//!   effect (`u_name`), so it can be keyframed and driven by expressions.
//!   `iResolution` (the layer), `iTime` (layer time), `iTimeDelta` and `iFrame`
//!   are filled by the renderer. `iMouse` and `iDate` compile but are always zero.
//! * `uniform shader name;` samples a picture with `name.eval(coord)` in layer
//!   pixels. `uBackdrop` is the effect's input: on an adjustment layer that is
//!   the composition beneath it. `iChannel0` to `iChannel3` take the Input 1 to 4
//!   layers (an unset `iChannel0` is the input), and the other samplers take the
//!   inputs left over, in declaration order. A `mainImage` program may use
//!   `texture(iChannel0, uv)`.
//!   `coord` is in the sampled layer's own pixels; its Input Fit instead places
//!   that layer on the shader's box (stretched to fill it, or contained).
//!
//! The pixels are computed by a [`ShaderRunner`] the host registers (the GPU
//! crate's). Without one the effect passes its input through and says so.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use effectcraft_keyframe::Value;
use effectcraft_project::ParamUi;
use effectcraft_raster::Image;

use crate::{Buf, EffectCtx, EffectSpec, Params, p, popup};

/// The effect's id.
pub const ID: &str = "ec.generate.shader";
/// The prefix of a property that holds a user uniform's value.
pub const UNIFORM_PREFIX: &str = "u_";
/// Longest program accepted.
pub const MAX_SOURCE: usize = 256 * 1024;
/// Sampler inputs that can be bound to a layer.
pub const INPUTS: usize = 4;

/// The Input Fit choices: how a sampled layer lies on the shader's box.
pub const FITS: [&str; 3] = ["Layer Pixels", "Stretch", "Contain"];
/// The program a new instance holds: the input, unchanged.
pub const DEFAULT_SOURCE: &str = "uniform shader uBackdrop;\nhalf4 main(float2 coord) {\n    return uBackdrop.eval(coord);\n}\n";

/// The language of a program.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Language {
    #[default]
    Sksl,
    MainImage,
}

impl Language {
    pub const NAMES: [&'static str; 2] = ["SkSL", "Main Image"];

    pub fn from_index(i: u32) -> Language {
        if i == 1 { Language::MainImage } else { Language::Sksl }
    }

    pub fn index(self) -> u32 {
        match self {
            Language::Sksl => 0,
            Language::MainImage => 1,
        }
    }

    pub fn parse(name: &str) -> Option<Language> {
        match name.to_ascii_lowercase().as_str() {
            "sksl" => Some(Language::Sksl),
            "mainimage" | "main image" | "glsl" => Some(Language::MainImage),
            _ => None,
        }
    }
}

/// The type of a user uniform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UniformKind {
    Float,
    Float2,
    Float3,
    Float4,
    Int,
}

impl UniformKind {
    fn glsl(self) -> &'static str {
        match self {
            UniformKind::Float => "float",
            UniformKind::Float2 => "vec2",
            UniformKind::Float3 => "vec3",
            UniformKind::Float4 => "vec4",
            UniformKind::Int => "int",
        }
    }

    /// The property value a new uniform starts at.
    pub fn default_value(self) -> Value {
        match self {
            UniformKind::Float | UniformKind::Int => Value::Scalar(0.0),
            UniformKind::Float2 => Value::Vec2([0.0; 2]),
            UniformKind::Float3 => Value::Vec3([0.0; 3]),
            UniformKind::Float4 => Value::Color([0.0; 4]),
        }
    }

    fn parse(name: &str) -> Option<UniformKind> {
        match name {
            "float" | "half" => Some(UniformKind::Float),
            "float2" | "half2" | "vec2" => Some(UniformKind::Float2),
            "float3" | "half3" | "vec3" => Some(UniformKind::Float3),
            "float4" | "half4" | "vec4" => Some(UniformKind::Float4),
            "int" => Some(UniformKind::Int),
            _ => None,
        }
    }
}

/// Where a sampler's pixels come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binding {
    /// The effect's input (the composition below, on an adjustment layer).
    Input,
    /// The layer of Input `n` (0-based), transparent when none is chosen.
    Layer(usize),
    /// Input `n`'s layer, or the effect's input when none is chosen (`iChannel0`).
    LayerOrInput(usize),
}

/// A translated program.
#[derive(Debug)]
pub struct Program {
    /// WGSL with a fragment entry point `main` returning one `vec4<f32>`.
    pub wgsl: String,
    /// Byte size of the uniform block at `@group(0) @binding(0)`.
    pub uniform_size: usize,
    /// Byte offset of every block member.
    offsets: HashMap<String, usize>,
    /// The user's uniforms, in declaration order.
    pub uniforms: Vec<(String, UniformKind)>,
    /// The samplers, in binding order: binding 2 + i is a `texture_2d<f32>`
    /// (binding 1 is the sampler they share).
    pub samplers: Vec<(String, Binding)>,
    /// The binding numbers the program reads: all a pipeline's automatic layout holds.
    pub used: Vec<u32>,
}

/// One frame of a program: its uniform block and the sampler images.
pub struct Draw<'a> {
    pub program: &'a Arc<Program>,
    pub uniforms: Vec<u8>,
    /// One image per [`Program::samplers`], premultiplied.
    pub images: Vec<&'a Image>,
    /// Size of the picture to draw.
    pub size: (u32, u32),
}

/// Draws programs; registered by the host that owns a GPU device.
pub trait ShaderRunner: Send + Sync {
    /// The `size` picture (premultiplied RGBA f32), or why it could not be drawn.
    fn draw(&self, draw: &Draw<'_>) -> Result<Image, String>;
    /// Why nothing can be drawn here at all (no usable adapter).
    fn unavailable(&self) -> Option<String>;
}

static RUNNER: OnceLock<Arc<dyn ShaderRunner>> = OnceLock::new();

/// Register the process's runner. The first registration stays.
pub fn set_runner(runner: Arc<dyn ShaderRunner>) {
    let _ = RUNNER.set(runner);
}

type Source = (String, Language);

/// Why each program's last frame could not be drawn (the effect's warning).
static DRAW_ERRORS: Mutex<Option<HashMap<Source, String>>> = Mutex::new(None);

fn note_error(source: &str, language: Language, why: Option<String>) {
    let Ok(mut errors) = DRAW_ERRORS.lock() else { return };
    let errors = errors.get_or_insert_with(HashMap::new);
    match why {
        Some(why) => {
            if errors.insert((source.to_string(), language), why.clone()).as_ref() != Some(&why) {
                log::warn!("shader: {why}");
            }
        }
        None => {
            if !errors.is_empty() {
                errors.remove(&(source.to_string(), language));
            }
        }
    }
}

/// The warning for an instance: its program does not compile, or it could not be drawn.
pub fn warning(params: &Params) -> Option<String> {
    let language = Language::from_index(params.e("language"));
    let source = params.s("source");
    if let Err(why) = compile(source, language) {
        return Some(why);
    }
    const NO_GPU: &str = "no GPU is available to run shaders: the layer passes through unchanged";
    let Some(runner) = RUNNER.get() else { return Some(NO_GPU.into()) };
    if let Some(why) = runner.unavailable() {
        return Some(format!("{NO_GPU} ({why})"));
    }
    DRAW_ERRORS.lock().ok().and_then(|e| e.as_ref().and_then(|e| e.get(&(source.to_string(), language)).cloned()))
}

// ---------------------------------------------------------------- translation

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `source` with comments replaced by spaces (line breaks kept).
fn strip_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('/', Some('/')) => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut star = false;
                out.push(' ');
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                    }
                    if star && c == '/' {
                        break;
                    }
                    star = c == '*';
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Every whole identifier of `source`, with its byte range.
fn words(source: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in source.char_indices() {
        match (is_word(c), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, source.len()));
    }
    out
}

/// The declarations of `source` and the source without them.
struct Declared {
    body: String,
    uniforms: Vec<(String, UniformKind)>,
    samplers: Vec<String>,
}

const BUILTINS: [&str; 6] = ["iResolution", "iTime", "iTimeDelta", "iFrame", "iMouse", "iDate"];

fn declarations(source: &str) -> Result<Declared, String> {
    let source = strip_comments(source);
    let words = words(&source);
    let word = |k: usize| words.get(k).and_then(|&(a, b)| source.get(a..b));
    let mut body = String::with_capacity(source.len());
    let mut uniforms: Vec<(String, UniformKind)> = Vec::new();
    let mut samplers: Vec<String> = Vec::new();
    let mut kept = 0;
    let mut k = 0;
    while let Some(&(start, end)) = words.get(k) {
        if source.get(start..end) != Some("uniform") {
            k += 1;
            continue;
        }
        let stop = source.get(end..).and_then(|rest| rest.find(';')).map(|i| end + i).ok_or("a `uniform` declaration has no `;`")?;
        let statement = source.get(end..stop).unwrap_or_default();
        if statement.contains('[') {
            return Err(format!("uniform arrays are not supported: `uniform{statement};`"));
        }
        let ty = word(k + 1).ok_or("a `uniform` declaration has no type")?;
        let list = statement.trim_start().strip_prefix(ty).unwrap_or_default();
        if !list.split(',').all(|name| !name.trim().is_empty() && name.trim().chars().all(is_word)) {
            return Err(format!("`uniform{statement};` is not a type followed by names separated by commas"));
        }
        let mut n = k + 2;
        let mut names = Vec::new();
        while let Some(&(a, b)) = words.get(n).filter(|&&(a, _)| a < stop) {
            names.push(source.get(a..b).unwrap_or_default().to_string());
            n += 1;
        }
        for name in names {
            if ty == "shader" {
                samplers.push(name);
            } else if !BUILTINS.contains(&name.as_str()) {
                let kind = UniformKind::parse(ty).ok_or_else(|| format!("uniform `{name}` has unsupported type `{ty}`"))?;
                if uniforms.iter().any(|(u, _)| *u == name) {
                    return Err(format!("uniform `{name}` is declared twice"));
                }
                uniforms.push((name, kind));
            }
        }
        body.push_str(source.get(kept..start).unwrap_or_default());
        // Keep the line count, so compile errors point near the user's line.
        for _ in source.get(start..=stop).unwrap_or_default().matches('\n') {
            body.push('\n');
        }
        kept = stop + 1;
        k = n;
    }
    body.push_str(source.get(kept..).unwrap_or_default());
    Ok(Declared { body, uniforms, samplers })
}

/// `source` with `name.eval(` and, for `mainImage` channels, `texture(name,` turned
/// into the sampler's own function.
fn rewrite_samplers(source: &str, samplers: &[(String, Binding)]) -> String {
    let mut out = String::with_capacity(source.len());
    let mut kept = 0;
    let all = words(source);
    let mut k = 0;
    while let Some(&(start, end)) = all.get(k) {
        let text = source.get(start..end).unwrap_or_default();
        let rest = source.get(end..).unwrap_or_default();
        if samplers.iter().any(|(n, _)| n == text)
            && let Some(after) = rest.trim_start().strip_prefix('.')
            && let Some(after) = after.trim_start().strip_prefix("eval")
            && let Some(after) = after.trim_start().strip_prefix('(')
        {
            out.push_str(source.get(kept..start).unwrap_or_default());
            out.push_str("ec_eval_");
            out.push_str(text);
            out.push('(');
            kept = source.len() - after.len();
            k += 2;
            continue;
        }
        if (text == "texture" || text == "textureLod")
            && let Some(after) = rest.trim_start().strip_prefix('(')
            && let Some((name, _)) = after.split_once(',')
            && samplers.iter().any(|(n, _)| n == name.trim())
            && let Some((_, tail)) = after.split_once(',')
        {
            out.push_str(source.get(kept..start).unwrap_or_default());
            out.push_str(if text == "texture" { "ec_tex_" } else { "ec_lod_" });
            out.push_str(name.trim());
            out.push('(');
            kept = source.len() - tail.len();
            k += 2;
            continue;
        }
        k += 1;
    }
    out.push_str(source.get(kept..).unwrap_or_default());
    out
}

const TYPE_ALIASES: &str = "\
#define float2 vec2
#define float3 vec3
#define float4 vec4
#define half float
#define half2 vec2
#define half3 vec3
#define half4 vec4
#define int2 ivec2
#define int3 ivec3
#define int4 ivec4
#define bool2 bvec2
#define bool3 bvec3
#define bool4 bvec4
#define float2x2 mat2
#define float3x3 mat3
#define float4x4 mat4
#define half2x2 mat2
#define half3x3 mat3
#define half4x4 mat4
#define saturate(x) clamp((x), 0.0, 1.0)
";

fn glsl_of(source: &str, language: Language) -> Result<(String, Vec<(String, UniformKind)>, Vec<(String, Binding)>), String> {
    let Declared { body, uniforms, samplers } = declarations(source)?;
    let mut bound: Vec<(String, Binding)> = Vec::new();
    match language {
        Language::MainImage => {
            let used = |name: &str| words(&body).iter().any(|&(a, b)| body.get(a..b) == Some(name));
            for i in 0..INPUTS {
                let name = format!("iChannel{i}");
                if samplers.contains(&name) || used(&name) {
                    bound.push((name, if i == 0 { Binding::LayerOrInput(0) } else { Binding::Layer(i) }));
                }
            }
            if let Some(other) = samplers.iter().find(|s| !bound.iter().any(|(n, _)| n == *s)) {
                if other != "uBackdrop" {
                    return Err(format!("a mainImage program samples iChannel0 to iChannel3 and uBackdrop, not `{other}`"));
                }
                bound.push((other.clone(), Binding::Input));
            }
        }
        Language::Sksl => {
            let channel = |name: &str| (0..INPUTS).find(|i| name == format!("iChannel{i}"));
            let mut free: Vec<usize> = (0..INPUTS).filter(|i| !samplers.contains(&format!("iChannel{i}"))).collect();
            free.reverse();
            for name in samplers {
                if name == "uBackdrop" {
                    bound.push((name, Binding::Input));
                    continue;
                }
                let binding = match channel(&name) {
                    Some(0) => Binding::LayerOrInput(0),
                    Some(i) => Binding::Layer(i),
                    None => Binding::Layer(free.pop().ok_or_else(|| format!("at most {INPUTS} samplers beside uBackdrop can be bound"))?),
                };
                bound.push((name, binding));
            }
        }
    }
    let body = rewrite_samplers(&body, &bound);

    let mut glsl = String::from("#version 450\n");
    glsl.push_str(TYPE_ALIASES);
    glsl.push_str("layout(location = 0) out vec4 ec_out;\n");
    glsl.push_str("layout(std140, set = 0, binding = 0) uniform RenUniforms {\n");
    // Layer point of pixel p: (p - ec_frame.yz) / ec_frame.x.
    glsl.push_str("vec4 ec_frame;\nvec3 iResolution;\nfloat iTime;\nvec4 iMouse;\nvec4 iDate;\nfloat iTimeDelta;\nint iFrame;\n");
    for i in 0..bound.len() {
        glsl.push_str(&format!("vec4 ec_map{i};\nvec4 ec_size{i};\nvec4 ec_crop{i};\n"));
    }
    for (name, kind) in &uniforms {
        glsl.push_str(&format!("{} {name};\n", kind.glsl()));
    }
    glsl.push_str("};\n");
    if !bound.is_empty() {
        glsl.push_str("layout(set = 0, binding = 1) uniform sampler ec_sampler;\n");
    }
    for (i, (name, _)) in bound.iter().enumerate() {
        glsl.push_str(&format!("layout(set = 0, binding = {}) uniform texture2D ec_texture{i};\n", i + 2));
        // `eval` takes layer pixels from the top left.
        glsl.push_str(&format!(
            "vec4 ec_eval_{name}(vec2 c) {{\n\
             vec2 t = c * ec_map{i}.xy + ec_map{i}.zw;\n\
             vec4 v = textureLod(sampler2D(ec_texture{i}, ec_sampler), t / ec_size{i}.xy, 0.0);\n\
             bool inside = t.x >= ec_crop{i}.x && t.y >= ec_crop{i}.y && t.x <= ec_crop{i}.z && t.y <= ec_crop{i}.w;\n\
             return inside ? v : vec4(0.0);\n}}\n"
        ));
        // `texture` takes 0..1 from the bottom left.
        glsl.push_str(&format!(
            "vec4 ec_tex_{name}(vec2 uv) {{ return ec_eval_{name}(vec2(uv.x, 1.0 - uv.y) * ec_size{i}.zw); }}\n\
             vec4 ec_lod_{name}(vec2 uv, float lod) {{ return ec_tex_{name}(uv); }}\n"
        ));
    }
    glsl.push_str("#line 1\n");
    match language {
        Language::Sksl => {
            let all = words(&body);
            let main = all.iter().find(|&&(a, b)| body.get(a..b) == Some("main") && body.get(b..).is_some_and(|r| r.trim_start().starts_with('(')));
            let &(a, b) = main.ok_or("an SkSL program defines `half4 main(float2 coord)`")?;
            glsl.push_str(body.get(..a).unwrap_or_default());
            glsl.push_str("ec_main");
            glsl.push_str(body.get(b..).unwrap_or_default());
            glsl.push_str("\nvoid main() {\nvec2 coord = (gl_FragCoord.xy - ec_frame.yz) / ec_frame.x;\nec_out = clamp(ec_main(coord), 0.0, 1.0);\n}\n");
        }
        Language::MainImage => {
            glsl.push_str(&body);
            glsl.push_str("\nvoid main() {\nvec2 coord = (gl_FragCoord.xy - ec_frame.yz) / ec_frame.x;\nvec4 color = vec4(0.0);\nmainImage(color, vec2(coord.x, iResolution.y - coord.y));\nec_out = vec4(clamp(color.rgb, 0.0, 1.0), 1.0);\n}\n");
        }
    }
    Ok((glsl, uniforms, bound))
}

fn translate(source: &str, language: Language) -> Result<Program, String> {
    let (glsl, uniforms, samplers) = glsl_of(source, language)?;
    let mut frontend = naga::front::glsl::Frontend::default();
    let module = frontend
        .parse(&naga::front::glsl::Options::from(naga::ShaderStage::Fragment), &glsl)
        .map_err(|e| format!("it does not compile:\n{}", e.emit_to_string(&glsl)))?;
    let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty())
        .validate(&module)
        .map_err(|e| format!("it does not compile: {}", e.emit_to_string(&glsl)))?;
    let entry = info.get_entry_point(0);
    let used = module
        .global_variables
        .iter()
        .filter(|(handle, _)| !entry[*handle].is_empty())
        .filter_map(|(_, var)| var.binding.as_ref().map(|b| b.binding))
        .collect();
    let wgsl = naga::back::wgsl::write_string(&module, &info, naga::back::wgsl::WriterFlags::empty()).map_err(|e| format!("it does not translate: {e}"))?;
    let mut offsets = HashMap::new();
    let mut uniform_size = 0;
    for (_, var) in module.global_variables.iter() {
        if var.space != naga::AddressSpace::Uniform {
            continue;
        }
        if let Some((_, ty)) = module.types.iter().find(|(h, _)| *h == var.ty)
            && let naga::TypeInner::Struct { members, span } = &ty.inner
        {
            uniform_size = *span as usize;
            for m in members {
                if let Some(name) = &m.name {
                    offsets.insert(name.clone(), m.offset as usize);
                }
            }
        }
    }
    Ok(Program { wgsl, uniform_size, offsets, uniforms, samplers, used })
}

type Compiled = Result<Arc<Program>, String>;

/// Translate `source`, once per program.
pub fn compile(source: &str, language: Language) -> Compiled {
    static CACHE: Mutex<Option<HashMap<(String, Language), Compiled>>> = Mutex::new(None);
    if source.len() > MAX_SOURCE {
        return Err(format!("the program is longer than {MAX_SOURCE} bytes"));
    }
    let key = (source.to_string(), language);
    if let Ok(cache) = CACHE.lock()
        && let Some(found) = cache.as_ref().and_then(|c| c.get(&key))
    {
        return found.clone();
    }
    let compiled = translate(source, language).map(Arc::new);
    if let Ok(mut cache) = CACHE.lock() {
        let cache = cache.get_or_insert_with(HashMap::new);
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(key, compiled.clone());
    }
    compiled
}

// ---------------------------------------------------------------- rendering

fn put(block: &mut [u8], program: &Program, name: &str, bytes: &[u8]) {
    if let Some(&at) = program.offsets.get(name)
        && let Some(slot) = block.get_mut(at..at.saturating_add(bytes.len()))
    {
        slot.copy_from_slice(bytes);
    }
}

fn floats(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// The numbers a property value gives a uniform of `kind`.
fn uniform_numbers(value: Option<&Value>, kind: UniformKind) -> [f32; 4] {
    let mut out = [0.0f32; 4];
    match (value, kind) {
        (Some(v), UniformKind::Float | UniformKind::Int) => out[0] = v.as_f64() as f32,
        (Some(v @ Value::Color(_)), _) => out = v.as_color(),
        (Some(Value::Vec3(v)), _) => {
            for (o, x) in out.iter_mut().zip(v) {
                *o = *x as f32;
            }
        }
        (Some(v), _) => {
            let v = v.as_vec2();
            out[0] = v[0] as f32;
            out[1] = v[1] as f32;
        }
        (None, _) => {}
    }
    out
}

fn render(ctx: &EffectCtx, mut buf: Buf) -> Buf {
    let language = Language::from_index(ctx.params.e("language"));
    let source = ctx.params.s("source");
    // The untouched effect keeps the pixels around the layer (an earlier effect's shadow).
    if source == DEFAULT_SOURCE && language == Language::Sksl {
        return buf;
    }
    let Ok(program) = compile(source, language) else { return buf };
    let Some(runner) = RUNNER.get() else { return buf };
    if buf.img.width == 0 || buf.img.height == 0 {
        return buf;
    }
    let layers: Vec<_> = program
        .samplers
        .iter()
        .map(|(_, binding)| match binding {
            Binding::Input => None,
            Binding::Layer(n) | Binding::LayerOrInput(n) => ctx.layer_param(&format!("input{}", n + 1), true),
        })
        .collect();
    let empty = Image::new(1, 1);
    let mut block = vec![0u8; program.uniform_size];
    let fps = ctx.fps();
    let size = ctx.layer_size;
    put(&mut block, &program, "ec_frame", &floats(&[buf.scale as f32, buf.offset[0] as f32, buf.offset[1] as f32, 0.0]));
    put(&mut block, &program, "iResolution", &floats(&[size[0] as f32, size[1] as f32, 1.0]));
    put(&mut block, &program, "iTime", &floats(&[ctx.time as f32]));
    put(&mut block, &program, "iTimeDelta", &floats(&[(1.0 / fps) as f32]));
    put(&mut block, &program, "iFrame", &((ctx.time * fps).round() as i32).to_le_bytes());
    let mut images: Vec<&Image> = Vec::with_capacity(program.samplers.len());
    for (i, ((_, binding), layer)) in program.samplers.iter().zip(&layers).enumerate() {
        let (image, scale, offset, layer_size, fit): (&Image, f64, [f64; 2], [f64; 2], u32) = match (binding, layer) {
            (Binding::Layer(n) | Binding::LayerOrInput(n), Some(l)) => (&l.buf.img, l.buf.scale, l.buf.offset, l.size, ctx.params.e(&format!("fit{}", n + 1))),
            (_, Some(l)) => (&l.buf.img, l.buf.scale, l.buf.offset, l.size, 0),
            (Binding::Input | Binding::LayerOrInput(_), None) => (&buf.img, buf.scale, buf.offset, size, 0),
            (Binding::Layer(_), None) => (&empty, 0.0, [0.0; 2], size, 0),
        };
        let (map, crop) = sample_map(size, layer_size, scale, offset, fit);
        put(&mut block, &program, &format!("ec_map{i}"), &floats(&map));
        put(&mut block, &program, &format!("ec_size{i}"), &floats(&[image.width as f32, image.height as f32, layer_size[0] as f32, layer_size[1] as f32]));
        put(&mut block, &program, &format!("ec_crop{i}"), &floats(&crop));
        images.push(image);
    }
    for (name, kind) in &program.uniforms {
        let value = ctx.params.get(&format!("{UNIFORM_PREFIX}{name}"));
        let numbers = uniform_numbers(value, *kind);
        match kind {
            UniformKind::Int => put(&mut block, &program, name, &(numbers[0].round() as i32).to_le_bytes()),
            UniformKind::Float => put(&mut block, &program, name, &floats(&numbers[..1])),
            UniformKind::Float2 => put(&mut block, &program, name, &floats(&numbers[..2])),
            UniformKind::Float3 => put(&mut block, &program, name, &floats(&numbers[..3])),
            UniformKind::Float4 => put(&mut block, &program, name, &floats(&numbers)),
        }
    }
    let draw = Draw { program: &program, uniforms: block, images, size: (buf.img.width, buf.img.height) };
    match runner.draw(&draw) {
        Ok(mut out) if out.width == buf.img.width && out.height == buf.img.height => {
            clip_to_layer(&mut out, &buf, size);
            note_error(source, language, None);
            buf.img = out;
        }
        Ok(_) => note_error(source, language, Some("the shader runner returned the wrong size".into())),
        Err(why) => note_error(source, language, Some(why)),
    }
    buf
}

/// From a point of the shader's box to a texel of the sampled image
/// (`texel = point * map.xy + map.zw`), and the texels that show.
fn sample_map(size: [f64; 2], layer_size: [f64; 2], scale: f64, offset: [f64; 2], fit: u32) -> ([f32; 4], [f32; 4]) {
    let stretch = [layer_size[0] / size[0].max(1e-9), layer_size[1] / size[1].max(1e-9)];
    // Layer point = point * k + shift.
    let (k, shift) = match fit {
        1 => (stretch, [0.0; 2]),
        2 => {
            let k = stretch[0].max(stretch[1]);
            ([k; 2], [(layer_size[0] - size[0] * k) / 2.0, (layer_size[1] - size[1] * k) / 2.0])
        }
        _ => ([1.0; 2], [0.0; 2]),
    };
    let map = [k[0] * scale, k[1] * scale, shift[0] * scale + offset[0], shift[1] * scale + offset[1]].map(|v| v as f32);
    // A contained picture ends at its own edges; the others extend them.
    let crop = if fit == 2 {
        [offset[0], offset[1], offset[0] + layer_size[0] * scale, offset[1] + layer_size[1] * scale].map(|v| v as f32)
    } else {
        [f32::MIN, f32::MIN, f32::MAX, f32::MAX]
    };
    (map, crop)
}

/// The program fills the layer's rectangle; the padding around it stays empty.
fn clip_to_layer(out: &mut Image, buf: &Buf, size: [f64; 2]) {
    let (x0, y0) = buf.to_px([0.0, 0.0]);
    let (x1, y1) = buf.to_px(size);
    let width = out.width as usize;
    for (y, row) in out.data.chunks_exact_mut(width.max(1)).enumerate() {
        let cy = y as f64 + 0.5;
        for (x, px) in row.iter_mut().enumerate() {
            let cx = x as f64 + 0.5;
            if cx < x0 || cx >= x1 || cy < y0 || cy >= y1 {
                *px = [0.0; 4];
            }
        }
    }
}

pub(crate) fn specs() -> Vec<EffectSpec> {
    let mut params =
        vec![p("source", "Source", Value::Str(DEFAULT_SOURCE.into()), ParamUi::Text), p("language", "Language", Value::Enum(0), popup(&Language::NAMES))];
    for (id, name) in [("input1", "Input 1"), ("input2", "Input 2"), ("input3", "Input 3"), ("input4", "Input 4")] {
        params.push(p(id, name, Value::Layer(None), ParamUi::Layer));
    }
    for (id, name) in [("fit1", "Input 1 Fit"), ("fit2", "Input 2 Fit"), ("fit3", "Input 3 Fit"), ("fit4", "Input 4 Fit")] {
        params.push(p(id, name, Value::Enum(0), popup(&FITS)));
    }
    vec![EffectSpec { id: ID, name: "Shader", category: "Generate", params, render, gpu: false, float: false }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sksl_declarations_become_properties_and_samplers() {
        let source = "uniform float3 iResolution; // the box\nuniform float uAmount;\nuniform half4 uTint;\nuniform shader uBackdrop;\nuniform shader uMask;\n\
                      half4 main(float2 p) { return uBackdrop.eval(p) * uAmount + uTint * uMask.eval(p).a; }";
        let program = compile(source, Language::Sksl).unwrap();
        assert_eq!(program.uniforms, vec![("uAmount".to_string(), UniformKind::Float), ("uTint".to_string(), UniformKind::Float4)]);
        assert_eq!(program.samplers, vec![("uBackdrop".to_string(), Binding::Input), ("uMask".to_string(), Binding::Layer(0))]);
        assert!(program.offsets.contains_key("uAmount") && program.offsets.contains_key("uTint"));
    }

    #[test]
    fn a_main_image_program_compiles_with_its_channel() {
        let source = "#define SPEED 2.0\nvoid mainImage(out vec4 c, in vec2 f) { vec2 uv = f / iResolution.xy; float t = iTime * SPEED; for (int i = 0; i < 4; i++) { t += 0.1; } c = texture(iChannel0, uv) * t; }";
        let program = compile(source, Language::MainImage).unwrap();
        assert_eq!(program.samplers, vec![("iChannel0".to_string(), Binding::LayerOrInput(0))]);
    }

    #[test]
    fn a_program_that_does_not_compile_says_why() {
        let why = compile("half4 main(float2 p) { return nothing; }", Language::Sksl).unwrap_err();
        assert!(why.contains("nothing"), "{why}");
        assert!(compile("uniform float a[4]; half4 main(float2 p) { return half4(a[0]); }", Language::Sksl).is_err());
        assert!(compile("uniform float gain bias; half4 main(float2 p) { return half4(gain); }", Language::Sksl).is_err());
        assert!(compile("uniform float gain, bias; half4 main(float2 p) { return half4(gain + bias); }", Language::Sksl).is_ok());
    }

    #[test]
    fn named_channels_keep_their_inputs_and_unread_samplers_stay_out_of_the_layout() {
        let source = "uniform shader uMask; uniform shader iChannel0; half4 main(float2 p) { return iChannel0.eval(p); }";
        let program = compile(source, Language::Sksl).unwrap();
        assert_eq!(program.samplers, vec![("uMask".to_string(), Binding::Layer(1)), ("iChannel0".to_string(), Binding::LayerOrInput(0))]);
        assert!(!program.used.contains(&2), "{:?}", program.used);
        assert!(program.used.contains(&3), "{:?}", program.used);
    }
}
