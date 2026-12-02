//! The Drive routes Fortuna uses (lucina-media `http.rs`; SecretaryIOS `DriveAPI.swift` reads the same answer):
//!
//! - `GET /v1/media/drive/browse?folder=<root>&path=<p>&offset=<n>&limit=<n>`: a folder's subfolders (on every page)
//!   and one page of its files, with `next_offset` while more follow.
//! - `GET /v1/media/items/{id}/original?download=1`: a file's bytes; Range requests are answered with 206.
//!
//! Every field may be missing on an older server; a missing list is empty, a file without an id or a size is dropped.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use serde_json::Value;

pub const BROWSE: &str = "/v1/media/drive/browse";
/// The Drive root that holds the games: what Home's download button opens.
pub const GAMES: &str = "Games";
/// Files asked for per page: an item's JSON is about 1.5 KB, so a page stays near 40 KB on the DSi's heap.
pub const PAGE: u32 = 25;
/// Entries kept of one folder, however many pages it has.
pub const MAX_ENTRIES: usize = 1000;

/// Percent-encodes a query value (everything but unreserved characters).
fn escape(s: &str, out: &mut String) {
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            const H: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(H[(b >> 4) as usize] as char);
            out.push(H[(b & 15) as usize] as char);
        }
    }
}

pub fn browse_path(root: &str, path: &str, offset: u32, limit: u32) -> String {
    let mut s = String::from(BROWSE);
    s.push_str("?folder=");
    escape(root, &mut s);
    if !path.is_empty() {
        s.push_str("&path=");
        escape(path, &mut s);
    }
    let _ = write!(s, "&offset={offset}&limit={limit}");
    s
}

/// The longest search kept (the shell's field holds 40 bytes).
pub const MAX_QUERY: usize = 64;

/// The words of a query with single spaces between them (what the matching and the server both read).
pub fn words(q: &str) -> String {
    let mut w = String::new();
    for x in q.split_whitespace() {
        if !w.is_empty() {
            w.push(' ');
        }
        w.push_str(x);
    }
    w
}

/// `browse_path` for a search: the words go to `q`, which the server matches against the names in the folder's whole
/// subtree. Each hit comes with the folder it is in (`File::dir`).
pub fn search_path(root: &str, path: &str, words: &str, offset: u32, limit: u32) -> String {
    let mut s = browse_path(root, path, offset, limit);
    let mut w = self::words(words);
    let mut cut = w.len().min(MAX_QUERY);
    while !w.is_char_boundary(cut) {
        cut -= 1;
    }
    w.truncate(cut);
    s.push_str("&q=");
    escape(w.trim_end(), &mut s);
    s
}

