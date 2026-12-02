// SPDX-License-Identifier: MPL-2.0

//! Usable RAM minus the ranges the firmware's boot services had (patch 1373, `lucina.fwranges=keep`). The kernel
//! (`ostd/src/arch/arm/boot/firmware.rs`) holds no copy of the rules: it reads the property with [`pairs`] and
//! [`Pair::pages`], and keeps each range out by making it a `Reserved` memory region.
//!
//! A range is `(start, end)` with `end` exclusive. The list a bank is measured against may come in any order, and its
//! ranges may overlap or be empty: the loader merges only the *touching* descriptors of one memory map, and this crate
//! makes no assumption beyond that. Calling [`next_usable`] again from the end of each piece it returns gives the
//! pieces of `[from, end)` no range covers, in ascending order and disjoint - together exactly the addresses no range
//! covers, because each piece starts at the lowest uncovered address and stops at the next covered one ([`pieces`] does
//! exactly that walk).
//!
//! [`next_usable`] and [`pieces`] are what the kernel would call to cut a bank into pieces; it does not, because a
//! `Reserved` region inside a bank reaches the frame allocator the same way - `into_non_overlapping` gives an address
//! the most restrictive type covering it. That claim, which is why 1373 is 150 lines instead of a rework of the memory
//! map, is exactly the statement the two functions are here to be proved against: what the walk leaves of a bank is
//! what the `Reserved` push leaves of it.
//!
//! [`keep_out`] holds the whole of the decision the kernel makes: which range is kept out (only one that holds an
//! address of a bank), and what the kept ranges really take of the banks, which it measures with the same walk - so
//! the console line names the RAM the cut would have left unusable, and the boot test reads the figure back from the
//! guest's own `MemTotal`.

use crate::rules;

/// The most `(base, size)` pairs a `/chosen/lucina,firmware-ranges` holds: LucinaUEFI's `MAX_FIRMWARE_RANGES`
/// (`kernel/lucina-boot/src/uefi.rs`), which is also the loader's cap on what it writes.
pub const MAX_PAIRS: usize = rules::MAX_PAIRS;

/// One `(base, size)` pair of the property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pair {
    pub base: u64,
    pub size: u64,
}

impl Pair {
    /// `start..end` widened outward to whole pages of `page` bytes (a power of two), so that the pieces left between the
    /// ranges stay page-aligned and a partial page at an edge is kept out too. `None` for an empty pair or one that does
    /// not end inside the address space.
    pub fn pages(self, page: u64) -> Option<(u64, u64)> {
        rules::pair_pages(self.base, self.size, page)
    }
}

/// How many 16-byte pairs a property of `len` bytes holds: `None` when the length is not a multiple of 16 or holds more
/// than [`MAX_PAIRS`] pairs, both of which the kernel takes as malformed and keeps nothing out for. A length of 0 is a
/// list of none, which a later loader always writes when its map held no boot services.
pub fn pair_count(len: usize) -> Option<usize> {
    rules::pair_count(len)
}

/// The pairs of a `/chosen/lucina,firmware-ranges` value, as the loader writes them: pairs of 64-bit big-endian
/// `(base, size)` and nothing else. `None` when the value is malformed ([`pair_count`]).
pub fn pairs(value: &[u8]) -> Option<impl Iterator<Item = Pair> + '_> {
    pair_count(value.len())?;
    Some(value.as_chunks::<16>().0.iter().map(|pair| Pair {
        base: u64::from_be_bytes(pair[..8].try_into().unwrap()),
        size: u64::from_be_bytes(pair[8..].try_into().unwrap()),
    }))
}

/// The index of a range that covers `x`.
#[cfg(test)]
fn range_at(fw: &[(u64, u64)], x: u64) -> Option<usize> {
    rules::range_at(fw, x)
}

/// The lowest start of a non-empty range above `x` and below `end`, or `end` when no range starts there.
#[cfg(test)]
fn next_start(fw: &[(u64, u64)], x: u64, end: u64) -> u64 {
    rules::next_start(fw, x, end)
}

