//! Apply Color LUT (`ADBE Apply Color LUT2`, #3314) arrives as EffectCraft's Apply Color LUT with
//! the LUT the file embeds: an ICC device link profile in the instance's `sdat`, built here into
//! `synthetic.aep` in place of its Glow (the values are made up; the layout is the one the issue
//! reads from a project of After Effects 2026: a 28-byte header ending in the profile's size, then
//! the profile with a `mAB ` AToB table).

use crate::import::fx_inject::{Default, Fx, bytes_with_effect, import_bytes, losses, other, sspc, v};
use craft_cms::Profile;
use craft_cms::lutfile::parse_cube;
use craft_cms::pipeline::Pipeline;
use effectcraft_aep::import::LossCategory;
use effectcraft_aep::{Body, Chunk, ParamKind as K};
use effectcraft_keyframe::Value;

const MATCH_NAME: &str = "ADBE Apply Color LUT2";

/// The effect as After Effects writes it: a group start named `<LUT not set>` and its end.
fn effect() -> Fx {
    Fx {
        match_name: MATCH_NAME,
        name: "Apply Color LUT",
        defs: vec![other(K::GroupStart, "<LUT not set>", Default::None), other(K::GroupEnd, "", Default::None)],
        values: vec![],
        data: vec![],
        keys: vec![],
    }
}

/// `synthetic.aep` with the effect and, when given, `sdat` as its sequence data.
fn with_sdat(sdat: Option<Vec<u8>>) -> Vec<u8> {
    bytes_with_effect(MATCH_NAME, |template| {
        let mut instance = sspc(&effect(), template);
        if let (Some(sdat), Body::List { children, .. }) = (sdat.clone(), &mut instance.body) {
            children.push(Chunk::data(*b"sdat", sdat));
        }
        instance
    })
}

fn be32(v: usize) -> [u8; 4] {
    u32::try_from(v).expect("fits").to_be_bytes()
}

/// A `curv` curve: the identity (no entries) or a gamma (one entry, u8Fixed8).
fn curve(gamma: Option<f64>) -> Vec<u8> {
    let mut c = b"curv\0\0\0\0".to_vec();
    match gamma {
        None => c.extend(be32(0)),
        Some(g) => {
            c.extend(be32(1));
            c.extend(((g * 256.0).round() as u16).to_be_bytes());
            c.extend([0, 0]);
        }
    }
    c
}

/// The sequence data of an instance: the header and an ICC v4 device link profile (RGB to RGB)
/// whose AToB0 is a `mAB ` table with a `grid`^3 CLUT of 16-bit values (the first input channel
/// slowest, as ICC stores it; `node` gives the output of node `[r, g, b]` in 0..1), identity B
/// curves and A curves that are the identity or a gamma. With `scale` the table also has an
/// identity M curves stage and a matrix that multiplies every channel by it (after the CLUT).
fn device_link_sdat(grid: usize, node: impl Fn([usize; 3]) -> [f64; 3], a_gamma: Option<f64>, scale: Option<f64>) -> Vec<u8> {
    device_link_sdat_grid([grid; 3], node, a_gamma, scale)
}

/// [`device_link_sdat`] with a CLUT of `grid[0]` × `grid[1]` × `grid[2]` nodes (red, green, blue).
fn device_link_sdat_grid(grid: [usize; 3], node: impl Fn([usize; 3]) -> [f64; 3], a_gamma: Option<f64>, scale: Option<f64>) -> Vec<u8> {
    device_link_sdat_curves(grid, node, &curve(a_gamma), scale)
}

/// A `curv` curve sampled at two points, 0 and 1: a table whose values are the identity.
fn sampled_identity_curve() -> Vec<u8> {
    let mut c = b"curv\0\0\0\0".to_vec();
    c.extend(be32(2));
    c.extend([0, 0, 0xff, 0xff]);
    c
}

