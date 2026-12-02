//! Fortuna's screens, drawn from plain models so the host (previews, tests) and the kernel draw the same pixels.
//!
//! Top screen (shows): the Home dashboard (the clock, Wi-Fi, uptime, activity with its ring, the watchdog), a status
//! strip over every other top screen, System's name and version, and the boot screen. Bottom screen (touch and
//! buttons): Home (the last game with the round Play, Fortuna's own games pinned), System's rows and Restart, the
//! segmented tab bar, dialogs. Files, Games and search are in `browse`.
//!
//! Copy follows docs/design/rules.md: one fact per card plus one short line, sentence case, buttons are verbs, a state
//! is a mark and a word (never colour alone), each fact once per screen pair.

use core::fmt::Write;

use crate::browse::{self, Game};
use crate::canvas::{Canvas, Rgba};
use crate::icons::{self as ic, Icon};
use crate::layout::{self as l, Rect, SCREEN_H, SCREEN_W};
use crate::skin::{self as s, ACCENT, ACCENT_FILL, INK, INK_2, INK_3, LIVE, POSITIVE, WARNING};
use crate::tokens::color as c;

pub(crate) struct Buf<const N: usize> {
    b: [u8; N],
    n: usize,
}
impl<const N: usize> Buf<N> {
    pub(crate) fn new() -> Self {
        Buf { b: [0; N], n: 0 }
    }
    pub(crate) fn s(&self) -> &str {
        core::str::from_utf8(&self.b[..self.n]).unwrap_or("")
    }
}
/// Counts text cut because a buffer was full (the host test holds it at 0).
#[cfg(test)]
pub(crate) static CUTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

impl<const N: usize> Write for Buf<N> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        if s.len() <= N - self.n {
            self.b[self.n..self.n + s.len()].copy_from_slice(s.as_bytes());
            self.n += s.len();
            return Ok(());
        }
        // full: what fits, then "…" (3 bytes), never a silent cut
        #[cfg(test)]
        CUTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        let room = (N - self.n).saturating_sub(3);
        let mut k = s.len().min(room);
        while !s.is_char_boundary(k) {
            k -= 1;
        }
        self.b[self.n..self.n + k].copy_from_slice(&s.as_bytes()[..k]);
        self.n += k;
        while self.n > N - 3 {
            self.n -= 1;
            while !self.s_ok() {
                self.n -= 1;
            }
        }
        self.b[self.n..self.n + 3].copy_from_slice("…".as_bytes());
        self.n += 3;
        Ok(())
    }
}

impl<const N: usize> Buf<N> {
    fn s_ok(&self) -> bool {
        core::str::from_utf8(&self.b[..self.n]).is_ok()
    }
}

/// `n` seconds the way a person says it: "40 s", "14 min", "2 h 14 min", "3 d 2 h".
pub(crate) fn span(out: &mut impl Write, n: u32) {
    let _ = match n {
        0..=59 => write!(out, "{n} s"),
        60..=3599 => write!(out, "{} min", n / 60),
        3600..=86399 => write!(out, "{} h {} min", n / 3600, n % 3600 / 60),
        _ => write!(out, "{} d {} h", n / 86400, n % 86400 / 3600),
    };
}

// ---- models -------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wifi {
    Off,
    Connecting,
    NoAp,
    Connected,
}

/// What the status strip shows.
#[derive(Clone, Copy, Debug)]
pub struct Bar {
    pub hh: u8,
    pub mm: u8,
    pub wifi: Wifi,
    /// The DSi's battery level 0..=15 (`getBatteryLevel() & 0xF`).
    pub battery: u8,
    pub charging: bool,
}

impl Bar {
    pub fn percent(&self) -> u32 {
        self.battery.min(15) as u32 * 100 / 15
    }
}

/// A watched service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    Ok,
    /// Silent for this many seconds.
    Silent(u32),
}