/// The first piece of `[from, end)` that no range in `fw` covers: from the lowest uncovered address up to the next
/// covered one, or `end`. `None` when the ranges cover all of `[from, end)`, and when `from` is not below `end`.
///
/// It walks up from `from`, jumping to the end of whatever range covers the address it stands on. Every address below
/// the piece it returns was covered on the way, and no range reaches into the piece: a range that covers an address of
/// it starts above `from` - it does not cover `x`, where the walk stopped - and [`next_start`] is the lowest such
/// start. The walk makes progress (the end of a covering range is above `x`) and stops at `end` at the latest.
pub fn next_usable(fw: &[(u64, u64)], from: u64, end: u64) -> Option<(u64, u64)> {
    rules::next_usable(fw, from, end)
}

/// The pieces of `[start, end)` that no range in `fw` covers, in ascending order: [`next_usable`] called again from the
/// end of each piece it gives.
pub fn pieces(fw: &[(u64, u64)], start: u64, end: u64) -> impl Iterator<Item = (u64, u64)> + '_ {
    let mut from = start;
    core::iter::from_fn(move || {
        let piece = next_usable(fw, from, end)?;
        from = piece.1;
        Some(piece)
    })
}

/// The addresses of `[start, end)` that at least one range in `fw` covers: the bank, minus what [`pieces`] leaves of
/// it. An empty or inverted bank covers nothing, and a range that hangs over either end counts only for what lies
/// between them.
fn covered(fw: &[(u64, u64)], start: u64, end: u64) -> u64 {
    rules::covered(fw, start, end)
}

/// What keeping a list out came to: the numbers of the kernel's console line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cost {
    /// Ranges handed to `push`, so made `Reserved` over the banks.
    pub kept: usize,
    /// Pairs kept nothing out for: [`Pair::pages`] named no range for them, or the list held more pairs than
    /// [`MAX_PAIRS`] and there was no room to hold the range.
    pub refused: usize,
    /// Ranges that hold no address of any bank, so keeping them out would take nothing the allocator had.
    pub skipped: usize,
    /// The bytes the property claims: every pair the walk accepted at its own `size`, so two pairs that overlap
    /// claim their bytes twice and the pages a pair widens to are not counted. Nothing of a refused pair is counted.
    pub listed: u64,
    /// The bytes really taken from the banks: an address two kept ranges share counts once, and a range hanging over
    /// the end of a bank counts only for what lies inside it.
    pub removed: u64,
}

/// Keeps the ranges of `pairs` out of the frame allocator, and says what that came to ([`Cost`]).
///
/// `banks` are the ranges of usable RAM as the kernel names them (`(start, end)` of each `reg` of every `memory`
/// node). A range that holds at least one address of a bank goes to `push` in the order the list has it, which the
/// kernel makes a `Reserved` region; one that holds no address of any bank is not pushed and counts as `skipped`. It
/// would keep out nothing the allocator had, and above the last bank it would raise the top of the memory map.
///
/// `removed` measures the kept ranges against the banks with the walk of [`pieces`], which is what the kernel would
/// call to cut a bank: an address two ranges cover counts once, a range over the end of a bank counts only inside it,
/// and a skipped or refused pair counts for nothing. That this figure is what the `Reserved` push really leaves
/// unusable is the equivalence of the module document, and `scripts/qemu-fwranges.sh` reads it back from the guest's
/// `MemTotal`.
///
/// Two banks that overlap each other count a shared address once for each of them. `parse_memory_regions` pushes each
/// `reg` as a `Usable` region of its own and `into_non_overlapping` merges them afterwards; a loader's `/memory` list
/// does not overlap.
///
/// The walk holds at most [`MAX_PAIRS`] widened ranges and one flag apiece on the stack (8.5 KiB), which is the most
/// the list can hold anyway: [`pairs`] refuses a longer property. A pair arriving beyond that room is refused.
pub fn keep_out<B, P>(pairs: impl Iterator<Item = Pair>, banks: B, page: u64, mut push: P) -> Cost
where
    B: IntoIterator<Item = (u64, u64)>,
    P: FnMut(u64, u64),
{
    let mut widened = [(0u64, 0u64); MAX_PAIRS];
    let mut inside = [false; MAX_PAIRS];
    let (mut held, mut refused) = (0usize, 0usize);
    let mut listed = 0u64;
    for pair in pairs {
        // An empty pair keeps out nothing to speak of, and a pair that does not end inside the address space is not a
        // half-open range this walk can name. The loader writes neither, so either is a device tree that lies about
        // its firmware, and the kernel says it on the console rather than guessing at it. A pair with no room left
        // is refused the same way (`rules::admit`).
        let Some(range) = rules::admit(held, pair.base, pair.size, page) else {
            refused += 1;
            continue;
        };
        listed = rules::add_sat(listed, pair.size);
        widened[held] = range;
        held += 1;
    }
    let mut removed = 0u64;
    for (start, end) in banks {
        inside = rules::mark_banks(&widened[..held], inside, start, end);
        removed = rules::add_sat(removed, covered(&widened[..held], start, end));
    }
    let kept = rules::kept_count(&inside[..held]);
    let skipped = rules::skipped(held, kept);
    for k in 0..held {
        if inside[k] {
            push(widened[k].0, widened[k].1);
        }
    }
    Cost {
        kept,
        refused,
        skipped,
        listed,
        removed,
    }
}

