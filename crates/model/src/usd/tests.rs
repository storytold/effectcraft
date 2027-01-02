use craft_usd::scene::{UsdAttr, UsdLayer, UsdPrim, UsdValue, write_usda, write_usdc};
use craft_zip::{Compression, Writer};

use super::*;
use crate::{AlphaMode, CameraProjection, ModelLightKind, TexRef, Wrap, load, vec3};

fn none(_: &str) -> Option<Vec<u8>> {
    None
}

/// A text layer holding `body`.
fn usda(body: &str) -> Vec<u8> {
    format!("#usda 1.0\n(\n upAxis = \"Y\"\n)\n{body}").into_bytes()
}

fn model(body: &str) -> Model {
    parse(&usda(body), &none).unwrap()
}

/// A unit square in the XY plane, facing +Z, with `more` properties and children.
fn square(name: &str, more: &str) -> String {
    format!(
        "def Mesh \"{name}\" {{\n int[] faceVertexCounts = [4]\n int[] faceVertexIndices = [0, 1, 2, 3]\n point3f[] points = [(0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 1, 0)]\n{more}\n}}\n"
    )
}

/// Where the corner (0, 0, 0) of every mesh drawn stands, and its corner (1, 0, 0).
fn placed(m: &Model) -> Vec<[[f64; 3]; 2]> {
    let at = |i: &crate::Instance, x: f64| {
        let p = i.world.apply(vec3(x, 0.0, 0.0));
        [p.x, p.y, p.z].map(|v| (v * 1000.0).round() / 1000.0 + 0.0)
    };
    m.instances(None, 0.0).iter().map(|i| [at(i, 0.0), at(i, 1.0)]).collect()
}

fn warned(m: &Model, about: &str) -> bool {
    m.warnings.iter().any(|w| w.contains(about))
}

fn png(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let img = image::RgbaImage::from_fn(width, height, |x, y| image::Rgba(pixel(x, y)));
    let mut out = std::io::Cursor::new(vec![]);
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = Writer::new();
    for (name, data) in files {
        zip.add(name, data, Compression::Stored).unwrap();
    }
    zip.finish().unwrap()
}

#[test]
fn transforms_apply_in_the_order_the_prim_lists() {
    let xform = |ops: &str, order: &str| model(&format!("def Xform \"A\" {{\n{ops}\n uniform token[] xformOpOrder = [{order}]\n{}}}", square("M", "")));
    let moved_then_turned = "double3 xformOp:translate = (5, 0, 0)\n float3 xformOp:rotateXYZ = (0, 0, 90)\n float3 xformOp:scale = (2, 2, 2)";
    let m = xform(moved_then_turned, "\"xformOp:translate\", \"xformOp:rotateXYZ\", \"xformOp:scale\"");
    assert_eq!(placed(&m), [[[5.0, 0.0, 0.0], [5.0, 2.0, 0.0]]]);
    // A pivot: moved there, turned, and moved back.
    let pivot = "float3 xformOp:translate:pivot = (1, 0, 0)\n float xformOp:rotateZ = 180";
    let m = xform(pivot, "\"xformOp:translate:pivot\", \"xformOp:rotateZ\", \"!invert!xformOp:translate:pivot\"");
    assert_eq!(placed(&m), [[[2.0, 0.0, 0.0], [1.0, 0.0, 0.0]]]);
    // Rows of a matrix are for row vectors: the last one moves.
    let m = xform("matrix4d xformOp:transform = ((0, 1, 0, 0), (-1, 0, 0, 0), (0, 0, 1, 0), (7, 8, 9, 1))", "\"xformOp:transform\"");
    assert_eq!(placed(&m), [[[7.0, 8.0, 9.0], [7.0, 9.0, 9.0]]]);
    // The first axis of the name turns first: X, which leaves (1, 0, 0) alone, then Z.
    let turned = |kind: &str| placed(&xform(&format!("float3 xformOp:{kind} = (90, 0, 90)"), &format!("\"xformOp:{kind}\"")))[0][1];
    assert_eq!((turned("rotateXYZ"), turned("rotateZYX")), ([0.0, 1.0, 0.0], [0.0, 0.0, 1.0]));
    // Quaternions are written with the real part first.
    let m = xform("quatf xformOp:orient = (0, 0, 0, 1)", "\"xformOp:orient\"");
    assert_eq!(placed(&m)[0][1], [-1.0, 0.0, 0.0]);
}