/// [`device_link_sdat_grid`] with `a_curve` as each of the three A curves.
fn device_link_sdat_curves(grid: [usize; 3], node: impl Fn([usize; 3]) -> [f64; 3], a_curve: &[u8], scale: Option<f64>) -> Vec<u8> {
    let b_curves: Vec<u8> = (0..3).flat_map(|_| curve(None)).collect();
    // The matrix (nine s15Fixed16 numbers, then the three offsets) and the M curves.
    let mut matrix = Vec::new();
    let mut m_curves = Vec::new();
    if let Some(scale) = scale {
        for k in 0..12 {
            let v = if k % 4 == 0 && k < 9 { scale } else { 0.0 };
            matrix.extend(((v * 65536.0).round() as i32).to_be_bytes());
        }
        m_curves = (0..3).flat_map(|_| curve(None)).collect();
    }
    let (matrix_at, m_curves_at) = (32 + b_curves.len(), 32 + b_curves.len() + matrix.len());
    let clut_at = m_curves_at + m_curves.len();
    let mut clut = vec![0u8; 20];
    for (at, n) in grid.iter().enumerate() {
        clut[at] = u8::try_from(*n).expect("fits");
    }
    clut[16] = 2;
    for r in 0..grid[0] {
        for g in 0..grid[1] {
            for b in 0..grid[2] {
                for value in node([r, g, b]) {
                    clut.extend(((value * 65535.0).round() as u16).to_be_bytes());
                }
            }
        }
    }
    clut.resize(clut.len().next_multiple_of(4), 0);
    let a_at = clut_at + clut.len();
    let a_curves: Vec<u8> = (0..3).flat_map(|_| a_curve.iter().copied()).collect();
    // The table: signature, the channel counts, then the offsets of the B curves, the matrix, the
    // M curves, the CLUT and the A curves (no matrix and M curves unless `scale` is given).
    let mut table = b"mAB \0\0\0\0\x03\x03\0\0".to_vec();
    let (matrix_off, m_curves_off) = if scale.is_some() { (matrix_at, m_curves_at) } else { (0, 0) };
    for at in [32, matrix_off, m_curves_off, clut_at, a_at] {
        table.extend(be32(at));
    }
    table.extend(b_curves);
    table.extend(matrix);
    table.extend(m_curves);
    table.extend(clut);
    table.extend(a_curves);
    let mut profile = vec![0u8; 128];
    profile[4..8].copy_from_slice(b"ADBE");
    profile[8] = 4;
    profile[9] = 0x30;
    profile[12..16].copy_from_slice(b"link");
    profile[16..20].copy_from_slice(b"RGB ");
    profile[20..24].copy_from_slice(b"RGB ");
    profile[36..40].copy_from_slice(b"acsp");
    // One tag, A2B0, right after the tag table.
    profile.extend(be32(1));
    profile.extend(b"A2B0");
    profile.extend(be32(144));
    profile.extend(be32(table.len()));
    profile.extend(table);
    let size = be32(profile.len());
    profile[..4].copy_from_slice(&size);
    let mut out = vec![0u8; 24];
    out.extend(size);
    out.extend(profile);
    out
}

/// The `lut` text of the imported Apply Color LUT.
fn imported_cube(bytes: &[u8]) -> (String, effectcraft_aep::import::ImportResult) {
    let (g, r) = import_bytes(bytes, "ec.utility.applylut");
    let Value::Str(cube) = v(&g.expect("Apply Color LUT"), "lut") else { panic!("the LUT is text") };
    (cube, r)
}

/// A table whose output is its input channels turned: red is the node's blue, green its red and
/// blue its green. Nothing about the order of nodes is symmetric, so a wrong channel or loop order
/// shows.
fn turned(node: [usize; 3]) -> [f64; 3] {
    let at = |i: usize| node[i] as f64 / 2.0;
    [at(2), at(0), at(1)]
}

