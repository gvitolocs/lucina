//! The user watchdog promise across a sleep (change JI-C008): spec `docs/spec/sleep-promise.md`, sections (b)-(d).
//!
//! What is modelled: the promise of `/dev/watchdog` ([`lucina_wdt::UserPromise`], called as shipped, not restated), the
//! framework's attempt ([`lucina_suspend::Transition`], called as shipped), and the actors of (c): the petter
//! (lucina-watchd, its cadence from [`lucina_watchd::Settings`]), the checker (`keep_promise()` on the boot CPU's watchdog
//! thread), the sleep side, the wake source, the kernel, and the hardware watchdog's counter. Every step is one atomic
//! action.
//!
//! Clock discipline, (c): `now` advances only by [`Action::Tick`], to the earliest pending deadline (the next check, the
//! petter's next pet, the parking deadline, the end of an entry or a way back, the wake, the bite, and the horizon), and
//! only when nothing is due at `now`. So no due check, pet or bite is skipped by a jump of the clock, and a step that may
//! happen "within" a bound (the park, the end of an entry or a way back) is taken at any deadline up to that bound.
//!
//! Configurations: the healthy one ([`Fault::None`]) and the faulty ones, one fault each ([`Fault`]). A fault is a
//! nondeterministic step that may happen in any state where it applies, so a wedge, a silence or a hang is tried at every
//! point of every run.
//!
//! Left out, as the spec says: 0737's clock-jump forgiveness (S1: it acts only when the checker missed its period, which
//! (c) rules out), and S10 (whether a press can end the sleep: its unit tests in `lucina-suspend` and Juno step 5 check
//! it; here the wake source is "never, or at a chosen time", with no question of how it reaches the machine).
//!
//! Time bounds (d) are `always` properties over the explicit clock (`lib.rs`), with the names of the spec's table.

use lucina_suspend::Transition;
use lucina_watchd::Settings;
use lucina_wdt::UserPromise;
use stateright::{Checker, Model, Property};
use std::hash::{Hash, Hasher};

/// Check period C (`THREAD_PERIOD`, `0683-*.patch:172`): a kernel constant no crate reaches.
pub const C_MS: u64 = 4_000;
/// Freeze bound F: a user thread parks within F of `freeze()`.
pub const F_MS: u64 = 1_000;
/// The healthy configuration's bound on an entry, E (spec (c)).
pub const E_MS: u64 = 5_000;
/// The healthy configuration's bound on a way back, W (spec (c)).
pub const W_MS: u64 = 5_000;

/// T, the promise's timeout: `Settings::default().watchdog_timeout_s`, set on the promise as lucina-watchd does and read
/// back through `UserPromise::timeout_s`.
pub fn t_ms() -> u64 {
    let mut p = UserPromise::new();
    p.set_timeout(Settings::default().watchdog_timeout_s, 0);
    u64::from(p.timeout_s()) * 1000
}

/// P, the petter's period: `Settings::pet_every()`.
pub fn p_ms() -> u64 {
    Settings::default().pet_every().as_millis() as u64
}

/// B, the hardware bite: `lucina_wdt::qcom::counts`'s bite at the default rate, in ms.
pub fn b_ms() -> u64 {
    use lucina_wdt::qcom::{DEFAULT_RATE, counts};
    let (_, bite) = counts(DEFAULT_RATE);
    u64::from(bite) * 1000 / u64::from(DEFAULT_RATE)
}

/// The design, or a witness with one assumption of the spec's table dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Variant {
    /// The fixed behaviour of this change: hold at publication (S3), release with a ping at the claim (S5), the checker
    /// judging and petting every C in every phase (S4, S7).
    Fixed,
    /// Gen 48, the behaviour shipped before this change: no hold, nothing at the claim (assumption H dropped).
    Shipped,
    /// Gen 47: no hold, and the petter is never parked (no freezer). The control: it must pass `healthy sleep never
    /// resets`, so that `Shipped` fails for the hold and not for a reason of the model's own.
    NoFreezer,
    /// G dropped: the hold starts at the freeze instead of the publication (and a refusal releases it).
    HoldFromFreeze,
    /// R dropped: the claim does not release the hold.
    NoReleaseAtClaim,
    /// Q dropped: the claim clears the hold but does not ping (the promise keeps its last ping from before the sleep).
    ReleaseWithoutPing,
    /// W dropped: the hold also stops the hardware counter, which the release starts again with a full count (the 1347
    /// shape without 1347).
    HoldStopsHardware,
    /// K dropped: the checker neither judges nor pets while the attempt is `Asleep`; the hardware still counts.
    QuietChecker,
    /// S dropped: every `UserWatchdog` crash reports `awake` whatever the transition (gen 48's message, which named no
    /// phase). Otherwise the fixed behaviour.
    PhaseBlind,
}

