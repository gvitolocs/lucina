//! A download in Range pieces (RFC 9110 14): Fortuna asks for `bytes=have-(end-1)` and takes the answer only when it
//! is that piece of the file the listing named. The server (lucina-media's `original`, tower-http's ServeFile) answers
//! a Range with 206, a range past the end with 416 and `bytes */size`.
//! A file the card already has whole is never asked for: the kernel stops when `have == size`.

use alloc::string::String;
use core::fmt::Write;

use crate::rules;

/// What to do with an answer to a piece's request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// 206 for exactly the piece: its body is bytes `have..end` of the file.
    Piece,
    /// 200 with the whole file (the server ignored the Range): the part file starts again from nothing and the body
    /// is all of it.
    Whole,
    /// 416 or a range that does not fit: the part file is not this file. Start again from nothing.
    Restart,
    /// Anything else: an error, a wrong size. Nothing is written.
    Refuse,
}

/// The Range header's value for `have..end`.
pub fn range_value(have: u64, end: u64) -> String {
    let mut s = String::new();
    let _ = write!(s, "bytes={}-{}", have, end.saturating_sub(1));
    s
}

fn number(v: &[u8]) -> Option<u64> {
    if v.is_empty() || v.len() > 19 {
        return None;
    }
    let mut n: u64 = 0;
    for &b in v {
        if !b.is_ascii_digit() {
            return None;
        }
        n = n * 10 + (b - b'0') as u64;
    }
    Some(n)
}

/// `bytes start-last/total` as `(Some((start, last)), total)`, or `bytes */total` as `(None, total)`. An unknown
/// total (`*`) or anything else is `None`: Fortuna only takes ranges it can check.
pub fn parse_range(v: &[u8]) -> Option<(Option<(u64, u64)>, u64)> {
    let v = v.strip_prefix(b"bytes ")?;
    let slash = v.iter().position(|&b| b == b'/')?;
    let (span, total) = (&v[..slash], number(&v[slash + 1..])?);
    if span == b"*" {
        return Some((None, total));
    }
    let dash = span.iter().position(|&b| b == b'-')?;
    let (start, last) = (number(&span[..dash])?, number(&span[dash + 1..])?);
    if start > last || last >= total {
        return None;
    }
    Some((Some((start, last)), total))
}

/// Judges the answer to the request for `have..end` of a `size`-byte file: its status, its Content-Length and its
/// Content-Range (raw header values).
pub fn check(
    status: u16,
    have: u64,
    end: u64,
    size: u64,
    length: Option<u32>,
    range: Option<&[u8]>,
) -> Answer {
    if have >= end || end > size || size > rules::MAX_FILE {
        return Answer::Refuse;
    }
    match status {
        206 => {
            let (Some((Some((start, last)), total)), Some(n)) =
                (range.and_then(parse_range), length)
            else {
                return Answer::Refuse;
            };
            if rules::range_ok(have, end, size, start, last, total)
                && rules::length_ok(n as u64, have, end)
            {
                Answer::Piece
            } else if total != size {
                // the file on the server is not the one listed
                Answer::Refuse
            } else {
                Answer::Restart
            }
        }
        200 => {
            if length.is_some_and(|n| n as u64 == size) {
                Answer::Whole
            } else {
                Answer::Refuse
            }
        }
        416 => match range.and_then(parse_range) {
            Some((None, total)) if total == size => Answer::Restart,
            _ => Answer::Refuse,
        },
        _ => Answer::Refuse,
    }
}

/// A piece's body as it arrives: how much the file holds, never past the piece's end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub have: u64,
    pub end: u64,
}

impl Progress {
    /// Takes `n` more bytes; false (and nothing taken) when they would pass the end.
    pub fn take(&mut self, n: usize) -> bool {
        if self.have > self.end || self.end > rules::MAX_FILE || n as u64 > rules::MAX_FILE {
            return false;
        }
        match rules::body_add(self.have, n as u64, self.end) {
            Some(v) => {
                self.have = v;
                true
            }
            None => false,
        }
    }

