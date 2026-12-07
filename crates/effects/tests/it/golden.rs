//! Shared set-up of the CPU golden tests: the generated layers, the frame hash, and the pinned
//! tables, one per platform (`golden/<test>.<platform>.txt`).

use effectcraft_raster::Image;

pub(crate) const W: u32 = 64;
pub(crate) const H: u32 = 48;
pub(crate) const TEX: u64 = 7;

/// The effect's own layer: a colour ramp with a clear hole and a half-transparent band
/// (`hdr` makes part of it overbright).
pub(crate) fn layer(hdr: bool) -> Image {
    let mut img = Image::new(W, H);
    for y in 0..H {
        for x in 0..W {
            let (u, v) = (x as f32 / W as f32, y as f32 / H as f32);
            let (dx, dy) = (x as f32 - 40.0, y as f32 - 20.0);
            let a = if dx * dx + dy * dy < 64.0 {
                0.0
            } else if (30..36).contains(&y) {
                0.45
            } else {
                1.0
            };
            let gain = if hdr && x < 20 { 1.6 } else { 1.0 };
            let c = [u * gain, v * gain, (0.3 + 0.4 * (u * 9.0).sin().abs()) * gain];
            img.set(x, y, [c[0] * a, c[1] * a, c[2] * a, a]);
        }
    }
    img
}

/// Another layer: a checker texture (`TEX`) or a radial luminance map (`MAP`).
pub(crate) fn other(id: u64) -> Image {
    let mut img = Image::new(W, H);
    for y in 0..H {
        for x in 0..W {
            let p = if id == TEX {
                let k = ((x / 8 + y / 8) % 2) as f32;
                [0.9 * k + 0.1, 0.3 + 0.5 * (1.0 - k), 0.6, 1.0]
            } else {
                let d = ((x as f32 - 32.0).powi(2) + (y as f32 - 24.0).powi(2)).sqrt() / 40.0;
                let l = (1.0 - d).clamp(0.0, 1.0);
                [l, l, l, 1.0]
            };
            img.set(x, y, p);
        }
    }
    img
}

