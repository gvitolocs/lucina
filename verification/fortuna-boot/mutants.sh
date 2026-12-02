#!/usr/bin/env bash
# Shows that boards/fortuna-boot/src/rules.rs is what keeps Verus on it: each line plants one bug in a copy of the shipped
# file, turned into what Verus reads exactly as scripts/verify-shipped.sh does, and Verus must refuse every mutant.
# Run on buildhost from the repo root, under verify-gate: verify-gate -- verification/fortuna-boot/mutants.sh
# (or on buildhost2: verus-remote <a copy holding boards/fortuna-boot/src/rules.rs and this script> env VERUS=verus verification/fortuna-boot/mutants.sh)
set -uo pipefail
verus=${VERUS:-/home/user/tools/verus/verus-x86-linux/verus}
rules=boards/fortuna-boot/src/rules.rs
work=$(mktemp -d "${TMPDIR:-/tmp}/fortuna-boot-mutants.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT

make_verus_input() {
    local body
    body=$(sed -E -e '/\/\/@omit$/d' -e 's/-> (.*[^ ]) \/\/@ret$/-> (ret: \1)/' -e 's/^( *)\/\/@ ?/\1\/*proof*\/ /' "$1")
    printf 'use vstd::prelude::*;\nverus! {\n%s\n}\nfn main() {}\n' "$body"
}

make_verus_input "$rules" > "$work/base.rs"
if ! "$verus" "$work/base.rs" > "$work/base.out" 2>&1; then
    echo "BASE FAILS"
    cat "$work/base.out"
    exit 1
fi
echo "baseline: verifies"

fail=0
weak=0
killed=0
try() {
    local from=$1 to=$2
    local text; text=$(<"$rules")
    case "$text" in
        *"$from"*) ;;
        *) echo "NOT FOUND: $from"; fail=1; return ;;
    esac
    local mut; mut=${text/"$from"/"$to"}
    if [ "$mut" = "$text" ]; then echo "NOT CHANGED: $from"; fail=1; return; fi
    printf "%s\n" "$mut" > "$work/mutant-src.rs"
    make_verus_input "$work/mutant-src.rs" > "$work/mutant.rs"
    if "$verus" "$work/mutant.rs" > "$work/verus.out" 2>&1; then
        echo "NOT REFUSED: $from -> $to"
        fail=1
    else
        if grep -qE 'verification results|simplifies to|not satisfied|assertion failed|possible arithmetic|may not terminate|cannot show|recommendation not met' "$work/verus.out" && ! grep -q 'error\[E' "$work/verus.out"; then
            killed=$((killed + 1))
            echo "refused: $from -> $to"
        else
            echo "refused (NO VERIFICATION RUN: compile or other error): $from -> $to"
            weak=$((weak+1))
        fi
    fi
}

# Each line below plants its bug in `code` (an executable line of rules.rs) unless its group comment says `statement` (a `//@` line).
# Every `from` text occurs exactly once in rules.rs, so the line named is the one that changes (`try` replaces the first match).

# ready, held_back: a parent ignored, a mask read as "all of", a mask read as "any of"
try 'parents & !done == 0' 'parents & done == 0'
try 'parents & !done == 0' 'parents & !done != 0'
try 'running & not_while != 0' 'running | not_while != 0'
# may_start: the first step of a turn refused when it is over budget, a step that fits exactly refused, the order of the
# two tests swapped so the subtraction can run below zero
try 'spent_us == 0 || (spent_us <= budget_us && est_us <= budget_us - spent_us)' '(spent_us <= budget_us && est_us <= budget_us - spent_us)'
try 'est_us <= budget_us - spent_us' 'est_us < budget_us - spent_us'
try 'spent_us == 0 || (spent_us <= budget_us && est_us <= budget_us - spent_us)' 'spent_us == 0 || (est_us <= budget_us - spent_us && spent_us <= budget_us)'
# may_begin, on the body (the four-space indent makes the match the code line, not the ensures): the settle time one
# millisecond late, the deadline one millisecond late, an opened tab not waived, idleness not required
try $'    bumped || (idle && idle_ms >= settle_ms) || now_ms >= deadline_ms' $'    bumped || (idle && idle_ms > settle_ms) || now_ms >= deadline_ms'
try $'    bumped || (idle && idle_ms >= settle_ms) || now_ms >= deadline_ms' $'    bumped || (idle && idle_ms >= settle_ms) || now_ms > deadline_ms'
try $'    bumped || (idle && idle_ms >= settle_ms) || now_ms >= deadline_ms' $'    (idle && idle_ms >= settle_ms) || now_ms >= deadline_ms'
try $'    bumped || (idle && idle_ms >= settle_ms) || now_ms >= deadline_ms' $'    bumped || (idle || idle_ms >= settle_ms) || now_ms >= deadline_ms'
# rank: bumped nodes last, stages that overlap the index (shift 7), a bump smaller than the stages (shift 15), the index
# counted twice
try '(if bumped { 0u32 } else { 1u32 << BUMP_SHIFT })' '(if bumped { 1u32 << BUMP_SHIFT } else { 0u32 })'
try 'pub const STAGE_SHIFT: u32 = 8;' 'pub const STAGE_SHIFT: u32 = 7;'
try 'pub const BUMP_SHIFT: u32 = 16;' 'pub const BUMP_SHIFT: u32 = 15;'
try '        + index as u32' '        + 2 * index as u32'

echo "mutants refused: $killed"
echo "mutants: $killed refused by verification, $weak refused without a verification run"
if [ "${MUTANTS_STRICT:-0}" = "1" ] && [ "$weak" -gt 0 ]; then exit 1; fi
exit "$fail"