/// `bytes` in MiB and its first decimal, counted down: `(whole, tenths)`, so 1 MiB and 1 byte together are `1.0` and
/// 2 MiB minus 1 byte are `1.9`. The kernel prints the pair of the console line with it.
pub fn mib(bytes: u64) -> (u64, u8) {
    const MIB: u64 = 1 << 20;
    (bytes / MIB, (bytes % MIB * 10 / MIB) as u8)
}

#[cfg(test)]
mod test {
    use super::{
        MAX_PAIRS, Pair, covered, keep_out, mib, next_start, next_usable, pair_count, pairs,
        pieces, range_at,
    };

    const PAGE: u64 = 4096;

    /// The property's bytes for a list of pairs: `(base, size)`, 64-bit big-endian each, 16 bytes apiece.
    fn bytes<const N: usize>(list: &[(u64, u64)]) -> [u8; N] {
        let mut out = [0u8; N];
        for (i, &(base, size)) in list.iter().enumerate() {
            out[i * 16..i * 16 + 8].copy_from_slice(&base.to_be_bytes());
            out[i * 16 + 8..i * 16 + 16].copy_from_slice(&size.to_be_bytes());
        }
        out
    }

    /// Asserts that `got` holds exactly `want`, in that order.
    fn is<const N: usize>(got: impl Iterator<Item = (u64, u64)>, want: [(u64, u64); N]) {
        let mut n = 0;
        for piece in got {
            assert_eq!(Some(piece), want.get(n).copied(), "piece {n}");
            n += 1;
        }
        assert_eq!(n, want.len(), "the pieces stop at {n}, not {}", want.len());
    }

    /// Asserts that `got` decodes to exactly `want`, in that order.
    fn decodes<const N: usize>(got: impl Iterator<Item = Pair>, want: [Pair; N]) {
        let mut n = 0;
        for pair in got {
            assert_eq!(Some(pair), want.get(n).copied(), "pair {n}");
            n += 1;
        }
        assert_eq!(n, want.len(), "the pairs stop at {n}, not {}", want.len());
    }

    #[test]
    fn pair_count_whole_pairs_only() {
        assert_eq!(pair_count(0), Some(0));
        assert_eq!(pair_count(16), Some(1));
        // Not whole pairs, or a pair cut in half: malformed.
        assert_eq!(pair_count(15), None);
        assert_eq!(pair_count(17), None);
        assert_eq!(pair_count(31), None);
    }

    #[test]
    fn pair_count_at_and_over_the_loaders_cap() {
        assert_eq!(pair_count(MAX_PAIRS * 16), Some(MAX_PAIRS));
        assert_eq!(pair_count(MAX_PAIRS * 16 + 16), None);
    }