/// What the activity card shows.
#[derive(Clone, Copy, Debug)]
pub enum Activity<'a> {
    Idle,
    /// An FTP transfer: its file, how much so far, the speed, and the second (for the ring's sweep: FTP does not say a
    /// file's size).
    Transfer {
        name: &'a str,
        receiving: bool,
        kib: u32,
        kib_s: u32,
        tick: u32,
    },
    /// A Drive download: the file and how far it is, in percent.
    Download {
        name: &'a str,
        percent: u32,
    },
    /// The Games index filling: games found, folders done of folders seen.
    Indexing {
        found: u32,
        done: u32,
        seen: u32,
    },
}

/// The Home dashboard on the top screen.
#[derive(Clone, Copy, Debug)]
pub struct Dash<'a> {
    pub bar: Bar,
    pub date: &'a str,
    pub ip: [u8; 4],
    pub up_s: u32,
    pub activity: Activity<'a>,
    /// main loop, Wi-Fi link, FTP server.
    pub wd: [Service; 3],
    pub wd_paused_s: u32,
    /// What the watchdog did before this boot, if anything.
    pub recovered: bool,
}

// ---- pieces -------------------------------------------------------------------------------------------------------

/// A battery: an outline, a nub and a fill in proportion. Low is urgent (red), charging is positive.
pub(crate) fn battery(cv: &mut Canvas, x: i32, y: i32, b: &Bar) {
    let (w, h) = (17, 8);
    let ink = INK_2;
    cv.round_rect(x, y, w, h, 2, ink);
    cv.round_rect(x + 1, y + 1, w - 2, h - 2, 1, s::BOTTOM_BG);
    cv.fill(x + w, y + 2, 1, h - 4, ink);
    let fill = (b.battery.min(15) as i32 * (w - 4) + 7) / 15;
    let tint = if b.charging {
        POSITIVE
    } else if b.battery <= 3 {
        LIVE
    } else {
        INK
    };
    if fill > 0 {
        cv.fill(x + 2, y + 2, fill, h - 4, tint);
    }
}

/// The status strip over every top screen but Home: the clock, Wi-Fi and the battery, small.
pub fn strip(cv: &mut Canvas, b: &Bar) {
    let mut t = Buf::<8>::new();
    let _ = write!(t, "{:02}:{:02}", b.hh, b.mm);
    cv.text(s::CAPTION, l::EDGE + 2, 11, t.s(), INK);
    battery(cv, SCREEN_W - l::EDGE - 20, 3, b);
    let wi = if b.wifi == Wifi::Connected {
        INK
    } else {
        INK_3
    };
    cv.icon(&ic::WIFI_12, SCREEN_W - l::EDGE - 38, 1, wi);
    if b.wifi == Wifi::NoAp {
        cv.text_right(
            s::FOOTNOTE,
            SCREEN_W - l::EDGE - 42,
            10,
            "No network",
            INK_2,
        );
    }
}

/// A card's label: its icon and a sentence-case caption.
pub(crate) fn label(cv: &mut Canvas, x: i32, y: i32, icon: &'static Icon, text: &str) {
    cv.icon(icon, x, y, INK_2);
    cv.text(s::CAPTION, x + 16, y + 10, text, INK_2);
}

/// A state as a mark and a word, never colour alone: a check or a cross before the word.
pub(crate) fn state(cv: &mut Canvas, x: i32, baseline: i32, ok: bool, word: &str) -> i32 {
    let (icon, col) = if ok {
        (&ic::CHECK_12, POSITIVE)
    } else {
        (&ic::CROSS_12, LIVE)
    };
    cv.icon(icon, x, baseline - 10, col);
    14 + cv.text(s::HEADLINE, x + 14, baseline, word, INK)
}

/// The segmented control along the bottom: a glass capsule, the active segment an accent pill.
pub fn tab_bar(cv: &mut Canvas, active: usize, focused: bool) {
    let r = l::TAB_BAR;
    s::glass(cv, r.x, r.y, r.w, r.h, r.h / 2);
    for (i, name) in l::TAB_NAMES.iter().enumerate() {
        let t = l::tab(i);
        let ink = if i == active {
            cv.pill(t.x, t.y, t.w, t.h, ACCENT_FILL);
            INK
        } else {
            INK_2
        };
        cv.text_centre(s::HEADLINE, t.cx(), t.y + 16, name, ink);
        if focused && i == active {
            s::focus(cv, t.x, t.y, t.w, t.h, t.h / 2);
        }
    }
}

