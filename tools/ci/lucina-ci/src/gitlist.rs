//! The changed-file lists git hands out, read the way git writes them for a machine: `-z`.
//!
//! Without `-z` a name holding a non-ASCII byte, a quote, a backslash or a control character comes back C-quoted
//! (`"\303\246.md"`), and a name that is not valid UTF-8 is mangled by the decode. Neither is a path anything can open, so a
//! step that drops what does not exist sees no file at all and says nothing (finding GATE-42). With `-z` a name is the raw
//! bytes between two NULs, quoted by nothing.
//!
//! A name that is valid UTF-8 flows on as a `String`, as every reader here has always taken it. A name that is not is
//! carried as bytes: `check-fast` still gives it to the secret scan, and every other caller refuses the run naming it.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStringExt;

/// git's `-z` output cut into records: every NUL ends one, so the piece after the last NUL is empty and is not a record.
/// An empty record in the middle of the stream stays, because for `merge-tree` that is what ends its list of names.
pub fn records(out: &[u8]) -> Vec<&[u8]> {
    let mut v: Vec<&[u8]> = out.split(|b| *b == 0).collect();
    if v.last().is_some_and(|r| r.is_empty()) {
        v.pop();
    }
    v
}

/// A `-z` name list cut where a program that reads both kinds needs it: the names that are valid UTF-8 as `String`, the
/// rest as raw bytes, in the order git listed them. A name list holds no sections, so an empty record in one is nothing.
pub fn split(out: &[u8]) -> (Vec<String>, Vec<OsString>) {
    let mut names = Vec::new();
    let mut raw = Vec::new();
    for r in records(out).into_iter().filter(|r| !r.is_empty()) {
        match name(r) {
            Ok(s) => names.push(s),
            Err(n) => raw.push(n),
        }
    }
    (names, raw)
}

/// One record of a name list: the path as text, or the bytes it is when no text can hold them.
pub fn name(record: &[u8]) -> Result<String, OsString> {
    match std::str::from_utf8(record) {
        Ok(s) => Ok(s.to_string()),
        Err(_) => Err(OsString::from_vec(record.to_vec())),
    }
}

/// A `-z` name list that every reader of it must be able to open: the names as `String`, or a refusal naming each one that
/// is not valid UTF-8. Nothing is dropped on the way.
pub fn as_strings(out: &[u8], what: &str) -> Result<Vec<String>, String> {
    let (names, raw) = split(out);
    if raw.is_empty() {
        return Ok(names);
    }
    Err(not_utf8(&raw, what))
}

/// The refusal of a list that holds a name no `String` can carry.
pub fn not_utf8(raw: &[OsString], what: &str) -> String {
    let names: Vec<String> = raw.iter().map(|n| show(n.as_os_str())).collect();
    format!(
        "{what}: {} is not valid UTF-8; this command reads only paths that are",
        names.join(", ")
    )
}

/// A name for a message: itself when it is valid UTF-8, its bytes escaped when it is not, so the reader can tell which
/// name is meant.
pub fn show(name: &OsStr) -> String {
    match name.to_str() {
        Some(s) => s.to_string(),
        None => format!("{name:?}"),
    }
}

/// The `check-fast` line that says where a changed name went: the secret scan reads its bytes, and a step that takes
/// `String` paths never sees it.
pub fn only_secrets(name: &OsStr) -> String {
    format!("{}: not UTF-8; only the secret scan reads it", show(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(bytes: &[u8]) -> OsString {
        OsString::from_vec(bytes.to_vec())
    }

    #[test]
    fn records_cuts_at_every_nul_and_drops_the_last_empty_one() {
        assert_eq!(records(b"a\0b\0"), vec![&b"a"[..], b"b"]);
        assert_eq!(records(b"a\0b"), vec![&b"a"[..], b"b"]);
        assert_eq!(records(b""), Vec::<&[u8]>::new());
        assert_eq!(records(b"\0"), vec![&b""[..]]);
        // the empty record merge-tree writes to end its list of names is a record like any other
        assert_eq!(records(b"t\0a\0\0m\0"), vec![&b"t"[..], b"a", b"", b"m"]);
    }

    /// The names `core.quotepath` makes git quote — a byte outside ASCII, a quote, a backslash, a control character —
    /// are the paths under `-z`.
    #[test]
    fn a_name_git_writes_quoted_survives_under_z() {
        let (names, raw) = split(b"\xc3\xa6.md\0quote\".md\0back\\slash.txt\0tab\tfile.txt\0");
        assert_eq!(raw, Vec::<OsString>::new());
        assert_eq!(
            names,
            vec![
                "æ.md".to_string(),
                "quote\".md".to_string(),
                "back\\slash.txt".to_string(),
                "tab\tfile.txt".to_string(),
            ]
        );
    }

    #[test]
    fn split_keeps_a_name_that_is_not_utf8_as_bytes() {
        let (names, raw) = split(b"ok.txt\0bad\xff.txt\0last.md\0");
        assert_eq!(names, vec!["ok.txt".to_string(), "last.md".to_string()]);
        assert_eq!(raw, vec![os(b"bad\xff.txt")]);
    }

    #[test]
    fn as_strings_refuses_the_name_that_is_not_utf8_and_names_it() {
        let e = as_strings(b"ok.txt\0bad\xff.txt\0", "git diff main HEAD").unwrap_err();
        assert!(e.starts_with("git diff main HEAD: "), "{e}");
        assert!(e.contains("\"bad\\xFF.txt\""), "{e}");
        assert!(e.contains("not valid UTF-8"), "{e}");
        assert_eq!(
            as_strings(b"ok.txt\0\xc3\xa6.md\0", "git diff").unwrap(),
            vec!["ok.txt".to_string(), "æ.md".to_string()]
        );
    }

    #[test]
    fn show_prints_a_utf8_name_and_escapes_the_other() {
        assert_eq!(show(OsStr::new("ok.txt")), "ok.txt");
        assert_eq!(show(&os(b"bad\xff.txt")), "\"bad\\xFF.txt\"");
    }

    #[test]
    fn the_check_fast_line_names_the_escaped_path_and_where_it_went() {
        assert_eq!(
            only_secrets(&os(b"bad\xff.txt")),
            "\"bad\\xFF.txt\": not UTF-8; only the secret scan reads it"
        );
    }
}