pub(crate) fn fnv(img: &Image) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in [img.width, img.height].iter().flat_map(|v| v.to_le_bytes()) {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    for p in &img.data {
        for c in p {
            for b in c.to_bits().to_le_bytes() {
                h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    h
}

/// The platform whose pinned tables this build checks: `linux-x86_64` (glibc, the PR gate's
/// runners) and `macos-aarch64` (the macOS legs after merge). The hashes are exact `f32` bit
/// patterns, so they follow the platform's libm (`sin`, `cos`, `powf`…); elsewhere the golden
/// tests only check that every case renders deterministically.
pub(crate) const PLATFORM: Option<&str> = if cfg!(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu")) {
    Some("linux-x86_64")
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("macos-aarch64")
} else {
    None
};

/// One golden test's pinned tables, one file per platform: `golden/<name>.<platform>.txt`, a
/// `case 0xhash` line per case in render order (`#` lines are comments).
pub(crate) struct Tables {
    pub(crate) name: &'static str,
    pub(crate) linux_x86_64: &'static str,
    pub(crate) macos_aarch64: &'static str,
}

/// The [`Tables`] of the golden test `name`.
macro_rules! tables {
    ($name:literal) => {
        crate::golden::Tables {
            name: $name,
            linux_x86_64: include_str!(concat!("golden/", $name, ".linux-x86_64.txt")),
            macos_aarch64: include_str!(concat!("golden/", $name, ".macos-aarch64.txt")),
        }
    };
}
pub(crate) use tables;

/// A hash also accepted for a case on one platform: the same frame rendered by the same code
/// through another release's libm (platform, case, hash, where it was seen).
pub(crate) type Variant = (&'static str, &'static str, u64, &'static str);

/// Checks `got` against this platform's table of `tables`, accepting `variants` for their own
/// case. With `GOLDEN_BLESS=1` it writes `got` as this platform's table instead (re-pinning
/// after an intended change; the Linux table comes from the `golden-bless` workflow).
pub(crate) fn check(tables: &Tables, got: &[(String, u64)], variants: &[Variant]) {
    let platform = PLATFORM.map_or_else(|| format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH), str::to_string);
    let pinned = parse(match platform.as_str() {
        "linux-x86_64" => tables.linux_x86_64,
        "macos-aarch64" => tables.macos_aarch64,
        _ => "",
    });
    let variants: Vec<(&str, u64)> = variants.iter().filter(|(p, ..)| *p == platform).map(|(_, n, h, _)| (*n, *h)).collect();
    if std::env::var_os("GOLDEN_BLESS").is_some() {
        // A case that renders one of its variants keeps its pinned hash.
        let blessed: Vec<(String, u64)> = got
            .iter()
            .map(|(n, h)| match pinned.iter().find(|(pn, _)| pn == n) {
                Some((_, ph)) if variants.contains(&(n.as_str(), *h)) => (n.clone(), *ph),
                _ => (n.clone(), *h),
            })
            .collect();
        let path = format!("{}/tests/it/golden/{}.{platform}.txt", env!("CARGO_MANIFEST_DIR"), tables.name);
        std::fs::write(&path, table_text(tables.name, &platform, &blessed)).unwrap_or_else(|e| panic!("writing {path}: {e}"));
        return;
    }
    if PLATFORM.is_none() {
        return;
    }
    let bad = mismatches(got, &pinned, &variants);
    assert!(
        bad.is_empty(),
        "{} golden hashes changed on {platform}; if the change is intended, re-pin with `GOLDEN_BLESS=1` \
         (docs/testing.md, Golden hashes):\n{}",
        tables.name,
        bad.join("\n"),
    );
}

/// A table file's text.
fn table_text(name: &str, platform: &str, got: &[(String, u64)]) -> String {
    let mut text = format!("# {name} golden hashes on {platform}; re-pin with GOLDEN_BLESS=1 (docs/testing.md, Golden hashes).\n");
    for (case, h) in got {
        text.push_str(&format!("{case} 0x{h:016x}\n"));
    }
    text
}

/// The `(case, hash)` lines of a table file.
fn parse(text: &str) -> Vec<(&str, u64)> {
    text.lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (case, h) = l.split_once(' ').unwrap_or_else(|| panic!("golden line {l:?}"));
            (case, u64::from_str_radix(h.trim_start_matches("0x"), 16).unwrap_or_else(|e| panic!("golden line {l:?}: {e}")))
        })
        .collect()
}

/// The cases whose hash is neither the pinned one nor one of the case's `variants`, and pinned
/// cases missing from `got`.
fn mismatches(got: &[(String, u64)], pinned: &[(&str, u64)], variants: &[(&str, u64)]) -> Vec<String> {
    let mut bad: Vec<String> = got
        .iter()
        .zip(pinned)
        .filter(|((n, h), (pn, ph))| n != pn || (h != ph && !variants.iter().any(|(vn, vh)| vn == n && vh == h)))
        .map(|((n, h), (pn, ph))| if n == pn { format!("{n}: 0x{h:016x} (pinned 0x{ph:016x})") } else { format!("{n}: pinned case here is {pn}") })
        .collect();
    bad.extend(got.iter().skip(pinned.len()).map(|(n, h)| format!("{n}: 0x{h:016x} (not pinned)")));
    bad.extend(pinned.iter().skip(got.len()).map(|(n, _)| format!("{n}: pinned but not rendered")));
    bad
}

/// A variant passes for its own case only (#232); a table file round-trips.
#[test]
fn variants_are_accepted_for_their_case_only() {
    let pinned = [("a", 1), ("b", 2)];
    let variants = [("a", 9)];
    let got = |a: u64, b: u64| vec![("a".to_string(), a), ("b".to_string(), b)];
    assert!(mismatches(&got(1, 2), &pinned, &variants).is_empty());
    assert!(mismatches(&got(9, 2), &pinned, &variants).is_empty(), "the variant");
    assert_eq!(mismatches(&got(9, 9), &pinned, &variants), ["b: 0x0000000000000009 (pinned 0x0000000000000002)"], "not another case's");
    assert_eq!(mismatches(&got(3, 2), &pinned, &variants).len(), 1);
    assert_eq!(mismatches(&got(1, 2)[..1], &pinned, &variants), ["b: pinned but not rendered"]);
    assert_eq!(parse(&table_text("t", "p", &got(1, 0xffff_ffff_ffff_ffff))), [("a", 1), ("b", u64::MAX)]);
}