    #[test]
    fn pairs_are_big_endian_in_order() {
        let value = bytes::<32>(&[(0x4000_0000, 0x1000), (0x8000_0000_0000, 16)]);
        decodes(
            pairs(&value).unwrap(),
            [
                Pair {
                    base: 0x4000_0000,
                    size: 0x1000,
                },
                Pair {
                    base: 0x8000_0000_0000,
                    size: 16,
                },
            ],
        );
        // Big-endian, 8 bytes apiece: the first base 0x4000_0000 is four zero bytes, then 0x40. A little-endian read
        // of the same bytes would name 0x400_0000_0000_0000, a range no bank holds.
        assert_eq!(value[..8], [0, 0, 0, 0, 0x40, 0, 0, 0]);
        assert_eq!(value[8..16], [0, 0, 0, 0, 0, 0, 0x10, 0]);
    }

    #[test]
    fn pairs_of_a_malformed_value_are_none() {
        let value = bytes::<16>(&[(0x4000_0000, 0x1000)]);
        assert!(pairs(&value).is_some());
        // A pair cut at either end: the length is no longer a whole number of pairs.
        assert!(pairs(&value[..15]).is_none());
        assert!(pairs(&bytes::<17>(&[(0x4000_0000, 0x1000)])).is_none());
        // One pair more than the loader's cap, which it drops rather than write.
        assert!(pairs(&bytes::<{ (MAX_PAIRS + 1) * 16 }>(&[(0, 0); MAX_PAIRS + 1])).is_none());
    }

    #[test]
    fn an_empty_value_is_a_list_of_none() {
        assert_eq!(pairs(&bytes::<0>(&[])).unwrap().count(), 0);
    }

    #[test]
    fn pages_widen_outward() {
        // A partial page at each edge is included: the pieces left between two ranges have to stay page-aligned.
        assert_eq!(
            Pair {
                base: 0x4000_1000,
                size: 0x10
            }
            .pages(PAGE),
            Some((0x4000_1000, 0x4000_2000))
        );
        assert_eq!(
            Pair {
                base: 0x4000_0ff0,
                size: 0x20
            }
            .pages(PAGE),
            Some((0x4000_0000, 0x4000_2000))
        );
        assert_eq!(
            Pair {
                base: 0x4000_0000,
                size: PAGE
            }
            .pages(PAGE),
            Some((0x4000_0000, 0x4000_1000))
        );
    }

    #[test]
    fn pages_refuses_empty_and_overflowing_pairs() {
        assert_eq!(
            Pair {
                base: 0x4000_0000,
                size: 0
            }
            .pages(PAGE),
            None
        );
        assert_eq!(
            Pair {
                base: u64::MAX,
                size: 2
            }
            .pages(PAGE),
            None
        );
        // A pair that runs to or past the top of the address space has no end to name: it cannot be kept out as a
        // half-open range, so the kernel keeps nothing out for it and says so.
        assert_eq!(
            Pair {
                base: u64::MAX - PAGE + 1,
                size: PAGE
            }
            .pages(PAGE),
            None
        );
        assert_eq!(
            Pair {
                base: u64::MAX - PAGE + 1,
                size: PAGE + 1
            }
            .pages(PAGE),
            None
        );
        // A page size that is not a power of two says nothing about alignment.
        assert_eq!(
            Pair {
                base: 0x4000_0000,
                size: PAGE
            }
            .pages(3000),
            None
        );
    }

    #[test]
    fn next_usable_of_an_empty_list_is_the_whole_bank() {
        assert_eq!(
            next_usable(&[], 0x4000_0000, 0x5000_0000),
            Some((0x4000_0000, 0x5000_0000))
        );
    }

