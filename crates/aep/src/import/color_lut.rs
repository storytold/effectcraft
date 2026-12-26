//! Apply Color LUT (`ADBE Apply Color LUT2`) to EffectCraft's Apply Color LUT (`ec.utility.applylut`).
//!
//! The effect has no value parameters: `parT` holds a group start (named `<LUT not set>`, a static
//! label) and its end. The LUT itself is embedded in the instance's sequence data (`sdat`, a child
//! of the effect's `sspc`): a 28-byte header that ends in the profile's size, then an ICC v4
//! **device link** profile (RGB to RGB) whose `A2B0` table is a `mAB ` pipeline (A curves, CLUT, M
//! curves, matrix, B curves). The importer decodes it with `craft-cms` and writes the pipeline as
//! inline `.cube` text, which `ec.utility.applylut` takes in place of a file path.
//!
//! - The cube is sampled on a grid as large as the profile's CLUT (an uneven CLUT on a cube of its
//!   longest side, shrunk only when that would hold far more nodes than the profile, #5021), red
//!   fastest (the CLUT stores the first input channel slowest). The whole pipeline is
//!   sampled at the grid nodes, so a matrix after the CLUT is part of the cube and outputs outside
//!   0..1 are kept (the effect's reader takes them). With identity curves and a cubic grid the
//!   cube holds the pipeline's own values at the CLUT's nodes and is exact; with any other curve
//!   the result is an approximation, which is reported.
//! - A reduced cube is accepted only for a verifiable separable transform within the color
//!   error budget; otherwise it stays a non-rendering placeholder, with the reason reported.
//! - No `sdat`, or one with nothing after the header: no LUT is set, the effect arrives empty (as in
//!   After Effects it does nothing).
//! - A profile that cannot be read stays a placeholder (the caller keeps the effect's name and
//!   reports why).

use craft_cms::clut::Clut;
use craft_cms::lutfile::{LutFile, MAX_SIZE, write_cube};
use craft_cms::pipeline::{Pipeline, Stage};
use craft_cms::{ColorSpace, Curve, Profile, ProfileClass};

use crate::Effect as AepEffect;

/// The bytes before the profile in `sdat` (the last four are the profile's size).
const HEADER: usize = 28;

/// The cube size when the profile has no CLUT to take it from.
const DEFAULT_SIZE: usize = 33;
// The original representation is still modest at 41³. Keep it for near-default cubes rather
// than discarding previously rendering transforms solely because of the ratio budget.
const MAX_MODEST_CUBE: usize = 41;
const MAX_BOUNDED_CUBE_TEXT: usize = 3 * 1024 * 1024;

// A reduced cube is at most the default 33³; the separability check scans this many
// source nodes at most once per input/output axis pair.
const MAX_REDUCED_SOURCE_NODES: usize = 4 * DEFAULT_SIZE.pow(3);
// Reserve part of the 0.001 target for f32 arithmetic and decimal .cube serialization. This is
// an absolute error in normalized output channels, not a perceptual color-distance metric.
const REDUCED_AXIS_BUDGET: f32 = 0.0009;

/// A decoded LUT.
pub(crate) struct ColorLut {
    /// The `.cube` text.
    pub cube: String,
    /// The grid size of the cube.
    pub size: usize,
    /// Why the cube only approximates the profile, when it does: its curves are not the identity
    /// (the cube is linear between its nodes, the profile is not) or its grid is not cubic.
    pub approximate: Option<&'static str>,
}

/// The LUT of `fx`: `Ok(None)` when none is set, `Err` with the reason when the profile cannot be
/// read.
pub(crate) fn read(fx: &AepEffect<'_, '_>) -> Result<Option<ColorLut>, String> {
    match fx.chunk().child(b"sdat").and_then(|c| c.bytes()) {
        Some(sdat) => decode(sdat),
        None => Ok(None),
    }
}