#[test]
fn apply_color_lut_arrives_with_the_lut_the_file_embeds() {
    let (cube, r) = imported_cube(&with_sdat(Some(device_link_sdat(3, turned, None, None))));
    let lut = parse_cube(&cube).expect("a cube file");
    assert_eq!(lut.size, 3);
    // Red fastest, then green, then blue: row r + 3 g + 9 b holds the output of node [r, g, b].
    for b in 0..3 {
        for g in 0..3 {
            for red in 0..3 {
                let row = &lut.data[3 * (red + 3 * g + 9 * b)..][..3];
                let want = turned([red, g, b]);
                assert!(row.iter().zip(want).all(|(a, w)| (f64::from(*a) - w).abs() < 1e-4), "node {red} {g} {b}: {row:?} != {want:?}");
            }
        }
    }
    // Through the effect's own reader: red 1, green 0 and blue 0.5 is node [2, 0, 1].
    let out = effectcraft_effects::load_lut(&cube).expect("the effect reads the text").apply([1.0, 0.0, 0.5]);
    assert!(out.iter().zip([0.5, 1.0, 0.0]).all(|(a, w)| (a - w).abs() < 1e-3), "{out:?}");
    // Nothing is lost and nothing is a placeholder.
    assert!(losses(&r, LossCategory::Effects, MATCH_NAME).is_empty(), "{:?}", losses(&r, LossCategory::Effects, MATCH_NAME));
    assert_eq!(r.report.imported.placeholder_effects, 0);
}

#[test]
fn apply_color_lut_with_input_curves_is_sampled_through_them_and_reported() {
    // A gamma 2 curve in front of the table: input 0.5 reaches the table as 0.25, so the middle
    // row of the cube holds 0.25 where the table's own middle node would give 0.5.
    let (cube, r) = imported_cube(&with_sdat(Some(device_link_sdat(3, turned, Some(2.0), None))));
    let lut = parse_cube(&cube).expect("a cube file");
    let middle = &lut.data[3 * (1 + 3 + 9)..][..3];
    assert!(middle.iter().all(|v| (v - 0.25).abs() < 1e-3), "{middle:?}");
    let found = losses(&r, LossCategory::Effects, MATCH_NAME);
    assert!(found.len() == 1 && found[0].contains("only approximates"), "{found:?}");
}

#[test]
fn apply_color_lut_keeps_outputs_beyond_one_from_a_matrix() {
    // The identity table followed by a matrix that doubles every channel: white comes out as 2, and
    // the cube keeps it where a clamp to 0..1 would store 1.
    let identity = |n: [usize; 3]| n.map(|i| i as f64 / 2.0);
    let (cube, r) = imported_cube(&with_sdat(Some(device_link_sdat(3, identity, None, Some(2.0)))));
    let lut = parse_cube(&cube).expect("a cube file");
    let white = &lut.data[3 * 26..][..3];
    assert!(white.iter().all(|v| (v - 2.0).abs() < 1e-3), "{white:?}");
    let middle = &lut.data[3 * (1 + 3 + 9)..][..3];
    assert!(middle.iter().all(|v| (v - 1.0).abs() < 1e-3), "{middle:?}");
    // Through the effect's own reader, between nodes: input 0.75 is halfway from 1 to 2 (per channel).
    let out = effectcraft_effects::load_lut(&cube).expect("the effect reads the text").apply([0.75, 0.75, 0.75]);
    assert!(out.iter().all(|v| (v - 1.5).abs() < 1e-3), "{out:?}");
    // The identity curves make the cube exact: nothing is reported.
    assert!(losses(&r, LossCategory::Effects, MATCH_NAME).is_empty());
}

#[test]
fn apply_color_lut_without_a_lut_imports_empty() {
    // No sequence data and a header with no profile behind it: no LUT is set.
    for sdat in [None, Some(vec![0u8; 28])] {
        let (cube, r) = imported_cube(&with_sdat(sdat));
        assert_eq!(cube, "");
        assert!(losses(&r, LossCategory::Effects, MATCH_NAME).is_empty());
        assert_eq!(r.report.imported.placeholder_effects, 0);
    }
}

#[test]
fn apply_color_lut_with_an_unreadable_profile_stays_a_placeholder_and_says_why() {
    let mut data = vec![0u8; 28];
    data.extend([7u8; 200]);
    let bytes = with_sdat(Some(data));
    let (g, r) = import_bytes(&bytes, MATCH_NAME);
    assert!(g.is_some(), "kept under its After Effects name");
    assert_eq!(r.report.imported.placeholder_effects, 1);
    let found = losses(&r, LossCategory::Effects, MATCH_NAME);
    assert!(found.iter().any(|l| l.contains("color profile cannot be read")), "{found:?}");
    assert!(found.iter().any(|l| l.ends_with("kept without rendering")), "{found:?}");
}

