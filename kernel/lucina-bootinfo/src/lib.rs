// SPDX-License-Identifier: MPL-2.0

//! The machine as the boot describes it, as pure code the kernel calls and the host tests (patches 1373 and 1374).
//! `no_std`, no allocation, unsafe-free; `kernel/inject.txt` copies it into OSTD, which uses it before the heap exists.
//!
//! - [`ranges`]: the `/chosen` property `lucina,firmware-ranges` the loader writes, and usable RAM minus the ranges
//!   it lists ([`FwRanges`], `lucina.fwranges=`).
//! - [`cpus`]: the CPU set `lucina.cpus=<mask>` names ([`cpus::parse_mask`], [`cpus::cpu_on`]).
//! - [`argument`]: one `key=value` of the kernel command line, the way both switches read it.
//!
//! The producer of the ranges is our own loader: `firmware_ranges`, `MAX_FIRMWARE_RANGES` and `FIRMWARE_RANGE_BYTES`
//! of `kernel/lucina-boot/src/uefi.rs`, which LucinaUEFI has written since 41c1dd176. It takes the BootServicesCode
//! and BootServicesData descriptors of its final memory map, rounds each outward to whole pages, merges the touching
//! ones and lists at most 512 of them as pairs of 64-bit big-endian `(base, size)`; the property is always there, of
//! length 0 for none. Why keep them: a controller the firmware left running keeps writing the RAM its boot services
//! had after `ExitBootServices` - 132.5 MiB on the Galaxy Book Go - which the loader has just reported as usable and
//! the frame allocator would hand out.
#![no_std]
#![forbid(unsafe_code)]

pub mod cpus;
pub mod ranges;
// rules.rs is read whole by the checker and keeps one plain shape: a named result at the end of each function, plain
// comparisons and remainders, no method chains. Clippy would write each of these another way.
#[allow(
    clippy::let_and_return,
    clippy::manual_range_contains,
    clippy::manual_is_multiple_of,
    clippy::manual_map
)]
pub mod rules;
#[cfg(test)]
mod rules_tests;

/// The name of the `/chosen` property the loader writes.
pub const FIRMWARE_RANGES_PROPERTY: &str = "lucina,firmware-ranges";

/// The most `(base, size)` pairs the kernel takes: `MAX_FIRMWARE_RANGES` of the loader that writes them, and the
/// longest list a `/chosen` value may hold before it counts as malformed ([`ranges::pair_count`]).
pub const MAX_FIRMWARE_RANGES: usize = ranges::MAX_PAIRS;

/// `lucina.fwranges=`: whether the firmware's boot-services ranges go to the frame allocator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FwRanges {
    /// Kept out of it: they stay reserved.
    Keep,
    /// Used as RAM, as UEFI allows after `ExitBootServices` (the default: nothing about a boot changes).
    Use,
}

/// `lucina.fwranges=keep|use`; anything else, or nothing, is [`FwRanges::Use`].
pub fn fwranges(cmdline: &str) -> FwRanges {
    match argument(cmdline, "lucina.fwranges") {
        Some("keep") => FwRanges::Keep,
        _ => FwRanges::Use,
    }
}

/// The value of the last `key=value` before `--` on a command line: a boot manager's own arguments come after the
/// file's, so the last one wins, and everything after `--` belongs to the init process.
pub fn argument<'a>(cmdline: &'a str, key: &str) -> Option<&'a str> {
    cmdline
        .split_ascii_whitespace()
        .take_while(|arg| *arg != "--")
        .filter_map(|arg| arg.strip_prefix(key)?.strip_prefix('='))
        .last()
}

#[cfg(test)]
mod test {
    use crate::{FIRMWARE_RANGES_PROPERTY, FwRanges, argument, fwranges};

    #[test]
    fn argument_reads_the_pairs_before_the_separator() {
        assert_eq!(argument("a=1 b=2", "b"), Some("2"));
        assert_eq!(argument("a=1 b=2", "c"), None);
        // An empty value is still a value; a bare key is not.
        assert_eq!(argument("lucina.fwranges=", "lucina.fwranges"), Some(""));
        assert_eq!(argument("lucina.fwranges", "lucina.fwranges"), None);
        // Arguments after `--` are the init process's, not the kernel's.
        assert_eq!(
            argument(
                "lucina.fwranges=keep -- lucina.fwranges=use",
                "lucina.fwranges"
            ),
            Some("keep")
        );
        assert_eq!(argument("-- lucina.fwranges=keep", "lucina.fwranges"), None);
    }

    #[test]
    fn the_last_of_a_key_wins() {
        // A boot manager appends its own arguments after the file's.
        assert_eq!(
            fwranges("lucina.fwranges=keep lucina.fwranges=use"),
            FwRanges::Use
        );
        assert_eq!(
            fwranges("lucina.fwranges=use lucina.fwranges=keep"),
            FwRanges::Keep
        );
    }

    #[test]
    fn only_keep_turns_the_feature_on() {
        // Absent, empty, or anything that is not the word: the default, which changes nothing.
        assert_eq!(fwranges(""), FwRanges::Use);
        assert_eq!(fwranges("console=ttyAMA0 earlycon"), FwRanges::Use);
        assert_eq!(fwranges("lucina.fwranges="), FwRanges::Use);
        assert_eq!(fwranges("lucina.fwranges=use"), FwRanges::Use);
        assert_eq!(fwranges("lucina.fwranges=KEEP"), FwRanges::Use);
        assert_eq!(fwranges("lucina.fwranges=yes"), FwRanges::Use);
        assert_eq!(fwranges("lucina.fwranges=keep"), FwRanges::Keep);
        // A prefix of another key is not this key.
        assert_eq!(fwranges("lucina.fwrangesx=keep"), FwRanges::Use);
    }

    #[test]
    fn the_property_is_the_one_the_loader_writes() {
        // `kernel/lucina-boot/src/uefi.rs` sets this name in `/chosen`; a kernel that reads another one keeps nothing
        // out, and would say so on the console.
        assert_eq!(FIRMWARE_RANGES_PROPERTY, "lucina,firmware-ranges");
    }
}