    #[test]
    fn next_usable_of_a_fully_covered_bank_is_none() {
        assert_eq!(
            next_usable(&[(0x4000_0000, 0x5000_0000)], 0x4000_0000, 0x5000_0000),
            None
        );
        // Covered by two ranges that meet inside the bank, and by one that hangs over both ends.
        assert_eq!(
            next_usable(
                &[(0x4000_0000, 0x4800_0000), (0x4800_0000, 0x5000_0000)],
                0x4000_0000,
                0x5000_0000
            ),
            None
        );
        assert_eq!(
            next_usable(&[(0, u64::MAX)], 0x4000_0000, 0x5000_0000),
            None
        );
    }

    #[test]
    fn next_usable_walks_out_of_every_covering_range() {
        // The first covering range ends early; the walk has to see the second before it calls an address free.
        assert_eq!(
            next_usable(
                &[(0x4000_0000, 0x4100_0000), (0x4000_0000, 0x5000_0000)],
                0x4000_0000,
                0x5000_0000
            ),
            None
        );
        assert_eq!(
            next_usable(
                &[(0x4000_0000, 0x4100_0000), (0x4100_0000, 0x4200_0000)],
                0x4000_0000,
                0x5000_0000
            ),
            Some((0x4200_0000, 0x5000_0000))
        );
    }

    #[test]
    fn next_usable_stops_at_the_next_range_start() {
        assert_eq!(
            next_usable(&[(0x4400_0000, 0x4500_0000)], 0x4000_0000, 0x5000_0000),
            Some((0x4000_0000, 0x4400_0000))
        );
        // The lowest start above `x` of an unsorted list, and ones that do not count: empty, at `end`, at `x`.
        assert_eq!(
            next_start(
                &[(0x4800_0000, 0x4900_0000), (0x4400_0000, 0x4500_0000)],
                0x4000_0000,
                0x5000_0000
            ),
            0x4400_0000
        );
        assert_eq!(
            next_start(&[(0x4400_0000, 0x4400_0000)], 0x4000_0000, 0x5000_0000),
            0x5000_0000
        );
        assert_eq!(
            next_start(&[(0x5000_0000, 0x6000_0000)], 0x4000_0000, 0x5000_0000),
            0x5000_0000
        );
        assert_eq!(
            next_start(&[(0x4000_0000, 0x4100_0000)], 0x4000_0000, 0x5000_0000),
            0x5000_0000
        );
    }

    #[test]
    fn next_usable_of_an_empty_or_inverted_interval_is_none() {
        assert_eq!(next_usable(&[], 0x4000_0000, 0x4000_0000), None);
        assert_eq!(next_usable(&[], 0x5000_0000, 0x4000_0000), None);
    }

    #[test]
    fn range_at_finds_a_covering_range_only() {
        assert_eq!(
            range_at(&[(0x4000_0000, 0x5000_0000)], 0x4000_0000),
            Some(0)
        );
        assert_eq!(
            range_at(&[(0x4000_0000, 0x5000_0000)], 0x4fff_ffff),
            Some(0)
        );
        // `end` is exclusive, and an inverted range covers nothing.
        assert_eq!(range_at(&[(0x4000_0000, 0x5000_0000)], 0x5000_0000), None);
        assert_eq!(range_at(&[(0x5000_0000, 0x4000_0000)], 0x4500_0000), None);
    }

    #[test]
    fn pieces_of_a_bank_around_several_ranges() {
        let fw = [(0x4400_0000, 0x4500_0000), (0x4100_0000, 0x4200_0000)];
        is(
            pieces(&fw, 0x4000_0000, 0x5000_0000),
            [
                (0x4000_0000, 0x4100_0000),
                (0x4200_0000, 0x4400_0000),
                (0x4500_0000, 0x5000_0000),
            ],
        );
    }

    #[test]
    fn pieces_ignore_the_ranges_outside_the_bank() {
        let fw = [(0x1000_0000, 0x2000_0000), (0x9000_0000, 0xa000_0000)];
        is(
            pieces(&fw, 0x4000_0000, 0x5000_0000),
            [(0x4000_0000, 0x5000_0000)],
        );
    }

