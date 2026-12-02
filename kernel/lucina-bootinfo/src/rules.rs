// SPDX-License-Identifier: MPL-2.0

// The rules of [`crate::ranges`] and [`crate::cpus`] as plain functions over plain data, written in the small subset
// of Rust a checker reads without help: `while` loops over explicit indices, no iterator chains, closures, formatting
// or allocation, one result expression at the end of each function, results returned rather than handed to a callback
// or an out parameter. `ranges.rs` and `cpus.rs` call these and keep the public API the kernel patches use.
//
// Arithmetic that could wrap is `checked_*` (the result is an `Option`) or `saturating_*`; each function says which.

// Verus checks this very file: `//@` lines hold the statements and their proofs, see scripts/verify-shipped.sh (D-011);
// verification/juno-bootinfo/mutants.sh plants bugs that Verus must refuse.

/// The most `(base, size)` pairs a `/chosen/lucina,firmware-ranges` holds (`ranges::MAX_PAIRS` re-exports it).
pub const MAX_PAIRS: usize = 512;

/// The most hexadecimal digits of a CPU mask: all of a `u64`.
pub const MASK_DIGITS: usize = 16;

/// How many 16-byte pairs a property of `len` bytes holds: `None` when the length is not a multiple of 16 or holds more
/// than [`MAX_PAIRS`] pairs. No arithmetic here can wrap: a remainder and a quotient.
pub fn pair_count(len: usize) -> Option<usize> //@ret
//@ ensures
//@     ret == (if len % 16 == 0 && len / 16 <= 512 { Some((len / 16) as usize) } else { None::<usize> }),
{
    let ret = if len % 16 != 0 || len / 16 > MAX_PAIRS {
        None
    } else {
        Some(len / 16)
    };
    ret
}

// Page arithmetic. `page` is a page size when it is a power of two (the one bit test the code makes).
//@ pub open spec fn page_ok(page: u64) -> bool {
//@     page != 0 && page & ((page - 1) as u64) == 0
//@ }

// `x` rounded down and up to a multiple of `m`.
//@ pub open spec fn round_down(x: int, m: int) -> int {
//@     x - x % m
//@ }
//@ pub open spec fn round_up(x: int, m: int) -> int {
//@     if x % m == 0 { x } else { x + (m - x % m) }
//@ }

// The pages of the pair `(base, size)`: the smallest run of whole pages that holds `[base, base + size)`, or `None`
// for an empty pair, a page size that is not a power of two, or a run that does not end inside the address space.
//@ pub open spec fn widen(base: u64, size: u64, page: u64) -> Option<(u64, u64)> {
//@     if size == 0 || !page_ok(page) || round_up(base + size, page as int) > u64::MAX {
//@         None
//@     } else {
//@         Some((round_down(base as int, page as int) as u64, round_up(base + size, page as int) as u64))
//@     }
//@ }

// For a power of two `p`, the low bits of `x` are its remainder by `p`.
//@ proof fn lemma_mask_is_mod(x: u64, p: u64)
//@     requires page_ok(p),
//@     ensures (x & ((p - 1) as u64)) as int == (x as int) % (p as int),
//@     decreases p,
//@ {
//@     if p == 1 {
//@         assert(x & 0u64 == 0u64) by (bit_vector);
//@     } else {
//@         let h: u64 = p >> 1u64;
//@         let y: u64 = x >> 1u64;
//@         assert(h != 0u64 && h < p && h & ((h - 1) as u64) == 0u64 && h + h == p) by (bit_vector)
//@             requires p != 0u64 && p != 1u64 && p & ((p - 1) as u64) == 0u64 && h == p >> 1u64;
//@         assert(x & ((p - 1) as u64) == 2u64 * (y & ((h - 1) as u64)) + (x & 1u64) && x == 2u64 * y + (x & 1u64)
//@             && x & 1u64 <= 1u64 && x & 1u64 == x % 2u64) by (bit_vector)
//@             requires h + h == p && h != 0u64 && y == x >> 1u64;
//@         lemma_mask_is_mod(y, h);
//@         assert((x as int) / 2 == y as int);
//@         assert(2 * (h as int) == p as int);
//@         vstd::arithmetic::div_mod::lemma_mod_breakdown(x as int, 2, h as int);
//@     }
//@ }

