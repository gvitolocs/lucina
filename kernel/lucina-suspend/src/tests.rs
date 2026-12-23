extern crate std;

use std::{format, string::String, vec, vec::Vec};

use super::*;

const NONE: Option<(Step, usize)> = None;

/// A machine that writes down every step it is asked for, and refuses or wakes when told to.
struct Fake {
    names: Vec<String>,
    log: Vec<String>,
    /// The `(step, device)` whose hook returns `Err`, if any.
    refuses: Option<(Step, usize)>,
    /// The first `wake_pending` call, counting from zero, that says a wake is pending.
    wake_at: usize,
    wake_calls: usize,
    /// What the wake IRQs were last told, for the tests that care about the arm point.
    armed: Option<bool>,
}

impl Fake {
    /// A machine with `n` devices, none of which refuses and no wake pending.
    fn new(names: &[&str]) -> Self {
        Self {
            names: names.iter().map(|n| (*n).to_string()).collect(),
            log: Vec::new(),
            refuses: NONE,
            wake_at: usize::MAX,
            wake_calls: 0,
            armed: None,
        }
    }

    fn with(mut self, refuses: Option<(Step, usize)>) -> Self {
        self.refuses = refuses;
        self
    }

    fn waking_at(mut self, call: usize) -> Self {
        self.wake_at = call;
        self
    }

    fn seen(&self, step: Step, device: &str) -> bool {
        self.log.contains(&format!("{}:{}", step.name(), device))
    }
}

impl Machine for Fake {
    fn wake_pending(&mut self) -> bool {
        self.wake_calls += 1;
        self.wake_calls > self.wake_at
    }

    fn hook(&mut self, step: Step, device: usize) -> Result<(), Halt> {
        let name = self.names[device].clone();
        self.log.push(format!("{}:{}", step.name(), name));
        if self.refuses == Some((step, device)) {
            return Err(Halt::Refused);
        }
        Ok(())
    }

    fn wake_irqs(&mut self, arm: bool) {
        self.armed = Some(arm);
        self.log
            .push(if arm { "arm" } else { "disarm" }.to_string());
    }
}

/// Down and up again over `machine`, returning the whole log of that one attempt.
fn round_trip(machine: &mut Fake) -> Vec<String> {
    machine.log.clear();
    let mut sequence = Sequence::new(machine.names.len());
    let down = sequence.down(machine);
    machine.log.extend(vec![format!("down {:?}", down)]);
    sequence.up(machine);
    machine.log.clone()
}

// ---------------------------------------------------------------- the order

#[test]
fn suppliers_come_first_and_the_walk_down_runs_backwards() {
    let mut order = Order::new();
    assert_eq!(order.add("bus", &[]), Ok(0));
    assert_eq!(order.add("panel", &["bus", "gpu"]), Ok(1));
    // `gpu` is named as a supplier of `panel`, which is already on the list, so it goes before it.
    assert_eq!(order.add("gpu", &["bus"]), Ok(1));
    assert_eq!(order.describe(), "bus gpu<bus> panel<bus+gpu>");

    let names = ["bus", "gpu", "panel"];
    let mut machine = Fake::new(&names);
    let mut sequence = Sequence::new(order.len());
    sequence.down(&mut machine).unwrap();
    // prepare forward, suspend and noirq in reverse (`main.c:1869` walks the list from its head, `:1737`
    // and `:1297` from their tails).
    assert_eq!(
        machine.log,
        [
            "prepare:bus",
            "prepare:gpu",
            "prepare:panel",
            "suspend:panel",
            "suspend:gpu",
            "suspend:bus",
            "arm",
            "suspend_noirq:panel",
            "suspend_noirq:gpu",
            "suspend_noirq:bus",
        ]
    );

    machine.log.clear();
    sequence.up(&mut machine);
    // The way up: disarm first (`main.c:758`), then forwards, with `complete` backwards (`main.c:1116`).
    assert_eq!(
        machine.log,
        [
            "disarm",
            "resume_noirq:bus",
            "resume_noirq:gpu",
            "resume_noirq:panel",
            "resume:bus",
            "resume:gpu",
            "resume:panel",
            "complete:panel",
            "complete:gpu",
            "complete:bus",
        ]
    );
    assert!(!sequence.is_asleep());
}

