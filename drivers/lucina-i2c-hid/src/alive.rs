// SPDX-License-Identifier: MPL-2.0

//! Whether a HID device is still there (patch 1412), as plain rules.
//!
//! Linux does not need any of this. Its thread reads the device from the interrupt alone (`i2c_hid_get_input`, run from
//! `i2c_hid_irq`: `docs/research/gbgo-geni-i2c.md` §3.4), and the reads it does make report their failures back, so a device
//! that stops answering is found out by the next transfer that fails. Juno lost both halves at once: [`crate::ReadGate`] stops
//! reading a device whose line has moved once (patch 0602), and [`crate::wait::Wait::Line`] parks its thread until that line
//! fires (patch 1193). A keyboard that dies, or whose interrupt is not delivered, is then silent for the rest of the boot and
//! nothing ever finds out. TC-C030's boot is that machine: the keyboard's line moved twice during its setup, its thread parked
//! at 2.754 s, and the next traffic of any kind for that device was the `SET_POWER SLEEP` of 900.663 s, which the keyboard did
//! not acknowledge (`evidence-TC/new-kernel-hid-lines.txt`, `evidence-TC/boot6-last-reset.txt`).
//!
//! So the park gets a bound, which [`Alive::next`] sets, and the expired bound has one job: [`crate::Device::look`] reads the
//! device although its line is high. That recovers a report whose interrupt was lost - a level line that is low is a device
//! with something to say, and reads are what raise it again - and it answers the question a parked thread cannot ask, whether
//! the device still acknowledges its address. A device that does not is put back through the reset handshake
//! ([`crate::Device::hwreset`], Linux's `i2c_hid_parse` loop) at the rate [`reset_spacing_ms`] allows, and the driver logs each
//! try.

/// How long a device may be silent before it is read although its line is high. A second after the last thing heard, so that a
/// device that died during its setup is found out at once rather than at the next sleep.
pub const FIRST_LOOK_MS: u64 = 1_000;
/// Silent looks that answer nothing double that window, up to here. Eleven bytes at 400 kHz is a few hundred microseconds of
/// bus once, and only ever while the machine is awake: nothing is read through a sleep.
pub const MAX_LOOK_MS: u64 = 15_000;
/// How often a device known not to answer is asked again. It may come back: this laptop's keyboard is powered by Samsung's EC
/// (`docs/research/juno-fnkeys.md` §8), whose rails no driver here controls.
pub const DEAD_LOOK_MS: u64 = 30_000;
/// One line about a device that has said nothing for this long, with its counts. An hour: the point is a boot that can be read
/// afterwards, not a console that scrolls.
pub const SILENCE_LOG_MS: u64 = 3_600_000;
/// How long after one reset handshake to run the next, for a device that has not come back. The first try is at once, in the
/// pass whose look found the device dead; this is the wait before the one after that.
pub const RESET_FIRST_MS: u64 = 30_000;
/// Each handshake that did not bring the device back doubles that wait, to here. A device that never comes back then costs one
/// line and one handshake every ten minutes, which a machine left running for days still survives.
pub const RESET_MAX_MS: u64 = 600_000;

/// `base` doubled `times` times. Saturating, not wrapping: `checked_shl` guards the shift against the type's width, not the
/// value against being pushed out of it, and `1000 << 63` is the bits of 1000 shifted out to nothing.
fn doubled(base: u64, times: u32) -> u64 {
    base.saturating_mul(1u64 << times.min(63))
}

/// The window before the next look at a device that answers but says nothing: [`FIRST_LOOK_MS`] doubled per silent look, to
/// [`MAX_LOOK_MS`].
pub fn look_window_ms(looks: u32) -> u64 {
    doubled(FIRST_LOOK_MS, looks).min(MAX_LOOK_MS)
}

/// How long to wait before the handshake that comes after `tries` that did not bring the device back: [`RESET_FIRST_MS`]
/// doubled per try, to [`RESET_MAX_MS`]. The first try of a death waits for nothing.
pub fn reset_spacing_ms(tries: u32) -> u64 {
    doubled(RESET_FIRST_MS, tries.saturating_sub(1)).min(RESET_MAX_MS)
}

/// What the device said when it was read although its line was high.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// A report was waiting: its interrupt never came, or came while the line was still masked.
    Report,
    /// The device answered and had nothing to give: an empty queue, idle bytes, or the report it gave last.
    Answered,
    /// The transfer failed: the device does not answer its address.
    Unreachable,
}

/// What a silent device's thread should do when its wait ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// Nothing is due yet: wait for the line for at most this many microseconds, so that the look stays on time.
    Wait { us: u64 },
    /// The device has been silent for a whole window: read it now, although its line is high.
    Look,
}