// The start mask of `pair_pages` is the start rounded down, a multiple of the page within one page of `base`.
//@ proof fn lemma_round_down(base: u64, page: u64)
//@     requires page_ok(page),
//@     ensures
//@         (base & !((page - 1) as u64)) as int == round_down(base as int, page as int),
//@         round_down(base as int, page as int) % (page as int) == 0,
//@         0 <= base - round_down(base as int, page as int) < page,
//@ {
//@     let m: u64 = (page - 1) as u64;
//@     lemma_mask_is_mod(base, page);
//@     assert(base & !m == (base - (base & m)) as u64 && base & m <= base) by (bit_vector);
//@     vstd::arithmetic::div_mod::lemma_mod_pos_bound(base as int, page as int);
//@     vstd::arithmetic::div_mod::lemma_fundamental_div_mod(base as int, page as int);
//@     vstd::arithmetic::div_mod::lemma_mod_multiples_basic((base as int) / (page as int), page as int);
//@     let b = base as int;
//@     let p = page as int;
//@     assert(b - b % p == (b / p) * p) by (nonlinear_arith) requires b == p * (b / p) + b % p;
//@ }

// `x` rounded up is a multiple of `m` within `m` above `x` (as kernel/lucina-kexec/src/pages.rs proves it).
//@ proof fn lemma_round_up(x: int, m: int)
//@     requires
//@         0 <= x,
//@         0 < m,
//@     ensures
//@         round_up(x, m) % m == 0,
//@         x <= round_up(x, m) < x + m,
//@ {
//@     if x % m != 0 {
//@         vstd::arithmetic::div_mod::lemma_fundamental_div_mod(x, m);
//@         vstd::arithmetic::div_mod::lemma_mod_multiples_vanish(x / m + 1, 0, m);
//@         assert(x + (m - x % m) == m * (x / m + 1)) by (nonlinear_arith)
//@             requires x == m * (x / m) + x % m;
//@         vstd::arithmetic::div_mod::lemma_mod_multiples_basic(x / m + 1, m);
//@     }
//@ }

/// `(base, base + size)` widened outward to whole pages of `page` bytes (a power of two). `None` for an empty pair, a
/// `page` that is not a power of two, or a pair that does not end inside the address space.
///
/// Checked: `base + size` is `checked_add`, and rounding the end up to a page is `checked_add` of the missing bytes
/// (the remainder is below `page`, so `page - rem` cannot wrap); either overflowing is `None`, because such a pair
/// is not a half-open range the walk can name. Rounding the start down is a mask and cannot wrap.
pub fn pair_pages(base: u64, size: u64, page: u64) -> Option<(u64, u64)> //@ret
//@ ensures
//@     ret == widen(base, size, page),
//@     ret is None <==> (size == 0 || !page_ok(page) || round_up(base + size, page as int) > u64::MAX),
//@     match ret {
//@         Some((s, e)) => (s as int) % (page as int) == 0 && (e as int) % (page as int) == 0
//@             && s <= base && base + size <= e && base - s < page && e - (base + size) < page,
//@         None => true,
//@     },
{
    //@ proof {
    //@     if size != 0 && page_ok(page) {
    //@         lemma_round_up(base + size, page as int);
    //@         lemma_round_down(base, page);
    //@     }
    //@ }
    let ret = if size == 0 || page == 0 || page & (page - 1) != 0 {
        None
    } else {
        match base.checked_add(size) {
            None => None,
            Some(end) => {
                let rem = end % page;
                let rounded = if rem == 0 {
                    Some(end)
                } else {
                    end.checked_add(page - rem)
                };
                match rounded {
                    None => None,
                    Some(last) => Some((base & !(page - 1), last)),
                }
            }
        }
    };
    ret
}

/// The widened range of a pair arriving when `held` ranges are already held: [`pair_pages`], or `None` when there is
/// no room left for it (`held` is at [`MAX_PAIRS`]). A `None` is a pair the kernel refuses. Nothing is computed.
pub fn admit(held: usize, base: u64, size: u64, page: u64) -> Option<(u64, u64)> //@ret
//@ ensures ret == (if held >= 512 { None::<(u64, u64)> } else { widen(base, size, page) }),
{
    let ret = if held >= MAX_PAIRS {
        None
    } else {
        pair_pages(base, size, page)
    };
    ret
}