impl Variant {
    fn hold_at_publication(self) -> bool {
        !matches!(self, Self::Shipped | Self::NoFreezer | Self::HoldFromFreeze)
    }

    fn freezes(self) -> bool {
        self != Self::NoFreezer
    }
}

/// The configuration: healthy, or one fault (spec (c), "the faulty ones (each of ...)").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fault {
    /// Kernel alive, petter not silent, no step hung, no refusal.
    None,
    /// The kernel may wedge at any time: nothing runs any more but the hardware counter.
    Wedge,
    /// The petter may stop petting at any time, while staying runnable (it still parks and thaws).
    Silent,
    /// The sleep side may hang between `freeze` and publication.
    HangEntry,
    /// The sleep side may hang between the claim and the thaw.
    HangWayBack,
    /// The entry may be refused at any of its steps.
    Refuse,
}

#[derive(Clone, Debug)]
pub struct SleepPromise {
    pub variant: Variant,
    pub fault: Fault,
    /// Model time explored, in ms. At least 4T + C (spec (c)).
    pub horizon_ms: u64,
    /// The first sleep may begin at any deadline up to this time (the phase of the begin against the pet and the check).
    pub begin_by_ms: u64,
    /// Sleeps tried, one after the other.
    pub sleeps: u8,
    /// A further sleep may begin at any deadline up to this long after the last one ended (a dark wake that sleeps again).
    pub again_within_ms: u64,
    /// The wake is never, or at any multiple of this up to the horizon.
    pub wake_every_ms: u64,
}

impl SleepPromise {
    /// The fixed behaviour in a configuration, with the spec's bounds: horizon 4T + C, one sleep that begins at any
    /// deadline within the first P, a wake at any multiple of C.
    pub fn fixed(fault: Fault) -> Self {
        SleepPromise {
            variant: Variant::Fixed,
            fault,
            horizon_ms: 4 * t_ms() + C_MS,
            begin_by_ms: p_ms(),
            sleeps: 1,
            again_within_ms: C_MS,
            wake_every_ms: C_MS,
        }
    }

    pub fn with(self, variant: Variant) -> Self {
        SleepPromise { variant, ..self }
    }

    /// The path to a discovery: the actions and the last state.
    pub fn discovery(&self, name: &'static str) -> Option<(Vec<Action>, S)> {
        let checker = self.clone().checker().threads(4).spawn_bfs().join();
        checker.discovery(name).map(|p| {
            let last = p.last_state().clone();
            (p.into_actions(), last)
        })
    }
}

/// [`UserPromise`] as model state. The hash reads what the promise lets one read (`is_held`, `last_ping_ms`,
/// `timeout_s`); equality is the shipped type's own, so equal promises hash equally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Promise(pub UserPromise);

impl Hash for Promise {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.0.is_held().hash(h);
        self.0.last_ping_ms().hash(h);
        self.0.timeout_s().hash(h);
    }
}

/// [`Transition`] as model state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attempt(pub Transition);

impl Hash for Attempt {
    fn hash<H: Hasher>(&self, h: &mut H) {
        (self.0 as u8).hash(h);
    }
}

/// The phase a `UserWatchdog` crash reports (S11), read from `Transition` at the crash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase {
    Awake,
    EnteringSleep,
    /// Cannot occur with the hold (S11); a witness without one reaches it.
    Asleep,
    WayBack,
}

