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
/// tests only check that every case renders deterministically. A Linux table also names the
/// glibc release it was rendered with and applies only under that release ([`check`]).
pub(crate) const PLATFORM: Option<&str> = if cfg!(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu")) {
    Some("linux-x86_64")
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("macos-aarch64")
} else {
    None
};

/// One golden test's pinned tables, one file per platform: `golden/<name>.<platform>.txt`, a
/// `case 0xhash` line per case in render order (`#` lines are comments; a Linux table's
/// `# glibc <release>` line names the glibc it was rendered with).
pub(crate) struct Tables {
    pub(crate) name: &'static str,
    pub(crate) linux_x86_64: &'static str,
    pub(crate) macos_aarch64: &'static str,
}

impl Tables {
    /// The table text of `platform`, if it has one.
    fn of(&self, platform: &str) -> Option<&'static str> {
        match platform {
            "linux-x86_64" => Some(self.linux_x86_64),
            "macos-aarch64" => Some(self.macos_aarch64),
            _ => None,
        }
    }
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

/// Hashes also accepted for a case on one platform, read by every golden test: the same frame
/// rendered by the same code through another release's libm (platform, case, hash, where it was
/// seen). `sim_golden.rs` says how to tell a libm difference from a change in the code.
pub(crate) const LIBM_VARIANTS: &[(&str, &str, u64, &str)] = &[
    // #232: the pinning commit (ce6ece4) renders byte-identical frames there.
    ("macos-aarch64", "ec.sim.ccmrmercury/1/32bpc/t2.2", 0x3823bd73a3cdab0d, "macOS 27.2 (26B5091g), rustc 1.98.0"),
];

/// Checks `got` against this platform's table of `tables`, accepting each case's
/// [`LIBM_VARIANTS`].
///
/// A Linux table applies only under the glibc release its header names. Under another release
/// (a contributor's distribution, or a CI job on another runner image such as SonarCloud's
/// coverage run) the test checks determinism only and says so; with `GOLDEN_GLIBC_STRICT=1`
/// (set by the PR gate, ci.yml) that fails instead, so the gate cannot stop checking when its
/// runner image moves to a new glibc.
///
/// With `GOLDEN_BLESS=1` it writes this platform's table from `got` instead, to re-pin after an
/// intended change (docs/testing.md, Golden hashes): a case that renders one of its variants
/// keeps its pinned hash, a comment stays above its case, and a Linux table records this host's
/// glibc.
pub(crate) fn check(tables: &Tables, got: &[(String, u64)]) {
    let bless = std::env::var("GOLDEN_BLESS").as_deref() == Ok("1");
    let Some((platform, text)) = PLATFORM.and_then(|p| Some((p, tables.of(p)?))) else {
        assert!(!bless, "GOLDEN_BLESS=1: {}-{} has no golden tables", std::env::consts::OS, std::env::consts::ARCH);
        return;
    };
    let variants: Vec<(&str, u64)> = LIBM_VARIANTS.iter().filter(|(p, ..)| *p == platform).map(|(_, n, h, _)| (*n, *h)).collect();
    let host_glibc = if platform == "linux-x86_64" { host_glibc() } else { None };
    if bless {
        assert!(platform != "linux-x86_64" || host_glibc.is_some(), "GOLDEN_BLESS=1: `getconf GNU_LIBC_VERSION` names no glibc");
        let table = table_text(tables.name, platform, host_glibc.as_deref(), &blessed(got, &parse(text), &variants), text);
        let path = format!("{}/tests/it/golden/{}.{platform}.txt", env!("CARGO_MANIFEST_DIR"), tables.name);
        std::fs::write(&path, table).unwrap_or_else(|e| panic!("writing {path}: {e}"));
        return;
    }
    let pinned_glibc = glibc_of(text);
    if pinned_glibc != host_glibc.as_deref() {
        let name = |v: Option<&str>| v.map_or_else(|| "unknown".to_string(), |v| format!("glibc {v}"));
        let msg =
            format!("the {} golden table for {platform} was pinned with {}, this host runs {}", tables.name, name(pinned_glibc), name(host_glibc.as_deref()));
        assert!(std::env::var("GOLDEN_GLIBC_STRICT").as_deref() != Ok("1"), "{msg}: re-pin it (docs/testing.md, Golden hashes)");
        eprintln!("{msg}: checking determinism only");
        return;
    }
    let bad = mismatches(got, &parse(text), &variants);
    assert!(
        bad.is_empty(),
        "{} golden hashes changed on {platform}; if the change is intended, re-pin this platform's table \
         (docs/testing.md, Golden hashes):\n{}",
        tables.name,
        bad.join("\n"),
    );
}