#[test]
fn a_consumer_registered_first_still_comes_after_its_supplier() {
    let mut order = Order::new();
    order.add("gpu", &["bus"]).unwrap();
    order.add("bus", &[]).unwrap();
    assert_eq!(order.name(0), Some("bus"));
    assert_eq!(order.name(1), Some("gpu"));
    assert!(order.unresolved(1).is_empty());
}

#[test]
fn a_supplier_that_never_arrives_is_reported_not_refused() {
    // Linux's `device_link_add` gives up on a supplier it cannot find; the driver carries on unordered.
    let mut order = Order::new();
    assert_eq!(order.add("wifi", &["rpmh"]), Ok(0));
    assert_eq!(order.unresolved(0), ["rpmh"].to_vec());
    assert_eq!(order.len(), 1);
}

#[test]
fn a_duplicate_and_a_cycle_are_turned_down() {
    let mut order = Order::new();
    order.add("bus", &[]).unwrap();
    assert_eq!(order.add("bus", &[]), Err(AddError::Duplicate));
    assert_eq!(order.len(), 1);

    let mut order = Order::new();
    order.add("a", &["b"]).unwrap();
    assert_eq!(order.add("b", &["a"]), Err(AddError::Cycle));
    // The refused registration left nothing behind: `a` is still the only device, still waiting for `b`.
    assert_eq!(order.len(), 1);
    assert_eq!(order.unresolved(0), ["b"].to_vec());
}

#[test]
fn the_empty_list_is_a_machine_that_sleeps() {
    let mut machine = Fake::new(&[]);
    let mut sequence = Sequence::new(0);
    assert_eq!(sequence.down(&mut machine), Ok(()));
    assert!(!sequence.is_asleep());
    sequence.up(&mut machine);
    // Nothing to suspend, but the wake IRQs are Linux's step, not a device's.
    assert_eq!(machine.log, ["arm", "disarm"]);
}

// ---------------------------------------------------------------- back-out

#[test]
fn a_refused_prepare_completes_only_the_devices_before_it() {
    let mut machine = Fake::new(&["bus", "gpu", "panel"]).with(Some((Step::Prepare, 1)));
    let mut sequence = Sequence::new(3);
    assert_eq!(sequence.down(&mut machine), Err(Halt::Refused));
    // `dpm_prepare` stops its walk at the first error (`main.c:1869`), so nothing after it is prepared.
    assert_eq!(machine.log, ["prepare:bus", "prepare:gpu"]);
    assert_eq!(sequence.mark(0), Mark::Prepared);
    assert_eq!(sequence.mark(1), Mark::Awake);
    assert_eq!(sequence.mark(2), Mark::Awake);

    machine.log.clear();
    sequence.up(&mut machine);
    // Only `bus` was prepared, so only `bus` is completed; no device is resumed from a phase it never
    // entered, and the backlight of the one that refused stays as it was.
    assert_eq!(machine.log, ["disarm", "complete:bus"]);
}

#[test]
fn a_refused_suspend_resumes_only_the_devices_already_suspended() {
    // `gpu` (index 1) refuses: walking backwards, `panel` got down first.
    let mut machine = Fake::new(&["bus", "gpu", "panel"]).with(Some((Step::Suspend, 1)));
    let mut sequence = Sequence::new(3);
    assert_eq!(sequence.down(&mut machine), Err(Halt::Refused));
    assert_eq!(sequence.mark(0), Mark::Prepared);
    assert_eq!(sequence.mark(1), Mark::Prepared);
    assert_eq!(sequence.mark(2), Mark::Suspended);

    machine.log.clear();
    sequence.up(&mut machine);
    // The suspended device is resumed; the one that refused is not (Linux skips the callback,
    // `main.c:934`) but is completed, because its prepare did happen.
    assert_eq!(
        machine.log,
        [
            "disarm",
            "resume:panel",
            "complete:panel",
            "complete:gpu",
            "complete:bus"
        ]
    );
    assert!(!machine.seen(Step::Resume, "gpu"));
    assert!(!machine.seen(Step::ResumeNoirq, "panel"));
}

