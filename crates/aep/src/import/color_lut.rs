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
//!   fastest (the CLUT stores the
//!   first input channel slowest, the pipeline evaluates it either way). The whole pipeline is
//!   sampled at the grid nodes, so a matrix after the CLUT is part of the cube and outputs outside
//!   0..1 are kept (the effect's reader takes them). With identity curves and a cubic grid the
//!   cube holds the pipeline's own values at the CLUT's nodes and is exact; with any other curve
//!   the result is an approximation, which is reported.
//! - No `sdat`, or one with nothing after the header: no LUT is set, the effect arrives empty (as in
//!   After Effects it does nothing).
//! - A profile that cannot be read stays a placeholder (the caller keeps the effect's name and
//!   reports why).

use craft_cms::lutfile::{LutFile, MAX_SIZE, write_cube};
use craft_cms::pipeline::{Pipeline, Stage};
use craft_cms::{ColorSpace, Curve, Profile, ProfileClass};

use crate::Effect as AepEffect;

/// The bytes before the profile in `sdat` (the last four are the profile's size).
const HEADER: usize = 28;

/// The cube size when the profile has no CLUT to take it from.
const DEFAULT_SIZE: usize = 33;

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
    // grid's nodes if that is more); a grid that was cheap keeps its longest side.
    let size = match &grid {
        Some(g) if uneven_grid => {
            let nodes = g.iter().fold(1usize, |n, side| n.saturating_mul(*side));
            let budget = DEFAULT_SIZE.pow(3).max(nodes.saturating_mul(8));
            if largest.pow(3) <= budget {
                largest
            } else {
                // The largest cube within the budget; of the sizes down to half of it, the largest
                // whose nodes fall on every node of the longest axis (`largest - 1` divisible by
                // `size - 1`).
                let fit = (2..largest).rev().find(|n| n.pow(3) <= budget).unwrap_or(2);
                (fit.div_ceil(2).max(2)..=fit).rev().find(|n| (largest - 1) % (n - 1) == 0).unwrap_or(fit)
            }
        }
        _ => largest,
    };
    let approximate = if curves_move {
        Some("its curves are not the identity")
    } else if uneven_grid {
        Some("its grid is not the same size in every direction")
    } else {
        None
    };
    let title: String = profile.description.chars().filter(|c| !c.is_control()).collect();
    let title = if title.trim().is_empty() { "Apply Color LUT" } else { title.trim() };
    // (`LutFile::from_fn` would clamp every sample to 0..1: the pipeline's matrix can give more.)
    if !(2..=MAX_SIZE).contains(&size) {
        return Err(format!("its color profile's table does not fit a cube (unsupported LUT size {size})"));
    }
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
    let lut = LutFile { title: title.to_string(), size, data, domain_min: [0.0; 3], domain_max: [1.0; 3] };
    Ok(Some(ColorLut { cube: write_cube(&lut), size, approximate }))
}
