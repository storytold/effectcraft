//! Colour profiles for the working spaces the exporter writes, authored here from the standards
//! so that no profile of another party is copied: "Rec.709 Gamma 2.4" (ITU-R BT.709 primaries,
//! a pure 2.4 power curve) and "sRGB IEC61966-2.1" (the same primaries, the IEC 61966-2-1
//! curve), both D65, ICC.1:2010 v4 with a D50 PCS and a Bradford adaptation. After Effects keeps
//! a working space as the profile's data (base64) and its profile ID (`cpid`, 624: the MD5
//! profile ID of the v4 header), R49.

/// The profile's description and the name After Effects lists the working space under (624).
pub(crate) const REC709_NAME: &str = "Rec.709 Gamma 2.4";
/// The name After Effects lists the sRGB working space under (620).
pub(crate) const SRGB_NAME: &str = "sRGB IEC61966-2.1";

fn s15(v: f64) -> [u8; 4] {
    let x = (v * 65536.0).round();
    let x = if x.is_finite() { x.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) } else { 0.0 };
    (x as i32).to_be_bytes()
}

type M3 = [[f64; 3]; 3];

fn mul(a: &M3, b: &M3) -> M3 {
    let mut o = [[0.0; 3]; 3];
    for (i, row) in o.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    o
}

fn mulv(a: &M3, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| (0..3).map(|k| a[i][k] * v[k]).sum())
}

fn inv(m: &M3) -> M3 {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    let det = if det.abs() < 1e-12 { 1.0 } else { det };
    [
        [(e * i - f * h) / det, (c * h - b * i) / det, (b * f - c * e) / det],
        [(f * g - d * i) / det, (a * i - c * g) / det, (c * d - a * f) / det],
        [(d * h - e * g) / det, (b * g - a * h) / det, (a * e - b * d) / det],
    ]
}

fn xyz(x: f64, y: f64) -> [f64; 3] {
    [x / y, 1.0, (1.0 - x - y) / y]
}

fn mluc(text: &str) -> Vec<u8> {
    let t: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let mut v = b"mluc\0\0\0\0".to_vec();
    v.extend(1u32.to_be_bytes());
    v.extend(12u32.to_be_bytes());
    v.extend(b"enUS");
    v.extend(u32::try_from(t.len()).unwrap_or(0).to_be_bytes());
    v.extend(28u32.to_be_bytes());
    v.extend(t);
    v
}

fn xyz_tag(v: [f64; 3]) -> Vec<u8> {
    let mut o = b"XYZ \0\0\0\0".to_vec();
    for c in v {
        o.extend(s15(c));
    }
    o
}

/// The Rec.709 Gamma 2.4 display profile (ICC v4.3) with its profile ID filled in.
pub(crate) fn rec709_gamma24() -> Vec<u8> {
    // A pure power curve: `para` function type 0.
    let mut trc = b"para\0\0\0\0".to_vec();
    trc.extend([0, 0, 0, 0]);
    trc.extend(s15(2.4));
    profile("Rec.709 Gamma 2.4 (EffectCraft)", trc)
}

/// The sRGB display profile (ICC v4.3): IEC 61966-2-1's curve as `para` function type 3, `Y =
/// ((X + 0.055) / 1.055) ^ 2.4` from 0.04045 and `X / 12.92` below.
pub(crate) fn srgb() -> Vec<u8> {
    let mut trc = b"para\0\0\0\0".to_vec();
    trc.extend([0, 3, 0, 0]);
    for v in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045] {
        trc.extend(s15(v));
    }
    profile(SRGB_NAME, trc)
}