/// `a + b` saturating at `u64::MAX`: the sums of byte counts (`listed`, `removed`), which a list of pairs written by
/// a lying device tree could push past the top of a `u64`. A saturated figure is a console line, never an address.
pub fn add_sat(a: u64, b: u64) -> u64 //@ret
//@ ensures ret == (if a + b > u64::MAX { u64::MAX as int } else { a + b }),
{
    a.saturating_add(b)
}

// A range list as a set of addresses: `(first, last)` holds `[first, last)` (nothing when `last <= first`), and the
// list covers an address when one of its ranges holds it.
//@ pub open spec fn holds(r: (u64, u64), a: int) -> bool {
//@     r.0 <= a && a < r.1
//@ }
//@ pub open spec fn covers(fw: Seq<(u64, u64)>, a: int) -> bool {
//@     exists|j: int| 0 <= j < fw.len() && #[trigger] holds(fw[j], a)
//@ }

/// The index of the first range of `fw` that covers `x`, if any.
pub fn range_at(fw: &[(u64, u64)], x: u64) -> Option<usize> //@ret
//@ ensures
//@     match ret {
//@         None => forall|j: int| 0 <= j < fw@.len() ==> !holds(fw@[j], x as int),
//@         Some(i) => i < fw@.len() && holds(fw@[i as int], x as int)
//@             && forall|j: int| 0 <= j < i ==> !holds(fw@[j], x as int),
//@     },
{
    let mut ret: Option<usize> = None;
    let mut k = 0usize;
    while k < fw.len()
    //@ invariant
    //@     k <= fw@.len(),
    //@     match ret {
    //@         None => forall|j: int| 0 <= j < k ==> !holds(fw@[j], x as int),
    //@         Some(i) => i < k && holds(fw@[i as int], x as int)
    //@             && forall|j: int| 0 <= j < i ==> !holds(fw@[j], x as int),
    //@     },
    //@ decreases fw@.len() - k,
    {
        if ret.is_none() && fw[k].0 <= x && x < fw[k].1 {
            ret = Some(k);
        }
        //@ assert(ret.is_none() ==> !holds(fw@[k as int], x as int));
        k += 1;
    }
    ret
}

// `r` is a non-empty range that starts above `x`.
//@ pub open spec fn starts_above(r: (u64, u64), x: int) -> bool {
//@     r.0 > x && r.0 < r.1
//@ }

/// The lowest start of a non-empty range above `x` and below `end`, or `end` when no range starts there.
pub fn next_start(fw: &[(u64, u64)], x: u64, end: u64) -> u64 //@ret
//@ ensures
//@     ret <= end,
//@     forall|j: int| 0 <= j < fw@.len() && #[trigger] starts_above(fw@[j], x as int) ==> ret <= fw@[j].0,
//@     ret == end || exists|j: int| 0 <= j < fw@.len() && #[trigger] starts_above(fw@[j], x as int) && fw@[j].0 == ret,
{
    let mut ret = end;
    let mut k = 0usize;
    while k < fw.len()
    //@ invariant
    //@     k <= fw@.len(),
    //@     ret <= end,
    //@     forall|j: int| 0 <= j < k && #[trigger] starts_above(fw@[j], x as int) ==> ret <= fw@[j].0,
    //@     ret == end || exists|j: int| 0 <= j < k && #[trigger] starts_above(fw@[j], x as int) && fw@[j].0 == ret,
    //@ decreases fw@.len() - k,
    {
        if fw[k].0 > x && fw[k].0 < fw[k].1 && fw[k].0 < ret {
            ret = fw[k].0;
            //@ assert(starts_above(fw@[k as int], x as int) && fw@[k as int].0 == ret);
        }
        //@ assert(starts_above(fw@[k as int], x as int) ==> ret <= fw@[k as int].0);
        k += 1;
    }
    ret
}

// The piece `[s, e)` that `next_usable` gives from `from` up to `end`: every address of `[from, s)` is covered, none of
// `[s, e)` is, and `e` is `end` or covered. At most one piece fits this for given `fw`, `from` and `end`.
//@ pub open spec fn is_piece(fw: Seq<(u64, u64)>, from: int, end: int, s: int, e: int) -> bool {
//@     &&& from <= s && s < e && e <= end
//@     &&& forall|a: int| from <= a < s ==> #[trigger] covers(fw, a)
//@     &&& forall|a: int| s <= a < e ==> !covers(fw, a)
//@     &&& (e == end || covers(fw, e))
//@ }

