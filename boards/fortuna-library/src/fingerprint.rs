//! A cheap fingerprint of the card as far as the Games index needs to see it, so a boot can skip the full walk when
//! nothing that could hold a game changed ([`crate::index::Library::fingerprint`], stored in the cache file).
//!
//! The fingerprint folds the root listing and, for every folder that holds games, that folder's entries that could
//! matter to the index ([`counts`]: a folder the walk would descend into, or a file that could be a game), each as
//! name and length. The fold is order-independent (folders sorted by path, entries by name), so the same
//! card gives the same value however the directory was read. It is FNV-1a over 64 bits, not a checksum: a false
//! "changed" only costs a walk, and a false "unchanged" would need two different cards to collide on 64 bits - and a
//! card changed outside the folded set (a new game folder deeper than the root, or a folder that only now gets its
//! first game) is exactly what a full or forced walk is for. The scope is the brief's: the root listing plus the
//! game-holding folders, checked without recursion.

use alloc::vec::Vec;

const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const PRIME: u64 = 0x0000_0100_0000_01b3;

struct Fold(u64);

impl Fold {
    fn byte(&mut self, b: u8) {
        self.0 ^= b as u64;
        self.0 = self.0.wrapping_mul(PRIME);
    }
    fn bytes(&mut self, s: &[u8]) {
        for &b in s {
            self.byte(b);
        }
    }
    /// Length-prefixed, so a name cannot run into the next field's bytes.
    fn str(&mut self, s: &[u8]) {
        self.bytes(&(s.len() as u32).to_le_bytes());
        self.bytes(s);
    }
    fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }
}

/// One entry of a folder listing: a file's name and size, or a folder's name (`is_dir`, size unused).
#[derive(Clone, Copy, Debug)]
pub struct Entry<'a> {
    pub name: &'a [u8],
    pub size: u32,
    pub is_dir: bool,
}

/// One folder of the card: its path (the root is `""`), and the entries the listing returned.
#[derive(Clone, Copy, Debug)]
pub struct Folder<'a> {
    pub path: &'a [u8],
    pub entries: &'a [Entry<'a>],
}

fn key<'a>(e: &'a Entry<'a>) -> (&'a [u8], u8, u32) {
    (e.name, e.is_dir as u8, size(e))
}

/// What the fold takes for an entry's length: a file's size. A folder's is whatever its cluster reports, and means
/// nothing to the index, so it is folded as 0 and `is_dir` carries the entry.
fn size(e: &Entry<'_>) -> u32 {
    if e.is_dir {
        0
    } else {
        e.size
    }
}

/// Whether a folder entry can change the Games index, and so belongs in the fold: a folder the walk would descend
/// into, or a file it could take for a game other than Fortuna's own ROM.
///
/// This is the walk's rule (`fortuna/kernel/src/library.rs`), entry for entry: it skips a name beginning with `.`
/// and a folder beginning with `_`, and takes a file only when [`crate::platform::from_name`] knows its extension -
/// except `FORTUNA.NDS` and `BOOT.NDS` at the card's root, which are Fortuna itself. Everything else changes the
/// card and never the index: `FORTUNA.TXT` grows with every line Fortuna logs and rotates to `FORTUNA.OLD`,
/// `FORTUNA.LAST` and `FORTUNA.BOOT` are rewritten each boot, a screenshot lands at the root, the console rewrites
/// its own `sysdata`, and a played game leaves its `.sav` beside it. Folding those made the fingerprint differ on
/// every boot, so the walk ran every boot (v1.70, HG-C013).
pub fn counts(path: &[u8], e: &Entry<'_>) -> bool {
    match e.name.first() {
        None | Some(b'.') => false,
        Some(b'_') if e.is_dir => false,
        _ => {
            if e.is_dir {
                true
            } else if crate::platform::from_name(e.name).is_none() {
                false
            } else {
                // The root is the folder the library keeps as `""`; the walk skips Fortuna's ROM there and nowhere else.
                !(path.is_empty()
                    && (e.name.eq_ignore_ascii_case(b"FORTUNA.NDS")
                        || e.name.eq_ignore_ascii_case(b"BOOT.NDS")))
            }
        }
    }
}