    #[test]
    fn pieces_of_overlapping_and_empty_ranges_are_disjoint() {
        // Overlap, an empty pair, a pair inside another, and a pair that hangs over the end of the bank.
        let fw = [
            (0x4200_0000, 0x4600_0000),
            (0x4400_0000, 0x4480_0000),
            (0x4100_0000, 0x4100_0000),
            (0x4800_0000, 0x6000_0000),
        ];
        // The empty pair at 0x4100_0000 covers nothing, so it does not end the first piece: that stops where the
        // first real range starts. The pair inside another reaches nothing beyond it, and the one over the end of the
        // bank leaves no piece after it.
        let want = [(0x4000_0000, 0x4200_0000), (0x4600_0000, 0x4800_0000)];
        is(pieces(&fw, 0x4000_0000, 0x5000_0000), want);
        // Sorted and disjoint: what the kernel hands to the frame allocator, one region per piece.
        let mut previous = 0u64;
        for (start, stop) in want {
            assert!(previous <= start, "not ascending");
            assert!(start < stop, "an empty piece makes a region of no use");
            previous = stop;
        }
    }

    #[test]
    fn pieces_of_a_wholly_covered_bank_are_none() {
        is(
            pieces(&[(0x4000_0000, 0x5000_0000)], 0x4000_0000, 0x5000_0000),
            [],
        );
    }

    #[test]
    fn a_512_pair_list_end_to_end() {
        // The longest list the loader writes, every other 4 KiB of a 4 MiB bank: every pair decodes and widens, and the
        // pieces left are the odd pages.
        let mut list = [(0u64, 0u64); MAX_PAIRS];
        let mut fw = [(0u64, 0u64); MAX_PAIRS];
        for i in 0..MAX_PAIRS {
            let base = 0x4000_0000 + (i as u64 * 2) * PAGE;
            list[i] = (base, PAGE);
            fw[i] = Pair { base, size: PAGE }.pages(PAGE).unwrap();
        }
        let value = bytes::<{ MAX_PAIRS * 16 }>(&list);
        is(
            pairs(&value).unwrap().filter_map(|pair| pair.pages(PAGE)),
            fw,
        );
        let (start, stop) = (0x4000_0000u64, 0x4040_0000u64);
        let mut pieces_left = 0;
        let mut usable = 0;
        for piece in pieces(&fw, start, stop) {
            // Each piece is one page, and it sits between two of the ranges.
            assert_eq!(piece.1 - piece.0, PAGE, "the piece at {:#x}", piece.0);
            assert_eq!(
                piece.0 % (2 * PAGE),
                PAGE,
                "the piece at {:#x} is an even page",
                piece.0
            );
            pieces_left += 1;
            usable += piece.1 - piece.0;
        }
        assert_eq!(pieces_left, MAX_PAIRS);
        assert_eq!(usable, (stop - start) / 2, "half the bank is kept out");
    }

    /// A pair of the property, by its `base` and `size`.
    const fn pair(base: u64, size: u64) -> Pair {
        Pair { base, size }
    }

    /// Asserts that `keep_out` of these pairs and banks hands `push` exactly `want`, in that order, and gives back
    /// what it counted.
    fn keeps(pairs: &[Pair], banks: &[(u64, u64)], want: &[(u64, u64)]) -> super::Cost {
        let mut got = [(0u64, 0u64); MAX_PAIRS];
        let mut n = 0;
        let cost = keep_out(
            pairs.iter().copied(),
            banks.iter().copied(),
            PAGE,
            |start, end| {
                got[n] = (start, end);
                n += 1;
            },
        );
        assert_eq!(
            n,
            want.len(),
            "the kernel pushed {n} ranges, not {}",
            want.len()
        );
        for k in 0..want.len() {
            assert_eq!(got[k], want[k], "pushed range {k}");
        }
        assert_eq!(
            cost.kept,
            want.len(),
            "the cost of the {} pushes",
            want.len()
        );
        cost
    }