/// The first piece of `[from, end)` that no range in `fw` covers: from the lowest uncovered address up to the next
/// covered one, or `end`. `None` when the ranges cover all of `[from, end)`, and when `from` is not below `end`.
///
/// It walks up from `from`, jumping to the end of the range that covers the address it stands on; that end is above
/// the address, so every turn of the loop moves up, and the loop stops at `end` at the latest. Nothing is computed
/// but comparisons, so nothing can wrap.
pub fn next_usable(fw: &[(u64, u64)], from: u64, end: u64) -> Option<(u64, u64)> //@ret
//@ ensures
//@     match ret {
//@         None => forall|a: int| from <= a < end ==> #[trigger] covers(fw@, a),
//@         Some((s, e)) => is_piece(fw@, from as int, end as int, s as int, e as int),
//@     },
{
    let mut x = from;
    let mut ret: Option<(u64, u64)> = None;
    let mut done = false;
    while x < end && !done
    //@ invariant
    //@     from <= x,
    //@     forall|a: int| from <= a < x ==> #[trigger] covers(fw@, a),
    //@     !done ==> ret is None,
    //@     done ==> match ret {
    //@         None => forall|a: int| from <= a < end ==> #[trigger] covers(fw@, a),
    //@         Some((s, e)) => is_piece(fw@, from as int, end as int, s as int, e as int),
    //@     },
    //@ decreases (end - x) + (if done { 0int } else { 1int }),
    {
        match range_at(fw, x) {
            Some(i) => {
                let stop = fw[i].1;
                //@ assert forall|a: int| from <= a < stop && a < end implies #[trigger] covers(fw@, a) by {
                //@     if a >= x {
                //@         assert(holds(fw@[i as int], a));
                //@     }
                //@ }
                if stop >= end {
                    done = true;
                } else {
                    x = stop;
                }
            }
            None => {
                ret = Some((x, next_start(fw, x, end)));
                //@ proof {
                //@     let e = ret.unwrap().1;
                //@     assert forall|a: int| x <= a < e implies !covers(fw@, a) by {
                //@         if covers(fw@, a) {
                //@             let j = choose|j: int| 0 <= j < fw@.len() && #[trigger] holds(fw@[j], a);
                //@             assert(!holds(fw@[j], x as int));
                //@             assert(starts_above(fw@[j], x as int));
                //@         }
                //@     }
                //@     if e != end {
                //@         let j = choose|j: int| 0 <= j < fw@.len() && #[trigger] starts_above(fw@[j], x as int)
                //@             && fw@[j].0 == e;
                //@         assert(holds(fw@[j], e as int));
                //@     }
                //@ }
                done = true;
            }
        }
    }
    ret
}

// How many addresses of `[lo, hi)` the list leaves uncovered (`gaps`) and covers (`hits`).
//@ pub open spec fn gaps(fw: Seq<(u64, u64)>, lo: int, hi: int) -> int
//@     decreases hi - lo,
//@ {
//@     if hi <= lo { 0 } else { gaps(fw, lo, hi - 1) + (if covers(fw, hi - 1) { 0int } else { 1int }) }
//@ }
//@ pub open spec fn hits(fw: Seq<(u64, u64)>, lo: int, hi: int) -> int
//@     decreases hi - lo,
//@ {
//@     if hi <= lo { 0 } else { hits(fw, lo, hi - 1) + (if covers(fw, hi - 1) { 1int } else { 0int }) }
//@ }

//@ proof fn lemma_gaps_hits(fw: Seq<(u64, u64)>, lo: int, hi: int)
//@     requires lo <= hi,
//@     ensures
//@         0 <= gaps(fw, lo, hi),
//@         0 <= hits(fw, lo, hi),
//@         gaps(fw, lo, hi) + hits(fw, lo, hi) == hi - lo,
//@     decreases hi - lo,
//@ {
//@     if hi > lo {
//@         lemma_gaps_hits(fw, lo, hi - 1);
//@     }
//@ }

//@ proof fn lemma_gaps_split(fw: Seq<(u64, u64)>, lo: int, mid: int, hi: int)
//@     requires lo <= mid <= hi,
//@     ensures gaps(fw, lo, hi) == gaps(fw, lo, mid) + gaps(fw, mid, hi),
//@     decreases hi - mid,
//@ {
//@     if hi > mid {
//@         lemma_gaps_split(fw, lo, mid, hi - 1);
//@     }
//@ }