// ---- top: the Home dashboard ----------------------------------------------------------------------------------------

/// A tile's header: its icon and a sentence-case label on the header baseline. Returns the x after the label.
fn tile_head(cv: &mut Canvas, t: Rect, icon: &'static Icon, text: &str) -> i32 {
    let x = t.x + l::TILE_PAD;
    cv.icon(icon, x, t.y + l::TILE_HEADER - 10, INK_2);
    x + 16
        + cv.text_fit(
            s::CAPTION,
            x + 16,
            t.y + l::TILE_HEADER,
            text,
            l::tile_inner(t.w) - 16,
            INK_2,
        )
}

/// A check or a cross at the header's height (the state as a mark; the word is beside it or under it).
fn mark(cv: &mut Canvas, x: i32, y: i32, ok: bool) {
    let (icon, col) = if ok {
        (&ic::CHECK_12, POSITIVE)
    } else {
        (&ic::CROSS_12, LIVE)
    };
    cv.icon(icon, x, y, col);
}

/// A tile's first line in the headline face.
fn line1(cv: &mut Canvas, t: Rect, text: &str) {
    cv.text_fit(
        s::HEADLINE,
        t.x + l::TILE_PAD,
        t.y + l::TILE_LINE1,
        text,
        l::tile_inner(t.w),
        INK,
    );
}

/// A tile's second line in the footnote face.
fn line2(cv: &mut Canvas, t: Rect, text: &str, ink: Rgba) {
    cv.text_fit(
        s::FOOTNOTE,
        t.x + l::TILE_PAD,
        t.y + l::TILE_LINE2,
        text,
        l::tile_inner(t.w),
        ink,
    );
}

/// The Activity tile's small ring, in the header row at the tile's right edge (whole-pixel centre: ring masks).
fn tile_ring(cv: &mut Canvas, t: Rect, start: u32, len: u32, den: u32) {
    let (cx, cy) = (t.right() - l::TILE_PAD - 6, t.y + l::TILE_HEADER - 5);
    cv.ring(
        cx as f32,
        cy as f32,
        6.0,
        2.0,
        start,
        len,
        den,
        ACCENT,
        s::HAIR,
    );
}

