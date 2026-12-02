//! Drive in Files: a Drive folder uses the Files rows (`browse::files`) and the folder's top screen
//! (`browse::folder_top`, crumbs from "Drive"); this adds the line a folder shows while it has no rows (loading,
//! signed out, empty).

use crate::canvas::Canvas;
use crate::layout::{self as l, Rect, SCREEN_H, SCREEN_W};
use crate::screens::{Button, FIELD, SCRIM};
use crate::skin::{self as s, ACCENT_FILL, INK, INK_2, LIVE};

/// Where the line sits: under the up row, above the tab bar.
pub const NOTE_Y: i32 = 100;

/// One line in the middle of an empty Drive folder.
pub fn note(cv: &mut Canvas, line: &str) {
    cv.text_centre(s::BODY, SCREEN_W / 2, NOTE_Y, line, INK_2);
}

/// A dialog with three buttons ("Play <game>?": Delete, Cancel, Play): the look of `screens::alert`, three equal
/// pills. Returns their rectangles in the order given.
pub fn alert3(
    cv: &mut Canvas,
    title: &str,
    line: &str,
    buttons: &[(&str, Button); 3],
    focus: Option<usize>,
) -> [Rect; 3] {
    cv.flatten();
    cv.fill(0, 0, SCREEN_W, SCREEN_H, SCRIM);
    let room = l::ALERT_W - 24;
    let lines = if s::FOOTNOTE.width(line) > room { 2 } else { 1 };
    let h = 14 + 16 + lines * 12 + 12 + l::TAP + 10;
    let a = l::alert(h);
    s::sheet(cv, a.x, a.y, a.w, a.h, 16);
    let f = if s::TITLE.width(title) <= room {
        s::TITLE
    } else {
        s::HEADLINE
    };
    let tw = f.width(title).min(room);
    cv.text_fit(f, a.cx() - tw / 2, a.y + 28, title, room, INK);
    let mut rest = line;
    for i in 0..lines {
        let part = if i + 1 == lines {
            rest
        } else {
            crate::canvas::wrap_line(s::FOOTNOTE, rest, room)
        };
        let pw = s::FOOTNOTE.width(part).min(room);
        cv.text_fit(
            s::FOOTNOTE,
            a.cx() - pw / 2,
            a.y + 44 + i * 12,
            part,
            room,
            INK_2,
        );
        rest = rest[part.len()..].trim_start();
    }
    let mut out = [Rect::default(); 3];
    for (i, (label, kind)) in buttons.iter().enumerate() {
        let b = l::alert_button(a, i as i32, 3);
        out[i] = b;
        let (fill, ink) = match kind {
            Button::Plain => (FIELD, INK),
            Button::Primary => (ACCENT_FILL, INK),
            Button::Destructive => (FIELD, LIVE),
        };
        cv.note_control();
        cv.pill(b.x, b.y, b.w, b.h, fill);
        cv.text_centre(s::HEADLINE, b.cx(), b.y + 16, label, ink);
        if focus == Some(i) {
            s::focus(cv, b.x, b.y, b.w, b.h, b.h / 2);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_buttons_are_tappable_and_apart() {
        let mut px = vec![0u16; (SCREEN_W * SCREEN_H) as usize];
        let mut cv = Canvas::new(&mut px, SCREEN_W, SCREEN_H, SCREEN_W);
        let r = alert3(
            &mut cv,
            "Play Test Game?",
            "Wi-Fi and FTP stop while you play.",
            &[
                ("Delete", Button::Destructive),
                ("Cancel", Button::Plain),
                ("Play", Button::Primary),
            ],
            Some(2),
        );
        for (i, b) in r.iter().enumerate() {
            assert!(b.w >= l::TAP && b.h >= l::TAP, "button {i} {b:?}");
            assert!(b.x >= 0 && b.right() <= SCREEN_W);
            if i > 0 {
                assert!(r[i - 1].right() <= b.x, "buttons overlap");
            }
        }
    }
}
