use crate::rules::*;

const PAGE: u64 = 4096;

#[test]
fn pair_pages_overflow_branches() {
    // The end wraps.
    assert_eq!(pair_pages(u64::MAX, 2, PAGE), None);
    assert_eq!(pair_pages(1, u64::MAX, PAGE), None);
    // The end fits but rounding it up to a page does not.
    assert_eq!(pair_pages(u64::MAX - 10, 5, PAGE), None);
    // The last whole page ends exactly at the top of the space minus one: fits.
    assert_eq!(
        pair_pages(u64::MAX - PAGE + 1 - PAGE, PAGE, PAGE),
        Some((u64::MAX - PAGE + 1 - PAGE, u64::MAX - PAGE + 1))
    );
    assert_eq!(pair_pages(0, 0, PAGE), None);
    assert_eq!(pair_pages(0, 1, 0), None);
    assert_eq!(pair_pages(0, 1, 3), None);
    assert_eq!(pair_pages(0x1234, 1, 1), Some((0x1234, 0x1235)));
    assert_eq!(pair_pages(0x1fff, 2, PAGE), Some((0x1000, 0x3000)));
}

#[test]
fn pair_pages_agrees_with_the_std_rounding() {
    let mut base = 0u64;
    while base < 0x3000 {
        let mut size = 0u64;
        while size < 0x3000 {
            let want = if size == 0 {
                None
            } else {
                base.checked_add(size)
                    .and_then(|e| e.checked_next_multiple_of(PAGE))
                    .map(|e| (base & !(PAGE - 1), e))
            };
            assert_eq!(pair_pages(base, size, PAGE), want, "{base:#x} {size:#x}");
            size += 0x7f1;
        }
        base += 0x3d1;
    }
}

#[test]
fn admit_refuses_at_the_cap() {
    assert_eq!(admit(MAX_PAIRS - 1, 0, 1, PAGE), Some((0, PAGE)));
    assert_eq!(admit(MAX_PAIRS, 0, 1, PAGE), None);
    assert_eq!(admit(0, 0, 0, PAGE), None);
}

#[test]
fn add_sat_saturates() {
    assert_eq!(add_sat(1, 2), 3);
    assert_eq!(add_sat(u64::MAX, 1), u64::MAX);
    assert_eq!(add_sat(u64::MAX - 1, 5), u64::MAX);
}

#[test]
fn uncovered_and_covered_split_a_bank() {
    let fw = [(10, 20), (15, 30), (40, 50)];
    assert_eq!(uncovered(&fw, 0, 60), 10 + 10 + 10);
    assert_eq!(covered(&fw, 0, 60), 30);
    assert_eq!(covered(&fw, 60, 0), 0);
    assert_eq!(covered(&[(0, u64::MAX)], 5, u64::MAX), u64::MAX - 5);
}

#[test]
fn mark_banks_and_counts() {
    let widened = [(10, 20), (30, 40), (50, 60)];
    let flags = mark_banks(&widened, [false; MAX_PAIRS], 15, 35);
    assert_eq!(&flags[..4], &[true, true, false, false]);
    // A bank that only touches a range does not hold it.
    let flags = mark_banks(&widened, flags, 60, 70);
    assert!(!flags[2]);
    assert_eq!(kept_count(&flags[..3]), 2);
    assert_eq!(skipped(3, 2), 1);
    assert_eq!(skipped(1, 2), 0);
}

#[test]
fn digits_and_masks_over_bytes() {
    assert_eq!(digit(b'0'), Some(0));
    assert_eq!(digit(b'9'), Some(9));
    assert_eq!(digit(b'a'), Some(10));
    assert_eq!(digit(b'F'), Some(15));
    assert_eq!(digit(b'g'), None);
    assert_eq!(digit(b'/'), None);
    assert_eq!(digit(b':'), None);
    assert_eq!(digit(b'`'), None);
    assert_eq!(digit(b'G'), None);
    assert_eq!(digit(b'@'), None);
    assert_eq!(parse_mask(b"0x3f"), Some(0x3f));
    assert_eq!(parse_mask(b"ffffffffffffffff"), Some(u64::MAX));
    assert_eq!(parse_mask(b"1ffffffffffffffff"), None);
    assert_eq!(parse_mask(b"0x"), None);
    assert_eq!(parse_mask(b""), None);
    assert_eq!(parse_mask(b"0"), Some(0));
    assert_eq!(parse_mask(&[b'0', 0xff]), None);
}

#[test]
fn cpu_on_and_bits_ignored() {
    assert!(cpu_on(Some(0), 7, true));
    assert!(cpu_on(None, 70, false));
    assert!(cpu_on(Some(1 << 63), 63, false));
    assert!(!cpu_on(Some(u64::MAX), 64, false));
    assert!(!cpu_on(Some(0b10), 0, false));
    for present in [0u32, 1, 8, 63, 64, 65, u32::MAX] {
        for mask in [0u64, 1, 0xc0, 0xdead_beef_cafe_f00d, u64::MAX] {
            let want = if present >= 64 {
                0
            } else {
                (mask >> present).count_ones()
            };
            assert_eq!(bits_ignored(mask, present), want);
        }
    }
}

#[test]
fn pair_count_matches() {
    assert_eq!(pair_count(0), Some(0));
    assert_eq!(pair_count(MAX_PAIRS * 16), Some(MAX_PAIRS));
    assert_eq!(pair_count(MAX_PAIRS * 16 + 16), None);
    assert_eq!(pair_count(17), None);
    assert_eq!(pair_count(usize::MAX), None);
}
