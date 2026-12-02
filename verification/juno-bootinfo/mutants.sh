#!/usr/bin/env bash
# Shows that kernel/lucina-bootinfo/src/rules.rs is what keeps Verus on it: each line plants one bug in a copy of the shipped
# file, turned into what Verus reads exactly as scripts/verify-shipped.sh does, and Verus must refuse every mutant.
# Run on buildhost from the repo root, under verify-gate: verify-gate -- verification/juno-bootinfo/mutants.sh
set -uo pipefail
verus=${VERUS:-/home/user/tools/verus/verus-x86-linux/verus}
rules=kernel/lucina-bootinfo/src/rules.rs
work=$(mktemp -d "${TMPDIR:-/tmp}/juno-bootinfo-mutants.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT

# What Verus reads from the shipped file, exactly the mechanical steps of scripts/verify-shipped.sh.
make_verus_input() {
    local body
    body=$(sed -E -e '/\/\/@omit$/d' -e 's/-> (.*[^ ]) \/\/@ret$/-> (ret: \1)/' -e 's/^( *)\/\/@ ?/\1\/*proof*\/ /' "$1")
    printf 'use vstd::prelude::*;\nverus! {\n%s\n}\nfn main() {}\n' "$body"
}

# The unchanged file must verify, or nothing below means anything.
make_verus_input "$rules" > "$work/base.rs"
if ! "$verus" "$work/base.rs" > "$work/base.out" 2>&1; then
    echo "BASE FAILS"
    cat "$work/base.out"
    exit 1
fi
echo "baseline: verifies"

fail=0
refused=0
weak=0
try() {
    local from=$1 to=$2
    local text; text=$(<"$rules")
    case "$text" in
        *"$from"*) ;;
        *) echo "NOT FOUND: $from"; fail=1; return ;;
    esac
    local mut; mut=${text/"$from"/"$to"}
    if [ "$mut" = "$text" ]; then echo "NOT CHANGED: $from"; fail=1; return; fi
    local in=$work/mutant-src.rs out=$work/mutant.rs
    printf "%s\n" "$mut" > "$in"
    make_verus_input "$in" > "$out"
    if "$verus" "$out" > "$work/verus.out" 2>&1; then
        echo "NOT REFUSED: $from -> $to"
        cat "$work/verus.out"
        fail=1
    else
        if grep -qE 'verification results|simplifies to|not satisfied|assertion failed|possible arithmetic|may not terminate|cannot show|recommendation not met' "$work/verus.out" && ! grep -q 'error\[E' "$work/verus.out"; then
            refused=$((refused + 1))
            echo "refused: $from -> $to ($(grep -c "^error" "$work/verus.out") errors)"
        else
            echo "refused (NO VERIFICATION RUN: compile or other error): $from -> $to ($(grep -c "^error" "$work/verus.out") errors)"
            weak=$((weak+1))
        fi
    fi
}
# pair_count: at most MAX_PAIRS pairs.
try "len / 16 > MAX_PAIRS" "len / 16 >= MAX_PAIRS"
# pair_pages: a page size that is not a power of two is refused.
try "size == 0 || page == 0 || page & (page - 1) != 0" "size == 0 || page == 0"
# pair_pages: the end of the pair is checked for overflow.
try "match base.checked_add(size) {" "match Some(base + size) {"
# pair_pages: the end is rounded up to the next page, exactly.
try "let rounded = if rem == 0 {" "let rounded = if rem <= 1 {"
try "end.checked_add(page - rem)" "Some(end + (page - rem))"
try "end.checked_add(page - rem)" "end.checked_add(page)"
# pair_pages: the start is rounded down to its page.
try "Some(last) => Some((base & !(page - 1), last))," "Some(last) => Some((base & !page, last)),"
# admit: no room past MAX_PAIRS held ranges.
try "if held >= MAX_PAIRS {" "if held > MAX_PAIRS {"
# range_at: a range holds [first, last), not its last address.
try "if ret.is_none() && fw[k].0 <= x && x < fw[k].1 {" "if ret.is_none() && fw[k].0 <= x && x <= fw[k].1 {"
# next_usable: a piece stops at the next kept range, it never runs over one.
try "ret = Some((x, next_start(fw, x, end)));" "ret = Some((x, end));"
# next_start: an empty range does not end a piece.
try "fw[k].0 > x && fw[k].0 < fw[k].1 && fw[k].0 < ret" "fw[k].0 > x && fw[k].0 < ret"
# uncovered: only the pieces count, not the covered stretch before each.
try "left = left.saturating_add(last.saturating_sub(first));" "left = left.saturating_add(last.saturating_sub(from));"
# covered: the bank minus what is uncovered.
try "(end - start).saturating_sub(uncovered(fw, start, end))" "uncovered(fw, start, end)"
# mark_banks: a range that only touches the bank does not overlap it.
try "if widened[k].0 < end && start < widened[k].1 {" "if widened[k].0 <= end && start < widened[k].1 {"
# kept_count and skipped: the counts.
try "if flags[k] {" "if !flags[k] {"
try "held.saturating_sub(kept)" "kept.saturating_sub(held)"
# digit and parse_mask: exactly the grammar (0x or 0X, then 1 to 16 hexadecimal digits) and its value.
try "} else if b >= b'a' && b <= b'f' {" "} else if b >= b'a' && b <= b'g' {"
try "if n == 0 || n > MASK_DIGITS {" "if n > MASK_DIGITS {"
try "if n == 0 || n > MASK_DIGITS {" "if n == 0 || n > MASK_DIGITS + 1 {"
try "let first = if prefixed { 2usize } else { 0usize };" "let first = if prefixed { 1usize } else { 0usize };"
try "Some(d) => match acc.checked_mul(16) {" "Some(d) => match acc.checked_mul(10) {"
# cpu_on: the boot CPU always, every CPU under no mask, bit n otherwise (CPU 63 included).
try "    let ret = if boot {" "    let ret = if false {"
try "            None => true," "            None => false,"
try "Some(m) => n < 64 && (m >> n) & 1 == 1," "Some(m) => n < 63 && (m >> n) & 1 == 1,"
# bits_ignored: the set bits at or above present, bit 63 included.
try "    let ret = if present >= 64 {" "    let ret = if present >= 63 {"
try "c += (v & 1) as u32;" "c += 1;"
echo "mutants: $refused refused by verification, $weak refused without a verification run"
if [ "${MUTANTS_STRICT:-0}" = "1" ] && [ "$weak" -gt 0 ]; then exit 1; fi
exit "$fail"
