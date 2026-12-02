//! Games stored as `<name>.nds` folders. A Drive can hold a game as `Cards/Region/Game One (Europe).nds/Game One
//! (Europe).nds`: a folder named like the game, holding the game file of the same name. On
//! the DSi that looks like a folder and is easy to miss, so Files shows it as the game it holds.
//!
//! - `shows_as_game`: a listing has only a folder's name and its file count, so a folder named like a game that holds
//!   at least one file is *shown* as a game (the game icon, its bytes as the size).
//! - `inner`: once the folder is read, the game is the file of the same name in it. Without one the folder stays a folder.
//! - `local_folder`: where the download goes: the mirrored path *without* the doubled folder, so the game lands at
//!   `sd:/Games/<path>/<name>.nds` and not at `.../<name>.nds/<name>.nds`.
//!
//! No I/O; the shell and the Lucina thread read the folders.

use alloc::string::String;

/// The extensions of games Fortuna lists (lower case, no dot).
pub const EXTS: [&str; 5] = ["nds", "gba", "gbc", "gb", "dsi"];

/// Whether `name` is a game file's name: a game extension after a non-empty stem (`.nds` alone is not a name).
pub fn is_game_name(name: &str) -> bool {
    match name.rsplit_once('.') {
        Some((stem, ext)) => !stem.is_empty() && EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e)),
        None => false,
    }
}

/// Whether a folder in a listing is shown as a game: it is named like a game file and holds a file.
pub fn shows_as_game(folder_name: &str, files: u32) -> bool {
    files > 0 && is_game_name(folder_name)
}

/// The game inside a folder named `folder_name`, from the folder's files (name, size): the index of the one with the
/// same name. A different case counts (FAT and the card do not tell them apart), but only when no file matches exactly.
pub fn inner<'a>(folder_name: &str, files: impl Iterator<Item = &'a str>) -> Option<usize> {
    if !is_game_name(folder_name) {
        return None;
    }
    let mut loose = None;
    for (i, n) in files.enumerate() {
        if n == folder_name {
            return Some(i);
        }
        if loose.is_none() && n.eq_ignore_ascii_case(folder_name) {
            loose = Some(i);
        }
    }
    loose
}

/// `path` (a folder's path in a Drive root, `/`-separated) without a last part equal to `name`: the folder that
/// holds the game as the card should have it. A path that does not end in the game's name is returned as it is.
pub fn local_folder<'a>(path: &'a str, name: &str) -> &'a str {
    let p = path.trim_end_matches('/');
    let (head, last) = match p.rsplit_once('/') {
        Some((h, l)) => (h, l),
        None => ("", p),
    };
    if !name.is_empty() && last == name && is_game_name(name) {
        head
    } else {
        p
    }
}

/// `path` below `base` (both `/`-separated, with or without outer slashes) as the shell shows it: the parts joined
/// with `›`. The folder itself is "". A path not below `base` is shown whole.
pub fn place_below(path: &str, base: &str) -> String {
    let rest = path.trim_matches('/');
    let base = base.trim_matches('/');
    let rest = if base.is_empty() {
        rest
    } else {
        match rest.strip_prefix(base) {
            // only at a part's end: "Games2/x" is not below "Games"
            Some(r) if r.is_empty() || r.starts_with('/') => r.trim_start_matches('/'),
            _ => rest,
        }
    };
    let mut out = String::new();
    for p in rest.split('/').filter(|p| !p.is_empty()) {
        if !out.is_empty() {
            out.push_str(" › ");
        }
        out.push_str(p);
    }
    out
}

/// The path of a folder that is a game, one level up: where its row lives (`a/b/x.nds` -> `a/b`).
pub fn parent(path: &str) -> &str {
    let p = path.trim_end_matches('/');
    p.rsplit_once('/').map_or("", |(h, _)| h)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAME: &str = "Game One (Europe).nds";

    #[test]
    fn game_names() {
        for n in [GAME, "a.GBA", "x.gbc", "y.gb", "z.dsi", "My Game.Nds"] {
            assert!(is_game_name(n), "{n}");
        }
        for n in [
            "",
            ".nds",
            "nds",
            "save.sav",
            "a.nds.part",
            "folder",
            "a.ndsx",
            "a.n",
        ] {
            assert!(!is_game_name(n), "{n}");
        }
    }

    #[test]
    fn a_folder_shows_as_a_game_when_it_is_named_like_one_and_holds_a_file() {
        assert!(shows_as_game(GAME, 1));
        assert!(shows_as_game(GAME, 2));
        assert!(!shows_as_game(GAME, 0));
        assert!(!shows_as_game("Europe", 4572));
        assert!(!shows_as_game("beta", 1));
    }

    #[test]
    fn the_game_is_the_file_with_the_folders_name() {
        let names = ["readme.txt", GAME, "save.sav"];
        assert_eq!(inner(GAME, names.iter().copied()), Some(1));
        // a folder that only looks like a game: nothing of that name inside
        assert_eq!(inner(GAME, ["other.nds", "x.sav"].iter().copied()), None);
        assert_eq!(inner(GAME, core::iter::empty()), None);
        // a folder not named like a game is never one, whatever it holds
        assert_eq!(inner("Europe", ["Europe"].iter().copied()), None);
        // the exact name beats a different case, a different case still counts
        let upper = GAME.to_uppercase();
        assert_eq!(inner(GAME, [upper.as_str(), GAME].iter().copied()), Some(1));
        assert_eq!(inner(GAME, [upper.as_str()].iter().copied()), Some(0));
        // a part of the name is not the name
        assert_eq!(
            inner("a.nds", ["a.nds.part", "b.a.nds"].iter().copied()),
            None
        );
    }

    #[test]
    fn the_doubled_folder_is_dropped_from_the_path() {
        let p = "Roms+Extras/Cards/Region/Game One (Europe).nds";
        assert_eq!(local_folder(p, GAME), "Roms+Extras/Cards/Region");
        assert_eq!(
            local_folder("Roms+Extras/Cards/Region/", GAME),
            "Roms+Extras/Cards/Region"
        );
        assert_eq!(local_folder(GAME, GAME), "");
        // a plain folder, or one that is not this game's, is kept
        assert_eq!(
            local_folder("Roms+Extras/library", GAME),
            "Roms+Extras/library"
        );
        assert_eq!(
            local_folder("Roms+Extras/other.nds", GAME),
            "Roms+Extras/other.nds"
        );
        assert_eq!(local_folder("", GAME), "");
        // only a game's name is dropped
        assert_eq!(local_folder("a/Europe", "Europe"), "a/Europe");
    }

    #[test]
    fn places_are_below_the_folder_searched() {
        assert_eq!(
            place_below("Roms+Extras/Cards/Region", "Roms+Extras"),
            "Cards › Region"
        );
        assert_eq!(place_below("Roms+Extras", "Roms+Extras"), "");
        assert_eq!(place_below("/Games/DS/", ""), "Games › DS");
        assert_eq!(place_below("/Games/DS/", "/Games/"), "DS");
        assert_eq!(place_below("Games2/x", "Games"), "Games2 › x");
        assert_eq!(place_below("a/b", "x"), "a › b");
    }

    #[test]
    fn a_game_folders_parent() {
        assert_eq!(parent("a/b/x.nds"), "a/b");
        assert_eq!(parent("a/b/x.nds/"), "a/b");
        assert_eq!(parent("x.nds"), "");
        assert_eq!(parent(""), "");
    }
}