//@ proof fn lemma_gaps_all_covered(fw: Seq<(u64, u64)>, lo: int, hi: int)
//@     requires forall|a: int| lo <= a < hi ==> #[trigger] covers(fw, a),
//@     ensures gaps(fw, lo, hi) == 0,
//@     decreases hi - lo,
//@ {
//@     if hi > lo {
//@         assert(covers(fw, hi - 1));
//@         lemma_gaps_all_covered(fw, lo, hi - 1);
//@     }
//@ }

//@ proof fn lemma_gaps_none_covered(fw: Seq<(u64, u64)>, lo: int, hi: int)
//@     requires
//@         lo <= hi,
//@         forall|a: int| lo <= a < hi ==> !covers(fw, a),
//@     ensures gaps(fw, lo, hi) == hi - lo,
//@     decreases hi - lo,
//@ {
//@     if hi > lo {
//@         assert(!covers(fw, hi - 1));
//@         lemma_gaps_none_covered(fw, lo, hi - 1);
//@     }
//@ }

/// The bytes of `[start, end)` that no range in `fw` covers: the sum of the lengths of the pieces [`next_usable`]
/// gives when called again from the end of each one. Saturating: the pieces are disjoint and inside `[start, end)`,
/// so the sum cannot pass `end - start`, but the sum is not left to that.
pub fn uncovered(fw: &[(u64, u64)], start: u64, end: u64) -> u64 //@ret
//@ ensures ret == gaps(fw@, start as int, end as int),
{
    let mut left = 0u64;
    let mut from = start;
    let mut more = start < end;
    while more
    //@ invariant
    //@     more ==> start <= from <= end,
    //@     more ==> left == gaps(fw@, start as int, from as int),
    //@     !more ==> left == gaps(fw@, start as int, end as int),
    //@ decreases if more { end - from + 1 } else { 0int },
    {
        match next_usable(fw, from, end) {
            Some((first, last)) => {
                //@ proof {
                //@     lemma_gaps_all_covered(fw@, from as int, first as int);
                //@     lemma_gaps_none_covered(fw@, first as int, last as int);
                //@     lemma_gaps_split(fw@, from as int, first as int, last as int);
                //@     lemma_gaps_split(fw@, start as int, from as int, last as int);
                //@     lemma_gaps_hits(fw@, start as int, last as int);
                //@ }
                left = left.saturating_add(last.saturating_sub(first));
                from = last;
            }
            None => {
                //@ proof {
                //@     lemma_gaps_all_covered(fw@, from as int, end as int);
                //@     lemma_gaps_split(fw@, start as int, from as int, end as int);
                //@ }
                more = false;
            }
        }
    }
    left
}

/// The addresses of `[start, end)` that at least one range in `fw` covers: the bank minus [`uncovered`]. An empty or
/// inverted bank covers nothing. `end - start` is only taken when `end > start`; the final subtraction saturates.
pub fn covered(fw: &[(u64, u64)], start: u64, end: u64) -> u64 //@ret
//@ ensures
//@     ret == hits(fw@, start as int, end as int),
//@     start < end ==> ret + gaps(fw@, start as int, end as int) == end - start,
{
    //@ proof {
    //@     if start <= end {
    //@         lemma_gaps_hits(fw@, start as int, end as int);
    //@     }
    //@ }
    let ret = if end <= start {
        0
    } else {
        (end - start).saturating_sub(uncovered(fw, start, end))
    };
    ret
}

// The range `r` and the bank `[start, end)` overlap, as `mark_banks` tests it.
//@ pub open spec fn meets(r: (u64, u64), start: u64, end: u64) -> bool {
//@     r.0 < end && start < r.1
//@ }

// For a non-empty range and a non-empty bank, that test is: they share an address.
//@ proof fn lemma_meets_shares(r: (u64, u64), start: u64, end: u64)
//@     requires
//@         r.0 < r.1,
//@         start < end,
//@     ensures meets(r, start, end) <==> exists|a: int| #[trigger] holds(r, a) && start <= a < end,
//@ {
//@     if meets(r, start, end) {
//@         let a: int = if r.0 > start { r.0 as int } else { start as int };
//@         assert(holds(r, a) && start <= a < end);
//@     }
//@ }

