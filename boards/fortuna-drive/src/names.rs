//! Where a Drive file goes on the card: `sd:/<root>/<path>/<name>`, so `Games/Roms+Extras/x.nds` on Drive is
//! `sd:/Games/Roms+Extras/x.nds` on the card and the games index finds it. Every part comes from the server, so each is
//! made safe for FAT here: no separators, no `.` or `..`, none of FAT's reserved characters, no control bytes, no
//! trailing dots or spaces, at most `MAX_PART` bytes, and never a name the shell keeps for itself (`_` or `.` first).

use alloc::string::String;
use alloc::vec::Vec;

/// The longest part kept (FAT's long names hold 255 UTF-16 units; a UTF-8 byte is never more than one of those).
pub const MAX_PART: usize = 200;
/// The suffix of a file still downloading.
pub const PART: &str = ".part";

/// One path part made safe for FAT, or `None` when nothing usable is left.
pub fn fat_part(name: &str) -> Option<String> {
    let mut out = String::with_capacity(name.len().min(MAX_PART));
    for c in name.chars() {
        let bad = (c as u32) < 32
            || c == '\u{7f}'
            || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|');
        let c = if bad { '_' } else { c };
        if out.len() + c.len_utf8() > MAX_PART {
            break;
        }
        out.push(c);
    }
    // `_` and `.` first are the card's system folders and hidden files (the index skips them); FAT drops trailing
    // dots and spaces itself, so two names could meet
    let s = out
        .trim_start_matches([' ', '_', '.'])
        .trim_end_matches([' ', '.']);
    if s.is_empty() {
        return None;
    }
    Some(String::from(s))
}

/// The card path for `name` in the Drive root `root` at `path` (`/`-separated, "" for the root itself).
pub fn local_path(root: &str, path: &str, name: &str) -> Option<String> {
    let mut out = String::from("sd:/");
    out.push_str(&fat_part(root)?);
    for p in path.split('/').filter(|p| !p.is_empty()) {
        out.push('/');
        out.push_str(&fat_part(p)?);
    }
    out.push('/');
    out.push_str(&fat_part(name)?);
    Some(out)
}

/// The folders to make before `file` can be written, outermost first (`sd:/` itself is not one).
pub fn folders_of(file: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some(rest) = file.strip_prefix("sd:/") else {
        return out;
    };
    let mut at = 4;
    for part in rest
        .split('/')
        .collect::<Vec<_>>()
        .iter()
        .rev()
        .skip(1)
        .rev()
    {
        at += part.len();
        out.push(String::from(&file[..at]));
        at += 1;
    }
    out
}

/// The part file a download writes before it is renamed to `file`.
pub fn part_of(file: &str) -> String {
    let mut s = String::from(file);
    s.push_str(PART);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_land_where_the_index_looks() {
        assert_eq!(
            local_path("Games", "Roms+Extras", "Alphé One (E).nds").as_deref(),
            Some("sd:/Games/Roms+Extras/Alphé One (E).nds")
        );
        assert_eq!(
            local_path("Games", "", "a.gba").as_deref(),
            Some("sd:/Games/a.gba")
        );
        assert_eq!(
            local_path("Games", "a//b/", "c.gb").as_deref(),
            Some("sd:/Games/a/b/c.gb")
        );
        assert_eq!(
            folders_of("sd:/Games/Roms+Extras/x.nds"),
            ["sd:/Games", "sd:/Games/Roms+Extras"]
        );
        assert!(folders_of("sd:/x.nds").is_empty());
        assert_eq!(part_of("sd:/Games/x.nds"), "sd:/Games/x.nds.part");
    }

    #[test]
    fn server_names_cannot_escape_or_break_fat() {
        assert_eq!(local_path("Games", "..", "x.nds"), None);
        assert_eq!(local_path("Games", "a/../..", "x.nds"), None);
        assert_eq!(local_path("..", "", "x.nds"), None);
        assert_eq!(local_path("Games", "", ".."), None);
        assert_eq!(local_path("Games", "", "   "), None);
        assert_eq!(
            fat_part("a:b*c?d\"e<f>g|h\\i").as_deref(),
            Some("a_b_c_d_e_f_g_h_i")
        );
        assert_eq!(fat_part("x\u{0}\n\u{7f}y").as_deref(), Some("x___y"));
        assert_eq!(fat_part("name. . ").as_deref(), Some("name"));
        assert_eq!(fat_part("  lead").as_deref(), Some("lead"));
        assert_eq!(fat_part("_nds").as_deref(), Some("nds"));
        assert_eq!(fat_part(".hidden").as_deref(), Some("hidden"));
        let long: String = core::iter::repeat_n('é', 150).collect();
        let f = fat_part(&long).unwrap();
        assert!(f.len() <= MAX_PART && f.chars().all(|c| c == 'é'));
    }

    #[test]
    fn folders_are_mirrored_and_every_one_is_made() {
        let file = local_path("Games", "Roms+Extras/library", "x.nds");
        assert_eq!(file.as_deref(), Some("sd:/Games/Roms+Extras/library/x.nds"));
        assert_eq!(
            folders_of(file.as_deref().unwrap()),
            [
                "sd:/Games",
                "sd:/Games/Roms+Extras",
                "sd:/Games/Roms+Extras/library"
            ]
        );
    }

    #[test]
    fn a_save_lands_beside_its_game() {
        let save = local_path("Games", "Roms+Extras", "Test Game.sav");
        let game = local_path("Games", "Roms+Extras", "Test Game.nds");
        assert_eq!(save.as_deref(), Some("sd:/Games/Roms+Extras/Test Game.sav"));
        assert_eq!(game.as_deref(), Some("sd:/Games/Roms+Extras/Test Game.nds"));
        assert_eq!(
            folders_of(save.as_deref().unwrap()),
            folders_of(game.as_deref().unwrap())
        );
    }

    #[test]
    fn paths_that_climb_are_refused() {
        for path in ["Roms+Extras/../x", "library/..", "../..", "./.."] {
            assert_eq!(
                local_path("Games", path, "x.nds"),
                None,
                "{} accepted",
                path
            );
        }
        assert_eq!(local_path("Games", "Roms+Extras/../library", "x.nds"), None);
    }

    #[test]
    fn a_part_of_only_dots_or_spaces_is_refused_wherever_it_sits() {
        assert_eq!(local_path("Games", "library/./x", "y.nds"), None);
        assert_eq!(local_path("Games", "library/ . /x", "y.nds"), None);
        assert_eq!(local_path("Games", "library", "."), None);
        assert_eq!(local_path("Games", "library", " . "), None);
        assert_eq!(fat_part("."), None);
        assert_eq!(fat_part(" . "), None);
    }
}