    pub fn done(&self) -> bool {
        self.have == self.end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1024 * 1024;

    #[test]
    fn pieces_cover_the_file_once() {
        let size = 3 * MB + 17;
        let (mut have, mut n) = (0u64, 0);
        while have < size {
            let end = rules::piece_end(have, size);
            assert!(end - have <= rules::PIECE);
            have = end;
            n += 1;
        }
        assert_eq!((have, n), (size, 13));
        assert_eq!(range_value(0, rules::PIECE), "bytes=0-262143");
    }

    #[test]
    fn content_range_is_read_strictly() {
        assert_eq!(parse_range(b"bytes 0-99/1000"), Some((Some((0, 99)), 1000)));
        assert_eq!(parse_range(b"bytes */1000"), Some((None, 1000)));
        for bad in [
            &b"bytes 0-99/*"[..],
            b"bytes 99-0/1000",
            b"bytes 0-1000/1000",
            b"items 0-1/2",
            b"bytes 0-/9",
            b"bytes -1/9",
            b"bytes 0-1/99999999999999999999",
            b"bytes +0-1/9",
        ] {
            assert_eq!(parse_range(bad), None, "{:?}", core::str::from_utf8(bad));
        }
    }

    #[test]
    fn only_the_asked_piece_is_taken() {
        let size = 600_000;
        let end = rules::piece_end(262_144, size);
        let ok = b"bytes 262144-524287/600000";
        assert_eq!(
            check(206, 262_144, end, size, Some(262_144), Some(ok)),
            Answer::Piece
        );
        // a wrong length, a shifted start, a wrong last byte
        assert_eq!(
            check(206, 262_144, end, size, Some(262_143), Some(ok)),
            Answer::Restart
        );
        assert_eq!(
            check(
                206,
                262_144,
                end,
                size,
                Some(262_144),
                Some(b"bytes 262143-524286/600000")
            ),
            Answer::Restart
        );
        assert_eq!(
            check(
                206,
                262_144,
                end,
                size,
                Some(100),
                Some(b"bytes 262144-262243/600000")
            ),
            Answer::Restart
        );
        // another file on the server, no header, no length
        assert_eq!(
            check(
                206,
                262_144,
                end,
                size,
                Some(262_144),
                Some(b"bytes 262144-524287/600001")
            ),
            Answer::Refuse
        );
        assert_eq!(
            check(206, 262_144, end, size, Some(262_144), None),
            Answer::Refuse
        );
        assert_eq!(
            check(206, 262_144, end, size, None, Some(ok)),
            Answer::Refuse
        );
    }

    #[test]
    fn whole_answers_errors_and_the_end() {
        assert_eq!(check(200, 0, 1000, 1000, Some(1000), None), Answer::Whole);
        assert_eq!(check(200, 500, 1000, 1000, Some(1000), None), Answer::Whole);
        assert_eq!(check(200, 0, 1000, 1000, Some(999), None), Answer::Refuse);
        assert_eq!(check(200, 0, 1000, 1000, None, None), Answer::Refuse);
        assert_eq!(
            check(416, 999, 1000, 1000, None, Some(b"bytes */1000")),
            Answer::Restart
        );
        assert_eq!(
            check(416, 999, 1000, 1000, None, Some(b"bytes */5")),
            Answer::Refuse
        );
        assert_eq!(check(404, 0, 1000, 1000, Some(10), None), Answer::Refuse);
        assert_eq!(
            check(206, 1000, 1000, 1000, Some(0), Some(b"bytes */1000")),
            Answer::Refuse
        );
        assert_eq!(
            check(200, 0, 10, rules::MAX_FILE + 1, Some(10), None),
            Answer::Refuse
        );
    }

    #[test]
    fn a_body_never_runs_past_its_piece() {
        let mut p = Progress {
            have: 100,
            end: 200,
        };
        assert!(p.take(60));
        assert!(!p.take(41));
        assert_eq!(p.have, 160);
        assert!(p.take(40));
        assert!(p.done());
        assert!(!p.take(1));
    }

    #[test]
    fn free_space_and_percent() {
        assert!(rules::fits(1024, 4097));
        assert!(!rules::fits(1025, 4097));
        assert!(!rules::fits(0, 4095));
        assert_eq!(rules::kib(0), 0);
        assert_eq!(rules::kib(1), 1);
        assert_eq!(rules::percent(0, 0), 100);
        assert_eq!(rules::percent(0, 10), 0);
        assert_eq!(rules::percent(999, 1000), 99);
        assert_eq!(rules::percent(1000, 1000), 100);
        assert_eq!(rules::percent(rules::MAX_FILE - 1, rules::MAX_FILE), 99);
        assert_eq!(rules::body_add(5, 5, 10), Some(10));
        assert_eq!(rules::body_add(5, 6, 10), None);
    }

    /// The callers of `percent` and `fits` meet their `requires` because a file's size comes from the kernel's
    /// `file_size`, which answers from a C `int`: `MAX_FILE` is exactly what that can answer.
    #[test]
    fn max_file_is_what_the_kernel_file_size_can_answer() {
        assert_eq!(rules::MAX_FILE, i32::MAX as u64);
    }

    /// What `range_value` asks for and `parse_range` reads back are the same piece, and the rules accept it: the text
    /// the request writes is the text the answer can carry, at the ends of the range that matter.
    #[test]
    fn the_range_asked_for_is_the_range_accepted() {
        for (have, end, size) in [
            (0, 1, 1),
            (0, rules::PIECE, 3 * rules::PIECE),
            (rules::PIECE, 2 * rules::PIECE, 2 * rules::PIECE + 5),
            (rules::MAX_FILE - 1, rules::MAX_FILE, rules::MAX_FILE),
        ] {
            let asked = range_value(have, end);
            let span = asked.strip_prefix("bytes=").unwrap();
            let reply = format!("bytes {span}/{size}");
            let Some((Some((start, last)), total)) = parse_range(reply.as_bytes()) else {
                panic!("{reply} does not read back as a range");
            };
            assert!(
                rules::range_ok(have, end, size, start, last, total),
                "{reply}: range_ok({have}, {end}, {size}, {start}, {last}, {total})"
            );
            assert!(
                rules::length_ok(end - have, have, end),
                "{reply}: length_ok({}, {have}, {end})",
                end - have
            );
        }
    }
}