    #[test]
    fn covered_is_the_bank_minus_the_pieces() {
        let fw = [(0x4400_0000, 0x4500_0000), (0x4100_0000, 0x4200_0000)];
        let (start, stop) = (0x4000_0000u64, 0x5000_0000u64);
        let left: u64 = pieces(&fw, start, stop)
            .map(|piece| piece.1 - piece.0)
            .sum();
        assert_eq!(covered(&fw, start, stop), (stop - start) - left);
        // A range that hangs over both ends counts only for what lies inside the bank.
        assert_eq!(covered(&[(0, u64::MAX)], start, stop), stop - start);
        // An inverted or empty bank holds nothing to cover.
        assert_eq!(covered(&fw, stop, start), 0);
        assert_eq!(covered(&fw, start, start), 0);
    }

    #[test]
    fn keep_out_of_no_pairs_and_of_no_banks_keeps_nothing() {
        assert_eq!(
            keeps(&[], &[(0x4000_0000, 0x5000_0000)], &[]),
            super::Cost {
                kept: 0,
                refused: 0,
                skipped: 0,
                listed: 0,
                removed: 0,
            }
        );
        // A range with no bank to lie in is skipped, not pushed: it would keep out nothing.
        let one = [pair(0x4000_0000, 0x1000)];
        assert_eq!(
            keeps(&one, &[], &[]).skipped,
            1,
            "a list of no banks skips its range"
        );
    }

    #[test]
    fn keep_out_skips_a_range_outside_every_bank() {
        let bank = (0x4000_0000u64, 0x5000_0000u64);
        let list = [
            pair(0x1000_0000, 0x1000_0000), // below every bank
            pair(0x4100_0000, 0x80_0000),   // inside it
            pair(0x9000_0000, 0x1000_0000), // above the last one
        ];
        // Only the range inside the bank reaches the allocator, and in the order the list has it.
        let cost = keeps(&list, &[bank], &[(0x4100_0000, 0x4180_0000)]);
        assert_eq!((cost.kept, cost.skipped, cost.refused), (1, 2, 0));
        assert_eq!(cost.removed, 0x80_0000, "the 8 MiB inside the bank");
        assert_eq!(
            cost.listed,
            0x1000_0000 + 0x80_0000 + 0x1000_0000,
            "the list claims all three, the skipped ones included"
        );
    }

    #[test]
    fn keep_out_skips_a_range_that_only_touches_a_bank() {
        let bank = (0x4000_0000u64, 0x5000_0000u64);
        // A range ending at the bank's first address, and one starting at its last: `end` is exclusive, so neither
        // holds an address of the bank and neither is kept out.
        let cost = keeps(
            &[pair(0x3fff_f000, 0x1000), pair(0x5000_0000, 0x1000)],
            &[bank],
            &[],
        );
        assert_eq!((cost.kept, cost.skipped, cost.removed), (0, 2, 0));
        assert_eq!(cost.listed, 0x2000);
    }

    #[test]
    fn keep_out_counts_a_shared_address_once() {
        let bank = (0x4000_0000u64, 0x4200_0000u64);
        // Two 16 MiB ranges that overlap by 8 MiB, neither outside the bank.
        let list = [pair(0x4000_0000, 0x100_0000), pair(0x4080_0000, 0x100_0000)];
        let cost = keeps(
            &list,
            &[bank],
            &[(0x4000_0000, 0x4100_0000), (0x4080_0000, 0x4180_0000)],
        );
        assert_eq!((cost.kept, cost.skipped, cost.refused), (2, 0, 0));
        // The union is 24 MiB of the 32 MiB bank: the 8 MiB the two ranges share counts once.
        assert_eq!(
            cost.removed, 0x180_0000,
            "24 MiB, not the 32 MiB the list claims"
        );
        assert_eq!(cost.listed, 0x200_0000);
    }

    #[test]
    fn keep_out_measures_a_range_across_the_edge_of_a_bank() {
        // Two banks with a hole between them, as a loader that describes RAM in more than one node does.
        let banks = [(0x4000_0000u64, 0x4100_0000u64), (0x4200_0000, 0x4300_0000)];
        let cost = keeps(
            &[pair(0x4080_0000, 0x200_0000)],
            &banks,
            &[(0x4080_0000, 0x4280_0000)],
        );
        assert_eq!((cost.kept, cost.skipped), (1, 0));
        // 8 MiB of the first bank and 8 MiB of the second; the hole is not RAM and counts for nothing.
        assert_eq!(
            cost.removed, 0x100_0000,
            "16 MiB of the 32 MiB the pair names"
        );
        assert_eq!(cost.listed, 0x200_0000);
    }

