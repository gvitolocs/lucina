// SPDX-License-Identifier: MPL-2.0

//! The suspend framework's ordering: which hook runs when, and what a transition that stopped owes the
//! devices it already touched. Nothing here knows what a device, a register or a thread is; the kernel's
//! device layer drives these rules with a [`Machine`] implementation and shows the [`Stats`] it collects
//! in `/proc/lucina-power`.
//!
//! The original is Linux v6.12's PM core: `drivers/base/power/main.c` (the `dpm_*` walks) and
//! `kernel/power/suspend.c` (`suspend_devices_and_enter`, `suspend_enter`, `s2idle_loop`). Three rules, all
//! of them Linux's:
//!
//! 1. one list, suppliers before consumers (`dpm_list` and the device links, `main.c:60`, `:276`). The way
//!    down walks it backwards — `dpm_suspend` takes the tail of the prepared list (`main.c:1737`) — and the
//!    way up forwards, from the head of the list the down walk filled in reverse (`main.c:1028`);
//! 2. back-out undoes exactly what was done and nothing more. A device is only resumed from a phase it
//!    completed (`main.c:934` for `.suspend`, `:631` for `.suspend_noirq`), and a device that was never
//!    prepared never sees `complete`, which only walks the prepared list (`main.c:1115`);
//! 3. a wake that is pending stops the transition, before the first hook (`suspend.c:358`) and between the
//!    phases (`main.c:1613`, `suspend.c:124`) — which is what lets a resume be followed straight by a fresh
//!    suspend with nothing else in between (the dark wake: Linux retries `suspend_enter` in a loop,
//!    `suspend.c:515-518`).
//!
//! Not here: what a driver does in its hooks, the freezer, the s2idle loop and the platform's `commit`.
//! They are in the kernel, in `kernel/core/src/device/suspend.rs`.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::{
    string::{String, ToString},
    vec,
    vec::Vec,
};

#[cfg(test)]
mod tests;

/// A step of the transition, named as Linux names it (`drivers/base/power/main.c`, and its
/// `dpm_save_failed_step` argument in `include/linux/suspend.h`). The six first are the device hooks a driver
/// implements; the last three belong to the sequence itself, so that one record says where a sleep stopped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// `.prepare`: stop accepting new work; work in flight may finish (`main.c:1780`).
    Prepare,
    /// `.suspend`: quiet the device, save its state, drop its votes (`main.c:1583`).
    Suspend,
    /// `.suspend_noirq`: after the interrupts are taken from the drivers (`main.c:1203`).
    SuspendNoirq,
    /// `.resume_noirq`, before any driver has its interrupts back (`main.c:618`).
    ResumeNoirq,
    /// `.resume`: bring it back and re-take what it dropped (`main.c:903`).
    Resume,
    /// `.complete`: accept work again (`main.c:1059`).
    Complete,
    /// The last veto before the point of no return, the platform's `can_commit` and the devices it asks.
    CanCommit,
    /// The sleep itself: the s2idle loop or the platform's `commit` (`suspend.c:90`, `:453`).
    Enter,
    /// Stopping the user tasks (`suspend.c:371`, `kernel/power/process.c:121`).
    Freeze,
}

impl Step {
    /// The name in the record: Linux's, in lower case.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Prepare => "prepare",
            Self::Suspend => "suspend",
            Self::SuspendNoirq => "suspend_noirq",
            Self::ResumeNoirq => "resume_noirq",
            Self::Resume => "resume",
            Self::Complete => "complete",
            Self::CanCommit => "can_commit",
            Self::Enter => "enter",
            Self::Freeze => "freeze",
        }
    }

    /// Whether the step takes the devices down, so runs them in reverse.
    pub const fn is_down(self) -> bool {
        matches!(
            self,
            Self::Prepare | Self::Suspend | Self::SuspendNoirq | Self::CanCommit
        )
    }
}

/// How far one device got, which is what decides what the way back owes it. Linux keeps the same thing in
/// `struct dev_pm_info`'s `is_prepared`, `is_suspended` and `is_noirq_suspended`, set only when the callback
/// returned (`main.c:1883`, `:1264`, `:1231`), and in which of the `dpm_*_list`s the device sits on.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum Mark {
    /// Nothing has been done to it: the way back leaves it alone.
    #[default]
    Awake,
    /// `prepare` returned, so it takes no new work and still gets a `complete`.
    Prepared,
    /// `suspend` returned, so it needs a `resume`.
    Suspended,
    /// `suspend_noirq` returned, so it needs a `resume_noirq` before anything else.
    Noirq,
}

