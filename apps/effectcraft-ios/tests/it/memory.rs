use effectcraft_engine::prefs::Prefs;
use effectcraft_ios::memory::{Plan, Reading};

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;

fn at_launch(installed: u64, headroom: u64) -> Reading {
    Reading { installed, used: 150 * MIB, headroom }
}

/// The engine's cache budget and the process limit it trims at, for a launch's plan.
fn engine_limits(plan: &Plan, now: Reading) -> (u64, u64) {
    let mut prefs = Prefs::default();
    prefs.memory.ram_reserved_gb = plan.reserved_gb;
    let system = Some(plan.system(now));
    (prefs.memory_budget(system, false).bytes as u64, prefs.process_limits(system).unwrap().0)
}

/// Through the engine's own formulas, everything the policy lets caches and GPU frames hold leaves
/// at least a third of what iOS allows to the decoders and renders, on small and large devices.
#[test]
fn the_caches_leave_room_under_the_limit_on_every_device() {
    for (installed, headroom) in [(4 * GIB, 2 * GIB), (6 * GIB, 3 * GIB), (12 * GIB, 3400 * MIB), (12 * GIB, 6 * GIB), (16 * GIB, 11 * GIB)] {
        let reading = at_launch(installed, headroom);
        let plan = Plan::new(reading);
        let (caches, trim_at) = engine_limits(&plan, reading);
        let most = caches.max(trim_at) + plan.gpu_frames as u64;
        assert!(most * 3 <= plan.allowance * 2, "{installed}: {most} of {}", plan.allowance);
    }
}

/// An iPhone 18 Pro (12 GB) lets an app use about 3.3 GB, and the open editor takes 400 MB of it.
/// Trimming must start well above that, or the caches are emptied all the time.
#[test]
fn the_open_editor_alone_never_makes_the_caches_give_way() {
    let reading = at_launch(11_700 * MIB, 3_260 * MIB);
    let (caches, trim_at) = engine_limits(&Plan::new(reading), reading);
    assert!(trim_at > 400 * MIB + caches / 2, "{trim_at} with {caches} of caches");
}

/// Without a reading the engine falls back to a desktop-sized budget (5 GB).
#[test]
fn an_unknown_headroom_still_gives_a_small_plan() {
    let unknown = at_launch(24 * GIB, 0);
    let plan = Plan::new(unknown);
    let (caches, trim_at) = engine_limits(&plan, unknown);
    assert!(plan.allowance <= 4 * GIB && caches < 2 * GIB && trim_at < 2 * GIB);
    assert!(!plan.system(unknown).is_low());
}

#[test]
fn the_caches_go_before_ios_ends_the_app() {
    let plan = Plan::new(at_launch(12 * GIB, 6 * GIB));
    let now = |headroom| Reading { headroom, ..at_launch(12 * GIB, 0) };
    assert!(!plan.must_relieve(now(3 * GIB)));
    assert!(plan.must_relieve(now(GIB / 2)));
    assert!(!plan.must_relieve(now(0)), "0 is unknown, not full");
    // The engine halves its budget well before that.
    assert!(plan.system(now(GIB)).is_low());
}