    #[test]
    fn keep_out_widens_a_pair_before_it_measures_it() {
        let bank = (0x4000_0000u64, 0x4000_2000u64);
        // One byte of two pages, at an unaligned address: what is kept out is both pages, and only the first is RAM.
        let cost = keeps(
            &[pair(0x4000_1fff, 2)],
            &[bank],
            &[(0x4000_1000, 0x4000_3000)],
        );
        assert_eq!((cost.kept, cost.skipped, cost.refused), (1, 0, 0));
        assert_eq!(cost.removed, PAGE, "the page the bank holds");
        assert_eq!(cost.listed, 2, "what the pair says, not what is taken");
        assert_eq!(
            mib(cost.listed),
            (0, 0),
            "2 bytes do not fill a tenth of a MiB"
        );
        assert_eq!(
            mib(cost.removed),
            (0, 0),
            "one page is under a tenth either"
        );
    }

    #[test]
    fn keep_out_refuses_what_names_no_range() {
        let bank = (0x4000_0000u64, 0x4100_0000u64);
        let list = [
            pair(0x4000_0000, 0),            // an empty pair keeps out nothing
            pair(u64::MAX - PAGE + 1, PAGE), // and does not end inside the address space
            pair(0x4000_0000, 0x100_0000),   // this one is a range
        ];
        let cost = keeps(&list, &[bank], &[(0x4000_0000, 0x4100_0000)]);
        assert_eq!((cost.kept, cost.skipped, cost.refused), (1, 0, 2));
        assert_eq!((cost.listed, cost.removed), (0x100_0000, 0x100_0000));
    }

    #[test]
    fn keep_out_of_the_boot_test_list() {
        // QEMU virt with 8 GiB: the one `memory` bank its dumped tree describes (1 GiB to 9 GiB) and the three pairs
        // `scripts/qemu-fwranges.sh` writes - 8 MiB aligned inside the bank, a 64 MiB pair at an unaligned address
        // inside it, and 16 MiB at 12 GiB, above all RAM.
        let banks = [(0x4000_0000u64, 0x2_4000_0000u64)];
        let list = [
            pair(0x7000_0000, 0x80_0000),
            pair(0x7200_0800, 0x400_0000),
            pair(0x3_0000_0000, 0x100_0000),
        ];
        let cost = keeps(
            &list,
            &banks,
            &[(0x7000_0000, 0x7080_0000), (0x7200_0000, 0x7600_1000)],
        );
        assert_eq!((cost.kept, cost.skipped, cost.refused), (2, 1, 0));
        // 72 MiB and one page really taken, 88 MiB listed: the line the guest's MemTotal has to match.
        assert_eq!(cost.removed, 0x480_1000);
        assert_eq!(cost.listed, 0x580_0000);
        assert_eq!(mib(cost.removed), (72, 0));
        assert_eq!(mib(cost.listed), (88, 0));
    }

    #[test]
    fn mib_counts_down_to_the_tenth() {
        const MIB: u64 = 1 << 20;
        assert_eq!(mib(0), (0, 0));
        assert_eq!(mib(MIB), (1, 0));
        assert_eq!(mib(MIB + 1), (1, 0), "one byte over does not show");
        assert_eq!(mib(MIB + MIB / 2), (1, 5));
        assert_eq!(mib(2 * MIB - 1), (1, 9), "counted down, not up");
        assert_eq!(
            mib(MIB / 10 + 1),
            (0, 1),
            "a tenth of a MiB shows on its own"
        );
        assert_eq!(mib(MIB / 10 - 1), (0, 0));
        assert_eq!(mib(512 * MIB), (512, 0));
    }
}