/// The top screen on Home, on the grid of `layout::DASH_*`. Each fact once: the clock is here and not in a strip; the
/// version is on System. The Wi-Fi address has a line of its own across the whole tile.
pub fn dashboard(cv: &mut Canvas, d: &Dash) {
    s::top_backdrop(cv);
    for t in l::DASH_TILES {
        s::material(cv, t.x, t.y, t.w, t.h, l::PANEL_R);
    }

    // the clock, the date and the battery
    let head = l::DASH_HEAD;
    let mut t = Buf::<8>::new();
    let _ = write!(t, "{:02}:{:02}", d.bar.hh, d.bar.mm);
    cv.text(
        s::DISPLAY_XL,
        head.x + l::TILE_PAD + 1,
        head.y + 40,
        t.s(),
        INK,
    );
    cv.text_right(
        s::BODY,
        head.right() - l::TILE_PAD,
        head.y + 21,
        d.date,
        INK_2,
    );
    let mut p = Buf::<8>::new();
    let _ = write!(p, "{} %", d.bar.percent());
    let pw = cv.text_right(
        s::FOOTNOTE,
        head.right() - l::TILE_PAD,
        head.y + 40,
        p.s(),
        INK_2,
    );
    battery(
        cv,
        head.right() - l::TILE_PAD - pw - 24,
        head.y + 33,
        &d.bar,
    );

    // Wi-Fi: the check beside the label, the address (or the state) on its own line
    let wf = l::DASH_WIFI;
    let end = tile_head(cv, wf, &ic::WIFI_12, "Wi-Fi") + 5;
    let mut a = Buf::<24>::new();
    let word = match d.bar.wifi {
        Wifi::Connected => {
            mark(cv, end, wf.y + 7, true);
            let _ = write!(a, "{}.{}.{}.{}", d.ip[0], d.ip[1], d.ip[2], d.ip[3]);
            a.s()
        }
        Wifi::Connecting => {
            cv.ring(
                (end + 6) as f32,
                (wf.y + 12) as f32,
                6.0,
                2.0,
                0,
                1,
                4,
                ACCENT,
                INK_3,
            );
            "Connecting"
        }
        Wifi::NoAp => {
            mark(cv, end, wf.y + 7, false);
            "No network"
        }
        Wifi::Off => {
            mark(cv, end, wf.y + 7, false);
            "Off"
        }
    };
    cv.text_fit(
        s::BODY,
        wf.x + l::TILE_PAD,
        wf.y + l::TILE_LINE1,
        word,
        l::tile_inner(wf.w),
        INK,
    );

    // uptime
    let up = l::DASH_UPTIME;
    tile_head(cv, up, &ic::CLOCK_12, "Uptime");
    let mut u = Buf::<24>::new();
    span(&mut u, d.up_s);
    cv.text_fit(
        s::VALUE,
        up.x + l::TILE_PAD,
        up.y + l::TILE_LINE1 + 4,
        u.s(),
        l::tile_inner(up.w),
        INK,
    );

    // activity (with its ring)
    let act = l::DASH_ACTIVITY;
    let mut l2 = Buf::<48>::new();
    match d.activity {
        Activity::Idle => {
            tile_head(cv, act, &ic::DOWNLOAD_12, "Activity");
            line1(cv, act, "Idle");
        }
        Activity::Transfer {
            name,
            receiving,
            kib,
            kib_s,
            tick,
        } => {
            tile_head(
                cv,
                act,
                if receiving {
                    &ic::DOWNLOAD_12
                } else {
                    &ic::UPLOAD_12
                },
                "Activity",
            );
            tile_ring(cv, act, tick % 8, 2, 8);
            line1(cv, act, name);
            let _ = write!(
                l2,
                "{}.{} MB · {kib_s} KB/s",
                kib / 1024,
                (kib % 1024) * 10 / 1024
            );
            line2(cv, act, l2.s(), INK_2);
        }
        Activity::Download { name, percent } => {
            tile_head(cv, act, &ic::DOWNLOAD_12, "Activity");
            tile_ring(cv, act, 0, percent.min(100), 100);
            line1(cv, act, "Downloading");
            let _ = write!(l2, "{percent} % · {name}");
            line2(cv, act, l2.s(), INK_2);
        }
        Activity::Indexing { found, done, seen } => {
            tile_head(cv, act, &ic::GAMEPAD_12, "Activity");
            tile_ring(cv, act, 0, done, seen.max(1));
            line1(cv, act, "Indexing games");
            let _ = write!(l2, "{found} found");
            line2(cv, act, l2.s(), INK_2);
        }
    }

    // the watchdog
    let wd = l::DASH_WATCHDOG;
    tile_head(cv, wd, &ic::INFO_12, "Watchdog");
    let names = ["Main", "Wi-Fi", "FTP"];
    let mut line = Buf::<24>::new();
    if d.wd_paused_s > 0 {
        line1(cv, wd, "Paused");
        let _ = write!(
            line,
            "{}:{:02} left",
            d.wd_paused_s / 60,
            d.wd_paused_s % 60
        );
        line2(cv, wd, line.s(), INK_2);
    } else if let Some(i) = d.wd.iter().position(|w| *w != Service::Ok) {
        state(
            cv,
            wd.x + l::TILE_PAD,
            wd.y + l::TILE_LINE1,
            false,
            names[i],
        );
        if let Service::Silent(n) = d.wd[i] {
            let _ = write!(line, "Stalled {n} s");
        }
        line2(cv, wd, line.s(), LIVE);
    } else {
        state(cv, wd.x + l::TILE_PAD, wd.y + l::TILE_LINE1, true, "OK");
        if d.recovered {
            line2(cv, wd, "Recovered", WARNING);
        }
    }
}