#[test]
fn a_child_can_leave_its_parents_placement_and_a_z_up_stage_is_turned() {
    let body = |order: &str| {
        let child = format!("def Xform \"B\" {{\n double3 xformOp:translate = (0, 0, 3)\n uniform token[] xformOpOrder = [{order}]\n{}}}", square("M", ""));
        format!("def Xform \"A\" {{\n double3 xformOp:translate = (10, 0, 0)\n uniform token[] xformOpOrder = [\"xformOp:translate\"]\n{child}}}")
    };
    let at = |order: &str| placed(&parse(&format!("#usda 1.0\n(\n upAxis = \"Z\"\n)\n{}", body(order)).into_bytes(), &none).unwrap())[0][0];
    assert_eq!(at("\"xformOp:translate\""), [10.0, 3.0, 0.0]);
    assert_eq!(at("\"!resetXformStack!\", \"xformOp:translate\""), [0.0, 3.0, 0.0]);
}

/// Two faces side by side, one in a subset with its own material, with coordinates per corner.
const TWO_FACES: &str = r#"
def Mesh "M" {
    int[] faceVertexCounts = [4, 3, 3]
    int[] faceVertexIndices = [0, 1, 2, 3, 1, 4, 2, 0, 1, 2]
    int[] holeIndices = [2]
    point3f[] points = [(0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 1, 0), (2, 0, 0)]
    texCoord2f[] primvars:st = [(0, 0), (1, 0), (1, 1), (0, 0.25)] ( interpolation = "faceVarying" )
    int[] primvars:st:indices = [0, 1, 2, 3, 0, 1, 2, 0, 1, 2]
    rel material:binding = </Looks/Red>
    def GeomSubset "Side" {
        uniform token elementType = "face"
        int[] indices = [1]
        rel material:binding = </Looks/Blue>
    }
}
def Scope "Looks" {
    def Material "Red" {
        token outputs:surface.connect = </Looks/Red/S.outputs:surface>
        def Shader "S" {
            uniform token info:id = "UsdPreviewSurface"
            color3f inputs:diffuseColor = (1, 0, 0)
            float inputs:metallic = 0.25
        }
    }
    def Material "Blue" {
        color3f inputs:tint = (0, 0, 1)
        token outputs:surface.connect = </Looks/Blue/S.outputs:surface>
        def Shader "S" {
            uniform token info:id = "UsdPreviewSurface"
            color3f inputs:diffuseColor.connect = </Looks/Blue.inputs:tint>
            float inputs:opacity = 0.5
        }
    }
}
"#;

#[test]
fn faces_take_their_subsets_material_and_corners_their_own_coordinates() {
    let m = model(TWO_FACES);
    let [red, blue] = m.meshes[0].primitives.as_slice() else { panic!("{:?}", m.meshes[0].primitives.len()) };
    let look = |p: &crate::Primitive| &m.materials[p.material.unwrap()];
    // The hole is not drawn.
    assert_eq!((red.triangle_count(), blue.triangle_count()), (2, 1));
    assert_eq!((look(red).base_color, look(red).metallic, look(red).alpha_mode), ([1.0, 0.0, 0.0, 1.0], 0.25, AlphaMode::Opaque));
    assert_eq!((look(blue).base_color, look(blue).alpha_mode), ([0.0, 0.0, 1.0, 0.5], AlphaMode::Blend));
    // The file's coordinates go up, the renderer's down.
    let uv_at = |p: &crate::Primitive, at: [f32; 3]| p.uvs[p.positions.iter().position(|q| *q == at).unwrap()];
    assert_eq!(uv_at(red, [0.0, 1.0, 0.0]), [0.0, 0.75]);
    // One point, another coordinate in the other face.
    assert_ne!(uv_at(red, [1.0, 0.0, 0.0]), uv_at(blue, [1.0, 0.0, 0.0]));
    assert!(red.normals.iter().all(|n| n[2] > 0.99));
    assert!(m.warnings.is_empty(), "{:?}", m.warnings);
}

#[test]
fn left_handed_faces_are_turned_over() {
    let front = |more: &str| {
        let p = &model(&square("M", more)).meshes[0].primitives[0];
        let [a, b, c] = [0, 1, 2].map(|i| p.positions[p.indices[i] as usize]);
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]) > 0.0
    };
    assert!(front("") && !front(" uniform token orientation = \"leftHanded\""));
}

#[test]
fn damaged_faces_are_left_out_and_named() {
    let body = "def Mesh \"M\" {\n int[] faceVertexCounts = [3, 3, 9]\n int[] faceVertexIndices = [0, 1, 2, 0, 1, 77]\n point3f[] points = [(0, 0, 0), (1, 0, 0), (1, 1, 0)]\n}\n";
    let m = model(body);
    assert_eq!(m.triangle_count(), 1);
    assert!(warned(&m, "2 damaged faces"), "{:?}", m.warnings);
}

