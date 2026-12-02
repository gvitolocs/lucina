// The integer rules under Fortuna's Drive downloads: where the next piece ends, whether a 206's Content-Range and
// Content-Length are exactly the piece asked for, how much a piece's body may add to the file, whether a file fits the
// card, and the percentage shown. Verus checks this very file: `//@` lines hold the proof, see
// scripts/verify-shipped.sh (D-011). `piece.rs` and the kernel's `drive.rs` call these functions and keep no copy of
// the rules.
//
// The byte rules under deleting a game from the card (`delete.rs`): whether a name ends with a suffix or a path lies
// under a folder, ASCII case folded as FAT does, and where a file name's extension starts.
//
// Not proved: reading the Content-Range text (`piece::parse_range`, unit tests), writing the Range header
// (`piece::range_value`, unit tests), the browse JSON (`api.rs`), which names and folders `delete.rs` refuses (its lists and
// path checks, unit tests), and that `MAX_FILE` is `i32::MAX`: the callers meet the `requires` of `percent` and `fits`
// because the kernel's file size answers from a C `int` (`library::file_size`), which that equality ties to.

/// One Range request asks for at most this many bytes (256 KiB): a piece takes a few seconds on the DSi, so chat and
/// agents still get their turns, and a cut connection loses at most one piece.
pub const PIECE: u64 = 256 * 1024;
/// The largest file Fortuna downloads: 2 GiB less a byte (the card's FAT32 holds 4 GiB, the kernel's file size
/// call answers in an `i32`).
pub const MAX_FILE: u64 = 0x7fff_ffff;
/// Kept free on the card after a download, in KiB: the games cache, the log, a screenshot.
pub const RESERVE_KB: u64 = 4096;

/// The end (exclusive) of the piece that starts at `have` of a `size`-byte file.
pub fn piece_end(have: u64, size: u64) -> u64 //@ret
//@ requires have <= size,
//@ ensures
//@     have <= ret <= size,
//@     ret - have <= PIECE,
//@     ret == size || ret - have == PIECE,
//@     have < size ==> have < ret,
{
    if size - have > PIECE {
        have + PIECE
    } else {
        size
    }
}

/// Whether a 206's `Content-Range: bytes start-last/total` is the piece `have..end` of a `size`-byte file: it starts
/// where the file on the card ends, its last byte is the one before `end`, and the server's file is the size the
/// listing said.
pub fn range_ok(have: u64, end: u64, size: u64, start: u64, last: u64, total: u64) -> bool //@ret
//@ ensures ret == (start == have && last as int + 1 == end as int && total == size),
{
    start == have && last < end && end - last == 1 && total == size
}

/// Whether an answer's Content-Length is the `have..end` piece's length.
pub fn length_ok(length: u64, have: u64, end: u64) -> bool //@ret
//@ requires have <= end,
//@ ensures ret == (length as int == end as int - have as int),
{
    length == end - have
}

/// The file's length after `n` more body bytes, or `None` when they would run past `end`: a piece never writes a
/// byte it did not ask for.
pub fn body_add(have: u64, n: u64, end: u64) -> Option<u64> //@ret
//@ requires have <= end,
//@ ensures
//@     ret.is_some() == (have as int + n as int <= end as int),
//@     ret.is_some() ==> ret.unwrap() as int == have as int + n as int,
{
    if n > end - have {
        return None;
    }
    Some(have + n)
}

/// KiB that `bytes` take, rounded up.
pub fn kib(bytes: u64) -> u64 //@ret
//@ requires bytes <= MAX_FILE,
//@ ensures bytes as int <= ret as int * 1024 < bytes as int + 1024,
{
    (bytes + 1023) / 1024
}

/// Whether the `need` bytes still missing fit on a card with `free_kb` free, keeping `RESERVE_KB` free afterwards.
pub fn fits(need: u64, free_kb: u64) -> bool //@ret
//@ requires need <= MAX_FILE,
//@ ensures ret == (need as int + RESERVE_KB as int * 1024 <= free_kb as int * 1024),
{
    kib(need) + RESERVE_KB <= free_kb
}