// ---- bottom: Home -------------------------------------------------------------------------------------------------

/// A pinned game on Home: Fortuna's own builds, with a coloured app icon.
#[derive(Clone, Copy, Debug)]
pub struct Pin<'a> {
    pub name: &'a str,
    pub icon: &'static Icon,
    pub tint: Rgba,
}

/// What Home's focus ring is on (from the buttons).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HomeFocus {
    Play,
    Pin(usize),
    Tabs,
}

/// Home: the last game played with the round Play, Fortuna's own games pinned under it, the tab bar. `loading`: the
/// games cache is not read yet, so the card has nothing to say (it must not claim "no game played yet").
pub fn home(
    cv: &mut Canvas,
    last: Option<&Game>,
    loading: bool,
    pins: &[Pin],
    focus: Option<HomeFocus>,
) {
    s::bottom_backdrop(cv);
    let k = l::CONTINUE;
    s::material(cv, k.x, k.y, k.w, k.h, l::PANEL_R);
    match last {
        Some(g) => {
            browse::cover(cv, l::CONTINUE_COVER, g);
            let x = l::CONTINUE_COVER.right() + 10;
            let max = l::PLAY.x - 8 - x;
            let n = cv.text_wrap(s::GAME_TITLE, x, k.y + 28, g.name_shown(), max, 2, 18, INK);
            let mut when = Buf::<24>::new();
            browse::played(&mut when, g.played_ago);
            cv.text(s::FOOTNOTE, x, k.y + 28 + n * 18 + 2, when.s(), INK_2);
            play_button(cv, l::PLAY);
            if focus == Some(HomeFocus::Play) {
                s::focus(
                    cv,
                    l::PLAY.x,
                    l::PLAY.y,
                    l::PLAY.w,
                    l::PLAY.h,
                    l::PLAY.h / 2,
                );
            }
        }
        None if loading => {}
        None => {
            cv.text(s::HEADLINE, k.x + 12, k.y + 38, "No game played yet", INK);
            cv.text(
                s::FOOTNOTE,
                k.x + 12,
                k.y + 52,
                "Games lists every game on the card",
                INK_2,
            );
        }
    }
    // Fortuna's own games as icons only, on a glass shelf like a Dock; the focused one shows its name above it
    let shelf = Rect::new(
        l::pin(0).x,
        l::pin(0).y + 4,
        l::pin(l::PINS - 1).right() - l::pin(0).x,
        l::PIN_H - 8,
    );
    s::glass(cv, shelf.x, shelf.y, shelf.w, shelf.h, 14);
    let mut named: Option<(Rect, &str)> = None;
    for (i, p) in pins.iter().take(l::PINS).enumerate() {
        let a = pin_icon(i);
        cv.round_rect(a.x, a.y, a.w, a.h, 10, p.tint);
        let sz = p.icon.size as i32;
        cv.icon(p.icon, a.cx() - sz / 2, a.cy() - sz / 2, s::ON_LIGHT);
        if focus == Some(HomeFocus::Pin(i)) {
            s::focus(cv, a.x, a.y, a.w, a.h, 10);
            named = Some((a, p.name));
        }
    }
    if let Some((a, n)) = named {
        s::name_label(cv, a.x, a.y - 2, a.w, n);
    }
    tab_bar(cv, l::TAB_HOME, focus == Some(HomeFocus::Tabs));
}

/// Where pin `i`'s app icon sits (40 px, centred in its tap area).
pub const fn pin_icon(i: usize) -> Rect {
    let r = l::pin(i);
    Rect::new(r.x + (r.w - 40) / 2, r.y + (r.h - 40) / 2, 40, 40)
}

/// The round primary button: accentFill with the play glyph.
pub fn play_button(cv: &mut Canvas, r: Rect) {
    cv.note_control();
    cv.dot(r.x, r.y, r.w, ACCENT_FILL);
    let icon = if r.w >= 40 {
        &ic::PLAY_24
    } else {
        &ic::PLAY_16
    };
    let sz = icon.size as i32;
    cv.icon(icon, r.cx() - sz / 2 + 1, r.cy() - sz / 2, INK);
}