impl Phase {
    fn of(t: Transition) -> Self {
        match t {
            Transition::Awake => Self::Awake,
            Transition::Down => Self::EnteringSleep,
            Transition::Asleep => Self::Asleep,
            Transition::Up => Self::WayBack,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Crash {
    /// Kind 1004, judged by `keep_promise()`.
    UserWatchdog(Phase),
    /// The hardware bite.
    Hardware,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Petter {
    Runnable,
    /// `freeze()` ran: the petter parks at its next safe point, by this time at the latest.
    Parking(u64),
    Parked,
}

/// The sleep side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// No attempt.
    Idle,
    /// Between `freeze` and publication; the entry ends by this time.
    Entry(u64),
    /// Published; the wake source fires at this time, or never.
    Asleep(Option<u64>),
    /// Claimed; the way back (and the thaw) ends by this time.
    WayBack(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct S {
    pub now: u64,
    pub promise: Promise,
    pub attempt: Attempt,
    pub alive: bool,
    pub crash: Option<Crash>,
    pub petter: Petter,
    pub silent: bool,
    pub next_pet: u64,
    /// The petter's last write.
    pub last_pet: u64,
    pub next_check: u64,
    pub hw_last_pet: u64,
    /// Only with [`Variant::HoldStopsHardware`].
    pub hw_stopped: bool,
    pub side: Side,
    /// The sleep side hung: it never takes its next step.
    pub hung: bool,
    pub sleeps_left: u8,
    /// A sleep may begin while `now` is at most this.
    pub begin_until: u64,
    pub published_at: u64,
    pub claimed_at: u64,
    /// A pet since the last claim.
    pub petted_since_claim: bool,
    /// For the `sometimes` properties.
    pub thawed_after_claim: bool,
    pub woken_and_petted: bool,
    pub refused: bool,
    pub refused_then_petted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Tick(u64),
    /// The petter's `write`.
    Pet,
    /// The petter parks in the freezer.
    Park,
    /// `keep_promise()`: judge, then pet the hardware.
    Check,
    Bite,
    /// `transition.begin()` and `freezer::freeze()`.
    Begin,
    /// The publication step (`hold` + `slept`), with the wake source's time.
    Publish(Option<u64>),
    /// The wake: the claim (`finish` + `release`).
    Claim,
    /// The way back ends: `thaw` and `done`.
    Thaw,
    /// A refusal before publication: `thaw` and `done`.
    Refuse,
    Wedge,
    Silence,
    Hang,
}

impl SleepPromise {
    fn t(&self) -> u64 {
        t_ms()
    }

    /// The steps due at `now`: a tick waits for all of them.
    fn due(&self, s: &S) -> bool {
        let hw = !s.hw_stopped && s.hw_last_pet + b_ms() == s.now;
        if !s.alive {
            return hw;
        }
        hw || s.next_check == s.now
            || (s.petter != Petter::Parked && !s.silent && s.next_pet == s.now)
            || s.petter == Petter::Parking(s.now)
            || (!s.hung
                && match s.side {
                    Side::Entry(by) | Side::WayBack(by) => by == s.now,
                    Side::Asleep(wake) => wake == Some(s.now),
                    Side::Idle => false,
                })
    }

    /// The earliest deadline after `now`, the horizon included.
    fn next_deadline(&self, s: &S) -> u64 {
        let mut d = vec![self.horizon_ms];
        if !s.hw_stopped {
            d.push(s.hw_last_pet + b_ms());
        }
        if s.alive {
            d.push(s.next_check);
            if s.petter != Petter::Parked && !s.silent {
                d.push(s.next_pet);
            }
            if let Petter::Parking(by) = s.petter {
                d.push(by);
            }
            if !s.hung {
                match s.side {
                    Side::Entry(by) | Side::WayBack(by) => d.push(by),
                    Side::Asleep(Some(wake)) => d.push(wake),
                    _ => {}
                }
            }
        }
        d.into_iter().filter(|&t| t > s.now).min().unwrap_or(s.now)
    }

    fn thaw(&self, s: &mut S) {
        s.attempt.0.done();
        s.side = Side::Idle;
        s.hung = false;
        if s.petter != Petter::Runnable {
            s.petter = Petter::Runnable;
            s.next_pet = s.now + p_ms();
        }
        s.begin_until = s.now + self.again_within_ms;
    }
}

impl Model for SleepPromise {
    type State = S;
    type Action = Action;

    fn init_states(&self) -> Vec<S> {
        // lucina-watchd opens `/dev/watchdog` and sets its timeout at 0.
        let mut promise = UserPromise::new();
        promise.open(0).expect("nobody else has it open");
        promise.set_timeout(Settings::default().watchdog_timeout_s, 0);
        vec![S {
            now: 0,
            promise: Promise(promise),
            attempt: Attempt(Transition::default()),
            alive: true,
            crash: None,
            petter: Petter::Runnable,
            silent: false,
            next_pet: p_ms(),
            last_pet: 0,
            next_check: C_MS,
            hw_last_pet: 0,
            hw_stopped: false,
            side: Side::Idle,
            hung: false,
            sleeps_left: self.sleeps,
            begin_until: self.begin_by_ms,
            published_at: 0,
            claimed_at: 0,
            petted_since_claim: false,
            thawed_after_claim: false,
            woken_and_petted: false,
            refused: false,
            refused_then_petted: false,
        }]
    }

    fn actions(&self, s: &S, actions: &mut Vec<Action>) {
        if s.crash.is_some() {
            return;
        }
        if !s.hw_stopped && s.hw_last_pet + b_ms() == s.now {
            actions.push(Action::Bite);
        }
        if !self.due(s) && s.now < self.horizon_ms {
            actions.push(Action::Tick(self.next_deadline(s)));
        }
        if !s.alive {
            return;
        }
        if s.next_check == s.now {
            actions.push(Action::Check);
        }
        if s.petter != Petter::Parked && !s.silent && s.next_pet == s.now {
            actions.push(Action::Pet);
        }
        if let Petter::Parking(_) = s.petter {
            actions.push(Action::Park);
        }
        match (s.side, s.hung) {
            (Side::Idle, _) => {
                if s.sleeps_left > 0 && s.now <= s.begin_until && s.attempt.0 == Transition::Awake {
                    actions.push(Action::Begin);
                }
            }
            (Side::Entry(_), false) => {
                if s.petter == Petter::Parked || !self.variant.freezes() {
                    actions.push(Action::Publish(None));
                    let mut wake = (s.now / self.wake_every_ms + 1) * self.wake_every_ms;
                    while wake <= self.horizon_ms {
                        actions.push(Action::Publish(Some(wake)));
                        wake += self.wake_every_ms;
                    }
                }
                if self.fault == Fault::Refuse {
                    actions.push(Action::Refuse);
                }
                if self.fault == Fault::HangEntry {
                    actions.push(Action::Hang);
                }
            }
            (Side::Asleep(Some(wake)), false) if wake == s.now => actions.push(Action::Claim),
            (Side::WayBack(_), false) => {
                actions.push(Action::Thaw);
                if self.fault == Fault::HangWayBack {
                    actions.push(Action::Hang);
                }
            }
            _ => {}
        }
        if self.fault == Fault::Wedge {
            actions.push(Action::Wedge);
        }
        if self.fault == Fault::Silent && !s.silent {
            actions.push(Action::Silence);
        }
    }

    fn next_state(&self, last: &S, action: Action) -> Option<S> {
        let mut s = last.clone();
        let v = self.variant;
        match action {
            Action::Tick(to) => s.now = to,
            Action::Pet => {
                s.promise.0.write(b"1", s.now);
                s.last_pet = s.now;
                s.next_pet = s.now + p_ms();
                s.petted_since_claim = true;
                s.woken_and_petted |= s.thawed_after_claim;
                s.refused_then_petted |= s.refused;
            }
            Action::Park => s.petter = Petter::Parked,
            Action::Check => {
                s.next_check = s.now + C_MS;
                let quiet = v == Variant::QuietChecker && s.attempt.0 == Transition::Asleep;
                if !quiet {
                    if s.promise.0.expired(s.now) {
                        let phase = if v == Variant::PhaseBlind {
                            Phase::Awake
                        } else {
                            Phase::of(s.attempt.0)
                        };
                        s.crash = Some(Crash::UserWatchdog(phase));
                    } else {
                        s.hw_last_pet = s.now;
                    }
                }
            }
            Action::Bite => s.crash = Some(Crash::Hardware),
            Action::Begin => {
                if !s.attempt.0.begin() {
                    return None;
                }
                s.sleeps_left -= 1;
                s.side = Side::Entry(s.now + E_MS);
                if v.freezes() {
                    s.petter = Petter::Parking(s.now + F_MS);
                }
                if v == Variant::HoldFromFreeze {
                    s.promise.0.hold();
                }
            }
            Action::Publish(wake) => {
                if v.hold_at_publication() {
                    s.promise.0.hold();
                    if v == Variant::HoldStopsHardware {
                        s.hw_stopped = true;
                    }
                }
                s.attempt.0.slept();
                s.side = Side::Asleep(wake);
                s.published_at = s.now;
            }
            Action::Claim => {
                if !s.attempt.0.finish() {
                    return None;
                }
                match v {
                    Variant::Shipped | Variant::NoFreezer | Variant::NoReleaseAtClaim => {}
                    Variant::ReleaseWithoutPing => {
                        let before = s.promise.0.last_ping_ms();
                        s.promise.0.release(s.now);
                        s.promise.0.ping(before);
                    }
                    Variant::HoldStopsHardware => {
                        s.promise.0.release(s.now);
                        s.hw_stopped = false;
                        s.hw_last_pet = s.now;
                    }
                    Variant::Fixed
                    | Variant::HoldFromFreeze
                    | Variant::QuietChecker
                    | Variant::PhaseBlind => s.promise.0.release(s.now),
                }
                s.side = Side::WayBack(s.now + W_MS);
                s.claimed_at = s.now;
                s.petted_since_claim = false;
            }
            Action::Thaw => {
                self.thaw(&mut s);
                s.thawed_after_claim = true;
            }
            Action::Refuse => {
                if v == Variant::HoldFromFreeze {
                    s.promise.0.release(s.now);
                }
                self.thaw(&mut s);
                s.refused = true;
            }
            Action::Wedge => s.alive = false,
            Action::Silence => s.silent = true,
            Action::Hang => s.hung = true,
        }
        Some(s)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always("healthy sleep never resets", |m: &SleepPromise, s: &S| {
                m.fault != Fault::None || s.crash.is_none()
            }),
            Property::always("a parked petter is never blamed", |_, s: &S| {
                match s.crash {
                    Some(Crash::UserWatchdog(phase)) => {
                        (s.petter == Petter::Runnable || phase != Phase::Awake)
                            && !s.promise.0.is_held()
                    }
                    _ => true,
                }
            }),
            Property::always(
                "a silent runnable petter is blamed",
                |m: &SleepPromise, s: &S| {
                    // The promise is armed in every state: lucina-watchd opened it at 0 and never closes it.
                    !(s.alive
                        && !s.promise.0.is_held()
                        && s.now.saturating_sub(s.promise.0.last_ping_ms()) > m.t() + C_MS)
                        || matches!(s.crash, Some(Crash::UserWatchdog(_)))
                },
            ),
            Property::always("a wedged kernel resets", |_, s: &S| {
                s.alive || s.now.saturating_sub(s.hw_last_pet) <= b_ms() || s.crash.is_some()
            }),
            Property::always("a hung entry resets", |m: &SleepPromise, s: &S| {
                // The last pet is the petter's last write or the last claim, whichever is later: the claim gives a full
                // timeout (S5), so a sleep that begins again before the thawed petter wrote is judged from the claim.
                !(s.alive
                    && matches!(s.side, Side::Entry(_))
                    && s.now.saturating_sub(s.last_pet.max(s.claimed_at)) > m.t() + C_MS)
                    || s.crash == Some(Crash::UserWatchdog(Phase::EnteringSleep))
            }),
            Property::always("a hung way back resets", |m: &SleepPromise, s: &S| {
                !(s.alive
                    && matches!(s.side, Side::WayBack(_))
                    && !s.petted_since_claim
                    && s.now.saturating_sub(s.claimed_at) > m.t() + C_MS)
                    || s.crash == Some(Crash::UserWatchdog(Phase::WayBack))
            }),
            Property::always("held only while asleep", |_, s: &S| {
                // I1 and I2, between steps: publication (`hold` + `slept`) and the claim (`finish` + `release`) are one
                // step each, so the kernel's in-step windows (`held` with `Down` or `Up`) are not states here.
                s.promise.0.is_held() == (s.attempt.0 == Transition::Asleep)
            }),
            Property::sometimes("asleep for more than 3T", |m: &SleepPromise, s: &S| {
                m.fault == Fault::None
                    && s.attempt.0 == Transition::Asleep
                    && s.now - s.published_at > 3 * m.t()
            }),
            Property::sometimes("woken and petted again", |_, s: &S| s.woken_and_petted),
            Property::sometimes("silent petter crash reached", |_, s: &S| {
                s.crash == Some(Crash::UserWatchdog(Phase::Awake))
            }),
            Property::sometimes("hung entry crash reached", |_, s: &S| {
                s.crash == Some(Crash::UserWatchdog(Phase::EnteringSleep))
            }),
            Property::sometimes("hung way back crash reached", |_, s: &S| {
                s.crash == Some(Crash::UserWatchdog(Phase::WayBack))
            }),
            Property::sometimes("hardware bite reached", |_, s: &S| {
                s.crash == Some(Crash::Hardware) && s.promise.0.is_held()
            }),
            Property::sometimes("refused entry", |_, s: &S| {
                s.refused_then_petted && s.attempt.0 == Transition::Awake
            }),
        ]
    }

    fn within_boundary(&self, s: &S) -> bool {
        s.now <= self.horizon_ms
    }
}