/// The pipeline of the profile in `sdat`, as the importer builds it: the reference the cube is
/// compared with.
fn pipeline_of(sdat: &[u8]) -> Pipeline {
    let profile = Profile::parse(&sdat[28..]).expect("a profile");
    let table = profile.a2b.iter().flatten().next().expect("an AToB table");
    Pipeline::new(3, table.stages.clone()).expect("a pipeline")
}

/// The largest difference, over points between the cube's nodes, between the effect reading `cube`
/// and the profile's own pipeline.
fn largest_interior_error(cube: &str, sdat: &[u8]) -> f32 {
    let reference = pipeline_of(sdat);
    let lut = effectcraft_effects::load_lut(cube).expect("the effect reads the text");
    let at = [0.07f32, 0.21, 0.38, 0.5, 0.63, 0.79, 0.93];
    let mut worst = 0.0f32;
    for r in at {
        for g in at {
            for b in at {
                let rgb = [r, g, b];
                let mut want = [0.0f32; 3];
                reference.eval(&rgb, &mut want).expect("evaluates");
                let got = lut.apply(rgb);
                worst = worst.max(got.iter().zip(want).map(|(a, w)| (a - w).abs()).fold(0.0, f32::max));
            }
        }
    }
    worst
}

/// #5021: a grid much longer in one direction than the others (here 2 × 2 × 129, a few hundred
/// nodes) is not sampled as a full 129³ cube: the cube stays within a budget (the default cube, or
/// eight times the grid's nodes), so a small file can't make the import evaluate millions of nodes
/// and write tens of megabytes of text. The cube is still reported as approximate, as every uneven
/// grid is, and between its nodes it follows the profile.
#[test]
fn an_uneven_grid_is_sampled_on_a_cube_of_its_own_node_count() {
    let grid = [2, 2, 129];
    let nodes: usize = grid.iter().product();
    // Nonlinear along the long axis (blue squared), linear along the others.
    let node = |n: [usize; 3]| [n[0] as f64, n[1] as f64 * 0.5, (n[2] as f64 / 128.0).powi(2)];
    // The affine stage after the CLUT also survives certification and baking.
    let sdat = device_link_sdat_grid(grid, node, None, Some(2.0));
    let (cube, r) = imported_cube(&with_sdat(Some(sdat.clone())));
    let lut = parse_cube(&cube).expect("a cube file");
    assert!(lut.size < 129, "not the full 129³: {}", lut.size);
    assert_eq!(lut.size, 33, "the 2 × 2 × 129 grid is sampled on a 33³ cube");
    assert!(lut.size.pow(3) <= 33usize.pow(3).max(8 * nodes), "within the budget: {}", lut.size);
    assert!(cube.len() < 2 * 1024 * 1024, "the text stays small: {} bytes", cube.len());
    // The cube's nodes fall on every fourth node of the blue axis: its corners are the grid's corners.
    let corner = |r: usize, g: usize, b: usize| lut.data[3 * (r + lut.size * (g + lut.size * b))..][..3].to_vec();
    let last = lut.size - 1;
    assert!(corner(0, 0, 0).iter().all(|v| v.abs() < 1e-3), "{:?}", corner(0, 0, 0));
    assert!(corner(last, last, last).iter().zip([2.0, 1.0, 2.0]).all(|(v, w)| (v - w).abs() < 1e-3), "{:?}", corner(last, last, last));
    // Between its nodes, the effect's reading of the cube is within 1e-3 of the profile's own value
    // (the curvature of the blue ramp over a cube step).
    let error = largest_interior_error(&cube, &sdat);
    assert!(error < 1e-3, "interior error {error}");
    let found = losses(&r, LossCategory::Effects, MATCH_NAME);
    assert!(found.len() == 1 && found[0].contains("only approximates"), "{found:?}");
}