#[test]
fn text_and_binary_layers_give_the_same_model() {
    let mut mesh = UsdPrim::new("M", "Mesh");
    mesh.binding_api = true;
    mesh.attrs = vec![
        UsdAttr::new("faceVertexCounts", "int[]", Some(UsdValue::Ints(vec![4]))),
        UsdAttr::new("faceVertexIndices", "int[]", Some(UsdValue::Ints(vec![0, 1, 2, 3]))),
        UsdAttr::new("points", "point3f[]", Some(UsdValue::Vec3fs(vec![[0.0; 3], [3.0, 0.0, 0.0], [3.0, 2.0, 0.0], [0.0, 2.0, 1.0]]))),
        UsdAttr::new("primvars:st", "texCoord2f[]", Some(UsdValue::Vec2fs(vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]))).with_interpolation("vertex"),
        UsdAttr::rel("material:binding", "/World/Red".into()),
    ];
    let mut shader = UsdPrim::new("S", "Shader");
    shader.attrs = vec![
        UsdAttr::new("info:id", "token", Some(UsdValue::Token("UsdPreviewSurface".into()))).uniform(),
        UsdAttr::new("inputs:roughness", "float", Some(UsdValue::Double(0.75))),
        UsdAttr::new("outputs:surface", "token", None),
    ];
    let mut red = UsdPrim::new("Red", "Material");
    red.attrs = vec![UsdAttr::connected("outputs:surface", "token", "/World/Red/S.outputs:surface".into())];
    red.children = vec![shader];
    let mut world = UsdPrim::new("World", "Xform");
    world.children = vec![mesh, red];
    let layer = UsdLayer::new(world);
    let (text, binary) = (write_usda(&layer).into_bytes(), write_usdc(&layer).unwrap());
    let m = load("a.usda", &text, &none).unwrap();
    assert_eq!((m.triangle_count(), m.materials[0].roughness), (2, 0.75));
    for (name, bytes) in [("a.usdc", &binary), ("a.usd", &binary), ("a.usd", &text), ("no extension", &binary)] {
        assert_eq!(load(name, bytes, &none).unwrap(), m, "{name}");
    }
}

/// A square with a material whose inputs come from textures: `inputs` of the surface, and the
/// `nodes` beside it.
fn textured(inputs: &str, nodes: &str) -> String {
    let uvs = " texCoord2f[] primvars:st = [(0, 0), (1, 0), (1, 1), (0, 1)] ( interpolation = \"vertex\" )\n texCoord2f[] primvars:second = [(0, 0), (2, 0), (2, 2), (0, 2)] ( interpolation = \"vertex\" )\n rel material:binding = </L>";
    format!(
        "{}def Material \"L\" {{\n token outputs:surface.connect = </L/S.outputs:surface>\n def Shader \"S\" {{\n uniform token info:id = \"UsdPreviewSurface\"\n{inputs}\n}}\n{nodes}\n}}\n",
        square("M", uvs)
    )
}

/// Texture values that are numbers, not colours.
const RAW: &str = " token inputs:sourceColorSpace = \"raw\"";

fn texture_node(name: &str, file: &str, more: &str) -> String {
    format!("def Shader \"{name}\" {{\n uniform token info:id = \"UsdUVTexture\"\n asset inputs:file = @{file}@\n{more}\n}}\n")
}

#[test]
fn a_package_brings_its_textures_and_packs_the_channels_the_renderer_reads() {
    let inputs = " color3f inputs:diffuseColor.connect = </L/Base.outputs:rgb>\n float inputs:opacity.connect = </L/Mask.outputs:r>\n float inputs:roughness.connect = </L/Rough.outputs:r>\n float inputs:metallic.connect = </L/Metal.outputs:g>\n normal3f inputs:normal.connect = </L/Bumps.outputs:rgb>";
    let nodes = [
        texture_node("Base", "maps/base.png", " float4 inputs:scale = (0.5, 1, 1, 1)\n token inputs:wrapS = \"clamp\""),
        texture_node("Mask", "./maps/grey.png", RAW),
        texture_node("Rough", "../scene/maps/grey.png", RAW),
        texture_node("Metal", "maps/metal.png", RAW),
        texture_node("Bumps", "maps/bumps.png", " float4 inputs:scale = (2, -2, 2, 1)\n float4 inputs:bias = (-1, 1, -1, 0)"),
    ]
    .concat();
    let layer = usda(&textured(inputs, &nodes));
    let base = png(2, 1, |x, _| [if x == 0 { 255 } else { 0 }, 40, 80, 255]);
    let grey = png(1, 1, |_, _| [51, 51, 51, 255]);
    let metal = png(1, 1, |_, _| [0, 204, 0, 255]);
    let bumps = png(1, 1, |_, _| [128, 230, 200, 255]);
    let files: [(&str, &[u8]); 5] = [
        ("scene/main.usda", &layer),
        ("scene/maps/base.png", &base),
        ("scene/maps/grey.png", &grey),
        ("scene/maps/metal.png", &metal),
        ("scene/maps/bumps.png", &bumps),
    ];
    let m = load("a.usdz", &package(&files), &none).unwrap();
    assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    let look = &m.materials[0];
    let texture = |t: Option<TexRef>| &m.textures[t.unwrap().texture];
    let near = |a: f32, b: f32| (a - b).abs() < 0.01;
    // Colour with the mask as its alpha; the scale stays a factor.
    let color = texture(look.base_color_tex);
    assert_eq!((color.width, color.wrap, look.base_color, look.alpha_mode), (2, [Wrap::Clamp, Wrap::Repeat], [0.5, 1.0, 1.0, 1.0], AlphaMode::Blend));
    assert!(near(color.data[0][0], 1.0) && near(color.data[1][0], 0.0) && near(color.data[1][3], 0.2), "{:?}", color.data);
    // Roughness from one file in green, metalness from another in blue.
    let rough = texture(look.metallic_roughness_tex);
    assert!(near(rough.data[0][1], 0.2) && near(rough.data[0][2], 0.8), "{:?}", rough.data);
    assert_eq!((look.roughness, look.metallic), (1.0, 1.0));
    // A map with its green turned over is turned back.
    let normal = texture(look.normal_tex);
    assert!(near(normal.data[0][0], 0.5) && near(normal.data[0][1], 1.0 - 230.0 / 255.0), "{:?}", normal.data);
    assert!(!m.meshes[0].primitives[0].tangents.is_empty());
}

