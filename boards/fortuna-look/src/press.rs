//! What a finger on the touch screen meant: a short tap plays the game, a held press opens its menu.
//!
//! The owner's complaint about v1.70 was that the popup stood between him and the game he had just tapped: the
//! Play/Delete/Cancel dialog came up for *every* press, and the button he wanted was already the default one. The
//! dialog is not useless though - it is the only way to a ROM's Delete - so the two intents are split by how the
//! press is held rather than by where it lands: a tap is "open this", a hold is "show me this cell's choices".
//!
//! Only the numbers live here, over the ms a press lasted, the pixels it drifted and the second the boot keeps to
//! itself, so the thresholds are testable off the console (`tests` below) and the shell has one place to ask what a
//! press was.

/// How long a press must last before it is the menu rather than a start, in milliseconds. Half a second is long
/// enough that no ordinary tap reaches it, and short enough that the menu answers while the finger is still down.
pub const LONG_MS: u32 = 500;

/// How far the finger may travel and still count as the same press, in pixels. A cell is [`layout::TAP`](crate::layout::TAP)
/// at the smallest and a game card far wider, so 8 px is a fraction of the card: a slide to the next cell, or a
/// scroll that happened to start on this one, is not a hold and not a tap.
pub const DRIFT_PX: i32 = 8;

/// How long the shell withholds its starting hands after it comes up, in milliseconds. Boot #336: the owner had left
/// the game, A was still down as Fortuna answered, and HeartGold launched itself 0.7 s into the boot. One second is
/// the time the console needs to be *seen* on screen — a player who means to start something from the very first
/// frame is a hand already on the button, which is the other rule below.
pub const BOOT_LOCK_MS: u32 = 1_000;

/// What a press was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    /// Short and still: the player wants this game open.
    Tap,
    /// Held, and still: the player wants this cell's menu.
    Hold,
    /// Further than [`DRIFT_PX`] from where it landed: a scroll or a miss, and neither action.
    Drag,
}

/// How long a press that began at `down` has lasted at `now`. The millisecond counter is the console's own and can
/// be restarted; a difference that is not a length is no length, so the reading falls back to the short one and an
/// unmeasurable press is a tap - the intent a held press would only have delayed.
pub fn held_ms(down: u32, now: u32) -> u32 {
    now.saturating_sub(down)
}

/// The press `held` ms long, drifted `dx`/`dy` from where it landed.
pub fn gesture(held: u32, dx: i32, dy: i32) -> Gesture {
    if drifted(dx, dy) {
        Gesture::Drag
    } else if held >= LONG_MS {
        Gesture::Hold
    } else {
        Gesture::Tap
    }
}

/// Whether the menu can open already, while the finger is still down: the same reading as [`gesture`], asked at the
/// moment it turns from a tap into a hold, so the dialog is up before the player lifts.
pub fn hold_due(held: u32, dx: i32, dy: i32) -> bool {
    gesture(held, dx, dy) == Gesture::Hold
}

/// The press that no poll of the shell's saw: it went down and came up between two samples of the hardware, so the
/// shell has the two stamps and no reading of the finger in between. That is a press with no drift at all, and with
/// only the clock to decide it — held past [`LONG_MS`] the menu, and anything the stamps cannot say (a press with
/// one edge missing, or a counter that went backwards: [`held_ms`]'s case) the tap nobody delayed. The tuple the
/// shell keeps for it, so [`gesture`] answers it like a press it did see.
pub fn unseen_press(down: u32, up: u32) -> (u32, i32, i32) {
    if down == 0 || up == 0 {
        return (0, 0, 0);
    }
    (held_ms(down, up), 0, 0)
}

/// Whether a press `since` ms after the shell became interactive may start a game, delete one or restart the
/// console, `latched` being a control that was already down at that moment and has not been seen released since.
///
/// Two independent blocks, the second of them forever until the hand lets go. A control that was down when the shell
/// came up is not a request at all — nobody pressed it *for* the shell — so it is ignored until its release; the
/// clock alone does not free it. `BOOT_LOCK_MS` then holds the first second for everything else: the boot is still
/// answering, and a press that early is the thumb that was resting on A, not a player who has seen a screen.
pub fn starts_allowed(since: u32, latched: bool) -> bool {
    !latched && since >= BOOT_LOCK_MS
}

