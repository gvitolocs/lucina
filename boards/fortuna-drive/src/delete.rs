//! Whether a game file on the card may be deleted, and which files beside it are its saves.
//!
//! Games are moved from the Drive to the DSi and deleted there, keeping the saves: Fortuna deletes only the
//! game file itself, never anything beside it. `check_delete` refuses, in this order: a path that is not a plain card
//! path, the file Drive is downloading (or its `.part`), a file Fortuna or the card's system needs, and anything that
//! is not a game (`.sav`, `.ini` and the rest are never deletable). Case is ignored throughout, as FAT does.
//!
//! The byte rules (suffix, folder and extension) are `rules::ends_with_ci`, `rules::under_dir_ci` and
//! `rules::ext_start`, proved by Verus; this file holds the lists and the path checks (unit tests).

use crate::rules::{ends_with_ci, ext_start, under_dir_ci};

/// Why a delete is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    NotAGame,
    System,
    Downloading,
    BadPath,
}

impl Refusal {
    /// One short line for the dialog.
    pub fn text(self) -> &'static str {
        match self {
            Refusal::NotAGame => "Only game files can be deleted here.",
            Refusal::System => "Fortuna and the card's system need this file.",
            Refusal::Downloading => "It is downloading now.",
            Refusal::BadPath => "This file can't be deleted.",
        }
    }
}

/// The card root every path starts with.
const ROOT: &str = "sd:/";

/// File names the card's boot chain, Fortuna or its tools need, wherever they lie.
const SYSTEM_NAMES: [&[u8]; 4] = [b"boot.nds", b"unlaunch.dsi", b"godmode9i.nds", b"ftpd.nds"];

/// Name prefixes of Fortuna's own files (FORTUNA.NDS, FORTUNA.LOG, ...) and the calibration files, anywhere.
const SYSTEM_PREFIXES: [&[u8]; 2] = [b"fortuna.", b"calib."];

/// Folders at the card root that hold the system, the loaders, Fortuna's state, GodMode9i's and the saves.
const SYSTEM_DIRS: [&[u8]; 7] = [
    b"sd:/_nds",
    b"sd:/_gba",
    b"sd:/_fortuna",
    b"sd:/gm9i",
    b"sd:/private",
    b"sd:/saves",
    b"sd:/DT304D036A0C71FE2C",
];

/// Extensions of the game files that may be deleted.
const GAME_EXTS: [&[u8]; 5] = [b"nds", b"gba", b"gbc", b"gb", b"dsi"];

/// The suffix of a download not finished yet.
const PART: &[u8] = b".part";

/// Whether `a` and `b` are the same bytes, ASCII case ignored.
fn eq_ci(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && ends_with_ci(a, b)
}

/// Whether `h` starts with `p`, ASCII case ignored.
fn starts_with_ci(h: &[u8], p: &[u8]) -> bool {
    h.len() >= p.len() && ends_with_ci(&h[..p.len()], p)
}