/// An uneven grid that was cheap to sample keeps every node of its longest axis: 33 × 33 × 17 is
/// sampled on 33³ (twice its nodes), not on a smaller cube whose nodes miss the profile's.
#[test]
fn a_cheap_uneven_grid_keeps_its_longest_side() {
    let node = |n: [usize; 3]| [(n[0] as f64 / 32.0).powi(2), (n[1] as f64 / 32.0).powi(3), (n[2] as f64 / 16.0).powi(2)];
    let sdat = device_link_sdat_grid([33, 33, 17], node, None, None);
    let (cube, _) = imported_cube(&with_sdat(Some(sdat.clone())));
    assert_eq!(parse_cube(&cube).expect("a cube file").size, 33);
    let error = largest_interior_error(&cube, &sdat);
    assert!(error < 1e-3, "interior error {error}");
}

#[test]
fn a_lut_that_cannot_be_verified_after_reduction_stays_a_placeholder() {
    // 42³ is just beyond the 41³ full-cube limit for these few source nodes. This
    // transform couples two input axes, so the separable reduction cannot verify it.
    let node = |n: [usize; 3]| [n[0] as f64 * n[1] as f64, n[1] as f64, n[2] as f64 / 41.0];
    let bytes = with_sdat(Some(device_link_sdat_grid([2, 2, 42], node, None, None)));
    let (g, r) = import_bytes(&bytes, MATCH_NAME);
    assert!(g.is_some(), "kept under its After Effects name");
    assert_eq!(r.report.imported.placeholder_effects, 1);
    let losses = losses(&r, LossCategory::Effects, MATCH_NAME);
    assert!(losses.iter().any(|l| l.contains("reduced accuracy cannot be verified")), "{losses:?}");
    assert!(losses.iter().any(|l| l.ends_with("kept without rendering")), "{losses:?}");
}

/// CodeRabbit on #5701: A curves sampled as a table whose values are the identity are the identity
/// too, so a reducible profile with them is reduced and keeps rendering, as with plain identity curves.
#[test]
fn sampled_identity_curves_before_the_clut_still_reduce() {
    let node = |n: [usize; 3]| [n[0] as f64, n[1] as f64, n[2] as f64 / 41.0];
    let sdat = device_link_sdat_curves([2, 2, 42], node, &sampled_identity_curve(), None);
    let (cube, r) = imported_cube(&with_sdat(Some(sdat)));
    assert_eq!(r.report.imported.placeholder_effects, 0, "{:?}", losses(&r, LossCategory::Effects, MATCH_NAME));
    let out = effectcraft_effects::load_lut(&cube).expect("the effect reads the text").apply([0.5, 0.5, 0.5]);
    assert!(out.iter().all(|v| (v - 0.5).abs() < 1e-3), "{out:?}");
}

#[test]
fn a_modest_coupled_grid_keeps_rendering_as_before() {
    let node = |n: [usize; 3]| [n[0] as f64 * n[1] as f64, n[1] as f64, n[2] as f64 / 33.0];
    let sdat = device_link_sdat_grid([2, 2, 34], node, None, None);
    let (cube, r) = imported_cube(&with_sdat(Some(sdat)));
    assert_eq!(parse_cube(&cube).expect("a cube file").size, 34);
    assert_eq!(r.report.imported.placeholder_effects, 0);
    let out = effectcraft_effects::load_lut(&cube).expect("the effect reads the text").apply([0.5, 0.5, 0.5]);
    assert!(out.iter().all(|v| (v - 0.5).abs() < 1e-3), "{out:?}");
}

/// An even grid is still sampled at its own nodes, exactly.
#[test]
fn an_even_grid_keeps_its_size() {
    let (cube, r) = imported_cube(&with_sdat(Some(device_link_sdat(17, |n| [n[0] as f64 / 16.0, n[1] as f64 / 16.0, n[2] as f64 / 16.0], None, None))));
    assert_eq!(parse_cube(&cube).expect("a cube file").size, 17);
    assert!(losses(&r, LossCategory::Effects, MATCH_NAME).is_empty());
}