/// Why the way down stopped. All three back the machine out the way they came; they differ in the record, as
/// Linux's `-EBUSY` and a driver's own error differ (`main.c:1615`, `:1699`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Halt {
    /// A hook refused the transition.
    Refused,
    /// A wake was pending, so the sleep would have ended before it began.
    Wake,
    /// Nothing can end the sleep: neither of the two rescues S10 asks about stands, and a live kernel never wakes
    /// itself. `docs/spec/sleep-promise.md` S10, which is what makes a refusal of the sleep better than a sleep that
    /// never ends.
    NoWakeSource,
}

/// What the sequence asks of the machine it drives: the three things with side effects outside the list.
/// Keeping them behind one trait is what lets the ordering and back-out rules run on a host.
pub trait Machine {
    /// Linux's `pm_wakeup_pending()` (`drivers/base/power/wakeup.c:879`): a wake source fired since the
    /// transition began.
    fn wake_pending(&mut self) -> bool;

    /// One device's hook, `device` being its index in the [`Order`]. `Err` stops the transition; a
    /// `Ok`-returning `suspend` must have left the device quiet, a failing one must have left it as it was.
    fn hook(&mut self, step: Step, device: usize) -> Result<(), Halt>;

    /// Arm or disarm the wake IRQs, where Linux does it: `device_wakeup_arm_wake_irqs` just before the noirq
    /// callbacks (`main.c:1343`), `device_wakeup_disarm_wake_irqs` just before the noirq resumes (`main.c:758`).
    fn wake_irqs(&mut self, arm: bool);

    /// Whether a person can end this sleep from its power key, through the wake interrupts: the key's PON interrupt
    /// and, where the machine has one, the lid's line ([`Machine::key_poll_runs`] is the other way the same press
    /// reaches the machine, and one of the two is what [`Sequence::down`] refuses without — S10). A machine that
    /// answers nothing is one whose wake its caller arranges by itself: a machine with no wake lines registered,
    /// which nothing can wake but its own timers, and the machines these rules are tested on. It is answered yes,
    /// and the machine that has wake lines says whether they are on.
    fn wake_lines_up(&self) -> bool {
        true
    }

    /// Whether the driver polls the key while the machine sleeps: the fallback the same driver falls back to when its
    /// wake interrupts are off, which ends the sleep on its own round rather than on an interrupt. `S10` counts it as
    /// a wake, because the promise of S10 is that a person gets their machine back and not that a particular register
    /// bit is set. A machine that does not poll answers no.
    fn key_poll_runs(&self) -> bool {
        false
    }
}

/// The one list of the devices that take part, in registration order with every device after the suppliers
/// it names (Linux's `dpm_list` plus its device links, `main.c:60`, `:276`).
#[derive(Default)]
pub struct Order {
    entries: Vec<Entry>,
}

#[derive(Clone)]
struct Entry {
    name: String,
    /// The suppliers this device named, whether or not they are on the list.
    after: Vec<String>,
}

/// Why a registration was turned down, which the kernel prints and carries on without (a driver that cannot
/// be ordered is a driver that would be suspended in the wrong place).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum AddError {
    /// The name is on the list already. A driver registers once.
    Duplicate,
    /// Honouring `after` would need the list to order itself two ways at once.
    Cycle,
}

impl Order {
    /// The empty list.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a device after the suppliers of it that are already on the list, and returns its index. A name in
    /// `after` that is not there (yet) is kept as a pending supplier: Linux's `device_link_add` gives up on a
    /// supplier it cannot find and the driver carries on, so a wrong name costs an order, not a boot. If the
    /// supplier arrives later it is put before this device, and if that is impossible the *new* registration is
    /// the one turned down.
    pub fn add(&mut self, name: &str, after: &[&str]) -> Result<usize, AddError> {
        if self.index_of(name).is_some() {
            return Err(AddError::Duplicate);
        }
        // After the last supplier already on the list, which is also before every consumer of it that is.
        let mut at = 0;
        for supplier in after {
            if let Some(found) = self.index_of(supplier) {
                at = at.max(found + 1);
            }
        }
        let entry = Entry {
            name: name.to_string(),
            after: after.iter().map(|s| (*s).to_string()).collect(),
        };
        self.entries.insert(at, entry);
        if self.ordered() {
            return Ok(at);
        }
        self.entries.remove(at);
        Err(AddError::Cycle)
    }