/// What one device's thread has seen, for the log lines. Counts only: a key report's bytes are private, and the only report
/// this kernel prints at all is another patch's, under `lucina.hid=report`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Waits that ended because the line fired.
    pub interrupts: u32,
    /// Reports taken from the device.
    pub reports: u32,
    /// Reads made although the line was high.
    pub looks: u32,
    /// Reset handshakes run to bring the device back.
    pub resets: u32,
    /// Transfers that failed.
    pub failed: u32,
}

/// What one device's thread keeps about being heard from. One per thread, no lock: only that thread touches it.
#[derive(Clone, Copy, Debug)]
pub struct Alive {
    /// When the device last said anything.
    heard_ms: u64,
    /// When to look at it next, although its line is high.
    look_ms: u64,
    /// Looks since the last report, which set the window.
    silent_looks: u32,
    counts: Counts,
    /// Handshakes since the device was last heard from, which sets the next one's wait.
    resets: u32,
    /// When the next handshake is allowed; `None` since the device was heard from, which is what lets the first one run at once.
    next_reset_ms: Option<u64>,
    unreachable: bool,
    /// When the silence was last reported, so that it is reported hourly and not every pass.
    silence_ms: u64,
}

impl Alive {
    /// A device heard from at `now_ms`: its setup reads it at both ends, so a thread starts out believing in its device.
    pub fn new(now_ms: u64) -> Self {
        Self {
            heard_ms: now_ms,
            look_ms: now_ms.saturating_add(FIRST_LOOK_MS),
            silent_looks: 0,
            counts: Counts::default(),
            resets: 0,
            next_reset_ms: None,
            unreachable: false,
            silence_ms: 0,
        }
    }

    /// The wait for this pass: how long to sleep before looking, or that a look is due now.
    pub fn next(&self, now_ms: u64) -> Next {
        match self.look_ms.checked_sub(now_ms) {
            Some(ms) if ms > 0 => Next::Wait {
                us: ms.saturating_mul(1_000),
            },
            _ => Next::Look,
        }
    }

    /// A wait that ended because the line fired.
    pub fn interrupt(&mut self) {
        self.counts.interrupts = self.counts.interrupts.saturating_add(1);
    }

    /// A transfer failed: the device did not answer, or its serial engine said so. Counted, and taken as a look that found the
    /// device unreachable, but not counted as one: the thread was reading because the line asked it to.
    pub fn transfer_failed(&mut self, now_ms: u64) -> Counts {
        self.counts.failed = self.counts.failed.saturating_add(1);
        self.gone(now_ms);
        self.counts
    }

    /// A report came: the device is there, so the back-off starts again and the mark of being gone is dropped.
    pub fn report(&mut self, now_ms: u64) {
        self.heard(now_ms);
        self.counts.reports = self.counts.reports.saturating_add(1);
    }

    /// A look ended with `look`. An answered look is not being heard from: it says the device is on the bus, not that it has
    /// anything, and an idle keyboard stays silent for as long as nobody types. A look that failed is a failed transfer like any
    /// other and is counted as one, since the thread made it on its own.
    pub fn looked(&mut self, now_ms: u64, look: Look) {
        self.counts.looks = self.counts.looks.saturating_add(1);
        match look {
            Look::Report => self.report(now_ms),
            Look::Answered => self.answered(now_ms),
            Look::Unreachable => {
                self.counts.failed = self.counts.failed.saturating_add(1);
                self.gone(now_ms);
            }
        }
    }

    /// The device is on the bus but said nothing: the answer of a look, or of a command such as the SET_POWER ON of a wake.
    /// The mark of being gone goes, the window doubles, and the debt of handshakes is emptied, so that a device which came
    /// back is handed a fresh try if it goes quiet again.
    pub fn answered(&mut self, now_ms: u64) {
        self.unreachable = false;
        self.resets = 0;
        self.next_reset_ms = None;
        self.silent_looks = self.silent_looks.saturating_add(1);
        self.look_ms = now_ms.saturating_add(look_window_ms(self.silent_looks));
    }

    /// Whether the device is marked as one that does not answer its address.
    pub fn unreachable(&self) -> bool {
        self.unreachable
    }