/// `flags` with the flag of every range in `widened` set that holds an address of the bank `[start, end)`: a range
/// `(first, last)` does when `first < end` and `start < last`: that is the whole test, so a bank that is empty or
/// inverted (`start >= end`) holds no address yet still flags every range with `first < end` and `start < last`, as
/// `keep_out` always has. A range beyond the flags' length is not marked.
pub fn mark_banks(
    widened: &[(u64, u64)],
    flags: [bool; MAX_PAIRS],
    start: u64,
    end: u64,
) -> [bool; MAX_PAIRS] //@ret
//@ ensures
//@     forall|k: int| 0 <= k < 512 ==>
//@         #[trigger] ret@[k] == (flags@[k] || (k < widened@.len() && meets(widened@[k], start, end))),
{
    let mut out = flags;
    let mut k = 0usize;
    while k < widened.len() && k < MAX_PAIRS
    //@ invariant
    //@     k <= 512,
    //@     forall|j: int| 0 <= j < k ==>
    //@         #[trigger] out@[j] == (flags@[j] || (j < widened@.len() && meets(widened@[j], start, end))),
    //@     forall|j: int| k <= j < 512 ==> #[trigger] out@[j] == flags@[j],
    //@ decreases 512 - k,
    {
        if widened[k].0 < end && start < widened[k].1 {
            out[k] = true;
        }
        k += 1;
    }
    out
}

// How many of the flags are set.
//@ pub open spec fn count_set(s: Seq<bool>) -> int
//@     decreases s.len(),
//@ {
//@     if s.len() == 0 { 0 } else { count_set(s.drop_last()) + (if s.last() { 1int } else { 0int }) }
//@ }

/// How many of `flags` are set: the ranges kept out. At most `flags.len()`, so it cannot wrap.
pub fn kept_count(flags: &[bool]) -> usize //@ret
//@ ensures ret == count_set(flags@),
{
    let mut n = 0usize;
    let mut k = 0usize;
    while k < flags.len()
    //@ invariant
    //@     k <= flags@.len(),
    //@     n <= k,
    //@     n == count_set(flags@.subrange(0, k as int)),
    //@ decreases flags@.len() - k,
    {
        //@ assert(flags@.subrange(0, k + 1).drop_last() =~= flags@.subrange(0, k as int));
        if flags[k] {
            n += 1;
        }
        k += 1;
    }
    //@ assert(flags@.subrange(0, flags@.len() as int) =~= flags@);
    n
}

/// How many of `held` ranges are not kept: `held - kept`, saturating at 0.
pub fn skipped(held: usize, kept: usize) -> usize //@ret
//@ ensures ret == (if held >= kept { held - kept } else { 0 }),
{
    held.saturating_sub(kept)
}

// The mask grammar: an optional `0x` or `0X`, then 1 to 16 hexadecimal digits, nothing else.
//@ pub open spec fn hex_digit(c: u8) -> bool {
//@     (48 <= c && c <= 57) || (97 <= c && c <= 102) || (65 <= c && c <= 70)
//@ }
//@ pub open spec fn hex_value(c: u8) -> int {
//@     if 48 <= c && c <= 57 { c - 48 } else if 97 <= c && c <= 102 { c - 87 } else if 65 <= c && c <= 70 { c - 55 } else { 0 }
//@ }
//@ pub open spec fn has_prefix(s: Seq<u8>) -> bool {
//@     s.len() >= 2 && s[0] == 48 && (s[1] == 120 || s[1] == 88)
//@ }
//@ pub open spec fn digits_of(s: Seq<u8>) -> Seq<u8> {
//@     if has_prefix(s) { s.subrange(2, s.len() as int) } else { s }
//@ }
//@ pub open spec fn all_hex(d: Seq<u8>) -> bool {
//@     forall|i: int| 0 <= i < d.len() ==> #[trigger] hex_digit(d[i])
//@ }
//@ pub open spec fn mask_grammar(s: Seq<u8>) -> bool {
//@     1 <= digits_of(s).len() <= 16 && all_hex(digits_of(s))
//@ }
// The value of a string of hexadecimal digits, most significant first.
//@ pub open spec fn hex_number(d: Seq<u8>) -> int
//@     decreases d.len(),
//@ {
//@     if d.len() == 0 { 0 } else { hex_number(d.drop_last()) * 16 + hex_value(d.last()) }
//@ }
//@ pub open spec fn pow16(n: nat) -> nat
//@     decreases n,
//@ {
//@     if n == 0 { 1 } else { 16 * pow16((n - 1) as nat) }
//@ }