    /// Whether every device on the list comes after each of its suppliers that is on it.
    fn ordered(&self) -> bool {
        self.entries.iter().enumerate().all(|(i, entry)| {
            entry
                .after
                .iter()
                .all(|supplier| match self.index_of(supplier) {
                    Some(found) => found < i,
                    None => true,
                })
        })
    }

    /// How many devices take part.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing takes part, which is a legitimate machine.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The device at `index`, for the report and for the record of what failed.
    pub fn name(&self, index: usize) -> Option<&str> {
        self.entries.get(index).map(|entry| entry.name.as_str())
    }

    /// The index of a device by name.
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.entries.iter().position(|entry| entry.name == name)
    }

    /// The suppliers named for `index` that never registered: the order this device asked for and did not get.
    pub fn unresolved(&self, index: usize) -> Vec<String> {
        let Some(entry) = self.entries.get(index) else {
            return Vec::new();
        };
        entry
            .after
            .iter()
            .filter(|supplier| self.index_of(supplier).is_none())
            .cloned()
            .collect()
    }

    /// The way down: last first, as `dpm_suspend` takes the tail of the prepared list (`main.c:1737`).
    pub fn down(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.entries.len()).rev()
    }

    /// The way up: first first, as `dpm_resume` takes the head of the suspended list — which the walk down
    /// filled from the tail, so it is the original order again (`main.c:1028`, `:1739`).
    pub fn up(&self) -> impl Iterator<Item = usize> + '_ {
        0..self.entries.len()
    }

    /// The list as one line, for `/proc/lucina-power`.
    pub fn describe(&self) -> String {
        self.entries
            .iter()
            .map(|entry| match entry.after.is_empty() {
                true => entry.name.clone(),
                false => alloc::format!("{}<{}>", entry.name, entry.after.join("+")),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// One suspend attempt: how far each device got, so that the way back undoes exactly that. The kernel holds
/// one of these between the sleep and the wake, and may drive it down again from where it is (the dark wake,
/// which needs no thaw in between).
pub struct Sequence {
    marks: Vec<Mark>,
}

impl Sequence {
    /// An attempt over `devices` of the [`Order`], with nothing done to any of them.
    pub fn new(devices: usize) -> Self {
        Self {
            marks: vec![Mark::Awake; devices],
        }
    }

    /// How far `device` got.
    pub fn mark(&self, device: usize) -> Mark {
        self.marks[device]
    }

    /// Whether anything at all was done, which is what a `complete` on the way back answers.
    pub fn is_asleep(&self) -> bool {
        self.marks.iter().any(|mark| *mark != Mark::Awake)
    }

    /// The number of devices currently down to at least `mark`, for the report.
    pub fn count_at_least(&self, mark: Mark) -> usize {
        self.marks.iter().filter(|m| **m >= mark).count()
    }

    /// The way down: `prepare` in order, then `suspend` and `suspend_noirq` in reverse, the wake IRQs armed
    /// between the last two as Linux arms them (`main.c:1343`), and a pending wake checked before the first
    /// hook and between the phases (`suspend.c:124`, `main.c:1613`). Before the IRQs are armed the machine is
    /// asked whether anything can wake the sleep at all; a machine that cannot is refused (S10).
    ///
    /// On `Err` the machine is *not* yet put back: [`Sequence::up`] is what does it, so that the caller can
    /// tell the two apart in its record. `Ok(())` means every device is down and the sleep may be entered.
    pub fn down(&mut self, machine: &mut dyn Machine) -> Result<(), Halt> {
        // Step 1 of the sequence: nothing is touched while a wake is pending.
        if machine.wake_pending() {
            return Err(Halt::Wake);
        }
        for device in 0..self.marks.len() {
            machine.hook(Step::Prepare, device)?;
            self.marks[device] = Mark::Prepared;
        }
        // Between the phases, and per device on the way down, as `device_suspend` does (`main.c:1613`).
        for device in (0..self.marks.len()).rev() {
            if machine.wake_pending() {
                return Err(Halt::Wake);
            }
            machine.hook(Step::Suspend, device)?;
            self.marks[device] = Mark::Suspended;
        }
        // S10 of `docs/spec/sleep-promise.md`, before the IRQs go on so that a refusal arms nothing: with a live
        // kernel nothing ends a sleep but a wake, and while the machine sleeps the framework owns the program's
        // promise, so a sleep nothing can wake is one that never ends and never says why. Either rescue stands for
        // it: the key on its interrupt, or the key on the driver's own poll of it. A machine whose wake interrupts
        // did not come up is a machine that polls, and a machine whose poll has stopped is one that has its
        // interrupts: what S10 refuses is the case where neither is true, which is a machine no person can wake.
        if !machine.wake_lines_up() && !machine.key_poll_runs() {
            return Err(Halt::NoWakeSource);
        }
        machine.wake_irqs(true);
        if machine.wake_pending() {
            return Err(Halt::Wake);
        }
        for device in (0..self.marks.len()).rev() {
            if machine.wake_pending() {
                return Err(Halt::Wake);
            }
            machine.hook(Step::SuspendNoirq, device)?;
            self.marks[device] = Mark::Noirq;
        }
        Ok(())
    }

    /// The platform's last veto, asked of every device before its `commit` (contract v2 item 12a: the Mac's
    /// `last_check`, which may refuse while everything is still undoable). It changes no marks: a device that
    /// says no is put back by [`Sequence::up`] like one whose `suspend` refused.
    pub fn can_commit(&mut self, machine: &mut dyn Machine) -> Result<(), Halt> {
        for device in (0..self.marks.len()).rev() {
            machine.hook(Step::CanCommit, device)?;
        }
        Ok(())
    }

    /// The way back, in one pass and in Linux's order (`dpm_resume_noirq` → `dpm_resume` → `dpm_complete`,
    /// together `dpm_resume_end`, `main.c:753`, `:1007`, `:1106`, `:1147`): the wake IRQs disarmed first
    /// (`main.c:758`), then the noirq resumes and the resumes forwards, then `complete` backwards.
    ///
    /// Only what was done is undone: a device still [`Mark::Awake`] is not touched, one that only got through
    /// `prepare` is only completed, and the device whose hook refused is not resumed from the phase it failed
    /// — Linux skips that callback too (`main.c:934`, `:631`), and leaves it to `complete`.
    ///
    /// Every hook runs whatever came before it: a wake is not an error path, and a driver's `resume` must
    /// work whether or not its `suspend` finished (contract v2 item 2).
    pub fn up(&mut self, machine: &mut dyn Machine) {
        machine.wake_irqs(false);
        for device in 0..self.marks.len() {
            if self.marks[device] == Mark::Noirq {
                let _ = machine.hook(Step::ResumeNoirq, device);
                self.marks[device] = Mark::Suspended;
            }
        }
        for device in 0..self.marks.len() {
            if self.marks[device] >= Mark::Suspended {
                let _ = machine.hook(Step::Resume, device);
                self.marks[device] = Mark::Prepared;
            }
        }
        for device in (0..self.marks.len()).rev() {
            if self.marks[device] == Mark::Prepared {
                let _ = machine.hook(Step::Complete, device);
                self.marks[device] = Mark::Awake;
            }
        }
    }
}

/// Where the machine is with respect to a sleep, so that a second one is refused while a transition is going
/// on (Linux's `mutex_trylock(&system_transition_mutex)`, which answers `-EBUSY`, `suspend.c:556`) and a wake
/// is not taken for a machine that never slept.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Transition {
    /// Awake, and free to sleep.
    #[default]
    Awake,
    /// The way down is running, in the calling thread.
    Down,
    /// Down: asleep, or entering, with the way back still to come.
    Asleep,
    /// The way back is running.
    Up,
}

impl Transition {
    /// Starts a sleep. Only from [`Transition::Awake`]; `false` = busy or already asleep.
    pub fn begin(&mut self) -> bool {
        if *self != Self::Awake {
            return false;
        }
        *self = Self::Down;
        true
    }

    /// The entry has been taken: the machine sleeps, and only a wake ends it.
    pub fn slept(&mut self) {
        *self = Self::Asleep;
    }

    /// Starts the way back. Only from [`Transition::Asleep`]; `false` = nothing to wake.
    pub fn finish(&mut self) -> bool {
        if *self != Self::Asleep {
            return false;
        }
        *self = Self::Up;
        true
    }

    /// The transition is over, which is where both a completed sleep and a backed-out one end.
    pub fn done(&mut self) {
        *self = Self::Awake;
    }

    /// Whether the machine sleeps.
    pub fn is_asleep(self) -> bool {
        matches!(self, Self::Asleep | Self::Up)
    }
}

/// `struct suspend_stats` (`include/linux/suspend.h`, filled by `dpm_save_failed_dev` and
/// `dpm_save_failed_step`), the part of it this kernel keeps: how the tries went, which device and step
/// failed last, and what woke the last sleep. Linux shows it under `/sys/power/suspend_stats/`; ours is in
/// `/proc/lucina-power`.
#[derive(Default)]
pub struct Stats {
    success: u64,
    fail: u64,
    abort: u64,
    last_failed_step: Option<Step>,
    last_failed_device: Option<String>,
    last_wake: Option<String>,
    last_wake_ms: u64,
}

impl Stats {
    /// A sleep that reached its end and came back. Linux counts `success` when the transition returns
    /// without a failed step.
    pub fn note_sleep(&mut self) {
        self.success = self.success.saturating_add(1);
    }

    /// A hook that refused at `step` on `device`: Linux's `dpm_save_failed_dev` + `dpm_save_failed_step`
    /// (`main.c:1699`, `:1765`), and its `fail++` (`suspend.c`'s `suspend_stats.fail`).
    pub fn note_fail(&mut self, step: Step, device: Option<&str>) {
        self.fail = self.fail.saturating_add(1);
        self.last_failed_step = Some(step);
        self.last_failed_device = device.map(str::to_string);
    }

    /// A transition stopped by a wake that was already pending (`main.c:1615`). Linux counts these as
    /// failures too, but they are the interesting ones, so they are counted apart.
    pub fn note_abort(&mut self, step: Step) {
        self.abort = self.abort.saturating_add(1);
        self.last_failed_step = Some(step);
        self.last_failed_device = None;
    }

    /// What ended the last sleep: the reason and how long the machine slept for (ms).
    pub fn note_wake(&mut self, reason: &str, ms: u64) {
        self.last_wake = Some(reason.to_string());
        self.last_wake_ms = ms;
    }

    /// Sleeps that reached their end.
    pub fn success(&self) -> u64 {
        self.success
    }

    /// Transitions a hook refused.
    pub fn fail(&self) -> u64 {
        self.fail
    }

    /// Transitions a pending wake stopped.
    pub fn abort(&self) -> u64 {
        self.abort
    }

    /// The step of the last transition that did not complete, `None` if none failed yet.
    pub fn last_failed_step(&self) -> Option<Step> {
        self.last_failed_step
    }

    /// The device that failed last, `None` when a wake stopped it instead.
    pub fn last_failed_device(&self) -> Option<&str> {
        self.last_failed_device.as_deref()
    }

    /// What woke the last sleep.
    pub fn last_wake(&self) -> Option<&str> {
        self.last_wake.as_deref()
    }

    /// How long the last sleep slept, in ms.
    pub fn last_wake_ms(&self) -> u64 {
        self.last_wake_ms
    }

    /// The record as the lines of `/proc/lucina-power`, one figure per line as Linux's sysfs files are.
    pub fn describe(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        writeln!(
            out,
            "suspend_stats success {} fail {} pending-abort {}",
            self.success, self.fail, self.abort
        )?;
        match (self.last_failed_step, &self.last_failed_device) {
            (Some(step), Some(device)) => {
                writeln!(out, "last_failed {} device {}", step.name(), device)?
            }
            (Some(step), None) => writeln!(out, "last_failed {} device none", step.name())?,
            (None, _) => writeln!(out, "last_failed none")?,
        }
        match &self.last_wake {
            Some(reason) => writeln!(
                out,
                "last_wake_reason {} after {} ms",
                reason, self.last_wake_ms
            )?,
            None => writeln!(out, "last_wake_reason none")?,
        }
        Ok(())
    }
}