/// The percentage shown for `done` of `total` bytes, rounded down: 100 only once the file is whole.
pub fn percent(done: u64, total: u64) -> u32 //@ret
//@ requires done <= total <= MAX_FILE,
//@ ensures
//@     ret <= 100,
//@     (ret == 100) == (done == total),
//@     done < total ==> ret as int == done as int * 100 / total as int,
{
    if done == total {
        return 100;
    }
    //@ assert(done as int * 100 / total as int <= 99) by (nonlinear_arith) requires 0 <= done < total;
    let p = done * 100 / total;
    p as u32
}

//@ // FAT's ASCII case fold of one byte.
//@ pub open spec fn fold_spec(b: u8) -> u8 { if 65 <= b && b <= 90 { (b + 32) as u8 } else { b } }

/// ASCII upper case to lower case; every other byte unchanged (FAT folds names this way, the DSi's are ASCII).
pub fn fold(b: u8) -> u8 //@ret
//@ ensures ret == fold_spec(b),
{
    if b >= 65 && b <= 90 {
        b + 32
    } else {
        b
    }
}

/// Whether `h` ends with `s`, ASCII case ignored.
pub fn ends_with_ci(h: &[u8], s: &[u8]) -> bool //@ret
//@ ensures ret == (s@.len() <= h@.len()
//@     && forall|k: int| 0 <= k < s@.len() ==> fold_spec(#[trigger] s@[k]) == fold_spec(h@[h@.len() - s@.len() + k])),
{
    if s.len() > h.len() {
        return false;
    }
    let off = h.len() - s.len();
    let mut k: usize = 0;
    while k < s.len()
    //@ invariant
    //@     s@.len() <= h@.len() <= usize::MAX, off == h@.len() - s@.len(), k <= s@.len(),
    //@     forall|j: int| 0 <= j < k ==> fold_spec(#[trigger] s@[j]) == fold_spec(h@[off + j]),
    //@ decreases s@.len() - k,
    {
        if fold(h[off + k]) != fold(s[k]) {
            //@ assert(fold_spec(s@[k as int]) != fold_spec(h@[h@.len() - s@.len() + k]));
            return false;
        }
        k += 1;
    }
    true
}

/// Whether `path` is the folder `dir` or lies under it: it starts with `dir` (ASCII case ignored) and the next byte,
/// if any, is a '/'. So `sd:/_ndsx/a.nds` is not under `sd:/_nds`, and `sd:/_NDS/a.nds` is.
pub fn under_dir_ci(path: &[u8], dir: &[u8]) -> bool //@ret
//@ ensures ret == (dir@.len() <= path@.len()
//@     && (forall|k: int| 0 <= k < dir@.len() ==> fold_spec(#[trigger] dir@[k]) == fold_spec(path@[k]))
//@     && (path@.len() == dir@.len() || path@[dir@.len() as int] == 47u8)),
{
    if dir.len() > path.len() {
        return false;
    }
    let mut k: usize = 0;
    while k < dir.len()
    //@ invariant
    //@     dir@.len() <= path@.len(), k <= dir@.len(),
    //@     forall|j: int| 0 <= j < k ==> fold_spec(#[trigger] dir@[j]) == fold_spec(path@[j]),
    //@ decreases dir@.len() - k,
    {
        if fold(path[k]) != fold(dir[k]) {
            //@ assert(fold_spec(dir@[k as int]) != fold_spec(path@[k as int]));
            return false;
        }
        k += 1;
    }
    path.len() == dir.len() || path[dir.len()] == b'/'
}

/// Where the extension of the file name `name` starts: the index after its last '.', or `name.len()` when it has no
/// '.' or its only one is the first byte (`.hidden` has no extension).
pub fn ext_start(name: &[u8]) -> usize //@ret
//@ ensures
//@     (ret == name@.len() && forall|j: int| 1 <= j < name@.len() ==> #[trigger] name@[j] != 46u8)
//@     || (2 <= ret <= name@.len() && name@[ret - 1] == 46u8
//@         && forall|j: int| ret <= j < name@.len() ==> #[trigger] name@[j] != 46u8),
{
    let mut i = name.len();
    while i > 1
    //@ invariant
    //@     i <= name@.len(),
    //@     forall|j: int| i <= j < name@.len() ==> #[trigger] name@[j] != 46u8,
    //@ decreases i,
    {
        if name[i - 1] == b'.' {
            return i;
        }
        i -= 1;
    }
    name.len()
}