//@ proof fn lemma_pow16_pos(i: nat)
//@     ensures 1 <= pow16(i),
//@     decreases i,
//@ {
//@     if i > 0 {
//@         lemma_pow16_pos((i - 1) as nat);
//@     }
//@ }

//@ proof fn lemma_pow16_mono(i: nat, j: nat)
//@     requires i <= j,
//@     ensures 1 <= pow16(i) <= pow16(j),
//@     decreases j,
//@ {
//@     if j > i {
//@         lemma_pow16_mono(i, (j - 1) as nat);
//@     } else {
//@         lemma_pow16_pos(i);
//@     }
//@ }

/// The value of one hexadecimal digit, if `b` is one.
pub fn digit(b: u8) -> Option<u64> //@ret
//@ ensures
//@     match ret {
//@         Some(v) => hex_digit(b) && v == hex_value(b),
//@         None => !hex_digit(b),
//@     },
{
    let ret = if b >= b'0' && b <= b'9' {
        Some((b - b'0') as u64)
    } else if b >= b'a' && b <= b'f' {
        Some((b - b'a') as u64 + 10)
    } else if b >= b'A' && b <= b'F' {
        Some((b - b'A') as u64 + 10)
    } else {
        None
    };
    ret
}

/// `lucina.cpus=`'s value as bytes: hexadecimal, an optional `0x` or `0X`, and 1 to [`MASK_DIGITS`] digits after it.
/// `None` for anything else.
///
/// Checked: each step is `checked_mul(16)` then `checked_add(digit)`, and an overflow is `None`. With 16 digits at
/// most neither can overflow; the checks stay so that no length argument is needed to know the loop is sound.
pub fn parse_mask(b: &[u8]) -> Option<u64> //@ret
//@ ensures
//@     match ret {
//@         Some(v) => mask_grammar(b@) && v == hex_number(digits_of(b@)),
//@         None => !mask_grammar(b@),
//@     },
{
    let prefixed = b.len() >= 2 && b[0] == b'0' && (b[1] == b'x' || b[1] == b'X');
    let first = if prefixed { 2usize } else { 0usize };
    //@ assert(prefixed == has_prefix(b@));
    //@ assert(digits_of(b@) =~= b@.subrange(first as int, b@.len() as int));
    let n = b.len() - first;
    let ret = if n == 0 || n > MASK_DIGITS {
        None
    } else {
        let mut acc = 0u64;
        let mut ok = true;
        let mut k = first;
        while k < b.len() && ok
        //@ invariant
        //@     first <= k <= b@.len(),
        //@     1 <= b@.len() - first <= 16,
        //@     digits_of(b@) == b@.subrange(first as int, b@.len() as int),
        //@     ok ==> all_hex(b@.subrange(first as int, k as int)),
        //@     ok ==> acc == hex_number(b@.subrange(first as int, k as int)),
        //@     ok ==> acc < pow16((k - first) as nat),
        //@     !ok ==> exists|i: int| first <= i < b@.len() && !hex_digit(b@[i]),
        //@ decreases b@.len() - k,
        {
            //@ proof {
            //@     lemma_pow16_mono((k - first) as nat, 15);
            //@     assert(pow16(15) == 0x1000_0000_0000_0000) by (compute);
            //@     assert(pow16((k + 1 - first) as nat) == 16 * pow16((k - first) as nat));
            //@     assert(b@.subrange(first as int, k + 1).drop_last() =~= b@.subrange(first as int, k as int));
            //@ }
            match digit(b[k]) {
                None => {
                    //@ assert(!hex_digit(b@[k as int]));
                    ok = false;
                }
                Some(d) => match acc.checked_mul(16) {
                    None => {
                        ok = false;
                    }
                    Some(shifted) => match shifted.checked_add(d) {
                        None => {
                            ok = false;
                        }
                        Some(next) => {
                            acc = next;
                            //@ assert forall|i: int| 0 <= i < k + 1 - first
                            //@     implies #[trigger] hex_digit(b@.subrange(first as int, k + 1)[i]) by {
                            //@     assert(b@.subrange(first as int, k + 1)[i] == b@[first + i]);
                            //@     if i < k - first {
                            //@         assert(b@.subrange(first as int, k as int)[i] == b@[first + i]);
                            //@         assert(hex_digit(b@.subrange(first as int, k as int)[i]));
                            //@     }
                            //@ }
                        }
                    },
                },
            }
            k += 1;
        }
        //@ proof {
        //@     if !ok {
        //@         let i = choose|i: int| first <= i < b@.len() && !hex_digit(b@[i]);
        //@         assert(digits_of(b@)[i - first] == b@[i]);
        //@         assert(!hex_digit(digits_of(b@)[i - first]));
        //@     } else {
        //@         assert(b@.subrange(first as int, k as int) == digits_of(b@));
        //@     }
        //@ }
        if ok { Some(acc) } else { None }
    };
    ret
}

