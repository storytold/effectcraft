//! Apply Color LUT (`ADBE Apply Color LUT2`) to EffectCraft's Apply Color LUT (`ec.utility.applylut`).
//!
//! The effect has no value parameters: `parT` holds a group start (named `<LUT not set>`, a static
//! label) and its end. The LUT itself is embedded in the instance's sequence data (`sdat`, a child
//! of the effect's `sspc`): a 28-byte header that ends in the profile's size, then an ICC v4
//! **device link** profile (RGB to RGB) whose `A2B0` table is a `mAB ` pipeline (A curves, CLUT, M
//! curves, matrix, B curves). The importer decodes it with `craft-cms` and writes the pipeline as
//! inline `.cube` text, which `ec.utility.applylut` takes in place of a file path.
//!
//! - The cube is sampled on a grid as large as the profile's CLUT, red fastest (the CLUT stores the
//!   first input channel slowest, the pipeline evaluates it either way). When the A curves are the
//!   identity the grid nodes are the CLUT's own nodes and the cube is exact; otherwise the whole
//!   pipeline is sampled and the result is an approximation, which is reported.
//! - No `sdat`, or one with nothing after the header: no LUT is set, the effect arrives empty (as in
//!   After Effects it does nothing).
//! - A profile that cannot be read stays a placeholder (the caller keeps the effect's name and
//!   reports why).

use craft_cms::lutfile::{LutFile, write_cube};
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
    /// True when the cube samples a pipeline whose nodes are not the CLUT's own, so it only
    /// approximates the profile.
    pub resampled: bool,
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
    // The grid of the CLUT; sampling at its nodes is exact when the A curves in front of it are
    // the identity.
    let grid = table.stages.iter().find_map(|s| if let Stage::Clut(c) = s { Some(c.grid().to_vec()) } else { None });
    let size = grid.as_ref().and_then(|g| g.iter().copied().max()).filter(|n| *n >= 2).unwrap_or(DEFAULT_SIZE);
    let a_curves_move = matches!(table.stages.first(), Some(Stage::Curves(c)) if !c.iter().all(Curve::is_identity));
    let uneven_grid = grid.is_some_and(|g| g.iter().any(|n| *n != size));
    let title: String = profile.description.chars().filter(|c| !c.is_control()).collect();
    let title = if title.trim().is_empty() { "Apply Color LUT" } else { title.trim() };
    let lut = LutFile::from_fn(title, size, |rgb| {
        let mut out = [0.0f32; 3];
        // (The only error is a slice of the wrong length: the pipeline has 3 inputs and outputs.)
        pipeline.eval(&rgb, &mut out).map_or(rgb, |()| out)
    })
    .map_err(|e| format!("its color profile's table does not fit a cube ({e})"))?;
    Ok(Some(ColorLut { cube: write_cube(&lut), size, resampled: a_curves_move || uneven_grid }))
}