#[test]
fn an_image_that_fits_is_used_as_it_is_and_shared() {
    let inputs = " float inputs:roughness.connect = </L/T.outputs:g>\n float inputs:metallic.connect = </L/T.outputs:b>\n float inputs:occlusion.connect = </L/T.outputs:r>";
    let body = textured(inputs, &texture_node("T", "orm.png", RAW));
    let image = png(1, 1, |_, _| [10, 20, 30, 255]);
    let m = parse(&usda(&body), &|name| (name == "orm.png").then(|| image.clone())).unwrap();
    assert_eq!(m.textures.len(), 1);
    assert_eq!(m.materials[0].metallic_roughness_tex, m.materials[0].occlusion_tex);
    // Roughness alone must not take metalness from the image's blue.
    let body = textured(" float inputs:roughness.connect = </L/T.outputs:g>\n float inputs:metallic = 0.5", &texture_node("T", "orm.png", RAW));
    let m = parse(&usda(&body), &|_| Some(image.clone())).unwrap();
    assert_eq!((m.materials[0].metallic, m.textures[0].data[0][2]), (0.5, 1.0));
}

#[test]
fn textures_use_the_coordinates_and_placement_the_material_names() {
    let reader = "def Shader \"Uv\" {\n uniform token info:id = \"UsdPrimvarReader_float2\"\n string inputs:varname = \"second\"\n}\ndef Shader \"Move\" {\n uniform token info:id = \"UsdTransform2d\"\n float2 inputs:in.connect = </L/Uv.outputs:result>\n float2 inputs:scale = (3, 1)\n float2 inputs:translation = (0.5, 0)\n}\n";
    let base = " color3f inputs:diffuseColor.connect = </L/T.outputs:rgb>";
    let right_edge = |st: &str| {
        let body = textured(base, &format!("{reader}{}", texture_node("T", "a.png", st)));
        let m = parse(&usda(&body), &|_| Some(png(1, 1, |_, _| [255; 4]))).unwrap();
        m.meshes[0].primitives[0].uvs.iter().fold(0.0f32, |a, uv| a.max(uv[0]))
    };
    assert_eq!(right_edge(""), 1.0);
    assert_eq!(right_edge(" float2 inputs:st.connect = </L/Uv.outputs:result>"), 2.0);
    assert_eq!(right_edge(" float2 inputs:st.connect = </L/Move.outputs:result>"), 6.5);
}

#[test]
fn a_missing_texture_shows_its_fallback_and_is_named() {
    let inputs = " color3f inputs:diffuseColor.connect = </L/T.outputs:rgb>";
    let m = model(&textured(inputs, &texture_node("T", "gone.png", " float4 inputs:fallback = (0.1, 0.2, 0.3, 1)")));
    assert!(m.textures.is_empty() && warned(&m, "gone.png"), "{:?}", m.warnings);
    assert_eq!(m.materials[0].base_color, [0.1, 0.2, 0.3, 1.0]);
}

