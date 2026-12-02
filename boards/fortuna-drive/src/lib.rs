//! Fortuna and the Drive (`/v1/media/drive/browse` on the Secretary server), without I/O.
//!
//! - `api`: the browse route, its answer (folders, files, the next page) and a file's download route.
//! - `delete`: whether a card file may be deleted (only game files, never the system's, the download's or a save)
//!   and which files beside a game are its saves.
//! - `game_folder`: games kept as `<name>.nds` folders: which folders show as a game, the file inside, where it goes.
//! - `names`: where a Drive file goes on the card: `sd:/<root>/<path>/<name>`, every part made safe for FAT.
//! - `piece`: a download in Range pieces: what to ask for next and whether an answer's status, Content-Range and
//!   Content-Length are the piece that was asked for.
//! - `rules`: the rules Verus checks (piece ends, ranges, lengths, free space, the percentage; case-folded suffixes,
//!   folders and extensions for `delete`).
//!
//! The kernel's Lucina thread does the I/O (`fortuna/kernel/src/drive.rs`).
#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod api;
pub mod delete;
pub mod game_folder;
pub mod names;
pub mod piece;
#[allow(clippy::manual_div_ceil, clippy::manual_range_contains)] // the proof reads these forms
pub mod rules;