/// The LUT in the sequence data `sdat`.
fn decode(sdat: &[u8]) -> Result<Option<ColorLut>, String> {
    let Some(icc) = sdat.get(HEADER..).filter(|p| !p.is_empty()) else { return Ok(None) };
    let profile = Profile::parse(icc).map_err(|e| format!("its color profile cannot be read ({e})"))?;
    if profile.class != ProfileClass::DeviceLink || profile.color_space != ColorSpace::Rgb {
        return Err(format!("its color profile is a {:?} profile in {:?}, not an RGB device link", profile.class, profile.color_space));
    }
    let Some(table) = profile.a2b.iter().flatten().next() else { return Err("its color profile has no AToB table".into()) };
    if (table.inputs, table.outputs) != (3, 3) {
        return Err(format!("its color profile's table maps {} to {} channels, not 3 to 3", table.inputs, table.outputs));
    }
    let pipeline = Pipeline::new(3, table.stages.clone()).map_err(|e| format!("its color profile's table cannot be evaluated ({e})"))?;
    // The grid of the CLUT; sampling at its nodes is exact when every curve of the table is
    // the identity.
    let grid = table.stages.iter().find_map(|s| if let Stage::Clut(c) = s { Some(c.grid().to_vec()) } else { None });
    let largest = grid.as_ref().and_then(|g| g.iter().copied().max()).filter(|n| *n >= 2).unwrap_or(DEFAULT_SIZE);
    let curves_move = table.stages.iter().any(|s| matches!(s, Stage::Curves(c) if !c.iter().all(Curve::is_identity)));
    let uneven_grid = grid.as_ref().is_some_and(|g| g.iter().any(|n| *n != largest));
    // An even grid is sampled at its own nodes. An uneven one can't be (a cube is the same size in
    // every direction). A cube as long as its longest side keeps every node of the longest axis, but
    // can hold far more nodes than the profile: 2 × 2 × 129 holds 516 nodes and would sample 129³,
    // two million evaluations and tens of megabytes of text from a few hundred bytes (#5021). So
    // the cube is shrunk only when it would exceed a budget (the default cube, or eight times the
    // grid's nodes if that is more); a grid that was cheap keeps its longest side. Reduced cubes
    // have a stricter absolute ceiling and must pass the fidelity check below.
    let (size, bounded) = match &grid {
        Some(g) if uneven_grid => {
            let nodes = g.iter().fold(1usize, |n, side| n.saturating_mul(*side));
            let budget = DEFAULT_SIZE.pow(3).max(nodes.saturating_mul(8));
            if largest.pow(3) <= budget {
                (largest, false)
            } else if largest <= MAX_MODEST_CUBE {
                (largest, true)
            } else {
                // Prefer a cube whose nodes are a subset of those on the longest source axis.
                let fit = DEFAULT_SIZE;
                ((fit.div_ceil(2).max(2)..=fit).rev().find(|n| (largest - 1) % (n - 1) == 0).unwrap_or(fit), true)
            }
        }
        _ => (largest, false),
    };
    let approximate = if curves_move {
        Some("its curves are not the identity")
    } else if uneven_grid {
        Some("its grid is not the same size in every direction")
    } else {
        None
    };
    // (`LutFile::from_fn` would clamp every sample to 0..1: the pipeline's matrix can give more.)
    if !(2..=MAX_SIZE).contains(&size) {
        return Err(format!("its color profile's table does not fit a cube (unsupported LUT size {size})"));
    }
    let reduced = (size < largest).then(|| reduced_clut(&table.stages)).transpose()?;
    let title_limit = if bounded { 256 } else { usize::MAX };
    let title: String = profile.description.chars().filter(|c| !c.is_control()).take(title_limit).collect();
    let title = if title.trim().is_empty() { "Apply Color LUT" } else { title.trim() };
    let last = (size - 1) as f32;
    let mut data = Vec::with_capacity(3 * size.pow(3));
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                let rgb = [r as f32 / last, g as f32 / last, b as f32 / last];
                let mut out = [0.0f32; 3];
                // (The only error is a slice of the wrong length: the pipeline has 3 inputs and outputs.)
                data.extend(pipeline.eval(&rgb, &mut out).map_or(rgb, |()| out));
            }
        }
    }
    if let Some(clut) = reduced {
        check_reduced_cube(&pipeline, clut, size, &data)?;
    }
    let lut = LutFile { title: title.to_string(), size, data, domain_min: [0.0; 3], domain_max: [1.0; 3] };
    let cube = write_cube(&lut);
    if bounded && cube.len() > MAX_BOUNDED_CUBE_TEXT {
        return Err("its color lookup table exceeds the 3 MiB limit for a bounded cube".into());
    }
    Ok(Some(ColorLut { cube, size, approximate }))
}