#[test]
fn references_and_instancers_draw_copies_of_one_mesh() {
    let chair = format!("class Xform \"Chair\" {{\n{}}}\n", square("Seat", ""));
    let copy = |name: &str, x: i32| {
        format!(
            "def Xform \"{name}\" ( prepend references = </Chair> ) {{\n double3 xformOp:translate = ({x}, 0, 0)\n uniform token[] xformOpOrder = [\"xformOp:translate\"]\n}}\n"
        )
    };
    let m = model(&format!("{chair}{}{}", copy("A", 1), copy("B", 2)));
    // The class itself is not drawn.
    assert_eq!(placed(&m).iter().map(|p| p[0][0]).collect::<Vec<_>>(), [1.0, 2.0]);
    assert_eq!(m.meshes.len(), 1);

    let places = " int[] protoIndices = [0, 1, 0, 1]\n point3f[] positions = [(1, 0, 0), (2, 0, 0), (3, 0, 0), (4, 0, 0)]\n quath[] orientations = [(1, 0, 0, 0), (0, 0, 0, 1), (1, 0, 0, 0), (1, 0, 0, 0)]\n float3[] scales = [(1, 1, 1), (1, 1, 1), (5, 5, 5), (1, 1, 1)]\n int64[] invisibleIds = [3]\n rel prototypes = [</I/P/A>, </I/P/B>]";
    let m = model(&format!("def PointInstancer \"I\" {{\n{places}\n def Scope \"P\" {{\n{}{}}}\n}}", square("A", ""), square("B", "")));
    // Copies stand where they are told; the prototypes themselves are not drawn.
    let mut at = placed(&m);
    at.sort_by(|a, b| a[0][0].total_cmp(&b[0][0]));
    assert_eq!(at, [[[1.0, 0.0, 0.0], [2.0, 0.0, 0.0]], [[2.0, 0.0, 0.0], [1.0, 0.0, 0.0]], [[3.0, 0.0, 0.0], [8.0, 0.0, 0.0]]]);
}

#[test]
fn hidden_prims_and_helpers_are_not_drawn() {
    let hidden = [" token visibility = \"invisible\"", " uniform token purpose = \"guide\"", " uniform token purpose = \"proxy\""];
    let hidden: String = hidden.iter().enumerate().map(|(i, more)| square(&format!("H{i}"), more)).collect();
    let off = square("Off", "").replace("\"Off\"", "\"Off\" ( active = false )");
    let m = model(&format!("{hidden}{off}over \"Change\" {{\n{}}}\n{}", square("Under", ""), square("Shown", " uniform token purpose = \"render\"")));
    assert_eq!(m.instances(None, 0.0).iter().map(|i| i.mesh.name.as_str()).collect::<Vec<_>>(), ["Shown"]);
}

#[test]
fn parametric_shapes_stand_along_their_axis() {
    let size = |body: &str| {
        let (lo, hi) = model(body).bounds().unwrap();
        [0, 1, 2].map(|c| ((hi[c] - lo[c]) * 100.0).round() / 100.0)
    };
    assert_eq!(size("def Cube \"C\" { double size = 3 }"), [3.0; 3]);
    assert_eq!(size("def Sphere \"S\" { double radius = 2 }"), [4.0; 3]);
    assert_eq!(size("def Cylinder \"C\" { double height = 6 }"), [2.0, 2.0, 6.0]);
    assert_eq!(size("def Cone \"C\" { double height = 6\n uniform token axis = \"X\" }"), [6.0, 2.0, 2.0]);
    assert_eq!(size("def Plane \"P\" { double width = 5 }"), [5.0, 2.0, 0.0]);
    let red = model("def Cube \"C\" { color3f[] primvars:displayColor = [(1, 0, 0)] }");
    assert_eq!(red.materials[0].base_color, [1.0, 0.0, 0.0, 1.0]);
}

#[test]
fn cameras_and_lights_come_along() {
    let lights = "def DistantLight \"Sun\" { float inputs:intensity = 50000 }\ndef SphereLight \"Bulb\" { float inputs:intensity = 2\n float inputs:exposure = 1\n float inputs:radius = 1 }\ndef SphereLight \"Lamp\" { float inputs:shaping:cone:angle = 30\n color3f inputs:color = (1, 0, 0) }\n";
    let cameras = "def Camera \"Main\" { float focalLength = 10\n float verticalAperture = 20\n double3 xformOp:translate = (0, 0, 9)\n uniform token[] xformOpOrder = [\"xformOp:translate\"] }\ndef Camera \"Plan\" { token projection = \"orthographic\"\n float verticalAperture = 40 }\n";
    let m = model(&format!("{}{lights}{cameras}", square("M", "")));
    let CameraProjection::Perspective { yfov, .. } = m.cameras[0].projection else { panic!() };
    assert!((yfov.to_degrees() - 90.0).abs() < 1e-6);
    assert!(matches!(m.cameras[1].projection, CameraProjection::Orthographic { ymag, .. } if (ymag - 2.0).abs() < 1e-9));
    assert_eq!(m.placed(false, None, 0.0)[0].world.apply(vec3(0.0, 0.0, 0.0)).z, 9.0);
    let [sun, bulb, lamp] = m.lights.as_slice() else { panic!() };
    // The sun of the schema's defaults shows surfaces in about their own colour.
    assert!(sun.kind == ModelLightKind::Directional && (0.9..1.2).contains(&sun.intensity), "{}", sun.intensity);
    // 2 × 2¹ over a disc of radius 1.
    assert!(bulb.kind == ModelLightKind::Point && (bulb.intensity - 4.0).abs() < 1e-6);
    assert!(matches!(lamp.kind, ModelLightKind::Spot { outer, .. } if (outer.to_degrees() - 30.0).abs() < 1e-6) && lamp.color == [1.0, 0.0, 0.0]);
}