#[test]
fn a_refused_noirq_resumes_the_noirq_devices_first_then_the_rest() {
    // Index 0 refuses at noirq, so index 1 completed it and index 2 is suspended only.
    let mut machine = Fake::new(&["bus", "gpu", "panel"]).with(Some((Step::SuspendNoirq, 0)));
    let mut sequence = Sequence::new(3);
    assert_eq!(sequence.down(&mut machine), Err(Halt::Refused));
    assert_eq!(sequence.mark(0), Mark::Suspended);
    assert_eq!(sequence.mark(1), Mark::Noirq);
    assert_eq!(sequence.mark(2), Mark::Noirq);
    assert_eq!(sequence.count_at_least(Mark::Suspended), 3);

    machine.log.clear();
    sequence.up(&mut machine);
    assert_eq!(
        machine.log,
        [
            "disarm",
            "resume_noirq:gpu",
            "resume_noirq:panel",
            "resume:bus",
            "resume:gpu",
            "resume:panel",
            "complete:panel",
            "complete:gpu",
            "complete:bus",
        ]
    );
    // `bus` never finished its noirq hook, so it never sees a noirq resume.
    assert!(!machine.seen(Step::ResumeNoirq, "bus"));
}

#[test]
fn a_can_commit_veto_changes_nothing_of_its_own() {
    let mut machine = Fake::new(&["bus", "gpu"]);
    let mut sequence = Sequence::new(2);
    sequence.down(&mut machine).unwrap();
    machine.log.clear();
    machine.refuses = Some((Step::CanCommit, 1));
    assert_eq!(sequence.can_commit(&mut machine), Err(Halt::Refused));
    assert_eq!(machine.log, ["can_commit:gpu"]);
    // The veto is asked on the way down and the marks are untouched, so the back-out is the normal one.
    machine.log.clear();
    machine.refuses = NONE;
    sequence.up(&mut machine);
    assert!(machine.seen(Step::Resume, "bus"));
    assert!(machine.seen(Step::Complete, "gpu"));
}

// ---------------------------------------------------------------- a pending wake

#[test]
fn a_pending_wake_aborts_before_anything_is_touched() {
    let mut machine = Fake::new(&["bus", "gpu"]).waking_at(0);
    let mut sequence = Sequence::new(2);
    assert_eq!(sequence.down(&mut machine), Err(Halt::Wake));
    // No hook of any kind, and the wake lines were never armed.
    assert!(machine.log.is_empty());
    assert_eq!(sequence.mark(0), Mark::Awake);
    assert_eq!(machine.armed, None);
}

#[test]
fn a_pending_wake_aborts_between_the_phases() {
    // The check after `prepare` and before the first `suspend` (Linux's, per device, `main.c:1613`).
    let mut machine = Fake::new(&["bus", "gpu"]).waking_at(1);
    let mut sequence = Sequence::new(2);
    assert_eq!(sequence.down(&mut machine), Err(Halt::Wake));
    assert_eq!(machine.log, ["prepare:bus", "prepare:gpu"]);
    machine.log.clear();
    sequence.up(&mut machine);
    assert_eq!(machine.log, ["disarm", "complete:gpu", "complete:bus"]);
}

#[test]
fn a_pending_wake_stops_the_walk_but_leaves_what_is_down_down() {
    // Pending at the third check: `gpu` (last device) is suspended, nothing after the stop is.
    let mut machine = Fake::new(&["bus", "gpu"]).waking_at(2);
    let mut sequence = Sequence::new(2);
    assert_eq!(sequence.down(&mut machine), Err(Halt::Wake));
    assert_eq!(machine.log, ["prepare:bus", "prepare:gpu", "suspend:gpu"]);
    assert_eq!(sequence.mark(1), Mark::Suspended);
    assert_eq!(sequence.mark(0), Mark::Prepared);
    machine.log.clear();
    sequence.up(&mut machine);
    assert_eq!(
        machine.log,
        ["disarm", "resume:gpu", "complete:gpu", "complete:bus"]
    );
}

#[test]
fn a_pending_wake_after_the_arm_is_a_back_out_too() {
    // A line that fired while the wake IRQs were being armed: the sleep would end at once
    // (`s2idle_loop` checks for exactly this, `suspend.c:124`).
    let mut machine = Fake::new(&["bus"]).waking_at(3);
    let mut sequence = Sequence::new(1);
    assert_eq!(sequence.down(&mut machine), Err(Halt::Wake));
    assert_eq!(machine.log, ["prepare:bus", "suspend:bus", "arm"]);
    machine.log.clear();
    sequence.up(&mut machine);
    // The arming is undone even though no noirq hook ran: the wake lines are not left on a machine that
    // goes back to being awake.
    assert_eq!(machine.log, ["disarm", "resume:bus", "complete:bus"]);
}

