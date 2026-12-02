// SPDX-License-Identifier: MPL-2.0

//! The CPUs the command line names, as a bitmask (patch 1374, `lucina.cpus=<mask>`). The kernel
//! (`ostd/src/arch/arm/boot/smp.rs`) calls these functions and holds no copy of the rules.
//!
//! Bit `n` of the mask is CPU number `n`, which is a position in the order the CPUs start in rather than a position in
//! the device tree: the boot CPU is 0, and the application processors follow fastest first, by the tree's
//! `capacity-dmips-mhz`. `ostd/src/arch/arm/boot/smp.rs` holds that rule, and its numbers are what
//! `lucina.smp.hang=<cpu number>` names too. A mask is therefore read against a booted machine, not against a
//! datasheet's core list. The boot CPU is always on: a kernel that left its own CPU out of the count would have nobody
//! to run. A bit at or above the number of CPUs the tree offers names a CPU that is not there, and is ignored.
//!
//! `maxcpus=<n>` and `nosmp`, which main's bring-up already reads, limit the CPUs by *count*; the mask picks *which*,
//! and the two combine: the limit still applies to what the mask leaves.

/// `lucina.cpus=`'s value: hexadecimal, an optional `0x` or `0X`, and 1 to 16 digits after it - 16 digits is all of a
/// `u64`, so a longer list cannot be one mask and a shorter one costs nothing. `None` for anything else, which the
/// kernel takes as no mask at all and says so on the console.
pub fn parse_mask(value: &str) -> Option<u64> {
    crate::rules::parse_mask(value.as_bytes())
}

/// Whether CPU number `n` comes up under `mask`: every CPU under no mask at all, the boot CPU whatever the mask says,
/// and otherwise the bit the mask holds. A bit past the 64 a `u64` reaches cannot be set, so a CPU number above 63 is
/// off.
pub fn cpu_on(mask: Option<u64>, n: u32, boot: bool) -> bool {
    crate::rules::cpu_on(mask, n, boot)
}

/// How many bits of `mask` name a CPU number at or above `present`, which is a CPU this machine does not have and the
/// bring-up ignores. `present` of 64 or more, which a 64-bit mask cannot reach past, ignores nothing.
pub fn bits_ignored(mask: u64, present: u32) -> u32 {
    crate::rules::bits_ignored(mask, present)
}

#[cfg(test)]
mod test {
    use super::{bits_ignored, cpu_on, parse_mask};

    #[test]
    fn a_mask_is_hexadecimal_with_an_optional_prefix() {
        assert_eq!(parse_mask("3"), Some(3));
        assert_eq!(parse_mask("0x3"), Some(3));
        assert_eq!(parse_mask("0X3"), Some(3));
        assert_eq!(parse_mask("0xc0"), Some(0xc0));
        assert_eq!(parse_mask("0xdeadbeef"), Some(0xdead_beef));
        assert_eq!(parse_mask("DEADBEEF"), Some(0xdead_beef));
        assert_eq!(parse_mask("deadbeef"), Some(0xdead_beef));
        // Two shapes an 8-CPU part gets masked into: the low six CPUs, and the top two beside them.
        assert_eq!(parse_mask("0x3f"), Some(0b11_1111));
        assert_eq!(parse_mask("0xc0"), Some(0b1100_0000));
    }

    #[test]
    fn a_mask_of_zero_is_a_mask() {
        // It names no CPU: the boot CPU stays on alone, which is what `nosmp` does not say.
        assert_eq!(parse_mask("0"), Some(0));
        assert_eq!(parse_mask("0x0"), Some(0));
    }

    #[test]
    fn sixteen_digits_fill_a_u64_and_seventeen_are_no_mask() {
        assert_eq!(parse_mask("ffffffffffffffff"), Some(u64::MAX));
        assert_eq!(parse_mask("0xffffffffffffffff"), Some(u64::MAX));
        assert_eq!(parse_mask("0x1ffffffffffffffff"), None);
        assert_eq!(parse_mask("1ffffffffffffffff"), None);
    }

    #[test]
    fn anything_that_is_not_a_mask_is_none() {
        assert_eq!(parse_mask(""), None);
        assert_eq!(parse_mask("0x"), None);
        assert_eq!(parse_mask("x3"), None);
        assert_eq!(parse_mask("-1"), None);
        assert_eq!(parse_mask("g"), None);
        assert_eq!(parse_mask("0xzz"), None);
        // A digit would be a fine CPU list; a separator or a sign is not. `keep` is a word, not a number.
        assert_eq!(parse_mask("keep"), None);
        assert_eq!(parse_mask("0,1"), None);
        assert_eq!(parse_mask("3 "), None);
        assert_eq!(parse_mask("0x_3"), None);
    }

    #[test]
    fn no_mask_leaves_every_cpu_on() {
        for n in 0..80 {
            assert!(cpu_on(None, n, false), "CPU {n} under no mask");
            assert!(cpu_on(None, n, true), "the boot CPU {n} under no mask");
        }
    }

    #[test]
    fn the_boot_cpu_is_on_whatever_the_mask_says() {
        assert!(cpu_on(Some(0), 0, true));
        assert!(cpu_on(Some(0), 7, true));
        assert!(cpu_on(Some(0xc0), 0, true));
        assert!(!cpu_on(Some(0xc0), 0, false));
    }

    #[test]
    fn a_mask_names_exactly_its_bits() {
        // The big pair, CPUs 6 and 7: every other CPU is off.
        for n in 0..16 {
            assert_eq!(
                cpu_on(Some(0xc0), n, false),
                n == 6 || n == 7,
                "CPU {n} under 0xc0"
            );
        }
        assert!(!cpu_on(Some(0), 0, false));
        assert!(cpu_on(Some(u64::MAX), 63, false));
        // Past the 64 bits a mask holds there is no bit to read, so those CPUs are off.
        assert!(!cpu_on(Some(u64::MAX), 64, false));
        assert!(!cpu_on(Some(u64::MAX), u32::MAX, false));
    }

    #[test]
    fn bits_past_the_cpus_present_are_the_ignored_ones() {
        assert_eq!(bits_ignored(0xc0, 8), 0);
        assert_eq!(bits_ignored(0x3f, 6), 0);
        // The SC7180 has 8 CPUs; a mask that names 16 of them leaves 8 bits with nothing behind them.
        assert_eq!(bits_ignored(0xff00, 8), 8);
        assert_eq!(bits_ignored(0xffff, 8), 8);
        assert_eq!(bits_ignored(0xff, 0), 8);
        assert_eq!(bits_ignored(u64::MAX, 1), 63);
        // A machine with 64 CPUs or the most a mask reaches: no bit is beyond its CPUs.
        assert_eq!(bits_ignored(u64::MAX, 64), 0);
        assert_eq!(bits_ignored(u64::MAX, 65), 0);
        assert_eq!(bits_ignored(u64::MAX, u32::MAX), 0);
    }

    #[test]
    fn bits_ignored_counts_what_cpu_on_leaves_out() {
        // One rule, read two ways: the CPUs at or above the ones present that a mask still turns on are exactly the
        // bits the bring-up ignores.
        for (mask, present) in [(0xff00u64, 8u32), (0x3f, 6), (u64::MAX, 4), (0x2, 1)] {
            let above = (present..64)
                .filter(|&n| cpu_on(Some(mask), n, false))
                .count() as u32;
            assert_eq!(
                above,
                bits_ignored(mask, present),
                "mask {mask:#x} of {present} CPUs"
            );
        }
    }
}