#[test]
fn what_is_not_read_is_named() {
    let animated = "def Xform \"A\" {\n double3 xformOp:translate.timeSamples = {\n 0: (0, 0, 0),\n 24: (9, 0, 0),\n }\n uniform token[] xformOpOrder = [\"xformOp:translate\"]\n}\n";
    let others = "def BasisCurves \"Hair\" {}\ndef Xform \"Far\" ( prepend references = @other.usda@ ) {}\n";
    let m = model(&format!("{}{animated}{others}", square("M", "")));
    for about in ["animation", "BasisCurves", "external references"] {
        assert!(warned(&m, about), "{about}: {:?}", m.warnings);
    }
    assert!(!warned(&model(&square("M", "")), "animation"));
    // A file whose meshes are all elsewhere says so.
    let Err(e) = parse(&usda(others), &none) else { panic!() };
    assert!(e.to_string().contains("external references"), "{e}");
}

#[test]
fn a_binary_layer_with_samples_is_known_to_be_animated() {
    // The writer has no samples; a property of that name puts the word in the token table.
    let layer = |name: &str| {
        let mut prim = UsdPrim::new("A", "Xform");
        prim.attrs = vec![UsdAttr::new(name, "int", Some(UsdValue::Int(1)))];
        write_usdc(&UsdLayer::new(prim)).unwrap()
    };
    let animated = |name: &str| names_field(&layer(name), "timeSamples", &[]);
    assert!(animated("timeSamples") && !animated("other"));
}

#[test]
fn hostile_layers_end_in_an_error_or_a_small_model() {
    // An instancer of itself, and one instancer inside the next.
    let own = "def PointInstancer \"I\" {\n int[] protoIndices = [0, 0]\n point3f[] positions = [(0, 0, 0), (1, 0, 0)]\n rel prototypes = [</I>]\n}";
    assert!(parse(&usda(own), &none).is_err());
    // A prim that references what it is in.
    assert!(parse(&usda(&format!("def Xform \"A\" {{\n{}def Xform \"B\" ( references = </A> ) {{}}\n}}", square("M", ""))), &none).is_err());
    // Many copies of a heavy shape.
    let many = |n: usize| format!("[{}]", vec!["0"; n].join(","));
    let places = format!("[{}]", vec!["(0,0,0)"; 20_000].join(","));
    let heavy = format!(
        "def PointInstancer \"I\" {{\n int[] protoIndices = {}\n point3f[] positions = {places}\n rel prototypes = [</I/S>]\n def Sphere \"S\" {{}}\n}}",
        many(20_000)
    );
    assert!(parse(&usda(&heavy), &none).is_err());
    // Values that are no numbers, and connections that go round.
    let odd = " point3f[] normals = [(nan, 0, 0)]\n float2[] primvars:st = [(inf, 0)]\n double3 xformOp:scale = (nan, 1, 1)\n uniform token[] xformOpOrder = [\"xformOp:scale\", \"xformOp:none\"]";
    let m = model(&square("M", odd));
    assert!(m.meshes[0].primitives[0].positions.iter().flatten().all(|v| v.is_finite()) && warned(&m, "transform"));
    let round = textured(" float inputs:roughness.connect = </L.inputs:a>", "")
        .replace("def Material \"L\" {", "def Material \"L\" {\n float inputs:a.connect = </L.inputs:a>");
    assert_eq!(model(&round).materials[0].roughness, 0.5);
}

#[test]
fn cut_off_and_altered_files_never_panic() {
    let mut mesh = UsdPrim::new("M", "Mesh");
    mesh.attrs = vec![
        UsdAttr::new("faceVertexCounts", "int[]", Some(UsdValue::Ints(vec![3; 40]))),
        UsdAttr::new("faceVertexIndices", "int[]", Some(UsdValue::Ints((0..120).map(|i| i % 3).collect()))),
        UsdAttr::new("points", "point3f[]", Some(UsdValue::Vec3fs(vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]))),
    ];
    let binary = write_usdc(&UsdLayer::new(mesh)).unwrap();
    let text = usda(TWO_FACES);
    let zip = package(&[("a.usdc", &binary)]);
    for file in [&binary, &text, &zip] {
        assert!(parse(file, &none).is_ok());
        for cut in 0..file.len() {
            let _ = parse(&file[..cut], &none);
        }
        for at in 0..file.len() {
            for value in [0, 0x7F, 0xFF] {
                let mut altered = file.clone();
                altered[at] = value;
                let _ = parse(&altered, &none);
            }
        }
    }
    assert!(parse(&package(&[("readme.txt", b"hello")]), &none).is_err());
}