// ---------------------------------------------------------------- the dark wake

#[test]
fn a_resume_can_be_followed_straight_by_a_fresh_suspend() {
    // A dark wake (contract v2 item 8): the devices come back and go down again with the user tasks
    // untouched, so the second suspend starts from nothing and runs the whole sequence again.
    let mut machine = Fake::new(&["bus", "gpu"]);
    let mut sequence = Sequence::new(2);
    sequence.down(&mut machine).unwrap();
    machine.log.clear();
    sequence.up(&mut machine);
    let first = machine.log.clone();
    assert!(!sequence.is_asleep());

    machine.log.clear();
    sequence.down(&mut machine).unwrap();
    let second = machine.log.clone();
    machine.log.clear();
    sequence.up(&mut machine);
    assert_eq!(first, machine.log);
    assert_eq!(
        second,
        [
            "prepare:bus",
            "prepare:gpu",
            "suspend:gpu",
            "suspend:bus",
            "arm",
            "suspend_noirq:gpu",
            "suspend_noirq:bus",
        ]
    );
}

#[test]
fn a_second_suspend_of_a_machine_already_down_does_not_touch_it_twice() {
    // What the kernel's guard is for: `sleep` twice, and only one device pass.
    let mut state = Transition::default();
    assert!(state.begin());
    state.slept();
    assert!(state.is_asleep());
    assert!(!state.begin());
    assert!(state.finish());
    state.done();
    assert_eq!(state, Transition::Awake);
    // And a wake nobody asked for is refused, as Linux's `thaw_processes` of an unfrozen system is a no-op.
    assert!(!state.finish());
}

#[test]
fn a_wake_of_a_machine_never_asleep_is_refused() {
    let state = Transition::default();
    assert!(!state.is_asleep());
    let mut state = state;
    assert!(!state.finish());
    assert_eq!(state, Transition::Awake);
}

// ---------------------------------------------------------------- the record

#[test]
fn the_record_names_the_device_and_step_that_failed() {
    let mut stats = Stats::default();
    stats.note_sleep();
    stats.note_fail(Step::Suspend, Some("gpu"));
    stats.note_wake("lid", 1_200);
    assert_eq!(stats.success(), 1);
    assert_eq!(stats.fail(), 1);
    assert_eq!(stats.last_failed_step(), Some(Step::Suspend));
    assert_eq!(stats.last_failed_device(), Some("gpu"));
    assert_eq!(stats.last_wake(), Some("lid"));
    assert_eq!(stats.last_wake_ms(), 1_200);

    let mut text = String::new();
    stats.describe(&mut text).unwrap();
    assert_eq!(
        text,
        "suspend_stats success 1 fail 1 pending-abort 0\nlast_failed suspend device gpu\nlast_wake_reason lid after 1200 ms\n"
    );

    // A wake that stopped the transition is not a driver's failure, and says so.
    let mut stats = Stats::default();
    stats.note_abort(Step::Freeze);
    let mut text = String::new();
    stats.describe(&mut text).unwrap();
    assert!(text.contains("pending-abort 1"), "{text}");
    assert!(text.contains("last_failed freeze device none"), "{text}");
    assert_eq!(stats.last_failed_device(), None);
}

#[test]
fn the_step_names_are_the_ones_linux_uses() {
    assert_eq!(Step::SuspendNoirq.name(), "suspend_noirq");
    assert_eq!(Step::ResumeNoirq.name(), "resume_noirq");
    assert_eq!(Step::CanCommit.name(), "can_commit");
    assert!(Step::Suspend.is_down() && Step::Prepare.is_down() && !Step::Resume.is_down());
}

// ---------------------------------------------------------------- the whole path, as the kernel runs it

#[test]
fn a_full_sleep_and_wake_of_one_device_is_the_order_the_driver_sees_today() {
    // One device, as `qcom_power` is in patch 1341: the light off at prepare, the rest of the sleep's work
    // at suspend, the wake lines armed between the phases, and the light on at resume.
    let mut machine = Fake::new(&["qcom_power"]);
    assert_eq!(round_trip(&mut machine)[0], "prepare:qcom_power");
    assert_eq!(
        round_trip(&mut machine),
        [
            "prepare:qcom_power",
            "suspend:qcom_power",
            "arm",
            "suspend_noirq:qcom_power",
            "down Ok(())",
            "disarm",
            "resume_noirq:qcom_power",
            "resume:qcom_power",
            "complete:qcom_power",
        ]
    );
}