/// What the System tab's stat card says after the number of games: the card's free space once known (`free` in bytes).
pub fn games_line(out: &mut impl Write, free: Option<u64>) {
    match free {
        Some(b) => {
            let _ = write!(out, "· {} free", fortuna_library::Size(b));
        }
        None => {
            let _ = write!(out, "in the index");
        }
    }
}

// ---- Lucina -------------------------------------------------------------------------------------------------------

/// The Lucina tab's bottom screen until its chat and agents screens land: her mark, her name, the tab bar.
pub fn lucina(cv: &mut Canvas, focused: bool) {
    s::bottom_backdrop(cv);
    let mid = l::CONTENT_BOTTOM / 2;
    cv.icon(&ic::LUCINA_24, SCREEN_W / 2 - 12, mid - 30, INK_2);
    cv.text_centre(s::HEADLINE, SCREEN_W / 2, mid + 12, "Lucina", INK);
    cv.text_centre(
        s::FOOTNOTE,
        SCREEN_W / 2,
        mid + 28,
        "Chat and agents",
        INK_2,
    );
    tab_bar(cv, l::TAB_LUCINA, focused);
}

/// The Lucina tab's top screen: her name and one line (content only: the top screen takes no touch).
pub fn lucina_top(cv: &mut Canvas, bar: &Bar, line: &str) {
    s::top_backdrop(cv);
    strip(cv, bar);
    let g = l::EDGE;
    let head = Rect::new(g, 18, SCREEN_W - 2 * g, 70);
    s::material(cv, head.x, head.y, head.w, head.h, l::PANEL_R);
    cv.icon(&ic::LUCINA_24, head.x + 10, head.y + 14, INK);
    cv.text(s::DISPLAY, head.x + 42, head.y + 36, "Lucina", INK);
    cv.text_fit(
        s::FOOTNOTE,
        head.x + 12,
        head.y + 56,
        line,
        head.w - 24,
        INK_2,
    );
}

// ---- System -------------------------------------------------------------------------------------------------------

/// One row of a grouped list (System, Files, search): an icon, a label, an optional state mark, a value on the right.
#[derive(Clone, Copy, Debug)]
pub struct Row<'a> {
    pub icon: &'static Icon,
    pub label: &'a str,
    /// A state mark before the value: true = check, false = cross.
    pub ok: Option<bool>,
    pub value: &'a str,
    /// A chevron at the right: the row opens something.
    pub opens: bool,
}

/// Rows in one material group, `first_row` being the on-screen slot of the first; `focus` is the focused slot.
pub fn rows(cv: &mut Canvas, rows: &[Row], first_slot: i32, focus: Option<i32>) {
    let n = rows.len() as i32;
    if n == 0 {
        return;
    }
    let top = l::row(first_slot);
    s::material(cv, top.x, top.y, top.w, n * l::ROW_H, l::PANEL_R);
    for (i, r) in rows.iter().enumerate() {
        let b = l::row(first_slot + i as i32);
        if i > 0 {
            cv.fill(b.x + 30, b.y, b.w - 30, 1, s::HAIR);
        }
        row(cv, b, r);
    }
    // the ring after every row, so no later separator is drawn over it
    if let Some(f) = focus.filter(|f| (first_slot..first_slot + n).contains(f)) {
        let b = l::row(f);
        s::focus(cv, b.x + 1, b.y + 1, b.w - 2, b.h - 2, 6);
    }
}