/// The fingerprint of the given folders: the root listing and each game-holding folder, folded into 64 bits.
///
/// Only the entries that could be games count ([`counts`]), and a folder counts by its name, so a boot that only
/// wrote logs leaves the value standing. Passing a listing already filtered with [`counts`] gives the same value.
pub fn of(folders: &[Folder<'_>]) -> u64 {
    // Order-independent: sort the folders by path, and each folder's entries by name, so the value depends on the
    // card's contents and not on the order the directory walk happened to read them in.
    let mut order: Vec<&Folder<'_>> = folders.iter().collect();
    order.sort_by(|a, b| a.path.cmp(b.path));
    let mut h = Fold(OFFSET);
    h.bytes(&(folders.len() as u32).to_le_bytes());
    for f in order {
        h.str(f.path);
        h.byte(b'/');
        let mut ents: Vec<&Entry<'_>> = f.entries.iter().filter(|e| counts(f.path, e)).collect();
        ents.sort_by(|a, b| key(a).cmp(&key(b)));
        for e in ents {
            h.str(e.name);
            h.u32(size(e));
            h.byte(e.is_dir as u8);
        }
        h.byte(0);
    }
    h.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;

    const fn file(name: &'static [u8], size: u32) -> Entry<'static> {
        Entry {
            name,
            size,
            is_dir: false,
        }
    }
    const fn dir(name: &'static [u8]) -> Entry<'static> {
        Entry {
            name,
            size: 0,
            is_dir: true,
        }
    }

    // The card as a normal owner has it: the root, and one folder ("Games") with two games.
    const ROOT: [Entry<'static>; 3] = [dir(b"_nds"), dir(b"Games"), file(b"BOOT.NDS", 300_000)];
    const GAMES: [Entry<'static>; 2] = [
        file(b"heartgold.nds", 67_108_864),
        file(b"mariokart.nds", 134_217_728),
    ];
    const CARD: [Folder<'static>; 2] = [
        Folder {
            path: b"",
            entries: &ROOT,
        },
        Folder {
            path: b"Games",
            entries: &GAMES,
        },
    ];

    fn card() -> &'static [Folder<'static>] {
        &CARD
    }

    #[test]
    fn the_same_card_always_gives_the_same_value() {
        assert_eq!(of(card()), of(card()));
    }

    #[test]
    fn read_order_does_not_matter() {
        // The same contents: the two folders swapped, and the entries of one in the other order.
        const GAMES_REV: [Entry<'static>; 2] = [
            file(b"mariokart.nds", 134_217_728),
            file(b"heartgold.nds", 67_108_864),
        ];
        const ROOT_REV: [Entry<'static>; 3] =
            [file(b"BOOT.NDS", 300_000), dir(b"Games"), dir(b"_nds")];
        const SHUFFLED: [Folder<'static>; 2] = [
            Folder {
                path: b"Games",
                entries: &GAMES_REV,
            },
            Folder {
                path: b"",
                entries: &ROOT_REV,
            },
        ];
        assert_eq!(of(card()), of(&SHUFFLED));
    }

    /// One variant of the "Games" folder against the baseline card.
    fn games_variant(entries: &'static [Entry<'static>]) -> u64 {
        let folders = [
            Folder {
                path: b"",
                entries: &ROOT,
            },
            Folder {
                path: b"Games",
                entries,
            },
        ];
        of(&folders)
    }

    #[test]
    fn a_game_added_changes_it() {
        const ADDED: [Entry<'static>; 3] = [
            file(b"heartgold.nds", 67_108_864),
            file(b"mariokart.nds", 134_217_728),
            file(b"new.nds", 33_554_432),
        ];
        assert_ne!(of(card()), games_variant(&ADDED));
    }

    #[test]
    fn a_game_removed_changes_it() {
        const REMOVED: [Entry<'static>; 1] = [file(b"heartgold.nds", 67_108_864)];
        assert_ne!(of(card()), games_variant(&REMOVED));
    }

    #[test]
    fn a_game_renamed_changes_it() {
        const RENAMED: [Entry<'static>; 2] = [
            file(b"gold.nds", 67_108_864),
            file(b"mariokart.nds", 134_217_728),
        ];
        assert_ne!(of(card()), games_variant(&RENAMED));
    }

    #[test]
    fn a_game_resized_changes_it() {
        const RESIZED: [Entry<'static>; 2] = [
            file(b"heartgold.nds", 67_108_863),
            file(b"mariokart.nds", 134_217_728),
        ];
        assert_ne!(of(card()), games_variant(&RESIZED));
    }

    #[test]
    fn a_new_root_folder_changes_it() {
        const ROOT_NEW: [Entry<'static>; 4] = [
            dir(b"_nds"),
            dir(b"Games"),
            dir(b"DSi"), // a new folder at the root
            file(b"BOOT.NDS", 300_000),
        ];
        let folders = [
            Folder {
                path: b"",
                entries: &ROOT_NEW,
            },
            Folder {
                path: b"Games",
                entries: &GAMES,
            },
        ];
        assert_ne!(of(card()), of(&folders));
    }

    #[test]
    fn an_empty_card_and_a_root_only_folder_differ() {
        const EMPTY_ROOT: [Folder<'static>; 1] = [Folder {
            path: b"",
            entries: &[],
        }];
        assert_eq!(of(&[]), of(&[]));
        assert_ne!(of(&[]), of(card()));
        // A root that lists nothing is a different card from no folders at all.
        assert_ne!(of(&[]), of(&EMPTY_ROOT));
    }

    // What the DSi logs (boot #312..#315, HG-C013): `fingerprint changed, walking` on every boot, so the card walk ran
    // every time. The games were the same 11 (the walk said "unchanged") - only what Fortuna and the console write
    // while they run had moved. These are the two listings of one such card, a normal boot apart.

    /// A folder entry as the card reports it: a folder's size is whatever its cluster says, not a length.
    const fn entry(name: &'static [u8], size: u32, is_dir: bool) -> Entry<'static> {
        Entry { name, size, is_dir }
    }

    /// Boot N: the owner's two games in `Games`, and Fortuna's own files at the root (its log `/FORTUNA.TXT`,
    /// appended to every line it logs, and its boot count `/FORTUNA.BOOT`, rewritten every boot), plus the console's
    /// `sysdata` folder, which the walk descends into and so the fingerprint covers.
    const ROOT_A: [Entry<'static>; 5] = [
        entry(b"_nds", 0, true),
        entry(b"Games", 0, true),
        entry(b"sysdata", 4096, true),
        entry(b"FORTUNA.TXT", 100_000, false),
        entry(b"FORTUNA.BOOT", 6, false),
    ];
    const GAMES_A: [Entry<'static>; 2] = [
        entry(b"heartgold.nds", 67_108_864, false),
        entry(b"mariokart.nds", 134_217_728, false),
    ];
    const SYSDATA_A: [Entry<'static>; 2] = [
        entry(b"00000002", 0, true),
        entry(b"tool.txt", 1_024, false),
    ];

    /// The same card one boot later, nothing of the owner's touched: Fortuna's log grew and rotated (so
    /// `/FORTUNA.OLD` appeared and `/FORTUNA.TXT` started again), its crumb `/FORTUNA.LAST` is a new length, the boot
    /// count went up, a screenshot was taken, the console rewrote its system data and a game left its save file
    /// behind. Fortuna's own ROM at the root is here too (the walk skips it, `library.rs`).
    const ROOT_B: [Entry<'static>; 9] = [
        entry(b"_nds", 0, true),
        entry(b"Games", 0, true),
        entry(b"sysdata", 4096, true),
        entry(b"FORTUNA.TXT", 3_400, false),
        entry(b"FORTUNA.OLD", 262_144, false),
        entry(b"FORTUNA.LAST", 41, false),
        entry(b"FORTUNA.BOOT", 7, false),
        entry(b"SHOT.BMP", 98_304, false),
        entry(b"FORTUNA.NDS", 2_097_152, false),
    ];
    const GAMES_B: [Entry<'static>; 4] = [
        entry(b"heartgold.nds", 67_108_864, false),
        entry(b"heartgold.sav", 65_536, false),
        entry(b"mariokart.nds", 134_217_728, false),
        entry(b"mariokart.sav", 65_536, false),
    ];
    const SYSDATA_B: [Entry<'static>; 3] = [
        entry(b"00000002", 0, true),
        entry(b"tool.txt", 1_536, false),
        entry(b"sysinfo.txt", 300, false),
    ];

    fn listing<'a>(
        root: &'a [Entry<'a>],
        games: &'a [Entry<'a>],
        sysdata: &'a [Entry<'a>],
    ) -> Vec<Folder<'a>> {
        vec![
            Folder {
                path: b"",
                entries: root,
            },
            Folder {
                path: b"Games",
                entries: games,
            },
            Folder {
                path: b"sysdata",
                entries: sysdata,
            },
        ]
    }

    fn quiet_card() -> Vec<Folder<'static>> {
        listing(&ROOT_A, &GAMES_A, &SYSDATA_A)
    }

    fn busy_card() -> Vec<Folder<'static>> {
        listing(&ROOT_B, &GAMES_B, &SYSDATA_B)
    }

    /// The boot gate's whole point: the next boot of a card nobody changed skips the walk, and what Fortuna and the
    /// console write while they run is not a change to the games.
    /// The predicate itself, case by case: it is the walk's rule, not a list of names to ignore.
    #[test]
    fn the_fold_follows_the_walks_own_rule() {
        assert!(
            !counts(b"", &file(b".hidden.nds", 1)),
            "a dot entry is never walked"
        );
        assert!(
            !counts(b"", &dir(b"_fortuna")),
            "a folder Fortuna keeps to itself"
        );
        assert!(
            counts(b"", &file(b"_heartgold.nds", 1)),
            "a file is a file whatever it starts with"
        );
        assert!(counts(b"", &dir(b"Games")));
        assert!(!counts(b"", &file(b"notes.txt", 1)), "not a game extension");
        assert!(counts(b"Games", &file(b"x.gbc", 1)), "and one that is");
        assert!(
            !counts(b"", &file(b"BOOT.NDS", 1)),
            "Fortuna's own ROM at the root"
        );
        assert!(
            counts(b"Games", &file(b"BOOT.NDS", 1)),
            "in a folder it is the owner's file"
        );
    }

    #[test]
    fn what_fortuna_and_the_console_write_while_running_does_not_count() {
        assert_eq!(of(&quiet_card()), of(&busy_card()));
    }

    #[test]
    fn a_fortuna_log_that_only_grew_does_not_count() {
        let root = [
            entry(b"_nds", 0, true),
            entry(b"Games", 0, true),
            entry(b"sysdata", 4096, true),
            entry(b"FORTUNA.TXT", 100_001, false),
            entry(b"FORTUNA.BOOT", 6, false),
        ];
        assert_eq!(of(&quiet_card()), of(&listing(&root, &GAMES_A, &SYSDATA_A)));
    }

    #[test]
    fn a_save_file_written_next_to_a_game_does_not_count() {
        let games = [
            entry(b"heartgold.nds", 67_108_864, false),
            entry(b"heartgold.sav", 65_536, false),
            entry(b"mariokart.nds", 134_217_728, false),
        ];
        assert_eq!(of(&quiet_card()), of(&listing(&ROOT_A, &games, &SYSDATA_A)));
    }

    #[test]
    fn the_size_a_folder_reports_does_not_count() {
        // The same listings, every folder entry reporting another size (a cluster count, which is nothing to the
        // index: a folder is folded by its name alone).
        let root = [
            entry(b"_nds", 8_192, true),
            entry(b"Games", 4_096, true),
            entry(b"sysdata", 0, true),
            entry(b"FORTUNA.TXT", 100_000, false),
            entry(b"FORTUNA.BOOT", 6, false),
        ];
        let sysdata = [
            entry(b"00000002", 4_096, true),
            entry(b"tool.txt", 1_024, false),
        ];
        assert_eq!(of(&quiet_card()), of(&listing(&root, &GAMES_A, &sysdata)));
    }

    #[test]
    fn fortunas_own_rom_at_the_root_does_not_count() {
        // A Fortuna update writes sd:/FORTUNA.NDS and sd:/BOOT.NDS over. No game changed, and the walk never takes
        // them for one (`library.rs` skips them at the root).
        let before = [
            entry(b"Games", 0, true),
            entry(b"FORTUNA.NDS", 2_097_152, false),
            entry(b"BOOT.NDS", 1_048_576, false),
        ];
        let after = [
            entry(b"Games", 0, true),
            entry(b"FORTUNA.NDS", 3_145_728, false),
            entry(b"BOOT.NDS", 1_572_864, false),
        ];
        let games = [];
        assert_eq!(
            of(&listing(&before, &games, &games)),
            of(&listing(&after, &games, &games))
        );
    }

    // The other way round: none of this may hide a change to the games.

    #[test]
    fn a_new_game_still_counts_when_fortuna_wrote_its_files_too() {
        let games = [
            entry(b"heartgold.nds", 67_108_864, false),
            entry(b"heartgold.sav", 65_536, false),
            entry(b"mariokart.nds", 134_217_728, false),
            entry(b"mariokart.sav", 65_536, false),
            entry(b"new.gba", 33_554_432, false),
        ];
        assert_ne!(of(&busy_card()), of(&listing(&ROOT_B, &games, &SYSDATA_B)));
    }

    #[test]
    fn a_new_game_folder_at_the_root_still_counts_when_fortuna_wrote_its_files_too() {
        let root = [
            entry(b"_nds", 0, true),
            entry(b"Games", 0, true),
            entry(b"Pok\xE9mon", 0, true),
            entry(b"sysdata", 4096, true),
            entry(b"FORTUNA.TXT", 3_400, false),
            entry(b"FORTUNA.BOOT", 7, false),
        ];
        assert_ne!(of(&busy_card()), of(&listing(&root, &GAMES_B, &SYSDATA_B)));
    }

    #[test]
    fn a_new_game_in_a_folder_the_walk_knows_still_counts() {
        let sysdata = [
            entry(b"00000002", 0, true),
            entry(b"game.gbc", 2_097_152, false),
        ];
        assert_ne!(of(&busy_card()), of(&listing(&ROOT_B, &GAMES_B, &sysdata)));
    }

    #[test]
    fn a_game_named_whatever_fortuna_skips_still_counts() {
        // `_heartgold.nds` at the root is a file, and the walk takes files whatever they start with: only the folders
        // beginning with `_` are its own. So this is a game the index does not have yet.
        let root = [
            entry(b"_nds", 0, true),
            entry(b"Games", 0, true),
            entry(b"sysdata", 4096, true),
            entry(b"FORTUNA.TXT", 100_000, false),
            entry(b"FORTUNA.BOOT", 6, false),
            entry(b"_heartgold.nds", 67_108_864, false),
        ];
        assert_ne!(of(&quiet_card()), of(&listing(&root, &GAMES_A, &SYSDATA_A)));
    }

    #[test]
    fn a_new_subfolder_under_a_known_folder_still_counts() {
        let sysdata = [
            entry(b"00000002", 0, true),
            entry(b"00000003", 0, true),
            entry(b"tool.txt", 1_024, false),
        ];
        assert_ne!(of(&quiet_card()), of(&listing(&ROOT_A, &GAMES_A, &sysdata)));
    }

    #[test]
    fn a_folder_fortuna_never_walks_does_not_count() {
        // `_Games` is a folder the walk never descends into, so nothing in it is in the index either way. The rule
        // the fold follows is the walk's, entry for entry - not a list of file names to ignore.
        let root = [
            entry(b"_Games", 0, true),
            entry(b"_nds", 0, true),
            entry(b"Games", 0, true),
            entry(b"sysdata", 4096, true),
            entry(b"FORTUNA.TXT", 100_000, false),
            entry(b"FORTUNA.BOOT", 6, false),
        ];
        assert_eq!(of(&quiet_card()), of(&listing(&root, &GAMES_A, &SYSDATA_A)));
    }
}