/// The server's item ids (`valid_item_id`): 1..128 letters, digits, `_` and `-`.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn download_path(id: &str) -> Option<String> {
    if !valid_id(id) {
        return None;
    }
    let mut s = String::from("/v1/media/items/");
    s.push_str(id);
    s.push_str("/original?download=1");
    Some(s)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Folder {
    pub name: String,
    /// Within the Drive root.
    pub path: String,
    pub files: u32,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct File {
    pub id: String,
    pub name: String,
    pub size: u64,
    /// The folder it is in, within the Drive root (`/`-separated, "" for the root itself). A search shows it.
    pub dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Listing {
    pub root: String,
    pub path: String,
    pub folders: Vec<Folder>,
    pub files: Vec<File>,
    /// Files in the folder (all pages).
    pub total: u32,
    pub next_offset: Option<u32>,
}

fn str_of(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(String::from)
}

fn u64_of(v: &Value, k: &str) -> Option<u64> {
    v.get(k).and_then(Value::as_u64)
}

pub fn parse_browse(body: &[u8]) -> Option<Listing> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let o = v.as_object()?;
    let mut l = Listing {
        root: str_of(&v, "folder").unwrap_or_default(),
        path: str_of(&v, "path").unwrap_or_default(),
        total: u64_of(&v, "total").unwrap_or(0).min(u32::MAX as u64) as u32,
        next_offset: u64_of(&v, "next_offset").and_then(|n| u32::try_from(n).ok()),
        ..Listing::default()
    };
    for f in o
        .get("folders")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(MAX_ENTRIES)
    {
        let (Some(name), Some(path)) = (str_of(f, "name"), str_of(f, "path")) else {
            continue;
        };
        let files = u64_of(f, "files").unwrap_or(0).min(u32::MAX as u64) as u32;
        l.folders.push(Folder {
            name,
            path,
            files,
            bytes: u64_of(f, "bytes").unwrap_or(0),
        });
    }
    for f in o
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(MAX_ENTRIES)
    {
        let Some(id) = str_of(f, "id").filter(|i| valid_id(i)) else {
            continue;
        };
        let Some(size) = u64_of(f, "size") else {
            continue;
        };
        let drive = f.get("drive");
        let name = drive
            .and_then(|d| str_of(d, "name"))
            .or_else(|| str_of(f, "title"));
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            continue;
        };
        // the folder the file is in: the server's `dir`, or its `path` without the name, or the listed folder itself
        let dir = drive
            .and_then(|d| str_of(d, "dir"))
            .or_else(|| {
                drive
                    .and_then(|d| str_of(d, "path"))
                    .map(|p| String::from(p.rsplit_once('/').map_or("", |(h, _)| h)))
            })
            .unwrap_or_else(|| l.path.clone());
        let dir = String::from(dir.trim_matches('/'));
        l.files.push(File {
            id,
            name,
            size,
            dir,
        });
    }
    Some(l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes() {
        assert_eq!(
            browse_path("Games", "", 0, 25),
            "/v1/media/drive/browse?folder=Games&offset=0&limit=25"
        );
        assert_eq!(
            browse_path("Games", "Roms+Extras/a b", 25, 25),
            "/v1/media/drive/browse?folder=Games&path=Roms%2BExtras%2Fa%20b&offset=25&limit=25"
        );
        assert_eq!(
            download_path("it_9-x").as_deref(),
            Some("/v1/media/items/it_9-x/original?download=1")
        );
        assert_eq!(download_path("../x"), None);
        assert_eq!(download_path(""), None);
    }

    #[test]
    fn a_search_asks_the_subtree_with_its_words() {
        assert_eq!(
            search_path("Games", "Roms+Extras/Cards", "  alpha   eur ", 0, 25),
            "/v1/media/drive/browse?folder=Games&path=Roms%2BExtras%2FCards&offset=0&limit=25&q=alpha%20eur"
        );
        assert_eq!(
            search_path("Games", "", "Alphé", 25, 10),
            "/v1/media/drive/browse?folder=Games&offset=25&limit=10&q=Alph%C3%A9"
        );
        let long = "ab ".repeat(100);
        let p = search_path("Games", "", &long, 0, 25);
        assert!(p.split_once("&q=").unwrap().1.replace("%20", " ").len() <= MAX_QUERY);
    }

    #[test]
    fn words_are_single_spaced() {
        assert_eq!(words("  alpha   eur "), "alpha eur");
        assert_eq!(words("   "), "");
    }

    #[test]
    fn a_hits_folder_comes_from_dir_or_path() {
        let b = br#"{"folder":"Games","path":"Roms+Extras","files":[
            {"id":"p1","size":134217728,"drive":{"name":"Game One.nds","path":"Roms+Extras/Cards/Region/Game One.nds/Game One.nds","dir":"Roms+Extras/Cards/Region/Game One.nds"}},
            {"id":"p2","size":9,"drive":{"name":"B.nds","path":"x/y/B.nds"}},
            {"id":"p3","size":9,"title":"C.nds"}]}"#;
        let l = parse_browse(b).unwrap();
        let dirs: alloc::vec::Vec<&str> = l.files.iter().map(|f| f.dir.as_str()).collect();
        assert_eq!(
            dirs,
            [
                "Roms+Extras/Cards/Region/Game One.nds",
                "x/y",
                "Roms+Extras"
            ]
        );
    }

    #[test]
    fn the_games_root_as_production_answers_it() {
        // GET /v1/media/drive/browse?folder=Games&limit=4 on the Secretary server, 2026-11-11 (the coordinator's check)
        let b = br#"{"breadcrumbs":[{"name":"Games","path":""}],"files":[],"folder":"Games","folders":[{"bytes":51539607552,"files":913,"modified":"2026-11-10T09:00:00Z","name":"Roms+Extras","path":"Roms+Extras"}],"next_offset":null,"path":"","total":0}"#;
        let l = parse_browse(b).unwrap();
        assert_eq!(
            (l.root.as_str(), l.path.as_str(), l.total, l.next_offset),
            ("Games", "", 0, None)
        );
        assert_eq!(
            l.folders,
            [Folder {
                name: "Roms+Extras".into(),
                path: "Roms+Extras".into(),
                files: 913,
                bytes: 51_539_607_552
            }]
        );
        assert!(l.files.is_empty());
    }

    #[test]
    fn files_take_their_drive_name_and_bad_ones_are_dropped() {
        let b = br#"{"folder":"Games","path":"Roms+Extras","folders":[{"name":"x"}],"total":913,"next_offset":25,"files":[
            {"id":"a1","title":"t.nds","size":8388608,"drive":{"name":"Alpha One.nds"},"urls":{"download":"/x"}},
            {"id":"a2","title":"Beta.nds","size":1024},
            {"id":"../a3","title":"bad.nds","size":5},
            {"id":"a4","title":"nosize.nds"},
            {"id":"a5","size":5,"drive":{"name":""}}]}"#;
        let l = parse_browse(b).unwrap();
        assert_eq!((l.total, l.next_offset), (913, Some(25)));
        assert!(l.folders.is_empty());
        assert_eq!(
            l.files,
            [
                File {
                    id: "a1".into(),
                    name: "Alpha One.nds".into(),
                    size: 8_388_608,
                    dir: "Roms+Extras".into()
                },
                File {
                    id: "a2".into(),
                    name: "Beta.nds".into(),
                    size: 1024,
                    dir: "Roms+Extras".into()
                }
            ]
        );
        assert_eq!(parse_browse(b"[]"), None);
        assert_eq!(parse_browse(b"{"), None);
        assert_eq!(parse_browse(b"{}"), Some(Listing::default()));
    }
}