fn row(cv: &mut Canvas, b: Rect, r: &Row) {
    cv.icon(r.icon, b.x + 8, b.y + 4, INK_2);
    let mut right = b.right() - 9;
    if r.opens {
        cv.icon(&ic::NEXT_12, right - 10, b.y + 6, INK_2);
        right -= 14;
    }
    // the value takes at most three fifths of the row, cut with "…" past that; the label gets the rest
    let vmax = (right - (b.x + 30)) * 3 / 5;
    let vw = cv.text_right_fit(s::FOOTNOTE, right, b.y + 16, r.value, vmax, INK_2);
    let mut lmax = right - vw - 6 - (b.x + 30);
    if let Some(ok) = r.ok {
        let (icon, col) = if ok {
            (&ic::CHECK_12, POSITIVE)
        } else {
            (&ic::CROSS_12, LIVE)
        };
        cv.icon(icon, right - vw - 15, b.y + 6, col);
        lmax -= 15;
    }
    cv.text_fit(s::BODY, b.x + 30, b.y + 16, r.label, lmax, INK);
}

/// The System screen's bottom: its rows and the Restart button. Restart is red only while a transfer would be cut.
pub fn system(cv: &mut Canvas, list: &[Row], transfer_running: bool, focus: Option<i32>) {
    s::bottom_backdrop(cv);
    rows(
        cv,
        &list[..list.len().min(l::SYSTEM_ROWS as usize)],
        0,
        focus,
    );
    let b = l::RESTART;
    let ink = if transfer_running {
        s::glass(cv, b.x, b.y, b.w, b.h, b.h / 2);
        LIVE
    } else {
        cv.pill(b.x, b.y, b.w, b.h, ACCENT_FILL);
        INK
    };
    let w = s::HEADLINE.width("Restart") + 18;
    cv.icon(&ic::RESTART_16, b.cx() - w / 2, b.y + 4, ink);
    cv.text(s::HEADLINE, b.cx() - w / 2 + 18, b.y + 16, "Restart", ink);
    if focus == Some(l::SYSTEM_ROWS) {
        s::focus(cv, b.x, b.y, b.w, b.h, b.h / 2);
    }
    tab_bar(cv, l::TAB_SYSTEM, focus == Some(-1));
}

/// One stat card: an icon and label, a value in the display face, a short line after it.
#[derive(Clone, Copy, Debug)]
pub struct Stat<'a> {
    pub icon: &'static Icon,
    pub label: &'a str,
    pub value: &'a str,
    pub line: &'a str,
}

/// System's top screen: the name and version (the one place they show), and one stat card.
pub fn system_top(cv: &mut Canvas, bar: &Bar, version: &str, boots: u32, stat: &Stat) {
    s::top_backdrop(cv);
    strip(cv, bar);
    let g = l::EDGE;
    let head = Rect::new(g, 18, SCREEN_W - 2 * g, 70);
    s::material(cv, head.x, head.y, head.w, head.h, l::PANEL_R);
    cv.text(s::DISPLAY, head.x + 10, head.y + 36, "Fortuna", INK);
    let mut v = Buf::<40>::new();
    if boots > 0 {
        let _ = write!(v, "Version {version} · boot {boots}");
    } else {
        let _ = write!(v, "Version {version}");
    }
    cv.text_fit(
        s::FOOTNOTE,
        head.x + 12,
        head.y + 56,
        v.s(),
        head.w - 24,
        INK_2,
    );
    let card = Rect::new(g, head.bottom() + g, head.w, 56);
    s::material(cv, card.x, card.y, card.w, card.h, l::PANEL_R);
    label(cv, card.x + 9, card.y + 7, stat.icon, stat.label);
    let w = cv.text_fit(
        s::VALUE,
        card.x + 9,
        card.y + 40,
        stat.value,
        card.w - 18,
        INK,
    );
    cv.text_fit(
        s::FOOTNOTE,
        card.x + 9 + w + 6,
        card.y + 40,
        stat.line,
        card.w - 18 - w - 6,
        INK_2,
    );
}

// ---- dialogs ------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    /// Cancel: a quiet field pill.
    Plain,
    /// The main action: accentFill.
    Primary,
    /// An action that would cut something running: red text.
    Destructive,
}

/// What the scrim keeps of the page under a dialog: tokens.json scrim #00000099.
pub(crate) const SCRIM: Rgba = Rgba::new(0, 0, 0, c::SCRIM_ALPHA);
/// tokens.json field (#76768029): a quiet button.
pub(crate) const FIELD: Rgba = Rgba::new(0x76, 0x76, 0x80, c::FIELD_ALPHA);