/// To verify a reduced cube, allow one CLUT with each output channel depending on at most one
/// input axis, identity curves, and optionally one affine transform *after* the CLUT. In real
/// arithmetic tetrahedral interpolation of this CLUT and its baked cube is piecewise linear
/// and additive in the three independent axes, even with the affine post-transform.
/// Coupled CLUTs and nonidentity curves do not satisfy this argument.
fn reduced_clut(stages: &[Stage]) -> Result<&Clut, String> {
    let mut source = None;
    let mut has_matrix = false;
    let unsupported = || "its color lookup table needs reduction but has a transform whose reduced accuracy cannot be verified".to_string();
    for stage in stages {
        match stage {
            // A sampled curve whose values are the identity on 0..1 is one too, before the matrix: there its input stays
            // in 0..1 (CodeRabbit on #5701). After the matrix, where values can leave 0..1, only the exact identity is.
            Stage::Curves(c) if c.iter().all(|curve| matches!(curve, Curve::Identity) || (!has_matrix && curve.is_identity())) => {}
            Stage::Clut(clut) if source.is_none() => source = Some(clut),
            Stage::Matrix { rows: 3, cols: 3, m, offset } if source.is_some() && !has_matrix => {
                // Avoid claiming the f32 error margin for unbounded intermediate magnitudes.
                if !m.as_chunks::<3>().0.iter().zip(offset).all(|(row, v)| row.iter().map(|x| x.abs()).sum::<f64>() + v.abs() <= 8.0) {
                    return Err(unsupported());
                }
                has_matrix = true;
            }
            _ => return Err(unsupported()),
        }
    }
    let clut = source.ok_or_else(unsupported)?;
    if clut.nodes() > MAX_REDUCED_SOURCE_NODES {
        return Err("its color lookup table needs reduction but exceeds the fidelity check's source node budget".into());
    }
    let &[r, g, b] = clut.grid() else { return Err(unsupported()) };
    let stride = [g * b, b, 1];
    let data = clut.data();
    for channel in 0..3 {
        if !stride.iter().enumerate().any(|(axis, &step)| {
            data.as_chunks::<3>().0.iter().enumerate().all(|(i, v)| {
                let on_axis = (i / step) % [r, g, b][axis] * step;
                (0.0..=1.0).contains(&v[channel]) && v[channel] == data[3 * on_axis + channel]
            })
        }) {
            return Err(unsupported());
        }
    }
    Ok(clut)
}

/// On each input axis the difference between the two piecewise-linear functions attains its
/// maximum absolute error at a knot of either grid. The sum of the three axis maxima bounds
/// each output channel in the separable model. Also probe midpoints against the actual f32
/// pipeline. The proof is for the supported mathematical model, not arbitrary ICC transforms
/// or a formal floating-point bound.
fn check_reduced_cube(pipeline: &Pipeline, source: &Clut, size: usize, data: &[f32]) -> Result<(), String> {
    let mut total = [0.0; 3];
    for (axis, &nodes) in source.grid().iter().enumerate() {
        let mut peak = [0.0f32; 3];
        let last = size - 1;
        let step = [1, size, size * size][axis];
        for n in [nodes, size].into_iter().filter(|n| *n > 1) {
            let half_steps = 2 * (n - 1);
            for i in 0..=half_steps {
                let x = i as f32 / half_steps as f32;
                let mut rgb = [0.0; 3];
                rgb[axis] = x;
                let mut direct = [0.0; 3];
                pipeline.eval(&rgb, &mut direct).map_err(|e| format!("its reduced color lookup table cannot be checked ({e})"))?;
                let t = x * last as f32;
                let j = (t as usize).min(last - 1);
                let f = t - j as f32;
                for c in 0..3 {
                    let a = data[3 * step * j + c];
                    let b = data[3 * step * (j + 1) + c];
                    let error = (a + (b - a) * f - direct[c]).abs();
                    if !error.is_finite() {
                        return Err("its reduced color lookup table has a non-finite color error".into());
                    }
                    peak[c] = peak[c].max(error);
                }
            }
        }
        for c in 0..3 {
            total[c] += peak[c];
        }
    }
    let worst = total.into_iter().fold(0.0f32, f32::max);
    if worst > REDUCED_AXIS_BUDGET {
        return Err(format!("its reduced color lookup table exceeds the color error budget ({worst:.4}, limit {REDUCED_AXIS_BUDGET})"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduction_rejects_a_peak_between_retained_blue_nodes() {
        let clut = Clut::sample(vec![2, 2, 129], 3, |input, out| {
            out.copy_from_slice(&[0.0, 0.0, if input[2] == 61.0 / 128.0 { 1.0 } else { 0.0 }]);
        })
        .unwrap();
        let stages = vec![Stage::Clut(clut)];
        let source = reduced_clut(&stages).expect("an independent blue channel");
        let pipeline = Pipeline::new(3, stages.clone()).unwrap();
        let size = 33usize;
        // The candidate samples only every fourth blue node, and misses the peak entirely.
        let cube = vec![0.0; 3 * size.pow(3)];
        let error = check_reduced_cube(&pipeline, source, size, &cube).expect_err("the direct pipeline has a peak of 1");
        assert!(error.contains("color error budget (1.0000"), "{error}");
    }
}
