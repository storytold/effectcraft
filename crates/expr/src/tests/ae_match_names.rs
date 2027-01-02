//! Properties and groups found by their After Effects match names inside groups, as rigs write
//! them so they work in any UI language: `l("ADBE Transform Group")("ADBE Scale")`. Only a
//! layer's top-level groups were found by match name; the rest failed with "Property … not
//! found", inside rigs' `try`, so they fell back to stored values.

use super::*;

#[test]
fn transform_properties_by_match_name() {
    let f = fx();
    assert_close!(f.num("thisComp.layer('A')('ADBE Transform Group')('ADBE Scale')[0]", 0.0), 100.0);
    assert_close!(f.num("thisComp.layer('A')('ADBE Transform Group')('ADBE Position')[0]", 0.0), 50.0);
    assert_close!(f.num("thisComp.layer('A').transform('ADBE Opacity')", 0.0), 100.0);
}

#[test]
fn effects_and_parameters_by_match_name() {
    let f = fx();
    assert_close!(f.num("thisComp.layer('A')('ADBE Effect Parade')('ADBE Slider Control')('ADBE Slider Control-0001')", 0.0), 42.0);
    assert_close!(f.num("effect('ADBE Slider Control')('ADBE Slider Control-0001')", 0.0), 42.0);
}

#[test]
fn shape_contents_and_masks_by_match_name() {
    let f = fx();
    let rect =
        "thisComp.layer('Shape')('ADBE Root Vectors Group')('ADBE Vector Group')('ADBE Vectors Group')('ADBE Vector Shape - Rect')('ADBE Vector Rect Size')[0]";
    assert_close!(f.num(rect, 0.0), 60.0);
    assert_close!(f.num("thisComp.layer('A')('ADBE Mask Parade')('ADBE Mask Atom')('ADBE Mask Feather')[0]", 0.0), 0.0);
    // A name nothing has is still an error.
    assert_close!(f.num("try { thisComp.layer('A')('ADBE Transform Group')('ADBE Nothing'); 1 } catch (e) { -1 }", 0.0), -1.0);
}

/// Legacy match names resolve as in scripting (`matchnames::current_name`): a rig written for
/// Noise as `ADBE Noise` reads the Noise effect, now `ADBE Noise2`, and its parameters (review
/// of #3605).
#[test]
fn legacy_effects_and_parameters_by_match_name() {
    let mut f = fx();
    let spec = effectcraft_effects::find("ec.noise.noise").unwrap();
    let mut noise = group_push(&mut f.p, |ids| effectcraft_effects::instantiate(spec, ids, "Noise", [20.0, 20.0]));
    noise.prop_mut("amount").unwrap().value = Value::Scalar(25.0);
    let b = f.b;
    f.layer_mut(b).props.sub_mut("effects").unwrap().children.push(noise.into());
    let on_b = |e: &str| f.ev(f.b, ROT, e, 0.0).map(|v| v.as_f64()).unwrap_or_else(|e| panic!("{e}"));
    assert_close!(on_b("effect('ADBE Noise2')('ADBE Noise2-0001')"), 25.0);
    assert_close!(on_b("effect('ADBE Noise')('ADBE Noise-0001')"), 25.0);
    assert_close!(on_b("effect('ADBE Noise')('ADBE Noise2-0001')"), 25.0);
    assert_close!(on_b("thisLayer('ADBE Effect Parade')('ADBE Noise2')('ADBE Noise-0001')"), 25.0);
}

/// Names that changed only in case resolve as in scripting (#3113): earlier versions wrote
/// `ADBE Grow Bounds`, the table now has `ADBE GROW BOUNDS`, for the effect and its parameters.
#[test]
fn case_only_legacy_effects_and_parameters_by_match_name() {
    let mut f = fx();
    let spec = effectcraft_effects::find("ec.utility.growbounds").unwrap();
    let mut grow = group_push(&mut f.p, |ids| effectcraft_effects::instantiate(spec, ids, "Grow Bounds", [20.0, 20.0]));
    grow.prop_mut("pixels").unwrap().value = Value::Scalar(7.0);
    let b = f.b;
    f.layer_mut(b).props.sub_mut("effects").unwrap().children.push(grow.into());
    let on_b = |e: &str| f.ev(f.b, ROT, e, 0.0).map(|v| v.as_f64()).unwrap_or_else(|e| panic!("{e}"));
    assert_close!(on_b("effect('ADBE GROW BOUNDS')('ADBE GROW BOUNDS-0001')"), 7.0);
    assert_close!(on_b("effect('ADBE Grow Bounds')('ADBE Grow Bounds-0001')"), 7.0);
    assert_close!(on_b("thisLayer('ADBE Effect Parade')('ADBE Grow Bounds')('ADBE Grow Bounds-0001')"), 7.0);
}

/// #1943: the numbers of an effect's parameters run on through its groups, so the effect finds
/// those in a group too.
#[test]
fn parameters_in_an_effects_groups_by_match_name() {
    let mut f = fx();
    let spec = effectcraft_effects::find("ec.time.timewarp").unwrap();
    let mut timewarp = group_push(&mut f.p, |ids| effectcraft_effects::instantiate(spec, ids, "Timewarp", [20.0, 20.0]));
    timewarp.prop_mut("tuning/weighting/greenWeighting").unwrap().value = Value::Scalar(0.25);
    let b = f.b;
    f.layer_mut(b).props.sub_mut("effects").unwrap().children.push(timewarp.into());
    let on_b = |e: &str| f.ev(f.b, ROT, e, 0.0).map(|v| v.as_f64());
    assert_eq!(on_b("effect('ADBE Timewarp')('ADBE Timewarp-0019')"), Ok(0.25));
    assert_eq!(on_b("effect('ADBE Timewarp')('ADBE Timewarp-0005')('ADBE Timewarp-0017')('ADBE Timewarp-0019')"), Ok(0.25));
    assert_eq!(on_b("effect('ADBE Timewarp')('ADBE Timewarp-0017').propertyIndex"), Ok(8.0), "Weighting's place in Tuning");
    assert!(on_b("thisLayer('ADBE Effect Parade')('ADBE Timewarp-0019')").is_err(), "the group of effects finds only them");
}
