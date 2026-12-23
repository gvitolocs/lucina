//! docs/spec/sleep-promise.md (d): the sleep-promise model's configurations and its witnesses.

use lucina_models::check;
use lucina_models::sleep_promise::{
    Action, C_MS, Crash, Fault, Petter, Phase, S, SleepPromise, Variant, b_ms, p_ms, t_ms,
};
use lucina_suspend::Transition;

const SAFETY: [&str; 7] = [
    "healthy sleep never resets",
    "a parked petter is never blamed",
    "a silent runnable petter is blamed",
    "a wedged kernel resets",
    "a hung entry resets",
    "a hung way back resets",
    "held only while asleep",
];

fn run(m: &SleepPromise) -> Vec<&'static str> {
    let out = check(m.clone());
    println!(
        "{m:?}: {} states, {} unique, found {:?}",
        out.states, out.unique, out.discovered
    );
    out.discovered
}

fn show(m: &SleepPromise, property: &'static str) -> (Vec<Action>, S) {
    let (path, last) = m
        .discovery(property)
        .unwrap_or_else(|| panic!("{m:?}: no path to `{property}`"));
    println!("`{property}`: {} actions", path.len());
    for a in &path {
        println!("  {a:?}");
    }
    println!("  last state: {last:?}");
    (path, last)
}