/// The glibc release this host runs (`getconf GNU_LIBC_VERSION` prints `glibc 2.39`).
fn host_glibc() -> Option<String> {
    let out = std::process::Command::new("getconf").arg("GNU_LIBC_VERSION").output().ok()?;
    Some(String::from_utf8(out.stdout).ok()?.trim().strip_prefix("glibc ")?.to_string())
}

/// The glibc release a table names (`# glibc <release>`).
fn glibc_of(text: &str) -> Option<&str> {
    text.lines().find_map(|l| l.strip_prefix("# glibc ")).map(str::trim)
}

/// The table `got` re-pins: a case that renders one of its `variants` keeps its pinned hash.
fn blessed(got: &[(String, u64)], pinned: &[(&str, u64)], variants: &[(&str, u64)]) -> Vec<(String, u64)> {
    got.iter()
        .map(|(n, h)| match pinned.iter().find(|(pn, _)| pn == n) {
            Some((_, ph)) if variants.contains(&(n.as_str(), *h)) => (n.clone(), *ph),
            _ => (n.clone(), *h),
        })
        .collect()
}

/// A table file's text for `cases`, keeping each comment of the `old` table above its case
/// (comments above a case that is gone are dropped, those after the last case stay last).
fn table_text(name: &str, platform: &str, glibc: Option<&str>, cases: &[(String, u64)], old: &str) -> String {
    let header = format!("# {name} golden hashes on {platform}; re-pin with GOLDEN_BLESS=1 (docs/testing.md, Golden hashes).\n");
    let mut text = header.clone();
    if let Some(v) = glibc {
        text.push_str(&format!("# glibc {v}\n"));
    }
    let mut comments: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut pending = Vec::new();
    for l in old.lines() {
        if l.starts_with('#') {
            if l != header.trim_end() && !l.starts_with("# glibc ") {
                pending.push(l);
            }
        } else if let Some((case, _)) = l.split_once(' ') {
            comments.push((case, std::mem::take(&mut pending)));
        }
    }
    for (case, h) in cases {
        for c in comments.iter().filter(|(n, _)| n == case).flat_map(|(_, c)| c) {
            text.push_str(&format!("{c}\n"));
        }
        text.push_str(&format!("{case} 0x{h:016x}\n"));
    }
    for c in pending {
        text.push_str(&format!("{c}\n"));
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
    assert_eq!(parse(&table_text("t", "p", None, &got(1, 0xffff_ffff_ffff_ffff), "")), [("a", 1), ("b", u64::MAX)]);
}

/// Re-pinning keeps a variant case's pinned hash, takes every other case's new one, keeps a
/// comment above its case and records the glibc it ran under.
#[test]
fn bless_keeps_variants_and_comments() {
    let old = table_text("t", "p", Some("2.39"), &[("a".to_string(), 1), ("b".to_string(), 2), ("c".to_string(), 3)], "");
    let old = old.replace("b 0x", "# b moved in 1234abcd\nb 0x");
    let got = [("a".to_string(), 9), ("b".to_string(), 7), ("c".to_string(), 8)];
    let cases = blessed(&got, &parse(&old), &[("a", 9)]);
    assert_eq!(cases, [("a".to_string(), 1), ("b".to_string(), 7), ("c".to_string(), 8)]);
    let new = table_text("t", "p", Some("2.40"), &cases, &old);
    assert_eq!(glibc_of(&new), Some("2.40"));
    assert_eq!(new.matches("# t golden hashes").count(), 1, "one header");
    assert!(new.contains("# b moved in 1234abcd\nb 0x0000000000000007\n"), "{new}");
}

/// Every variant names a case of one of its platform's tables.
#[test]
fn libm_variants_name_pinned_cases() {
    let all = [tables!("sim"), tables!("particle"), tables!("gen"), tables!("timewarp")];
    for (platform, case, ..) in LIBM_VARIANTS {
        let texts: Vec<&str> = all.iter().filter_map(|t| t.of(platform)).collect();
        assert!(!texts.is_empty(), "{platform} has no golden tables");
        assert!(texts.iter().any(|t| parse(t).iter().any(|(c, _)| c == case)), "{platform} {case}");
    }
}