#[test]
fn asset_paths_stay_inside_the_package() {
    assert_eq!(package_path("a/b", "../c/./d.png").as_deref(), Some("a/c/d.png"));
    assert_eq!(package_path("a", "../../d.png"), None);
}

/// The materials the drawn meshes show, by mesh instance.
fn shown(m: &Model) -> Vec<&crate::Material> {
    m.instances(None, 0.0).iter().map(|i| &m.materials[i.mesh.primitives[0].material.unwrap()]).collect()
}

#[test]
fn a_copy_can_change_the_material_it_brings() {
    let source = format!(
        "def Xform \"Source\" {{\n{}def Scope \"Looks\" {{\n def Material \"M\" {{\n color3f inputs:tint = (1, 0, 0)\n token outputs:surface.connect = </Source/Looks/M/S.outputs:surface>\n def Shader \"S\" {{\n uniform token info:id = \"UsdPreviewSurface\"\n color3f inputs:diffuseColor.connect = </Source/Looks/M.inputs:tint>\n}}\n}}\n}}\n}}\n",
        square("Seat", " rel material:binding = </Source/Looks/M>")
    );
    let changed = "over \"Looks\" {\n over \"M\" {\n color3f inputs:tint = (0, 0, 1)\n}\n}\n";
    let copy = |name: &str, more: &str| format!("def Xform \"{name}\" ( prepend references = </Source> ) {{\n{more}}}\n");
    let m = model(&format!("{source}{}{}", copy("Same", ""), copy("Changed", changed)));
    let colors: Vec<_> = shown(&m).iter().map(|m| m.base_color).collect();
    assert_eq!(colors, [[1.0, 0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]]);
    // What changes nothing shares the mesh and the material.
    assert_eq!((m.meshes.len(), m.materials.len()), (2, 2));
    // A copy inside a copy.
    let outer = format!(
        "def Xform \"Outer\" {{\n{}}}\ndef Xform \"Again\" ( references = </Outer> ) {{\n over \"Changed\" {{\n{}}}\n}}\n",
        copy("Changed", changed),
        changed.replace("(0, 0, 1)", "(0, 1, 0)")
    );
    let m = model(&format!("{source}{outer}"));
    assert_eq!(shown(&m).iter().map(|m| m.base_color[..3].to_vec()).collect::<Vec<_>>(), [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]]);
}

#[test]
fn a_child_can_be_drawn_below_a_guide() {
    let guide = |purpose: &str| format!("def Xform \"G\" {{\n uniform token purpose = \"guide\"\n{}}}\n", square("Child", purpose));
    let m = model(&format!("{}{}", guide(" uniform token purpose = \"render\""), square("Other", "")));
    assert_eq!(placed(&m).len(), 2);
    assert_eq!(placed(&model(&format!("{}{}", guide(""), square("Other", "")))).len(), 1);
}

#[test]
fn schema_defaults_fill_what_a_file_leaves_out() {
    let sides = |body: &str| model(body).materials[0].double_sided;
    assert!(sides("def Plane \"P\" {}") && !sides("def Plane \"P\" { uniform bool doubleSided = 0 }") && !sides("def Cube \"C\" {}"));
    // Three normals of a triangle are one per point, in the order of the points.
    let turned = "def Mesh \"M\" {\n int[] faceVertexCounts = [3]\n int[] faceVertexIndices = [2, 0, 1]\n point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]\n normal3f[] normals = [(1, 0, 0), (0, 1, 0), (0, 0, 1)]\n}\n";
    let p = &model(turned).meshes[0].primitives[0];
    let at = |place: [f32; 3]| p.normals[p.positions.iter().position(|q| *q == place).unwrap()];
    assert_eq!((at([0.0, 0.0, 0.0]), at([1.0, 0.0, 0.0])), ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]));
    // Sunlight without an angle is as bright as the file says.
    let sun = |angle: &str| {
        model(&format!("{}def DistantLight \"Sun\" {{ float inputs:intensity = 3\n float inputs:angle = {angle} }}", square("M", ""))).lights[0].intensity
    };
    assert!(sun("0") > sun("0.5"));
}