/// What the shell's own readings of the panel have made of the finger, for [`hand_over`]: the millisecond a reading
/// found it down (`open`), the millisecond the next one found it gone (`close`), and whether the reading being taken
/// right now has it on the glass (`down`). A press still under way has `down` and no `close` yet; a shell that has
/// never read a finger has neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    pub open: u32,
    pub close: u32,
    pub down: bool,
}

impl Seen {
    /// Nothing of the panel has been read yet: the first poll of a boot.
    pub const NONE: Seen = Seen {
        open: 0,
        close: 0,
        down: false,
    };
}

/// Whether the frame sampler's pair of panel edges is a press the shell has not seen, and is therefore the
/// sampler's to hand over (`docs/ds-launch.md` §23).
///
/// Both sides hold a window over the same finger and neither window is the finger: `land`/`leave` are the frames at
/// or after the two edges, `seen`'s pair the polls at or after them, so each is wider than the press and no
/// narrower than the moment between its edges. Two windows that touch are therefore one press, and the shell has
/// the whole of it already — the pixel it landed on, the drift, both edges — so handing the pair over as well is a
/// second tap at the same point, on whatever screen the first one opened. A pair that misses the shell's window
/// entirely is the press no poll of the shell's saw, which is what the sampler is for.
///
/// The v1.77 first cut asked a single reading instead - "was the finger down at my *last* reading" - and a press
/// spans more polls than that, so every ordinary tap came back a second time one pass after the first.
pub fn hand_over(land: u32, leave: u32, seen: Seen) -> bool {
    land != 0 && leave != 0 && !seen.down && !same_press(land, leave, seen)
}

/// Whether the sampler's window and the shell's readings cover one press. A press still under way (`down`) never
/// gets here: [`hand_over`] has already kept it.
fn same_press(land: u32, leave: u32, seen: Seen) -> bool {
    seen.open != 0 && before(seen.open, leave) && after(seen.close, land)
}

/// The button bits one frame of the sampler's hands over, and the claims that frame settles. `up` are the button
/// bits (the panel's own bit excluded by the caller) that came up at this frame, `claim` the bits a reading of the
/// shell's has found pressed since. A claimed bit is a press the shell has its own edges for, so the frame keeps it
/// out of the pile - and lets go of the claim, which was only ever for this press.
pub fn blind_frame(up: u32, claim: u32) -> (u32, u32) {
    (up & !claim, claim & !up)
}

/// The button claims after one reading of the shell's: `down` are the bits this reading found pressed, `up` the bits
/// it found gone and `held` the bits the sampler's own last frame still had pressed. A claim survives until the
/// frame sampler has settled the press it was made for; a bit the frames never saw down has no press left for them
/// to hand over, so the shell's two edges close it here.
pub fn blind_claim(claim: u32, down: u32, up: u32, held: u32) -> u32 {
    (claim | down) & !(up & !held)
}

/// Whether `a` is at or after `b` on a millisecond counter that wraps.
fn after(a: u32, b: u32) -> bool {
    a.wrapping_sub(b) as i32 >= 0
}

/// Whether `a` is at or before `b` on a millisecond counter that wraps.
fn before(a: u32, b: u32) -> bool {
    a.wrapping_sub(b) as i32 <= 0
}