    /// How long the device has been silent.
    pub fn silence_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.heard_ms)
    }

    /// The hourly line about a device that has said nothing: `Some(how long)` once an hour of it, `None` otherwise.
    pub fn silence_line(&mut self, now_ms: u64) -> Option<u64> {
        let silence = self.silence_ms(now_ms);
        if silence < SILENCE_LOG_MS || now_ms.saturating_sub(self.silence_ms) < SILENCE_LOG_MS {
            return None;
        }
        self.silence_ms = now_ms;
        Some(silence)
    }

    /// Whether to run the reset handshake now, taking the try when it says yes: only for a device marked unreachable, the first
    /// one at once, then at the rate [`reset_spacing_ms`] allows until the device is heard from again. The driver logs every try
    /// it makes. A quiet device that still answers its address is a keyboard nobody is typing on: it gets nothing.
    pub fn reset_now(&mut self, now_ms: u64) -> bool {
        if !self.unreachable || self.next_reset_ms.is_some_and(|next| next > now_ms) {
            return false;
        }
        self.resets = self.resets.saturating_add(1);
        self.counts.resets = self.counts.resets.saturating_add(1);
        // The try after this one waits twice as long, so a device that never comes back is asked about ten minutes at most.
        self.next_reset_ms = Some(now_ms.saturating_add(reset_spacing_ms(self.resets)));
        // What the handshake changed is worth reading the device again soon rather than in half a minute.
        self.look_ms = now_ms.saturating_add(FIRST_LOOK_MS);
        true
    }

    /// What to print with the silence and the failure lines.
    pub fn counts(&self) -> Counts {
        self.counts
    }

    /// The device did not answer: marked as one that is not there, and asked again at the dead rate. A report or an answer
    /// clears it again; nothing here gives up on a device for good.
    fn gone(&mut self, now_ms: u64) {
        self.unreachable = true;
        self.look_ms = now_ms.saturating_add(DEAD_LOOK_MS);
    }

    /// The device is there and talking again.
    fn heard(&mut self, now_ms: u64) {
        self.heard_ms = now_ms;
        self.silent_looks = 0;
        self.look_ms = now_ms.saturating_add(FIRST_LOOK_MS);
        self.resets = 0;
        self.next_reset_ms = None;
        self.unreachable = false;
        self.silence_ms = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_device_is_looked_at_within_a_second_and_then_slower() {
        let alive = Alive::new(1_000);
        assert_eq!(alive.next(1_000), Next::Wait { us: 1_000_000 });
        assert_eq!(alive.next(1_999), Next::Wait { us: 1_000 });
        assert_eq!(alive.next(2_000), Next::Look);
        assert_eq!(alive.next(9_000), Next::Look);

        for (silent, window) in [
            (0, 1_000),
            (1, 2_000),
            (2, 4_000),
            (3, 8_000),
            (4, 15_000),
            (9, 15_000),
        ] {
            assert_eq!(look_window_ms(silent), window);
        }
        assert_eq!(look_window_ms(u32::MAX), MAX_LOOK_MS);
    }

    #[test]
    fn a_device_that_answers_keeps_being_asked_and_never_gives_up() {
        let mut alive = Alive::new(0);
        alive.looked(1_000, Look::Answered);
        assert_eq!(alive.next(1_000), Next::Wait { us: 2_000_000 });
        alive.looked(3_000, Look::Answered);
        assert_eq!(alive.next(3_000), Next::Wait { us: 4_000_000 });
        assert!(!alive.unreachable());
        assert_eq!(alive.silence_ms(3_000), 3_000);
        // A report in the middle of it all starts the back-off again.
        alive.report(5_000);
        assert_eq!(alive.next(5_000), Next::Wait { us: 1_000_000 });
        assert_eq!(alive.counts().reports, 1);
        assert_eq!(alive.counts().looks, 2);
        // An acknowledged command clears the same things without pretending a report read was made: the look count stays the
        // look's, which is what makes the hourly line worth reading.
        alive.answered(7_000);
        assert_eq!(alive.counts().looks, 2);
        assert_eq!(alive.next(7_000), Next::Wait { us: 2_000_000 });
    }

    #[test]
    fn a_device_that_does_not_answer_is_marked_and_asked_every_thirty_seconds() {
        let mut alive = Alive::new(0);
        alive.looked(1_000, Look::Unreachable);
        assert!(alive.unreachable());
        // The look is the transfer that failed, so it is in both counts: the hourly line reads one from the other.
        assert_eq!(alive.counts().failed, 1);
        assert_eq!(alive.counts().looks, 1);
        assert_eq!(
            alive.next(1_000),
            Next::Wait {
                us: DEAD_LOOK_MS * 1_000
            }
        );
        alive.looked(31_000, Look::Unreachable);
        assert_eq!(
            alive.next(31_000),
            Next::Wait {
                us: DEAD_LOOK_MS * 1_000
            }
        );
        // It comes back the moment one look gets through: the mark is the look's, not the thread's.
        alive.looked(61_000, Look::Answered);
        assert!(!alive.unreachable());
        assert_eq!(alive.next(61_000), Next::Wait { us: 2_000_000 });
        // A report does the same, with the window begun again rather than doubled.
        alive.looked(70_000, Look::Unreachable);
        assert!(alive.unreachable());
        alive.looked(100_000, Look::Report);
        assert!(!alive.unreachable());
        assert_eq!(alive.next(100_000), Next::Wait { us: 1_000_000 });
    }

    #[test]
    fn the_first_handshake_runs_at_once_and_the_rest_back_off() {
        let mut alive = Alive::new(0);
        alive.looked(1_000, Look::Unreachable);
        assert!(alive.reset_now(1_000), "the try for the death itself");
        assert_eq!(
            alive.next(1_000),
            Next::Wait { us: 1_000_000 },
            "a try looks again in a second"
        );
        // A second try inside the wait is refused: one handshake already takes up to five seconds to fail.
        assert!(!alive.reset_now(1_001));
        assert!(!alive.reset_now(30_999));
        // Then 30 s, 60, 120, 240, 480, and ten minutes for ever after.
        for next in [
            31_000, 91_000, 211_000, 451_000, 931_000, 1_531_000, 2_131_000,
        ] {
            assert!(!alive.reset_now(next - 1), "{next} ms is too early");
            assert!(alive.reset_now(next), "a try is owed at {next} ms");
        }
        assert_eq!(alive.counts().resets, 8);
        assert_eq!(alive.silence_ms(2_131_000), 2_131_000);
        // Being heard from empties the debt, and nothing is owed to a device that was just heard from: the next try waits for a
        // fresh sign that the device is gone.
        alive.report(2_200_000);
        assert!(!alive.reset_now(2_200_001));
        alive.looked(2_200_002, Look::Unreachable);
        assert!(alive.reset_now(2_200_002), "and then it runs at once again");
        assert_eq!(alive.counts().resets, 9);
    }

    #[test]
    fn the_handshake_wait_doubles_to_ten_minutes() {
        for (tries, wait) in [
            (0, 30_000),
            (1, 30_000),
            (2, 60_000),
            (3, 120_000),
            (4, 240_000),
            (5, 480_000),
            (6, 600_000),
            (9, 600_000),
        ] {
            assert_eq!(reset_spacing_ms(tries), wait);
        }
        assert_eq!(reset_spacing_ms(u32::MAX), RESET_MAX_MS);
    }

    #[test]
    fn the_silence_line_fires_hourly_and_not_more() {
        let mut alive = Alive::new(0);
        assert_eq!(alive.silence_line(SILENCE_LOG_MS - 1), None);
        assert_eq!(alive.silence_line(SILENCE_LOG_MS), Some(SILENCE_LOG_MS));
        assert_eq!(alive.silence_line(SILENCE_LOG_MS * 2 - 1), None);
        assert_eq!(
            alive.silence_line(SILENCE_LOG_MS * 2),
            Some(SILENCE_LOG_MS * 2)
        );
        // Being heard starts the hour again.
        alive.report(7_200_000);
        assert_eq!(alive.silence_line(7_200_000 + SILENCE_LOG_MS - 1), None);
        assert_eq!(
            alive.silence_line(7_200_000 + SILENCE_LOG_MS),
            Some(SILENCE_LOG_MS)
        );
    }

    #[test]
    fn counts_move_only_with_the_event_they_count() {
        let mut alive = Alive::new(0);
        alive.interrupt();
        alive.interrupt();
        assert_eq!(alive.transfer_failed(10).failed, 1);
        assert_eq!(alive.transfer_failed(20).failed, 2);
        let counts = alive.counts();
        assert_eq!((counts.interrupts, counts.failed), (2, 2));
        assert_eq!(counts.reports, 0);
        assert_eq!(counts.looks, 0);
        assert_eq!(counts.resets, 0);
    }

    #[test]
    fn a_failed_transfer_says_the_device_is_gone_and_a_report_that_it_is_not() {
        let mut alive = Alive::new(0);
        alive.report(1_000);
        assert_eq!(alive.transfer_failed(5_000).failed, 1);
        assert!(
            alive.unreachable(),
            "a device that does not answer its address"
        );
        assert_eq!(
            alive.next(5_000),
            Next::Wait {
                us: DEAD_LOOK_MS * 1_000
            },
            "asked again at the dead rate, not every second"
        );
        assert!(
            alive.reset_now(5_000),
            "and the handshake is owed to it at once"
        );
        // An interrupt that brings a report with it is the device coming back: the mark goes, and the window with it.
        alive.interrupt();
        alive.report(6_000);
        assert!(!alive.unreachable());
        assert_eq!(alive.next(6_000), Next::Wait { us: 1_000_000 });
        let counts = alive.counts();
        assert_eq!(
            (counts.interrupts, counts.reports, counts.failed),
            (1, 2, 1)
        );
    }
}