fn holds(m: SleepPromise, examples: &[&'static str]) {
    let found = run(&m);
    for p in SAFETY {
        if found.contains(&p) {
            show(&m, p);
            panic!("{m:?}: `{p}` fails");
        }
    }
    for p in examples {
        assert!(
            found.contains(p),
            "{m:?}: never reached `{p}`: the model is vacuous there"
        );
    }
}

/// The witness fails `property`; its counterexample is returned for the shape checks.
fn fails(m: SleepPromise, property: &'static str) -> (Vec<Action>, S) {
    let found = run(&m);
    assert!(
        found.contains(&property),
        "witness {m:?}: `{property}` held, the model cannot see this bug"
    );
    show(&m, property)
}

#[test]
fn the_constants_are_the_shipped_ones() {
    assert_eq!(t_ms(), 60_000);
    assert_eq!(p_ms(), 20_000);
    assert_eq!(b_ms(), 30_000);
    let m = SleepPromise::fixed(Fault::None);
    assert!(m.horizon_ms >= 4 * t_ms() + C_MS);
}

#[test]
fn fixed_holds_healthy() {
    holds(
        SleepPromise::fixed(Fault::None),
        &["asleep for more than 3T", "woken and petted again"],
    );
}

#[test]
fn fixed_holds_two_sleeps_healthy() {
    // A dark wake that sleeps again (S5): two sleeps, wakes at multiples of 3C to keep the space small.
    let m = SleepPromise {
        sleeps: 2,
        wake_every_ms: 3 * C_MS,
        ..SleepPromise::fixed(Fault::None)
    };
    holds(m, &["asleep for more than 3T", "woken and petted again"]);
}

#[test]
fn fixed_holds_a_wedge() {
    holds(
        SleepPromise::fixed(Fault::Wedge),
        &["hardware bite reached"],
    );
}

#[test]
fn fixed_holds_a_silent_petter() {
    holds(
        SleepPromise::fixed(Fault::Silent),
        &["silent petter crash reached", "woken and petted again"],
    );
}

#[test]
fn fixed_holds_a_hung_entry() {
    holds(
        SleepPromise::fixed(Fault::HangEntry),
        &["hung entry crash reached"],
    );
}

#[test]
fn fixed_holds_a_hung_way_back() {
    holds(
        SleepPromise::fixed(Fault::HangWayBack),
        &["hung way back crash reached"],
    );
}

#[test]
fn fixed_holds_a_refused_entry() {
    holds(SleepPromise::fixed(Fault::Refuse), &["refused entry"]);
}

/// H: gen 48 had no hold. Its healthy sleep crashes at the last pet + T + at most C, phase not `awake` (it is the
/// `Asleep` phase S11 rules out with the hold).
#[test]
fn shipped_gen48_resets_a_healthy_sleep() {
    let (path, s) = fails(
        SleepPromise::fixed(Fault::None).with(Variant::Shipped),
        "healthy sleep never resets",
    );
    assert!(matches!(s.crash, Some(Crash::UserWatchdog(_))), "{s:?}");
    let age = s.now - s.last_pet;
    assert!(
        age > t_ms() && age <= t_ms() + C_MS,
        "crash {age} ms after the last pet"
    );
    println!(
        "gen 48 counterexample: {} actions, crash at {} ms, {age} ms after the last pet",
        path.len(),
        s.now
    );
}

/// H, the invariant's side: gen 48 publishes the sleep without a hold, so I2 (`Asleep` ⇒ held) fails.
#[test]
fn shipped_gen48_is_asleep_unheld() {
    let (_, s) = fails(
        SleepPromise::fixed(Fault::None).with(Variant::Shipped),
        "held only while asleep",
    );
    assert!(
        s.attempt.0 == Transition::Asleep && !s.promise.0.is_held(),
        "{s:?}"
    );
}

/// The control: gen 47's petter is never parked, so without a hold the healthy sleep still never resets.
#[test]
fn no_freezer_gen47_passes_the_healthy_sleep() {
    let m = SleepPromise::fixed(Fault::None).with(Variant::NoFreezer);
    let found = run(&m);
    assert!(
        !found.contains(&"healthy sleep never resets"),
        "the healthy configuration crashes for a reason of the model's own"
    );
    assert!(found.contains(&"asleep for more than 3T"));
}

/// G: a hold from the freeze leaves a hung entry with a live kernel unjudged.
#[test]
fn hold_from_freeze_misses_a_hung_entry() {
    let (_, s) = fails(
        SleepPromise::fixed(Fault::HangEntry).with(Variant::HoldFromFreeze),
        "a hung entry resets",
    );
    assert!(s.hung && s.attempt.0 == Transition::Down && s.crash.is_none());
    assert!(s.promise.0.is_held());
}

/// R: without the release at the claim, a hung way back is never judged and the hold outlives the sleep.
#[test]
fn no_release_at_claim_misses_a_hung_way_back() {
    let m = SleepPromise::fixed(Fault::HangWayBack).with(Variant::NoReleaseAtClaim);
    let (_, s) = fails(m.clone(), "a hung way back resets");
    assert!(s.hung && s.attempt.0 == Transition::Up && s.crash.is_none());
    let (_, s) = fails(m, "held only while asleep");
    assert!(s.promise.0.is_held() && s.attempt.0 != Transition::Asleep);
}

/// Q: a release without a ping crashes a sleep longer than T at the claim's first check. The phase is the one S11 reads
/// at that check: `way back`, or `awake` when the way back ended before it (it may end at the claim's own instant).
#[test]
fn release_without_ping_resets_a_long_sleep_at_the_claim() {
    let (_, s) = fails(
        SleepPromise::fixed(Fault::None).with(Variant::ReleaseWithoutPing),
        "healthy sleep never resets",
    );
    assert!(
        matches!(
            s.crash,
            Some(Crash::UserWatchdog(Phase::WayBack | Phase::Awake))
        ),
        "{s:?}"
    );
    assert!(s.now - s.claimed_at <= C_MS, "{s:?}");
    assert!(s.now - s.promise.0.last_ping_ms() > t_ms(), "{s:?}");
}

/// S: a crash that reports `awake` whatever the transition blames the parked petter for a hung entry.
#[test]
fn phase_blind_blames_a_parked_petter() {
    let (_, s) = fails(
        SleepPromise::fixed(Fault::HangEntry).with(Variant::PhaseBlind),
        "a parked petter is never blamed",
    );
    assert_eq!(s.crash, Some(Crash::UserWatchdog(Phase::Awake)), "{s:?}");
    assert!(
        s.hung && s.attempt.0 == Transition::Down && s.petter != Petter::Runnable,
        "{s:?}"
    );
}

/// W: a hold that stops the hardware lets a kernel that wedged while held run forever.
#[test]
fn hold_stopping_the_hardware_misses_a_wedge_while_held() {
    let (_, s) = fails(
        SleepPromise::fixed(Fault::Wedge).with(Variant::HoldStopsHardware),
        "a wedged kernel resets",
    );
    assert!(!s.alive && s.promise.0.is_held() && s.hw_stopped && s.crash.is_none());
}

/// K: a checker quiet while asleep stops petting the hardware, which bites a healthy sleep by publication + B.
#[test]
fn quiet_checker_bites_a_healthy_sleep() {
    let (_, s) = fails(
        SleepPromise::fixed(Fault::None).with(Variant::QuietChecker),
        "healthy sleep never resets",
    );
    assert_eq!(s.crash, Some(Crash::Hardware), "{s:?}");
    assert!(
        s.now > s.published_at && s.now <= s.published_at + b_ms(),
        "{s:?}"
    );
}