fn drifted(dx: i32, dy: i32) -> bool {
    dx.abs() > DRIFT_PX || dy.abs() > DRIFT_PX
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_of_the_threshold_is_a_hold() {
        assert_eq!(gesture(LONG_MS - 1, 0, 0), Gesture::Tap);
        assert_eq!(gesture(LONG_MS, 0, 0), Gesture::Hold);
        assert_eq!(gesture(LONG_MS + 1, 0, 0), Gesture::Hold);
        assert_eq!(gesture(4_000, 0, 0), Gesture::Hold);
    }

    #[test]
    fn a_slide_is_neither_a_tap_nor_a_hold() {
        assert_eq!(gesture(LONG_MS - 1, DRIFT_PX, 0), Gesture::Tap);
        assert_eq!(gesture(LONG_MS - 1, 0, DRIFT_PX), Gesture::Tap);
        assert_eq!(gesture(0, DRIFT_PX + 1, 0), Gesture::Drag);
        assert_eq!(gesture(0, 0, DRIFT_PX + 1), Gesture::Drag);
        assert_eq!(gesture(0, -(DRIFT_PX + 1), 0), Gesture::Drag);
        // movement outranks the clock: a long drag is a scroll, not a request for the menu
        assert_eq!(gesture(LONG_MS + 900, 0, 40), Gesture::Drag);
    }

    #[test]
    fn the_drift_is_measured_from_where_the_finger_landed() {
        // a still press never drifts, however the two coordinates are shared out
        for (dx, dy) in [(0, 0), (3, 4), (-8, -8), (8, -8)] {
            assert_eq!(
                gesture(LONG_MS, dx, dy),
                Gesture::Hold,
                "{dx},{dy} is still the same cell"
            );
        }
    }

    #[test]
    fn the_menu_fires_at_the_hold_and_not_before() {
        assert!(!hold_due(LONG_MS - 1, 0, 0));
        assert!(hold_due(LONG_MS, 0, 0));
        assert!(!hold_due(LONG_MS + 500, 0, DRIFT_PX + 1));
        assert_eq!(hold_due(700, 0, 0), gesture(700, 0, 0) == Gesture::Hold);
    }

    #[test]
    fn a_counter_that_went_backwards_is_a_tap() {
        assert_eq!(held_ms(1_000, 1_500), 500);
        assert_eq!(held_ms(1_500, 1_000), 0);
        assert_eq!(held_ms(u32::MAX, 0), 0);
        assert_eq!(gesture(held_ms(1_500, 1_000), 0, 0), Gesture::Tap);
    }

    #[test]
    fn the_boot_holds_its_starting_hands_for_a_second() {
        assert!(!starts_allowed(0, false));
        assert!(!starts_allowed(747, false), "boot #336 started a game here");
        assert!(!starts_allowed(BOOT_LOCK_MS - 1, false));
        assert!(starts_allowed(BOOT_LOCK_MS, false));
        assert!(starts_allowed(BOOT_LOCK_MS + 1, false));
    }

    #[test]
    fn a_control_held_from_the_boot_never_starts_until_it_is_let_go() {
        // the clock does not free a press that was already down: only its release does
        for since in [0, BOOT_LOCK_MS - 1, BOOT_LOCK_MS, 60_000] {
            assert!(!starts_allowed(since, true), "{since} ms with A still down");
        }
        assert!(starts_allowed(BOOT_LOCK_MS, false));
    }

    #[test]
    fn a_press_between_two_samples_is_the_tap_it_could_not_time() {
        // HG-C018: the finger landed and left inside one busy pass, and the frame sampler only knows the edges.
        // A frame is 16 ms, and the first lost tap measured was 17 ms of nothing but card work.
        for (down, up) in [(3_759, 3_775), (3_759, 3_759), (3_759, 3_760)] {
            let (held, dx, dy) = unseen_press(down, up);
            assert_eq!(gesture(held, dx, dy), Gesture::Tap, "{down}..{up} is a tap");
        }
        // A press the stamps put past the threshold is the menu, unseen or not.
        assert_eq!(unseen_press(3_600, 4_250), (650, 0, 0));
        assert_eq!(gesture(unseen_press(3_600, 4_250).0, 0, 0), Gesture::Hold);
        assert!(hold_due(unseen_press(3_600, 4_250).0, 0, 0));
    }

    #[test]
    fn a_press_with_nothing_to_time_is_a_tap_and_never_a_drag() {
        // an edge the sampler missed, or a counter that went backwards, is no length
        for (down, up) in [(0, 0), (3_600, 0), (0, 3_600), (4_250, 3_600)] {
            let (held, dx, dy) = unseen_press(down, up);
            assert_eq!(held, 0, "{down}..{up} cannot be timed");
            assert_eq!(gesture(held, dx, dy), Gesture::Tap);
            assert!(!drifted(dx, dy), "a press nobody sampled cannot travel");
        }
    }

    /// One press of the panel in the milliseconds the shell counts: down at the first, gone at the second.
    #[derive(Clone, Copy)]
    struct Tap {
        down: u32,
        up: u32,
    }

    /// §23's protocol on the host: the frame sampler is called at `frames` and the shell polls at `polls`, and a
    /// reading taken at millisecond `t` says what the finger was doing then. Both keep their side of the record the
    /// way `Input::poll` and `fortuna_input_sample` do, and the answer is how many presses the loop announced and
    /// how many of those came from the sampler's pair. A frame and a poll in the same millisecond run frame first,
    /// as they do on the console: the main cothread wakes on the vertical blank and the shell polls after it.
    fn announced(taps: &[Tap], polls: &[u32], frames: &[u32]) -> (usize, usize) {
        let on = |t: u32| taps.iter().any(|p| p.down <= t && t < p.up);
        let (mut ours, mut land, mut leave, mut prev) = (Seen::NONE, 0u32, 0u32, false);
        let (mut own, mut over) = (0, 0);
        let mut when: Vec<(u32, u8)> = polls
            .iter()
            .map(|t| (*t, 1u8))
            .chain(frames.iter().map(|t| (*t, 0u8)))
            .collect();
        when.sort_by_key(|(t, which)| (*t, *which));
        for (t, which) in when {
            let raw = on(t);
            if which == 0 {
                if raw && !prev {
                    land = t;
                    leave = 0;
                } else if !raw && prev {
                    leave = t;
                }
                prev = raw;
                continue;
            }
            if raw {
                if !ours.down {
                    own += 1;
                    ours = Seen {
                        open: t,
                        close: 0,
                        down: true,
                    };
                }
            } else if ours.down {
                ours = Seen {
                    open: ours.open,
                    close: t,
                    down: false,
                };
            }
            if land != 0 && leave != 0 {
                let pair = hand_over(land, leave, ours);
                land = 0;
                leave = 0;
                over += pair as usize;
            }
        }
        (own + over, over)
    }

    /// Frames every 16 ms up to `to`, the console's own beat.
    fn every(to: u32) -> Vec<u32> {
        (0..=to / 16).map(|k| k * 16).collect()
    }

    #[test]
    fn a_press_seen_down_at_one_poll_and_up_at_the_next_is_not_handed_over() {
        // (a) the tap of §23.1's trace at 4 000 ms of the files-find run: the finger was down at one reading and
        // gone at the next, so the shell has both edges and the pixel, and the sampler's pair is the same press.
        let taps = [Tap {
            down: 4_000,
            up: 4_090,
        }];
        assert_eq!(announced(&taps, &[4_043, 4_170], &every(4_200)), (1, 0));
        // The trace of §23.1: the shell reads the finger down at 4 043 and gone at 4 111, and the frame that
        // completes the pair only comes at 4 176, between the shell's two next readings. The first cut handed that
        // pair over at 4 179, 136 ms and two passes after the tap it was the same press as.
        assert_eq!(
            announced(&taps, &[4_043, 4_111, 4_179], &[3_975, 4_040, 4_176]),
            (1, 0),
            "one press, said once"
        );
        assert!(
            !hand_over(
                4_040,
                4_176,
                Seen {
                    open: 4_043,
                    close: 4_111,
                    down: false
                }
            ),
            "the pair is the press the shell read at 4 043 and closed at 4 111"
        );
    }

    #[test]
    fn a_press_between_two_polls_is_handed_over_once() {
        // (b) the tap the busy pass used to eat: down and gone with no reading of ours in between.
        let taps = [Tap { down: 100, up: 115 }];
        assert_eq!(announced(&taps, &[90, 170], &every(200)), (1, 1));
        // Once: the drain spends the pair, so the poll after it has nothing left to answer.
        assert_eq!(announced(&taps, &[90, 170, 186, 202], &every(210)), (1, 1));
        assert!(hand_over(
            112,
            128,
            Seen {
                open: 0,
                close: 0,
                down: false
            }
        ));
    }

    #[test]
    fn the_second_of_two_quick_taps_is_handed_over_once() {
        // (c) two taps 100 ms apart: the shell read the first one and not the second, which is the sampler's.
        let taps = [Tap { down: 100, up: 140 }, Tap { down: 200, up: 215 }];
        assert_eq!(announced(&taps, &[110, 180, 260], &every(300)), (2, 1));
        assert_eq!(
            announced(&taps, &[110, 180, 260, 340, 420], &every(440)),
            (2, 1),
            "and once: the pass after the hand-over has nothing left to answer"
        );
        // The second tap's pair is not the first tap's press: the shell's window closed before it opened.
        assert!(
            hand_over(
                208,
                224,
                Seen {
                    open: 110,
                    close: 180,
                    down: false
                }
            ),
            "a pair that starts after the shell's window closed is a press of the sampler's"
        );
        // ...and while the second tap is under way no pair is handed over at all, not even the stale one.
        assert!(
            !hand_over(
                208,
                224,
                Seen {
                    open: 210,
                    close: 0,
                    down: true
                }
            ),
            "the finger is on the glass at this reading"
        );
    }

    #[test]
    fn a_press_still_down_at_the_poll_is_not_handed_over() {
        // (d) a hold: the shell is inside it, and a pair that went stale under the finger is not an answer.
        for seen in [
            Seen {
                open: 110,
                close: 0,
                down: true,
            },
            Seen {
                open: 4_043,
                close: 0,
                down: true,
            },
        ] {
            assert!(!hand_over(112, 128, seen), "{seen:?} is still held");
        }
        // The pair waits out the hold and is spent while the finger is up again, with the hold's window still
        // covering it: one press, said once.
        let taps = [Tap { down: 100, up: 115 }, Tap { down: 130, up: 500 }];
        assert_eq!(announced(&taps, &[110, 200, 520], &every(560)), (1, 0));
    }

    #[test]
    fn several_polls_in_one_pass_count_a_press_once() {
        // (e) `ahead_tick` reads the controls between the pieces of its copy, so one pass takes many readings:
        // whichever of them sees the finger owns the press, and the pair is spent by the first of them that can.
        let taps = [Tap { down: 100, up: 115 }];
        assert_eq!(
            announced(&taps, &[90, 100, 108, 116, 124, 200], &every(210)),
            (1, 0)
        );
        // The same pass with a tap no reading of ours fell inside: the reproducer, handed over once.
        let taps = [Tap { down: 104, up: 120 }];
        assert_eq!(announced(&taps, &[90, 100, 124, 200], &every(210)), (1, 1));
        // A frame starved for the whole of the pass leaves the pair empty and the shell's own edges the answer.
        let taps = [Tap { down: 100, up: 115 }];
        assert_eq!(announced(&taps, &[110, 200], &[96, 208]), (1, 0));
    }

    #[test]
    fn the_frames_never_hand_over_a_button_the_shell_claimed() {
        const A: u32 = 1 << 1;
        // A bit the shell read down is its own press: the frame that sees it come up keeps it out of the pile and
        // lets go of the claim with it.
        assert_eq!(blind_frame(A, A), (0, 0));
        // A bit that came up with no claim on it went down and up between two readings of the shell's.
        assert_eq!(blind_frame(A, 0), (A, 0));
        // A frame that saw nothing come up settles nothing.
        assert_eq!(blind_frame(0, A), (0, A));
    }

    #[test]
    fn a_button_claim_survives_until_the_frames_settle_it() {
        const A: u32 = 1 << 1;
        // The shell read A down at one poll and A gone at the next, while the sampler's own last frame still holds
        // it down: that frame has not had its turn yet, so the claim has to outlive this reading.
        assert_eq!(blind_claim(A, 0, A, A), A);
        // The frames never saw A down, so there is no press of theirs left to hand over and the claim is spent.
        assert_eq!(blind_claim(A, 0, A, 0), 0);
        // A button found pressed is claimed from this reading on, including the reading that arms the latch.
        assert_eq!(blind_claim(0, A, 0, 0), A);
        assert_eq!(blind_claim(A, A, 0, A), A);
        // Down and gone in one reading: the claim never starts.
        assert_eq!(blind_claim(0, A, A, 0), 0);
    }

    #[test]
    fn the_boot_lock_still_holds_a_control_that_was_down_at_the_first_poll() {
        // §20 through the sampler: the first reading claims what it found pressed, so the frames settle its
        // release without handing it over as a press of the shell's.
        const A: u32 = 1 << 1;
        let claim = A;
        let (over, claim) = blind_frame(A, claim);
        assert_eq!((over, claim), (0, 0));
        assert_eq!(
            blind_frame(A, 0),
            (A, 0),
            "a button pressed after the boot is a press"
        );
    }

    #[test]
    fn windows_that_touch_are_one_press_and_windows_that_do_not_are_two() {
        // the geometry behind `hand_over`, at the sizes the console runs at: a frame is 16 ms, a pass 135 ms
        let held = |open, close| Seen {
            open,
            close,
            down: false,
        };
        assert!(
            same_press(112, 128, held(110, 180)),
            "the shell's polls bracket the pair"
        );
        assert!(
            same_press(112, 128, held(112, 112)),
            "a poll in the same ms as the land"
        );
        assert!(
            !same_press(112, 128, held(0, 0)),
            "a shell that never read a finger"
        );
        assert!(!same_press(208, 224, held(100, 180)), "an older press");
        assert!(!same_press(112, 128, held(140, 180)), "a later press");
        // the counter wraps at 49.7 days and a press does not become somebody else's for it
        let (w_open, w_land) = (u32::MAX - 40, u32::MAX - 20);
        assert!(same_press(w_land, 12, held(w_open, 30)));
        assert!(!same_press(20, 36, held(w_open, w_land)));
    }
}