/// The file name: what follows the last '/'.
fn file_name(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|&b| b == b'/') {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

/// `name` split at its extension: the stem and the extension, or `None` when it has none.
fn split_ext(name: &[u8]) -> Option<(&[u8], &[u8])> {
    let e = ext_start(name);
    if e < name.len() {
        Some((&name[..e - 1], &name[e..]))
    } else {
        None
    }
}

/// Whether `path` is a plain card path to a file: under "sd:/", a non-empty name, no empty, "." or ".." part, no
/// backslash or NUL.
fn path_ok(path: &[u8]) -> bool {
    if !path.starts_with(ROOT.as_bytes()) {
        return false;
    }
    let rest = &path[ROOT.len()..];
    if rest.is_empty() || rest.ends_with(b"/") {
        return false;
    }
    if rest.iter().any(|&b| b == b'\\' || b == 0) {
        return false;
    }
    // An empty part ("sd://_nds/x.nds") would slip past the root folder check below.
    rest.split(|&b| b == b'/')
        .all(|seg| !seg.is_empty() && seg != b"." && seg != b"..")
}

/// Whether `path` is the download `d` or its `.part`.
fn is_download(path: &[u8], d: &[u8]) -> bool {
    if eq_ci(path, d) {
        return true;
    }
    path.len() == d.len() + PART.len() && ends_with_ci(path, PART) && eq_ci(&path[..d.len()], d)
}

/// Whether `path` (already a plain card path) is a file Fortuna or the card's system needs.
fn is_system(path: &[u8]) -> bool {
    let name = file_name(path);
    SYSTEM_NAMES.iter().any(|s| eq_ci(name, s))
        || SYSTEM_PREFIXES.iter().any(|p| starts_with_ci(name, p))
        || SYSTEM_DIRS.iter().any(|d| under_dir_ci(path, d))
}

/// Whether the file name `name` has a game's extension.
fn is_game(name: &[u8]) -> bool {
    match split_ext(name) {
        Some((_, ext)) => GAME_EXTS.iter().any(|g| eq_ci(ext, g)),
        None => false,
    }
}

/// Whether the card file `path` ("sd:/..." with '/' separators) may be deleted. `downloading`: the card path of the
/// Drive download under way, if any (its `.part` counts too).
pub fn check_delete(path: &str, downloading: Option<&str>) -> Result<(), Refusal> {
    let p = path.as_bytes();
    if !path_ok(p) {
        return Err(Refusal::BadPath);
    }
    if let Some(d) = downloading {
        if is_download(p, d.as_bytes()) {
            return Err(Refusal::Downloading);
        }
    }
    if is_system(p) {
        return Err(Refusal::System);
    }
    if !is_game(file_name(p)) {
        return Err(Refusal::NotAGame);
    }
    Ok(())
}

/// Whether `other` (a file name in the same folder as the game file `game`) is one of that game's saves or settings:
/// same stem (case-insensitive) and an extension that is `sav`, starts with `sav` (sav1, sav0, savx...), or is `ini`.
/// `game` may be a name or a whole card path.
pub fn is_save_beside(game: &str, other: &str) -> bool {
    let game_name = file_name(game.as_bytes());
    let stem = match split_ext(game_name) {
        Some((stem, _)) => stem,
        None => game_name,
    };
    match split_ext(other.as_bytes()) {
        Some((other_stem, ext)) => {
            eq_ci(stem, other_stem) && (starts_with_ci(ext, b"sav") || eq_ci(ext, b"ini"))
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(p: &str) {
        assert_eq!(check_delete(p, None), Ok(()), "{p}");
    }

    fn refused(p: &str, r: Refusal) {
        assert_eq!(check_delete(p, None), Err(r), "{p}");
    }

    #[test]
    fn games_anywhere_are_deletable() {
        ok("sd:/game.nds");
        ok("sd:/Games/Alpha One.nds");
        ok("sd:/roms/gba/Beta.gba");
        ok("sd:/.hidden/x.nds");
        ok("sd:/a.b.c.nds");
    }

    #[test]
    fn every_game_extension_both_cases() {
        for ext in ["nds", "gba", "gbc", "gb", "dsi"] {
            ok(&format!("sd:/Games/x.{ext}"));
            ok(&format!("sd:/Games/x.{}", ext.to_ascii_uppercase()));
        }
        ok("sd:/Games/x.Nds");
    }

    #[test]
    fn saves_and_other_files_are_not_games() {
        for name in [
            "x.sav",
            "x.sav1",
            "x.ini",
            "x.SAV",
            "x.Sav0",
            "x.txt",
            "x.nds.sav",
            "x",
            "x.",
            ".nds",
            "x.ndsx",
            "x.nd",
            "x.part",
            "x.nds.part",
        ] {
            refused(&format!("sd:/Games/{name}"), Refusal::NotAGame);
        }
    }

    #[test]
    fn bad_paths() {
        for p in [
            "",
            "sd:",
            "sd:/",
            "Sd:/x.nds",
            "/x.nds",
            "x.nds",
            "fat:/x.nds",
            "sd:/Games/",
            "sd:/Games/x.nds/",
            "sd:/./x.nds",
            "sd:/../x.nds",
            "sd:/Games/../boot.nds",
            "sd:/Games/./x.nds",
            "sd:/Games/..",
            "sd:/Games/.",
            "sd:/Games\\x.nds",
            "sd:/Games/x\0.nds",
            "sd://x.nds",
            "sd://_nds/x.nds",
            "sd:/Games//x.nds",
        ] {
            refused(p, Refusal::BadPath);
        }
    }

    #[test]
    fn system_names_anywhere_any_case() {
        for p in [
            "sd:/boot.nds",
            "sd:/BOOT.NDS",
            "sd:/Boot.nds",
            "sd:/Games/boot.nds",
            "sd:/UNLAUNCH.DSI",
            "sd:/x/unlaunch.dsi",
            "sd:/GodMode9i.nds",
            "sd:/ftpd.nds",
            "sd:/FTPD.NDS",
            "sd:/FORTUNA.NDS",
            "sd:/fortuna.nds",
            "sd:/Games/fortuna.nds",
            "sd:/Games/Fortuna.gba",
            "sd:/CALIB.NDS",
            "sd:/deep/er/calib.gb",
        ] {
            refused(p, Refusal::System);
        }
        // Only the exact names and the prefixes with their dot count.
        ok("sd:/boot2.nds");
        ok("sd:/Fortunate.nds");
        ok("sd:/calibration.nds");
        ok("sd:/myboot.nds");
    }

    #[test]
    fn system_folders_at_the_root_only() {
        for p in [
            "sd:/_nds/x.nds",
            "sd:/_NDS/x.nds",
            "sd:/_nds/sub/x.nds",
            "sd:/_gba/x.gba",
            "sd:/_fortuna/x.nds",
            "sd:/_Fortuna/x.nds",
            "sd:/gm9i/x.nds",
            "sd:/GM9I/x.nds",
            "sd:/private/ds/app/x.dsi",
            "sd:/saves/x.nds",
            "sd:/Saves/x.sav",
            "sd:/DT304D036A0C71FE2C/x.nds",
            "sd:/dt304d036a0c71fe2c/x.nds",
        ] {
            refused(p, Refusal::System);
        }
        // Segment-exact: a folder whose name only starts like a system one is not that folder.
        ok("sd:/_ndsx/game.nds");
        ok("sd:/_nds2/game.nds");
        ok("sd:/savesold/game.nds");
        ok("sd:/privateer/game.nds");
        // Only the root's folders count.
        ok("sd:/Games/_nds/game.nds");
        ok("sd:/Games/saves/game.nds");
        ok("sd:/x/private/game.dsi");
    }

    #[test]
    fn the_download_and_its_part() {
        let d = Some("sd:/Games/Alpha.nds");
        assert_eq!(
            check_delete("sd:/Games/Alpha.nds", d),
            Err(Refusal::Downloading)
        );
        assert_eq!(
            check_delete("sd:/games/ALPHA.NDS", d),
            Err(Refusal::Downloading)
        );
        assert_eq!(
            check_delete("sd:/Games/Alpha.nds.part", d),
            Err(Refusal::Downloading)
        );
        assert_eq!(
            check_delete("sd:/Games/Alpha.nds.PART", d),
            Err(Refusal::Downloading)
        );
        assert_eq!(
            check_delete("sd:/GAMES/alpha.nds.Part", d),
            Err(Refusal::Downloading)
        );
        // Other files are not the download.
        assert_eq!(check_delete("sd:/Games/Alpha2.nds", d), Ok(()));
        assert_eq!(
            check_delete("sd:/Games/Alpha.nd", d),
            Err(Refusal::NotAGame)
        );
        assert_eq!(
            check_delete("sd:/Games/Alpha.nds.par", d),
            Err(Refusal::NotAGame)
        );
        assert_eq!(
            check_delete("sd:/Games/Alpha.nds.partx", d),
            Err(Refusal::NotAGame)
        );
        assert_eq!(check_delete("sd:/Other/Alpha.nds", d), Ok(()));
        assert_eq!(check_delete("sd:/Games/Alpha.nds", None), Ok(()));
        // A bad path is refused as such first, the download before the system check.
        assert_eq!(
            check_delete("sd:/Games/../Alpha.nds", Some("sd:/Games/../Alpha.nds")),
            Err(Refusal::BadPath)
        );
        assert_eq!(
            check_delete("sd:/_nds/x.nds", Some("sd:/_nds/x.nds")),
            Err(Refusal::Downloading)
        );
    }

    #[test]
    fn refusal_order() {
        // BadPath before System, System before NotAGame.
        refused("sd:/_nds/../x.nds", Refusal::BadPath);
        refused("sd:/_nds/x.sav", Refusal::System);
        refused("sd:/fortuna.log", Refusal::System);
    }

    #[test]
    fn refusal_texts() {
        assert_eq!(
            Refusal::NotAGame.text(),
            "Only game files can be deleted here."
        );
        assert_eq!(
            Refusal::System.text(),
            "Fortuna and the card's system need this file."
        );
        assert_eq!(Refusal::Downloading.text(), "It is downloading now.");
        assert_eq!(Refusal::BadPath.text(), "This file can't be deleted.");
    }

    #[test]
    fn saves_beside_a_game() {
        assert!(is_save_beside("Alpha.nds", "alpha.SAV"));
        assert!(is_save_beside("Alpha.nds", "Alpha.sav"));
        assert!(is_save_beside("Alpha.nds", "Alpha.sav1"));
        assert!(is_save_beside("Alpha.nds", "Alpha.sav0"));
        assert!(is_save_beside("Alpha.nds", "ALPHA.SAVX"));
        assert!(is_save_beside("Alpha.nds", "Alpha.ini"));
        assert!(is_save_beside("Alpha.nds", "Alpha.INI"));
        assert!(is_save_beside("sd:/Games/Alpha.nds", "Alpha.sav"));
        assert!(is_save_beside("My.Game.gba", "my.game.sav"));
        assert!(!is_save_beside("Alpha.nds", "Alpha2.sav"));
        assert!(!is_save_beside("Alpha.nds", "Alph.sav"));
        assert!(!is_save_beside("Alpha.nds", "Alpha.nds"));
        assert!(!is_save_beside("Alpha.nds", "Alpha.gba"));
        assert!(!is_save_beside("Alpha.nds", "Alpha.txt"));
        assert!(!is_save_beside("Alpha.nds", "Alpha.sa"));
        assert!(!is_save_beside("Alpha.nds", "Alpha.inix"));
        assert!(!is_save_beside("Alpha.nds", "Alpha"));
        assert!(!is_save_beside("Alpha.nds", "Alpha.nds.sav"));
        assert!(!is_save_beside("Alpha.nds", ".sav"));
    }

    #[test]
    fn rules_used_here() {
        assert_eq!(ext_start(b"x.nds"), 2);
        assert_eq!(ext_start(b"a.b.gba"), 4);
        assert_eq!(ext_start(b".nds"), 4);
        assert_eq!(ext_start(b"x."), 2);
        assert_eq!(ext_start(b"x"), 1);
        assert_eq!(ext_start(b""), 0);
        assert!(ends_with_ci(b"Alpha.NDS", b".nds"));
        assert!(!ends_with_ci(b"nds", b".nds"));
        assert!(under_dir_ci(b"sd:/_NDS", b"sd:/_nds"));
        assert!(under_dir_ci(b"sd:/_NDS/x", b"sd:/_nds"));
        assert!(!under_dir_ci(b"sd:/_ndsx/x", b"sd:/_nds"));
    }
}