#[test]
fn inactive_subsets_and_hidden_instances_are_left_out() {
    let off = TWO_FACES.replace("def GeomSubset \"Side\" {", "def GeomSubset \"Side\" ( active = false ) {");
    assert_eq!(model(&off).meshes[0].primitives.len(), 1);
    let places = " int[] protoIndices = [0, 0]\n point3f[] positions = [(1, 0, 0), (2, 0, 0)]\n int64[] ids = [-1, 5000000000]\n int64[] invisibleIds = [-1]\n rel prototypes = [</I/A>]";
    let m = model(&format!("def PointInstancer \"I\" {{\n{places}\n{}}}", square("A", "")));
    assert_eq!(placed(&m).iter().map(|p| p[0][0]).collect::<Vec<_>>(), [2.0]);
}

#[test]
fn a_mesh_can_use_a_few_of_many_points() {
    let many = vec!["(9, 9, 9)"; 1000].join(", ");
    let long = format!("class Mesh \"Long\" {{\n point3f[] points = [{many}, (0, 0, 0), (1, 0, 0), (0, 1, 0)]\n}}\n");
    let layer = format!("{long}def Mesh \"M\" ( references = </Long> ) {{\n int[] faceVertexCounts = [3]\n int[] faceVertexIndices = [1000, 1001, 1002]\n}}\n");
    let m = model(&layer);
    assert_eq!((m.triangle_count(), m.bounds().unwrap().1), (1, [1.0, 1.0, 0.0]));
}

#[test]
fn number_textures_are_read_as_their_image_is_stored() {
    let roughness = |space: &str, image: Vec<u8>| {
        let body = textured(" float inputs:roughness.connect = </L/T.outputs:r>", &texture_node("T", "r.png", space));
        let m = parse(&usda(&body), &|_| Some(image.clone())).unwrap();
        m.textures[0].data[0][1]
    };
    let color = || png(1, 1, |_, _| [128, 128, 128, 255]);
    let mut grey = std::io::Cursor::new(vec![]);
    image::GrayImage::from_pixel(1, 1, image::Luma([128])).write_to(&mut grey, image::ImageFormat::Png).unwrap();
    // Left to the image: 8-bit colour is sRGB, one channel is not.
    assert!((roughness("", color()) - 0.216).abs() < 0.01);
    assert!((roughness(RAW, color()) - 0.502).abs() < 0.01);
    assert!((roughness("", grey.into_inner()) - 0.502).abs() < 0.01);
}

#[test]
fn constant_occlusion_is_kept() {
    let m = model(&textured(" float inputs:occlusion = 0.25", ""));
    assert_eq!(m.textures[m.materials[0].occlusion_tex.unwrap().texture].data[0][0], 0.25);
    assert!(model(&textured(" float inputs:occlusion = 1", "")).textures.is_empty());
}

#[test]
fn textures_that_cannot_be_kept_as_they_are_say_so() {
    let wrap = |mode: &str| format!("{RAW}\n token inputs:wrapS = \"{mode}\"");
    let inputs = " float inputs:roughness.connect = </L/A.outputs:g>\n float inputs:metallic.connect = </L/B.outputs:b>";
    let of = |a: &str, b: &str| {
        let body = textured(inputs, &[texture_node("A", "a.png", &wrap(a)), texture_node("B", "a.png", &wrap(b))].concat());
        let model = |body: &str| parse(&usda(body), &|_| Some(png(1, 1, |_, _| [9; 4]))).unwrap();
        // Coordinates that stay inside the image, and ones that leave it.
        [model(&body), model(&body.replace("(1, 0), (1, 1)", "(3, 0), (3, 1)"))]
    };
    let ([inside, outside], [_, black], [_, same]) = (of("repeat", "clamp"), of("black", "black"), of("clamp", "clamp"));
    assert!(warned(&outside, "repeat differently") && warned(&black, "black outside"));
    assert!(inside.warnings.is_empty() && same.warnings.is_empty());
    // Two thin images whose join would hold more pixels than any texture may.
    let inputs = " color3f inputs:diffuseColor.connect = </L/A.outputs:rgb>\n float inputs:opacity.connect = </L/B.outputs:r>";
    let body = textured(inputs, &[texture_node("A", "wide", ""), texture_node("B", "tall", "")].concat());
    let (wide, tall) = (png(16_384, 1, |_, _| [9; 4]), png(1, 16_384, |_, _| [9; 4]));
    let m = parse(&usda(&body), &|name| Some(if name == "wide" { wide.clone() } else { tall.clone() })).unwrap();
    assert!(m.textures.is_empty() && warned(&m, "16384×16384"), "{:?}", m.warnings);
}

#[test]
fn inheritance_is_named() {
    let m = model(&format!("class Xform \"C\" {{\n{}}}\ndef Xform \"A\" ( inherits = </C> ) {{}}\n{}", square("Lost", ""), square("M", "")));
    assert!(warned(&m, "inherit"), "{:?}", m.warnings);
}