/// A display profile with BT.709 primaries and D65 white, tone curve `trc` and description
/// `desc`, its profile ID filled in.
fn profile(desc: &str, trc: Vec<u8>) -> Vec<u8> {
    let prim = [(0.640, 0.330), (0.300, 0.600), (0.150, 0.060)];
    let w65 = xyz(0.3127, 0.3290);
    let w50 = [0.9642, 1.0, 0.8249];
    let cols = prim.map(|(x, y)| xyz(x, y));
    let p: M3 = [0, 1, 2].map(|r| [0, 1, 2].map(|c| cols[c][r]));
    let s = mulv(&inv(&p), w65);
    let m: M3 = [0, 1, 2].map(|r| [0, 1, 2].map(|c| p[r][c] * s[c]));
    let brad: M3 = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
    let (cs, cd) = (mulv(&brad, w65), mulv(&brad, w50));
    let d: M3 = [[cd[0] / cs[0], 0.0, 0.0], [0.0, cd[1] / cs[1], 0.0], [0.0, 0.0, cd[2] / cs[2]]];
    let chad = mul(&inv(&brad), &mul(&d, &brad));
    let m50 = mul(&chad, &m);
    let mut sf32 = b"sf32\0\0\0\0".to_vec();
    for row in chad {
        for v in row {
            sf32.extend(s15(v));
        }
    }
    let tags: [(&[u8; 4], Vec<u8>); 10] = [
        (b"desc", mluc(desc)),
        (b"cprt", mluc("No copyright, use freely (EffectCraft)")),
        (b"wtpt", xyz_tag(w50)),
        (b"chad", sf32),
        (b"rXYZ", xyz_tag([m50[0][0], m50[1][0], m50[2][0]])),
        (b"gXYZ", xyz_tag([m50[0][1], m50[1][1], m50[2][1]])),
        (b"bXYZ", xyz_tag([m50[0][2], m50[1][2], m50[2][2]])),
        (b"rTRC", trc.clone()),
        (b"gTRC", trc.clone()),
        (b"bTRC", trc),
    ];
    let start = 128 + 4 + 12 * tags.len();
    let mut table = Vec::new();
    let mut body: Vec<u8> = Vec::new();
    let mut placed: Vec<(Vec<u8>, usize)> = Vec::new();
    for (sig, data) in &tags {
        let off = match placed.iter().find(|(d, _)| d == data) {
            Some((_, off)) => *off,
            None => {
                let off = start + body.len();
                body.extend(data);
                body.resize(body.len().div_ceil(4) * 4, 0);
                placed.push((data.clone(), off));
                off
            }
        };
        table.extend(*sig);
        table.extend(u32::try_from(off).unwrap_or(0).to_be_bytes());
        table.extend(u32::try_from(data.len()).unwrap_or(0).to_be_bytes());
    }
    let size = start + body.len();
    let mut icc = vec![0u8; 128];
    icc[0..4].copy_from_slice(&u32::try_from(size).unwrap_or(0).to_be_bytes());
    icc[8..12].copy_from_slice(&[4, 0x30, 0, 0]);
    icc[12..16].copy_from_slice(b"mntr");
    icc[16..20].copy_from_slice(b"RGB ");
    icc[20..24].copy_from_slice(b"XYZ ");
    for (i, v) in [2026u16, 10, 19, 0, 0, 0].iter().enumerate() {
        icc[24 + 2 * i..26 + 2 * i].copy_from_slice(&v.to_be_bytes());
    }
    icc[36..40].copy_from_slice(b"acsp");
    for (i, c) in w50.iter().enumerate() {
        icc[68 + 4 * i..72 + 4 * i].copy_from_slice(&s15(*c));
    }
    icc.extend(u32::try_from(tags.len()).unwrap_or(0).to_be_bytes());
    icc.extend(table);
    icc.extend(body);
    // Profile ID (ICC.1:2010 7.2.18): the MD5 with flags, rendering intent and the ID zeroed.
    if let Ok(id) = craft_cms::profile_id(&icc) {
        icc[84..100].copy_from_slice(&id);
    }
    icc
}

/// The profile ID of a v4 profile (header bytes 84..100).
pub(crate) fn profile_id(icc: &[u8]) -> [u8; 16] {
    let mut id = [0u8; 16];
    if let Some(src) = icc.get(84..100) {
        id.copy_from_slice(src);
    }
    id
}

/// The colour profile JSON After Effects stores for a working space or a footage item (620, 624):
/// the profile's data and its name.
pub(crate) fn profile_json(icc: &[u8], name: &str) -> String {
    format!("{{\"baseColorProfile\":{{\"colorProfileData\":\"{}\",\"colorProfileName\":\"{}\"}},\"baseProfileType\":2}}", base64(icc), name)
}

/// Standard base64 with padding.
pub(crate) fn base64(data: &[u8]) -> String {
    craft_mime::base64::STANDARD.encode(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_its_specification() {
        // RFC 4648.
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
    }

    #[test]
    fn the_srgb_profile_carries_the_iec_curve() {
        let icc = srgb();
        let at = icc.windows(8).position(|w| w == b"para\0\0\0\0").unwrap();
        assert_eq!(&icc[at + 8..at + 12], &[0, 3, 0, 0]);
        // AE shows its own name for the space only when the description is exactly this.
        let name: Vec<u8> = SRGB_NAME.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let at = icc.windows(name.len()).position(|w| w == name.as_slice()).unwrap();
        assert_ne!(&icc[at + name.len()..at + name.len() + 2], b"\0 ", "no suffix after the name");
    }

    #[test]
    fn the_rec709_profile_is_a_valid_v4_display_profile() {
        let icc = rec709_gamma24();
        assert_eq!(u32::from_be_bytes(icc[0..4].try_into().unwrap()) as usize, icc.len());
        assert_eq!(&icc[36..40], b"acsp");
        // The ID is the MD5 of the profile with the ID zeroed (known answers).
        let hex = |id: [u8; 16]| id.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(profile_id(&icc)), "7fd597263bbf8ddc4c4a27145de39294");
        assert_eq!(hex(profile_id(&srgb())), "04f7dad17f423c0e0f73be429429d2ec");
        // D50 red primary of BT.709 (0.4361, 0.2225, 0.0139).
        let tags = u32::from_be_bytes(icc[128..132].try_into().unwrap()) as usize;
        let r = (0..tags).find(|t| &icc[132 + 12 * t..136 + 12 * t] == b"rXYZ").unwrap();
        let off = u32::from_be_bytes(icc[136 + 12 * r..140 + 12 * r].try_into().unwrap()) as usize;
        let x = f64::from(i32::from_be_bytes(icc[off + 8..off + 12].try_into().unwrap())) / 65536.0;
        assert!((x - 0.4361).abs() < 2e-4, "{x}");
    }
}