// Bit `n` of `m` is set (`n` below 64).
//@ pub open spec fn bit(m: u64, n: u32) -> bool {
//@     n < 64 && (m >> n) & 1u64 == 1u64
//@ }

/// Whether CPU number `n` comes up under `mask`: the boot CPU whatever the mask says, every CPU under no mask, and
/// otherwise the bit the mask holds. A CPU number above 63 is off. The shift is only taken for `n < 64`.
pub fn cpu_on(mask: Option<u64>, n: u32, boot: bool) -> bool //@ret
//@ ensures
//@     boot ==> ret,
//@     mask is None ==> ret,
//@     !boot && mask is Some ==> (ret <==> bit(mask.unwrap(), n)),
{
    let ret = if boot {
        true
    } else {
        match mask {
            None => true,
            Some(m) => n < 64 && (m >> n) & 1 == 1,
        }
    };
    ret
}

// `m` shifted down by `i`, 0 once `i` reaches the width; and how many bits of `m` are set at or above `i`.
//@ pub open spec fn shr(m: u64, i: u32) -> u64 {
//@     if i >= 64 { 0 } else { m >> i }
//@ }
//@ pub open spec fn ones_from(m: u64, i: u32) -> nat
//@     decreases 64 - i,
//@ {
//@     if i >= 64 { 0 } else { (if bit(m, i) { 1nat } else { 0nat }) + ones_from(m, (i + 1) as u32) }
//@ }

//@ proof fn lemma_shr_step(m: u64, i: u32)
//@     requires i < 64,
//@     ensures
//@         shr(m, i) >> 1u32 == shr(m, (i + 1) as u32),
//@         shr(m, i) & 1u64 <= 1u64,
//@         (shr(m, i) & 1u64 == 1u64) == bit(m, i),
//@ {
//@     if i < 63 {
//@         assert((m >> i) >> 1u32 == m >> ((i + 1) as u32)) by (bit_vector) requires i < 63u32;
//@     } else {
//@         assert((m >> 63u32) >> 1u32 == 0u64) by (bit_vector);
//@     }
//@     let v: u64 = m >> i;
//@     assert(v & 1u64 <= 1u64) by (bit_vector);
//@ }

//@ proof fn lemma_shr_zero(m: u64, i: u32)
//@     requires
//@         i <= 64,
//@         shr(m, i) == 0,
//@     ensures ones_from(m, i) == 0,
//@     decreases 64 - i,
//@ {
//@     if i < 64 {
//@         lemma_shr_step(m, i);
//@         assert(0u64 >> 1u32 == 0u64 && 0u64 & 1u64 == 0u64) by (bit_vector);
//@         lemma_shr_zero(m, (i + 1) as u32);
//@     }
//@ }

/// How many bits of `mask` name a CPU number at or above `present`. `present` of 64 or more ignores nothing. The shift
/// is only taken for `present < 64`, and the count is at most 64.
pub fn bits_ignored(mask: u64, present: u32) -> u32 //@ret
//@ ensures ret == (if present >= 64 { 0 } else { ones_from(mask, present) }),
{
    let ret = if present >= 64 {
        0
    } else {
        let mut v = mask >> present;
        let mut c = 0u32;
        //@ let ghost mut i: u32 = present;
        while v != 0
        //@ invariant
        //@     present < 64,
        //@     present <= i <= 64,
        //@     v == shr(mask, i),
        //@     c <= i - present,
        //@     c + ones_from(mask, i) == ones_from(mask, present),
        //@ decreases 64 - i,
        {
            //@ proof {
            //@     lemma_shr_step(mask, i);
            //@ }
            c += (v & 1) as u32;
            v >>= 1;
            //@ proof {
            //@     i = (i + 1) as u32;
            //@ }
        }
        //@ proof {
        //@     lemma_shr_zero(mask, i);
        //@ }
        c
    };
    ret
}