#[test]
fn a_hook_that_refuses_after_the_arm_still_disarms() {
    let mut machine = Fake::new(&["one"]).with(Some((Step::SuspendNoirq, 0)));
    let log = round_trip(&mut machine);
    let arm = log.iter().position(|l| l == "arm").unwrap();
    let disarm = log.iter().position(|l| l == "disarm").unwrap();
    assert!(arm < disarm, "{log:?}");
    assert_eq!(machine.armed, Some(false));
}

// ---------------------------------------------------------------- the wake source (S10)

/// A machine whose only news is whether anything can wake it: the hooks answer and no wake comes in, so the wake
/// source is the one thing that can stop the way down.
struct Wakeable {
    log: Vec<String>,
    lines: bool,
    poll: bool,
}

impl Wakeable {
    /// A machine whose key reaches it on `lines` and on its driver's `poll`.
    fn wake(lines: bool, poll: bool) -> Self {
        Self {
            log: Vec::new(),
            lines,
            poll,
        }
    }
}

impl Machine for Wakeable {
    fn wake_pending(&mut self) -> bool {
        false
    }

    fn hook(&mut self, step: Step, device: usize) -> Result<(), Halt> {
        self.log.push(format!("{}:{}", step.name(), device));
        Ok(())
    }

    fn wake_irqs(&mut self, arm: bool) {
        self.log
            .push(if arm { "arm" } else { "disarm" }.to_string());
    }

    fn wake_lines_up(&self) -> bool {
        self.lines
    }

    fn key_poll_runs(&self) -> bool {
        self.poll
    }
}

fn woke_log(machine: &Wakeable, line: &str) -> bool {
    machine.log.iter().any(|seen| seen == line)
}

/// S10: a machine nothing can wake is refused, before the wake IRQs go on and with everything the walk had done
/// left for `up` to give back. The same machine with a person wake goes all the way down.
#[test]
fn down_refuses_a_machine_nothing_can_wake() {
    let mut machine = Wakeable::wake(false, false);
    let mut sequence = Sequence::new(2);
    assert_eq!(sequence.down(&mut machine), Err(Halt::NoWakeSource));
    assert!(
        !woke_log(&machine, "arm"),
        "the refusal armed the wake lines: {:?}",
        machine.log
    );
    assert_eq!(sequence.mark(0), Mark::Suspended);
    assert_eq!(sequence.mark(1), Mark::Suspended);

    machine.log.clear();
    sequence.up(&mut machine);
    assert!(
        woke_log(&machine, "disarm") && woke_log(&machine, "resume:0"),
        "{:?}",
        machine.log
    );
    assert_eq!(sequence.mark(0), Mark::Awake);
    assert_eq!(sequence.mark(1), Mark::Awake);
    assert!(!sequence.is_asleep());

    let mut armed = Wakeable::wake(true, false);
    let mut sequence = Sequence::new(2);
    assert_eq!(sequence.down(&mut armed), Ok(()));
    assert!(woke_log(&armed, "arm"), "{:?}", armed.log);
    assert!(woke_log(&armed, "suspend_noirq:1"), "{:?}", armed.log);
}

/// S10's four combinations, each on its own: the promise is that a person gets their machine back, so either way
/// the press reaches it - the wake interrupt or the driver's poll - lets the sleep in, and only a machine where
/// neither stands is refused. A keyboard or an alarm line that did not map is not in this question at all.
#[test]
fn either_rescue_wakes_the_machine_and_only_the_absence_of_both_refuses() {
    for (lines, poll, want) in [
        (true, true, Ok(())),
        (true, false, Ok(())),
        (false, true, Ok(())),
        (false, false, Err(Halt::NoWakeSource)),
    ] {
        let mut machine = Wakeable::wake(lines, poll);
        let mut sequence = Sequence::new(1);
        assert_eq!(
            sequence.down(&mut machine),
            want,
            "lines {lines}, poll {poll}: the walk went {:?}",
            machine.log
        );
        assert_eq!(
            woke_log(&machine, "arm"),
            want.is_ok(),
            "lines {lines}, poll {poll}: the arming does not follow the verdict: {:?}",
            machine.log
        );
    }
}
