//! Searching Files (the card's folder or Drive's): the same field, keyboard and two result rows as Games' search, and the
//! top screen listing every hit so far with the folder it is in. What matches comes from `fortuna-library`'s `hit`; this
//! module only draws.

use core::fmt::Write;

use fortuna_library::{Hit, Kind, Size};

use crate::browse::{art_small, kind_icon, search_glyph_field, text_hit, Art, Entry};
use crate::canvas::Canvas;
use crate::icons::{self as ic};
use crate::layout::{self as l, Key, SCREEN_H, SCREEN_W};
use crate::screens::{self, Bar, Buf};
use crate::skin::{self as s, ACCENT, INK, INK_2};

/// One hit: a file or folder found somewhere under the folder searched.
#[derive(Clone, Copy, Debug)]
pub struct Found<'a> {
    pub name: &'a str,
    /// The folder it is in, as the owner reads it ("Games › DsRom › Europe"), "" for the folder searched itself.
    pub folder: &'a str,
    pub kind: Kind,
    pub size: u64,
    /// A DS game's own icon, when it is loaded.
    pub art: Option<Art<'a>>,
    /// Where the query matched in `name`, for lighting it.
    pub hit: Hit,
}

impl<'a> Found<'a> {
    pub fn entry(&self) -> Entry<'a> {
        Entry {
            name: self.name,
            kind: self.kind,
            size: self.size,
            date: 0,
            art: self.art,
        }
    }
}

/// A hit's glyph: the game's own icon where it is loaded, the system's otherwise (16 px, in the row at `x`, `y`).
fn glyph(cv: &mut Canvas, f: &Found, x: i32, y: i32) {
    match f.art {
        Some(a) => cv.art(&art_small(a.tiles), a.palette, x, y, 1),
        None => cv.icon(kind_icon(f.kind), x, y, INK_2),
    }
}

/// The size a hit shows on the right: a game's or file's bytes, nothing for a folder.
fn meta(out: &mut Buf<24>, f: &Found) {
    if f.kind != Kind::Folder {
        let _ = write!(out, "{}", Size(f.size));
    }
}

/// The result rows' panel and, in each row, the glyph, the name with its match lit and the size.
fn rows(cv: &mut Canvas, top: i32, results: &[Found], max_rows: usize, two_lines: bool) {
    let n = results.len().min(max_rows) as i32;
    s::material(
        cv,
        l::EDGE,
        top,
        SCREEN_W - 2 * l::EDGE,
        max_rows as i32 * l::ROW_H,
        l::PANEL_R,
    );
    for i in 1..max_rows as i32 {
        cv.fill(
            l::EDGE + 30,
            top + i * l::ROW_H,
            SCREEN_W - 2 * l::EDGE - 30,
            1,
            s::HAIR,
        );
    }
    for (i, f) in results.iter().take(n as usize).enumerate() {
        let b = l::Rect::new(
            l::EDGE,
            top + i as i32 * l::ROW_H,
            SCREEN_W - 2 * l::EDGE,
            l::ROW_H,
        );
        glyph(cv, f, b.x + 8, b.y + 4);
        let mut m = Buf::<24>::new();
        meta(&mut m, f);
        let right = b.right() - 9;
        let mw = cv.text_right(
            s::FOOTNOTE,
            right,
            if two_lines { b.y + 11 } else { b.y + 16 },
            m.s(),
            INK_2,
        );
        let room = right - mw - 6 - (b.x + 30);
        if two_lines {
            // the name above, the folder it is in below: a hit is told apart by where it lives
            text_hit(cv, s::BODY, b.x + 30, b.y + 11, f.name, f.hit, room);
            let place = if f.folder.is_empty() {
                "this folder"
            } else {
                f.folder
            };
            cv.text_fit(
                s::FOOTNOTE,
                b.x + 30,
                b.y + 21,
                place,
                right - (b.x + 30),
                INK_2,
            );
        } else {
            text_hit(cv, s::BODY, b.x + 30, b.y + 16, f.name, f.hit, room);
        }
    }
}

/// The bottom screen while searching: the field with the query and the count, the two best hits, the keyboard.
/// `state` is the line shown in place of hits while there are none ("Searching…", "No file matches").
#[allow(clippy::too_many_arguments)]
pub fn search(
    cv: &mut Canvas,
    query: &str,
    results: &[Found],
    count: &str,
    state: &str,
    shift: bool,
    pressed: Option<Key>,
) {
    s::bottom_backdrop(cv);
    let r = l::SEARCH_TYPING;
    let w = search_glyph_field(cv, r, query, INK, s::BODY);
    // the caret: an overlay, so typing redraws only the field
    cv.begin_overlay();
    cv.fill(r.x + 24 + w + 1, r.y + 6, 1, 13, ACCENT);
    cv.end_overlay();
    s::focus(cv, r.x, r.y, r.w, r.h, r.h / 2);
    cv.icon(&ic::CROSS_12, r.right() - 20, r.y + 6, INK_2);
    cv.text_right(s::FOOTNOTE, r.right() - 26, r.y + 16, count, INK_2);
    if results.is_empty() {
        cv.text_centre(s::BODY, SCREEN_W / 2, l::RESULTS_TOP + 28, state, INK_2);
    }
    rows(cv, l::RESULTS_TOP, results, l::RESULT_ROWS as usize, false);
    crate::browse::keyboard(cv, shift, pressed);
}

/// The top screen while searching: where, what, and every hit so far with its folder.
pub fn results_top(
    cv: &mut Canvas,
    bar: &Bar,
    scope: &str,
    query: &str,
    results: &[Found],
    count: &str,
    state: &str,
) {
    s::top_backdrop(cv);
    screens::strip(cv, bar);
    let mut t = Buf::<48>::new();
    let _ = write!(t, "“{query}”");
    let nw = s::FOOTNOTE.width(count);
    let w = cv.text_fit(
        s::VALUE,
        l::EDGE + 4,
        38,
        t.s(),
        SCREEN_W - 2 * (l::EDGE + 4) - nw - 8,
        INK,
    );
    cv.text(s::FOOTNOTE, l::EDGE + 4 + w + 8, 38, count, INK_2);
    let mut sc = Buf::<64>::new();
    let _ = write!(sc, "in {scope}");
    cv.text_fit(
        s::FOOTNOTE,
        l::EDGE + 4,
        51,
        sc.s(),
        SCREEN_W - 2 * (l::EDGE + 4),
        INK_2,
    );
    let max = ((SCREEN_H - 58 - 6) / l::ROW_H) as usize;
    if results.is_empty() {
        cv.text_centre(s::BODY, SCREEN_W / 2, 110, state, INK_2);
    }
    rows(cv, 58, results, max, true);
}

/// How many hits the top screen's list holds.
pub const TOP_ROWS: usize = ((SCREEN_H - 58 - 6) / l::ROW_H) as usize;
