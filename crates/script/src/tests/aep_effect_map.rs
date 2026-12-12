//! The script match names (`matchnames::EFFECTS`) agree with the AEP importer's effect map. Here,
//! not beside the names in `effectcraft-project`, because only this crate sees the importer.

use crate::matchnames::EFFECTS;

/// Effects the AEP importer converts whose After Effects match name scripts do not know yet
/// (`effect()` gives our id for them). Adding one to `EFFECTS` removes it from here.
const ONLY_IN_AEP_MAP: &[&str] = &[
    "ec.3d.cryptomatte",
    "ec.3d.extractor",
    "ec.3d.identifier",
    "ec.blur.ccradial",
    "ec.blur.ccradialfast",
    "ec.channel.removecolormatting",
    "ec.color.cccolorneutralizer",
    "ec.color.cctoner",
    "ec.color.colorstabilizer",
    "ec.distort.ccbendit",
    "ec.distort.ccpowerpin",
    "ec.generate.cclightsweep",
    "ec.noise.noisehls",
    "ec.obsolete.gaussianlegacy",
    "ec.utility.hdrcompression",
];

/// How many `EFFECTS` entries the AEP importer does not convert (it reports them as unmapped).
const ONLY_IN_SCRIPT_NAMES: usize = 85;

#[test]
fn effect_names_agree_with_the_aep_effect_map() {
    let map = effectcraft_aep::container::effect_map::EFFECTS;
    let mut only_map: Vec<&str> = Vec::new();
    let mut shared = 0;
    for m in map {
        match EFFECTS.iter().find(|(id, _)| *id == m.effect) {
            Some((_, name)) => {
                assert_eq!(*name, m.match_name, "{}", m.effect);
                shared += 1;
            }
            None => only_map.push(m.effect),
        }
    }
    only_map.sort_unstable();
    assert_eq!(only_map, ONLY_IN_AEP_MAP, "effects in the AEP map without a script match name");
    let only_here = EFFECTS.iter().filter(|(id, _)| !map.iter().any(|m| m.effect == *id)).count();
    assert_eq!(only_here, ONLY_IN_SCRIPT_NAMES, "script match names the AEP map does not convert");
    assert_eq!(shared + ONLY_IN_AEP_MAP.len(), map.len());
    assert_eq!(shared + ONLY_IN_SCRIPT_NAMES, EFFECTS.len());
}
