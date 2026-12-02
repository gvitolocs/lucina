#!/usr/bin/env bash
# Shows that boards/fortuna-drive/src/rules.rs is what keeps Verus on it: each line plants one bug in a copy of the shipped
# file, turned into what Verus reads exactly as scripts/verify-shipped.sh does, and Verus must refuse every mutant.
# Run on buildhost from the repo root, under verify-gate: verify-gate -- verification/fortuna-drive/mutants.sh
# (or on buildhost2: verus-remote <a copy holding boards/fortuna-drive/src/rules.rs and this script> env VERUS=verus verification/fortuna-drive/mutants.sh)
set -uo pipefail
verus=${VERUS:-/home/user/tools/verus/verus-x86-linux/verus}
rules=boards/fortuna-drive/src/rules.rs
work=$(mktemp -d "${TMPDIR:-/tmp}/fortuna-drive-mutants.XXXXXX")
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

# piece_end: a piece one byte short, the last piece one byte short
try '        have + PIECE' '        have + PIECE - 1'
try $'    } else {\n        size\n    }\n}' $'    } else {\n        size - 1\n    }\n}'
# range_ok: a range that starts before the file's end, a range that ends early, a server file larger than listed
try 'start == have && last < end' 'start <= have && last < end'
try 'end - last == 1' 'end - last <= 2'
try 'end - last == 1 && total == size' 'end - last == 1 && total >= size'
# length_ok: a short body accepted
try 'length == end - have' 'length <= end - have'
# body_add: one byte past the piece's end accepted
try 'if n > end - have {' 'if n > end - have + 1 {'
# kib, fits: rounded down, one KiB too many, the reserve dropped, a card exactly full refused
try '(bytes + 1023) / 1024' 'bytes / 1024'
try '(bytes + 1023) / 1024' '(bytes + 1024) / 1024'
try 'kib(need) + RESERVE_KB <= free_kb' 'kib(need) <= free_kb'
try 'kib(need) + RESERVE_KB <= free_kb' 'kib(need) + RESERVE_KB < free_kb'
# percent: 99 for a whole file, rounded up (100 before the end)
try '        return 100;' '        return 99;'
try 'let p = done * 100 / total;' 'let p = (done * 100 + total - 1) / total;'
# fold: '[' folded, upper case folded one short
try 'if b >= 65 && b <= 90 {' 'if b >= 65 && b <= 91 {'
try '        b + 32' '        b + 31'
# ends_with_ci: a suffix longer than the name accepted, the comparison started at the name's first byte
try $'    if s.len() > h.len() {\n        return false;' $'    if s.len() > h.len() {\n        return true;'
try 'if fold(h[off + k]) != fold(s[k]) {' 'if fold(h[k]) != fold(s[k]) {'
# under_dir_ci: the folder's last byte not compared, a name that only starts like the folder (`_ndsx`) taken as under it
try 'while k < dir.len()' 'while k + 1 < dir.len()'
try "path.len() == dir.len() || path[dir.len()] == b'/'" "path.len() >= dir.len()"
# ext_start: `.hidden` given an extension, the start one byte early
try 'while i > 1' 'while i > 0'
try '            return i;' '            return i - 1;'

echo "mutants refused: $killed"
echo "mutants: $killed refused by verification, $weak refused without a verification run"
if [ "${MUTANTS_STRICT:-0}" = "1" ] && [ "$weak" -gt 0 ]; then exit 1; fi
exit "$fail"