/// A dialog over whatever the frame holds: the scrim, a glass card with a title, one or two short lines and one or two
/// verb buttons; `focus` is the focused button. Returns the buttons' rectangles.
pub fn alert(
    cv: &mut Canvas,
    title: &str,
    line: &str,
    buttons: &[(&str, Button)],
    focus: Option<usize>,
) -> [Rect; 2] {
    // the page under a dialog is flattened into the base: the dialog's own changes redraw only the dialog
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
    let mut out = [Rect::default(); 2];
    let n = buttons.len().clamp(1, 2) as i32;
    for (i, (label, kind)) in buttons.iter().take(2).enumerate() {
        let b = l::alert_button(a, i as i32, n);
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

// ---- boot ---------------------------------------------------------------------------------------------------------

/// The boot screen on the top: the name in the display face, a ring for the steps, what is starting.
pub fn boot(cv: &mut Canvas, step: u32, steps: u32, what: &str) {
    s::top_backdrop(cv);
    cv.text_centre(s::DISPLAY_XL, SCREEN_W / 2, 92, "Fortuna", INK);
    cv.ring(
        SCREEN_W as f32 / 2.0,
        124.0,
        10.0,
        2.5,
        0,
        step,
        steps.max(1),
        ACCENT,
        s::HAIR,
    );
    cv.text_centre(s::FOOTNOTE, SCREEN_W / 2, 152, what, INK_2);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(free: Option<u64>) -> Buf<64> {
        let mut b = Buf::<64>::new();
        games_line(&mut b, free);
        b
    }

    #[test]
    fn games_line_has_the_free_space() {
        assert_eq!(line(None).s(), "in the index");
        assert_eq!(line(Some(1 << 30)).s(), "\u{b7} 1.0 GB free");
        assert_eq!(line(Some(7_400_000_000)).s(), "\u{b7} 6.9 GB free");
        assert_eq!(line(Some(0)).s(), "\u{b7} 0 B free");
    }

    #[test]
    fn games_line_fits_the_stat_card() {
        // the longest case: four digits of games in the value face, a free space in TB, in the card's inner width
        let b = line(Some(2_000_000_000_000));
        let w = l::SCREEN_W - 2 * l::EDGE - 2 * l::TILE_PAD - s::VALUE.width("9999") - 6;
        assert!(
            s::FOOTNOTE.width(b.s()) <= w,
            "{} px for {} px",
            s::FOOTNOTE.width(b.s()),
            w
        );
    }

    #[test]
    fn the_longest_values_fit_their_dashboard_tile() {
        let inner = l::tile_inner(l::DASH_COL_W);
        // the Wi-Fi address on its own line in the BODY face: the longest IPv4 address
        let ip = s::BODY.width("255.255.255.255");
        assert!(ip <= inner, "address {ip} px in {inner} px");
        // the uptime in the value face, the headers with their icon, the longest state words
        let up = s::VALUE.width("999 d 23 h");
        assert!(up <= inner, "uptime {up} px in {inner} px");
        for h in ["Wi-Fi", "Uptime", "Activity", "Watchdog"] {
            let w = 16 + s::CAPTION.width(h);
            assert!(w <= inner, "header {h:?} {w} px in {inner} px");
        }
        // Wi-Fi's check beside its label
        assert!(16 + s::CAPTION.width("Wi-Fi") + 5 + 12 <= inner);
        for w in ["Recovered", "Stalled 999 s", "99:59 left", "Paused"] {
            assert!(s::FOOTNOTE.width(w) <= inner, "{w:?} does not fit");
        }
        assert!(14 + s::HEADLINE.width("Main") <= inner);
        assert!(s::HEADLINE.width("Indexing games") <= inner);
        assert!(s::HEADLINE.width("Downloading") <= inner);
        // the transfer's second line at its longest
        assert!(s::FOOTNOTE.width("99.9 MB · 9999 KB/s") <= inner);
    }
}
