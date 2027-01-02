//! USD scenes: `.usda` (text), `.usdc` (binary), `.usd` (either) and `.usdz` (a package holding a
//! layer and its textures), read with `craft-usd` (storytold/craft-libs), which decodes a file
//! into one neutral layer of prims. This module composes that layer and maps it onto [`Model`]:
//!
//! - [`stage`]: prims joined with the prims their internal references name, transforms
//!   (`xformOpOrder`), visibility and purpose, and shader inputs followed through connections;
//! - [`geometry`]: meshes (any interpolation, `GeomSubset` materials, holes, left-handed faces),
//!   the parametric shapes, point instancers, cameras and lights;
//! - [`material`]: `UsdPreviewSurface` with its textures, onto the metallic-roughness model.
//!
//! Sources: the public OpenUSD documentation (openusd.org/release): the schema pages of UsdGeom,
//! UsdShade and UsdLux, "UsdPreviewSurface Specification" and "Usdz File Format Specification".
//! How specs are joined follows TextureCraft's own USD reader (storytold/texturecraft,
//! `crates/formats/src/mesh_import/usd`).
//!
//! A stage's up axis is turned to +Y; units stay the file's own (like FBX and OBJ). What the
//! layer holds but the model cannot show (other files, variants, animation, skeletons, curves…)
//! is named in [`Model::warnings`], which the import shows.

mod geometry;
mod material;
mod stage;

use craft_usd::codec;
use craft_usd::scene::SceneError;
use craft_zip::{Archive, Limits as ZipLimits};

use crate::scene::limits;
use crate::{Model, ModelError, Result, perr};

/// The first bytes of a binary USD layer.
pub const BINARY_MAGIC: &[u8; 8] = codec::MAGIC;
/// The first bytes of a text USD layer.
pub const TEXT_MAGIC: &[u8; 5] = b"#usda";
/// Most files one `.usdz` package may hold.
const MAX_PACKAGE_FILES: u64 = 100_000;

fn usd_error(e: SceneError) -> ModelError {
    match e {
        SceneError::Unsupported(m) => ModelError::Unsupported(m),
        e => ModelError::Parse(e.to_string()),
    }
}

/// Parse a USD layer or a `.usdz` package; `resolve(path)` reads the texture files a layer
/// outside a package names.
pub fn parse(bytes: &[u8], resolve: &dyn Fn(&str) -> Option<Vec<u8>>) -> Result<Model> {
    if !bytes.starts_with(b"PK") {
        return read(bytes, &mut Assets::Beside(resolve));
    }
    let limits = ZipLimits { max_entries: MAX_PACKAGE_FILES, max_total_bytes: limits().max_data_bytes as u64 };
    let mut archive = Archive::open(bytes, limits).map_err(|e| perr(format!("USDZ package: {e}")))?;
    // The package's first layer is the one it shows ("Usdz File Format Specification", Default Layer).
    let mut first = None;
    for i in 0..archive.len() {
        let name = archive.entry_name(i).map_err(|e| perr(format!("USDZ package: {e}")))?;
        if let Some(name) = name.filter(|n| is_layer(n)) {
            first = Some((i, name));
            break;
        }
    }
    let (index, name) = first.ok_or_else(|| perr("a USDZ package without a USD layer"))?;
    let layer = archive.read_index(index, limits.max_total_bytes).map_err(|e| perr(format!("USDZ package: {e}")))?;
    let layer = layer.ok_or_else(|| perr("the USDZ package's layer cannot be read"))?;
    let folder = name.rsplit_once('/').map_or(String::new(), |(folder, _)| folder.to_string());
    read(&layer, &mut Assets::Package { archive: Box::new(archive), folder })
}

fn is_layer(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| ["usdc", "usda", "usd"].iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

fn read(bytes: &[u8], assets: &mut Assets) -> Result<Model> {
    let layer = craft_usd::scene::read_layer(bytes).map_err(usd_error)?;
    let animated = names_field(bytes, "timeSamples", &[".timeSamples"]);
    let inherits =
        names_field(bytes, "inheritPaths", &["inherits = <", "inherits = ["]) || names_field(bytes, "specializes", &["specializes = <", "specializes = ["]);
    let mut model = geometry::model(&layer, assets)?;
    if animated {
        model.warnings.push("animation is not read: the model stands as in its first frame".into());
    }
    if inherits {
        model.warnings.push("what prims inherit from others (inherits, specializes) is not read: objects made that way can be missing".into());
    }
    for w in &model.warnings {
        log::warn!("model: {w}");
    }
    Ok(model)
}

/// Where the files a layer names are read from.
enum Assets<'a> {
    /// The package the layer is in, and the folder it is in there.
    Package { archive: Box<Archive<'a>>, folder: String },
    /// The files beside a loose layer.
    Beside(&'a dyn Fn(&str) -> Option<Vec<u8>>),
}

impl Assets<'_> {
    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        match self {
            Assets::Beside(resolve) => resolve(name.strip_prefix("./").unwrap_or(name)),
            Assets::Package { archive, folder } => {
                let max = limits().max_data_bytes as u64;
                // Relative to the layer, else to the package's root.
                [package_path(folder, name), package_path("", name)].into_iter().flatten().find_map(|path| archive.read(&path, max).ok().flatten())
            }
        }
    }
}

/// `name` as written in a layer in `folder`, as a path from the package's root; `None` when it
/// leads outside the package.
fn package_path(folder: &str, name: &str) -> Option<String> {
    let mut parts: Vec<&str> = folder.split('/').filter(|p| !p.is_empty()).collect();
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// Whether a layer uses a field `craft-usd` reads past without a word: of animated values it gives
/// the first. So the file is asked: a binary layer lists every field name it uses (`token`) in its
/// token table, and the text writes one of `text`.
fn names_field(bytes: &[u8], token: &str, text: &[&str]) -> bool {
    if bytes.starts_with(BINARY_MAGIC) {
        return token_table(bytes).is_some_and(|tokens| tokens.split(|&b| b == 0).any(|t| t == token.as_bytes()));
    }
    text.iter().any(|t| bytes.windows(t.len()).any(|w| w == t.as_bytes()))
}

/// The token table of a binary layer, its strings separated by zero bytes.
fn token_table(bytes: &[u8]) -> Option<Vec<u8>> {
    /// Name (16 bytes), start and size of a section.
    const SECTION: usize = 32;
    let word = |at: usize| Some(u64::from_le_bytes(bytes.get(at..at.checked_add(8)?)?.try_into().ok()?));
    let toc = usize::try_from(word(16)?).ok()?;
    let sections = bytes.get(toc.checked_add(8)?..)?.as_chunks::<SECTION>().0.iter().take(usize::try_from(word(toc)?).ok()?);
    let tokens = sections.into_iter().find(|s| s.starts_with(b"TOKENS\0"))?;
    let start = usize::try_from(u64::from_le_bytes(tokens.get(16..24)?.try_into().ok()?)).ok()?;
    // The number of tokens, then the unpacked and the packed size.
    let (unpacked, packed) = (usize::try_from(word(start.checked_add(8)?)?).ok()?, usize::try_from(word(start.checked_add(16)?)?).ok()?);
    let data = start.checked_add(24)?;
    craft_usd::decompress(bytes.get(data..data.checked_add(packed)?)?, unpacked).ok()
}

/// Add `message` to `warnings` unless it is there.
fn warn(warnings: &mut Vec<String>, message: impl Into<String>) {
    let message = message.into();
    if !warnings.contains(&message) {
        warnings.push(message);
    }
}

#[cfg(test)]
mod tests;
