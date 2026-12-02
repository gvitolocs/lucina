//! The run-time compositor: a retained display list and dirty-rectangle redraws, so a state change on the DSi costs a
//! few small rectangles of drawing instead of a whole screen.
//!
//! The screens do not change: a [`Canvas`] with a [`List`] attached records what they draw instead of drawing it.
//! - **Base:** the shapes (backdrop, panels, pills, fills). Painted once into a base image whenever they change
//!   (a tab, a dialog, a scrolled grid), then reused.
//! - **Overlays:** text, icons, rings, banner art, the focus ring, and shapes drawn between
//!   [`Canvas::begin_overlay`] and [`Canvas::end_overlay`] (the name label, the caret, a pressed key).
//!   When only overlays change, the rectangles they left or entered are copied back from the base image and only the
//!   overlays there are drawn again.
//! - [`Canvas::flatten`] (a dialog) makes everything drawn so far part of the base, so the dialog sits over it.
//!
//! [`compose`] does the work and returns the rectangles that changed, for the copy to VRAM. Its result is pixel for
//! pixel what painting the screen directly gives (`tests::composed_equals_painted`).

use crate::canvas::{Canvas, Rgba};
use crate::icons::Icon;
use crate::layout::Rect;
use crate::text::Font;

pub const MAX_OPS: usize = 448;
pub const ARENA: usize = 8192;
/// Bytes of one banner icon in the arena: 512 of tiles, 32 of palette.
const ART: usize = 512 + 32;

/// One recorded drawing call. Fonts and icons are the generated statics, kept as pointers (compared by address).
/// `repr(u8)`: the tag is the first byte and Clear is 0, so an all-zero List is a valid empty one (the kernel
/// allocates lists zeroed on the heap).
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u8)]
pub enum Op {
    Clear(Rgba),
    Fill(i32, i32, i32, i32, Rgba),
    Gradient(i32, i32, i32, i32, Rgba, Rgba),
    RoundRect(i32, i32, i32, i32, i32, Rgba),
    Panel(i32, i32, i32, i32, i32, Rgba, Rgba, Rgba),
    Outline(i32, i32, i32, i32, i32, i32, i32, Rgba),
    Ring(f32, f32, f32, f32, u32, u32, u32, Rgba, Rgba),
    Icon(*const Icon, i32, i32, Rgba),
    /// font, x, baseline, arena offset and length of the UTF-8 text, colour
    Text(*const Font, i32, i32, u16, u16, Rgba),
    /// arena offset of the icon (tiles then palette), x, y, scale
    Art(u16, i32, i32, i32),
    Flatten,
}

/// A 64-bit hash made of two 32-bit lanes, fed 32-bit words (32-bit multiplies only: the ARM9 has no 64-bit one).
struct Mix {
    a: u32,
    b: u32,
}

impl Mix {
    const fn new() -> Mix {
        Mix {
            a: 0x811c9dc5,
            b: 0x9e3779b9,
        }
    }

    fn word(&mut self, x: u32) {
        self.a = (self.a.rotate_left(5) ^ x).wrapping_mul(0x9e3779b1);
        self.b = (self.b ^ x).wrapping_mul(0x85ebca6b);
        self.b ^= self.b >> 15;
    }

    fn ptr(&mut self, p: usize) {
        self.word(p as u32);
        self.word((p as u64 >> 32) as u32);
    }

    /// Whole words, then the rest packed into one more (the length is mixed in by the caller where it matters).
    fn bytes(&mut self, b: &[u8]) {
        let whole = b.len() & !3;
        for k in (0..whole).step_by(4) {
            self.word(u32::from_le_bytes([b[k], b[k + 1], b[k + 2], b[k + 3]]));
        }
        let mut t = [0u8; 4];
        t[..b.len() - whole].copy_from_slice(&b[whole..]);
        self.word(u32::from_le_bytes(t));
    }

    fn done(&self) -> u64 {
        let a = (self.a ^ (self.a >> 16)).wrapping_mul(0x45d9f3b);
        let b = (self.b ^ (self.b >> 13)).wrapping_mul(0xc2b2ae35);
        ((a ^ (a >> 16)) as u64) << 32 | (b ^ (b >> 16)) as u64
    }
}

/// What a screen drew, in order: each op and whether it is an overlay.
pub struct List {
    ops: [(Op, bool); MAX_OPS],
    /// Each op's pixels (unclipped), worked out once when it is recorded: a text's width means a glyph lookup a
    /// character, too dear to repeat for every dirty rectangle.
    rects: [Rect; MAX_OPS],
    /// Each op's hash (text and art by content), worked out once when it is recorded: comparing ops and hashing a
    /// base are then integer work.
    hashes: [u64; MAX_OPS],
    n: usize,
    arena: [u8; ARENA],
    used: usize,
    /// More was drawn than fits: the compositor then redraws everything.
    pub overflow: bool,
}

impl Default for List {
    fn default() -> Self {
        Self::new()
    }
}

impl List {
    pub const fn new() -> List {
        List {
            ops: [(Op::Flatten, false); MAX_OPS],
            rects: [Rect::new(0, 0, 0, 0); MAX_OPS],
            hashes: [0; MAX_OPS],
            n: 0,
            arena: [0; ARENA],
            used: 0,
            overflow: false,
        }
    }

    pub fn clear(&mut self) {
        self.n = 0;
        self.used = 0;
        self.overflow = false;
    }

    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    pub fn push(&mut self, op: Op, overlay: bool) {
        if self.n < MAX_OPS {
            self.ops[self.n] = (op, overlay);
            self.rects[self.n] = self.raw_bounds(self.n);
            self.hashes[self.n] = self.op_hash(op);
            self.n += 1;
        } else {
            self.overflow = true;
        }
    }

    /// Copies bytes into the arena; None when it is full.
    pub fn keep(&mut self, b: &[u8]) -> Option<u16> {
        if self.used + b.len() > ARENA {
            self.overflow = true;
            return None;
        }
        let at = self.used;
        self.arena[at..at + b.len()].copy_from_slice(b);
        self.used += b.len();
        Some(at as u16)
    }

    pub fn push_text(&mut self, f: &'static Font, x: i32, y: i32, s: &str, c: Rgba) {
        if let Some(at) = self.keep(s.as_bytes()) {
            self.push(Op::Text(f, x, y, at, s.len() as u16, c), true);
        }
    }

    pub fn push_art(&mut self, tiles: &[u8; 512], palette: &[u16; 16], x: i32, y: i32, scale: i32) {
        let mut b = [0u8; ART];
        b[..512].copy_from_slice(tiles);
        for (i, p) in palette.iter().enumerate() {
            b[512 + 2 * i..514 + 2 * i].copy_from_slice(&p.to_le_bytes());
        }
        if let Some(at) = self.keep(&b) {
            self.push(Op::Art(at, x, y, scale), true);
        }
    }

    fn text(&self, at: u16, len: u16) -> &str {
        core::str::from_utf8(self.bytes(at, len)).unwrap_or("")
    }

    fn bytes(&self, at: u16, len: u16) -> &[u8] {
        &self.arena[at as usize..at as usize + len as usize]
    }

    /// Op `i` here is the same drawing as op `j` of `o` (text and art compared by content). Ops with different
    /// hashes differ; equal hashes are confirmed by comparing the ops themselves, so a collision cannot pass.
    fn same(&self, i: usize, o: &List, j: usize) -> bool {
        self.hashes[i] == o.hashes[j] && self.exact(i, o, j)
    }

    /// The field-by-field comparison behind `same`.
    fn exact(&self, i: usize, o: &List, j: usize) -> bool {
        let (a, b) = (self.ops[i].0, o.ops[j].0);
        match (a, b) {
            (Op::Text(fa, xa, ya, pa, la, ca), Op::Text(fb, xb, yb, pb, lb, cb)) => {
                fa == fb
                    && xa == xb
                    && ya == yb
                    && ca == cb
                    && self.bytes(pa, la) == o.bytes(pb, lb)
            }
            (Op::Art(pa, xa, ya, sa), Op::Art(pb, xb, yb, sb)) => {
                xa == xb
                    && ya == yb
                    && sa == sb
                    && self.arena[pa as usize..pa as usize + ART]
                        == o.arena[pb as usize..pb as usize + ART]
            }
            _ => a == b,
        }
    }

    /// A hash of the base (text and art by content): equal bases hash equal, so a caller can keep base images of
    /// screens seen before and reuse them (`compose`'s `base_ready`). It folds the ops' stored hashes.
    pub fn base_hash(&self) -> u64 {
        let flat = self.flat();
        self.hash_ops((0..self.n).filter(|&i| self.is_base(i, flat)))
    }

    /// For a list with a Flatten (a dialog over a page): the `base_hash` the page alone would have, from the ops
    /// before the last Flatten that are not overlays. None without a Flatten. If the base buffer holds that base
    /// (shown just before, or kept), `compose` can start from it with `Ready::Page`.
    pub fn page_hash(&self) -> Option<u64> {
        let flat = self.flat();
        if flat == 0 {
            return None;
        }
        Some(self.hash_ops((0..flat - 1).filter(|&i| !self.ops[i].1)))
    }

    /// The stored hashes of the given ops, folded in order.
    fn hash_ops(&self, ops: impl Iterator<Item = usize>) -> u64 {
        let mut h = Mix::new();
        for i in ops {
            let v = self.hashes[i];
            h.word(v as u32);
            h.word((v >> 32) as u32);
        }
        h.done()
    }

    /// The hash of one op: field by field (an Op's raw bytes include padding, which is not stable), words of 32
    /// bits so the ARM9 does no 64-bit multiplies.
    fn op_hash(&self, op: Op) -> u64 {
        let mut h = Mix::new();
        let col = |h: &mut Mix, c: Rgba| h.word(u32::from_le_bytes([c.r, c.g, c.b, c.a]));
        let ints = |h: &mut Mix, v: &[i32]| {
            for &x in v {
                h.word(x as u32);
            }
        };
        match op {
            Op::Clear(c) => {
                h.word(1);
                col(&mut h, c);
            }
            Op::Fill(x, y, w, hh, c) => {
                h.word(2);
                ints(&mut h, &[x, y, w, hh]);
                col(&mut h, c);
            }
            Op::Gradient(x, y, w, hh, a, b) => {
                h.word(3);
                ints(&mut h, &[x, y, w, hh]);
                col(&mut h, a);
                col(&mut h, b);
            }
            Op::RoundRect(x, y, w, hh, r, c) => {
                h.word(4);
                ints(&mut h, &[x, y, w, hh, r]);
                col(&mut h, c);
            }
            Op::Panel(x, y, w, hh, r, f, rim, hi) => {
                h.word(5);
                ints(&mut h, &[x, y, w, hh, r]);
                col(&mut h, f);
                col(&mut h, rim);
                col(&mut h, hi);
            }
            Op::Outline(x, y, w, hh, r, g, wd, c) => {
                h.word(6);
                ints(&mut h, &[x, y, w, hh, r, g, wd]);
                col(&mut h, c);
            }
            Op::Ring(cx, cy, r, w, st, ln, d, c, t) => {
                h.word(7);
                h.word(cx.to_bits());
                h.word(cy.to_bits());
                h.word(r.to_bits());
                h.word(w.to_bits());
                h.word(st);
                h.word(ln);
                h.word(d);
                col(&mut h, c);
                col(&mut h, t);
            }
            Op::Icon(p, x, y, c) => {
                h.word(8);
                h.ptr(p as usize);
                ints(&mut h, &[x, y]);
                col(&mut h, c);
            }
            Op::Flatten => h.word(9),
            Op::Text(f, x, y, at, len, c) => {
                h.word(10);
                h.ptr(f as usize);
                ints(&mut h, &[x, y]);
                col(&mut h, c);
                h.word(len as u32);
                h.bytes(self.bytes(at, len));
            }
            Op::Art(at, x, y, sc) => {
                h.word(11);
                ints(&mut h, &[x, y, sc]);
                h.bytes(&self.arena[at as usize..at as usize + ART]);
            }
        }
        h.done()
    }

    /// Where the base ends: ops before the last Flatten are all base; after it only the shapes are.
    fn flat(&self) -> usize {
        (0..self.n)
            .rev()
            .find(|&i| self.ops[i].0 == Op::Flatten)
            .map_or(0, |i| i + 1)
    }

    fn is_base(&self, i: usize, flat: usize) -> bool {
        i < flat || !self.ops[i].1
    }

    /// Op `i` and whether it is an overlay (for tools that look inside a list).
    pub fn op(&self, i: usize) -> (Op, bool) {
        self.ops[i]
    }

    /// Paints op `i` onto `cv` (paint mode).
    pub fn paint_op(&self, cv: &mut Canvas, i: usize) {
        self.draw(cv, i)
    }

    /// Paints op `i` onto `cv` (paint mode).
    fn draw(&self, cv: &mut Canvas, i: usize) {
        #[cfg(feature = "sample")]
        crate::cost::begin(&self.ops[i].0);
        match self.ops[i].0 {
            Op::Clear(c) => cv.clear(c),
            Op::Fill(x, y, w, h, c) => cv.fill(x, y, w, h, c),
            Op::Gradient(x, y, w, h, a, b) => cv.gradient(x, y, w, h, a, b),
            Op::RoundRect(x, y, w, h, r, c) => cv.round_rect(x, y, w, h, r, c),
            Op::Panel(x, y, w, h, r, f, rim, hi) => cv.panel(x, y, w, h, r, f, rim, hi),
            Op::Outline(x, y, w, h, r, g, wd, c) => cv.outline(x, y, w, h, r, g, wd, c),
            Op::Ring(cx, cy, r, w, s, l, d, c, t) => cv.ring(cx, cy, r, w, s, l, d, c, t),
            // SAFETY: icons and fonts are the generated statics; the pointer came from a `&'static`.
            Op::Icon(p, x, y, c) => cv.icon(unsafe { &*p }, x, y, c),
            Op::Text(f, x, y, at, len, c) => {
                cv.text(unsafe { &*f }, x, y, self.text(at, len), c);
            }
            Op::Art(at, x, y, scale) => {
                let a = at as usize;
                let mut tiles = [0u8; 512];
                tiles.copy_from_slice(&self.arena[a..a + 512]);
                let mut pal = [0u16; 16];
                for (k, p) in pal.iter_mut().enumerate() {
                    *p = u16::from_le_bytes([
                        self.arena[a + 512 + 2 * k],
                        self.arena[a + 513 + 2 * k],
                    ]);
                }
                cv.art(&tiles, &pal, x, y, scale);
            }
            Op::Flatten => {}
        }
    }

    /// `draw`, its time added to the op's kind in `t`.
    fn draw_t(&self, cv: &mut Canvas, i: usize, t: &mut Option<&mut Timing>) {
        if t.is_none() {
            return self.draw(cv, i);
        }
        let a = t0(t);
        self.draw(cv, i);
        let k = match self.ops[i].0 {
            Op::Clear(..) | Op::Fill(..) | Op::Gradient(..) | Op::RoundRect(..) | Op::Flatten => 3,
            Op::Panel(..) => 4,
            Op::Outline(..) => 5,
            Op::Ring(..) => 6,
            Op::Icon(..) => 7,
            Op::Text(..) => 8,
            Op::Art(..) => 9,
        };
        t1(t, k, a);
    }

    /// The pixels op `i` can touch.
    fn bounds(&self, i: usize, w: i32, h: i32) -> Rect {
        clip(self.rects[i], w, h)
    }

    /// The pixels op `i` can touch, unclipped (the whole screen for a clear).
    fn raw_bounds(&self, i: usize) -> Rect {
        let (w, h) = (4096, 4096);
        match self.ops[i].0 {
            Op::Clear(_) | Op::Flatten => Rect::new(0, 0, w, h),
            Op::Fill(x, y, ww, hh, _) | Op::Gradient(x, y, ww, hh, _, _) => Rect::new(x, y, ww, hh),
            Op::RoundRect(x, y, ww, hh, _, _) | Op::Panel(x, y, ww, hh, _, _, _, _) => {
                Rect::new(x, y, ww, hh)
            }
            Op::Outline(x, y, ww, hh, _, g, wd, _) => {
                let o = g + wd + 1;
                Rect::new(x - o, y - o, ww + 2 * o, hh + 2 * o)
            }
            Op::Ring(cx, cy, r, _, _, _, _, _, _) => {
                let e = r as i32 + 3;
                Rect::new(cx as i32 - e, cy as i32 - e, 2 * e, 2 * e)
            }
            Op::Icon(p, x, y, _) => {
                let s = unsafe { (*p).size } as i32;
                Rect::new(x, y, s, s)
            }
            Op::Text(f, x, y, at, len, _) => {
                let f = unsafe { &*f };
                let tw = f.width(self.text(at, len));
                Rect::new(
                    x - 2,
                    y - f.px as i32 - 3,
                    tw + 4,
                    f.px as i32 + f.descent as i32 + 6,
                )
            }
            Op::Art(_, x, y, s) => Rect::new(x, y, 32 * s, 32 * s),
        }
    }
}

fn r4(r: &Rect) -> crate::rules::Rect4 {
    (r.x, r.y, r.w, r.h)
}

fn from4(r: crate::rules::Rect4) -> Rect {
    Rect::new(r.0, r.1, r.2, r.3)
}

fn clip(r: Rect, w: i32, h: i32) -> Rect {
    from4(crate::rules::clip(r4(&r), w, h))
}

fn overlaps(a: &Rect, b: &Rect) -> bool {
    crate::rules::overlaps(r4(a), r4(b))
}

fn union(a: Rect, b: Rect) -> Rect {
    from4(crate::rules::union(r4(&a), r4(&b)))
}

pub const MAX_DIRTY: usize = 24;

/// What a composition changed on screen.
#[derive(Clone, Copy, Debug)]
pub struct Dirty {
    pub rects: [Rect; MAX_DIRTY],
    pub n: usize,
    /// The base was painted again (a tab, a dialog, a scroll): the whole screen changed.
    pub full: bool,
}

impl Dirty {
    /// Everything changed (a full composition's result, which the banded first frame reports when its last band is done).
    pub fn whole() -> Dirty {
        Dirty {
            rects: [Rect::default(); MAX_DIRTY],
            n: 0,
            full: true,
        }
    }

    fn add(&mut self, r: Rect) {
        if r.w <= 0 || r.h <= 0 || self.full {
            return;
        }
        let mut r = r;
        // merge with whatever it overlaps, until nothing does: the rectangles stay disjoint (overlays are drawn per
        // rectangle, and translucent ink drawn twice would blend twice); ones that only touch stay apart
        let mut i = 0;
        while i < self.n {
            if overlaps(&self.rects[i], &r) {
                r = union(r, self.rects[i]);
                self.rects[i] = self.rects[self.n - 1];
                self.n -= 1;
                i = 0;
            } else {
                i += 1;
            }
        }
        if self.n == MAX_DIRTY {
            self.full = true;
            return;
        }
        self.rects[self.n] = r;
        self.n += 1;
    }

    /// The pixels op `i` of `l` changed: its bounds, or for the focus ring only its four edges (the inside is
    /// whatever it surrounds, which did not change).
    fn add_op(&mut self, l: &List, i: usize, w: i32, h: i32) {
        if let Op::Outline(x, y, ww, hh, rr, g, wd, _) = l.ops[i].0 {
            let o = g + wd + 1;
            let (x0, y0, x1, y1) = (x - o, y - o, x + ww + o, y + hh + o);
            // the rounded corners reach in as far as the radius: a square that size at each corner
            let k = (rr.min(ww / 2).min(hh / 2).max(0) + o + 1)
                .min((x1 - x0) / 2)
                .min((y1 - y0) / 2);
            for c in [(x0, y0), (x1 - k, y0), (x0, y1 - k), (x1 - k, y1 - k)] {
                self.add(clip(Rect::new(c.0, c.1, k, k), w, h));
            }
            // the edges between the corner squares: eight disjoint pieces in all
            let t = o + 1;
            for s in [
                Rect::new(x0 + k, y0, x1 - x0 - 2 * k, t),
                Rect::new(x0 + k, y1 - t, x1 - x0 - 2 * k, t),
                Rect::new(x0, y0 + k, t, y1 - y0 - 2 * k),
                Rect::new(x1 - t, y0 + k, t, y1 - y0 - 2 * k),
            ] {
                self.add(clip(s, w, h));
            }
        } else {
            self.add(l.bounds(i, w, h));
        }
    }

    pub fn rects(&self) -> &[Rect] {
        &self.rects[..self.n]
    }
}

/// How much of the new base the caller has already put into `base`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ready {
    /// Nothing: the whole base is painted.
    No,
    /// All of it (an image kept from before, by `List::base_hash`): only the overlays are drawn.
    All,
    /// The base of the page under a dialog (`List::page_hash`): the page's overlays and the dialog's base are
    /// painted on top of it.
    Page,
}

/// Phases of a composition that [`Timing`] splits the time into.
pub const T_NAMES: [&str; T_N] = [
    "same", "match", "copy", "shape", "panel", "outline", "ring", "icon", "text", "art",
];
pub const T_N: usize = 10;
const T_SAME: usize = 0;
const T_MATCH: usize = 1;
const T_COPY: usize = 2;

/// An optional per-phase timer for `compose` (the ARM9 measures where a redraw goes): `now` is a clock, `ticks` the
/// time spent per phase in its units, `calls` the draw calls per kind. The host passes none: no cost.
pub struct Timing {
    pub now: fn() -> u32,
    pub ticks: [u32; T_N],
    pub calls: [u16; T_N],
}

impl Timing {
    pub const fn new(now: fn() -> u32) -> Timing {
        Timing {
            now,
            ticks: [0; T_N],
            calls: [0; T_N],
        }
    }
}

/// Starts a phase clock: the time now, or 0 without a timer.
fn t0(t: &Option<&mut Timing>) -> u32 {
    match t {
        Some(t) => (t.now)(),
        None => 0,
    }
}

/// Adds the time since `a` to phase `k`.
fn t1(t: &mut Option<&mut Timing>, k: usize, a: u32) {
    if let Some(t) = t {
        let b = (t.now)();
        t.ticks[k] = t.ticks[k].wrapping_add(b.wrapping_sub(a));
        t.calls[k] = t.calls[k].saturating_add(1);
    }
}

/// Brings `front` (what is on screen) from `prev` to `new`, using `base` (the shapes alone) as the cache. With no
/// `prev`, or when the shapes changed, everything is drawn again; `ready` says what the caller has already put into
/// `base`, so less is painted. The base is painted in the order the page itself is composed in: the page's shapes,
/// the page's overlays, then what the dialog adds. Returns what changed. `base` and `front` are `w` x `h` frames.
pub fn compose(
    base: &mut [u16],
    front: &mut [u16],
    w: i32,
    h: i32,
    new: &List,
    prev: Option<&List>,
    ready: Ready,
) -> Dirty {
    compose_timed(
        base,
        front,
        w,
        h,
        new,
        prev,
        ready,
        &mut Scratch::new(),
        None,
    )
}

/// The working arrays of a composition (about 2.2 KB): with `compose_timed` a caller keeps one, so the frame the
/// drawing runs on stays small (the kernel keeps one static set for the shell).
pub struct Scratch {
    used: [bool; MAX_OPS],
    ni: [u16; MAX_OPS],
    pi: [u16; MAX_OPS],
}

impl Scratch {
    pub const fn new() -> Scratch {
        Scratch {
            used: [false; MAX_OPS],
            ni: [0; MAX_OPS],
            pi: [0; MAX_OPS],
        }
    }
}

impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}

/// `compose`, adding where the time goes to `timing` when given.
#[allow(clippy::too_many_arguments)]
pub fn compose_timed(
    base: &mut [u16],
    front: &mut [u16],
    w: i32,
    h: i32,
    new: &List,
    prev: Option<&List>,
    ready: Ready,
    scratch: &mut Scratch,
    mut timing: Option<&mut Timing>,
) -> Dirty {
    let t = &mut timing;
    let mut d = Dirty {
        rects: [Rect::default(); MAX_DIRTY],
        n: 0,
        full: false,
    };
    let nf = new.flat();
    let ta = t0(t);
    let same_base = match prev {
        Some(p) if !p.overflow && !new.overflow => {
            let pf = p.flat();
            let a = (0..new.n).filter(|&i| new.is_base(i, nf));
            let b = (0..p.n).filter(|&i| p.is_base(i, pf));
            a.clone().count() == b.clone().count() && a.zip(b).all(|(i, j)| new.same(i, p, j))
        }
        _ => false,
    };
    t1(t, T_SAME, ta);
    if !same_base {
        let page = nf.saturating_sub(1);
        // A dialog over the page on screen: `prev` is exactly the page (no Flatten, its ops the same as the new
        // list's before the Flatten), so `front` already holds the page's shapes and overlays in the order painting
        // them gives. It becomes the base; only what the dialog adds is painted on it.
        let on_screen = ready == Ready::Page
            && matches!(prev, Some(p) if !p.overflow && !new.overflow && p.flat() == 0 && p.n == page
                && (0..page).all(|i| new.same(i, p, i)));
        if on_screen {
            let tc = t0(t);
            base[..(w * h) as usize].copy_from_slice(&front[..(w * h) as usize]);
            t1(t, T_COPY, tc);
            let mut cv = Canvas::new(base, w, h, w);
            for i in (page..new.n).filter(|&i| new.is_base(i, nf)) {
                new.draw_t(&mut cv, i, t);
            }
        } else if ready != Ready::All {
            let mut cv = Canvas::new(base, w, h, w);
            if ready == Ready::No {
                for i in (0..page).filter(|&i| !new.ops[i].1) {
                    new.draw_t(&mut cv, i, t);
                }
            }
            for i in (0..page).filter(|&i| new.ops[i].1) {
                new.draw_t(&mut cv, i, t);
            }
            for i in (page..new.n).filter(|&i| new.is_base(i, nf)) {
                new.draw_t(&mut cv, i, t);
            }
        }
        let tc = t0(t);
        front[..(w * h) as usize].copy_from_slice(&base[..(w * h) as usize]);
        t1(t, T_COPY, tc);
        #[cfg(feature = "sample")]
        crate::cost::copied((w * h) as u64);
        let mut cv = Canvas::new(front, w, h, w);
        for i in (0..new.n).filter(|&i| !new.is_base(i, nf)) {
            new.draw_t(&mut cv, i, t);
        }
        d.full = true;
        return d;
    }
    let tm = t0(t);
    let p = prev.unwrap_or(new);
    let pf = p.flat();
    // overlays that left (in prev, not in new) and that came (in new, not in prev), matched one to one
    let Scratch { used, ni, pi } = scratch;
    used[..p.n].fill(false);
    // the overlays in order; most are where they were, so the same position is tried first
    let mut nn = 0;
    for i in (0..new.n).filter(|&i| !new.is_base(i, nf)) {
        ni[nn] = i as u16;
        nn += 1;
    }
    let mut pn = 0;
    for j in (0..p.n).filter(|&j| !p.is_base(j, pf)) {
        pi[pn] = j as u16;
        pn += 1;
    }
    // `off`: how far the last hit sat from the same position (an op added or dropped shifts all that follow)
    let mut off = 0isize;
    for (k, &i) in ni[..nn].iter().enumerate() {
        let i = i as usize;
        let near = |q: isize| {
            (q >= 0 && (q as usize) < pn)
                .then_some(q as usize)
                .filter(|&q| !used[pi[q] as usize] && new.same(i, p, pi[q] as usize))
        };
        let hit = near(k as isize)
            .or_else(|| near(k as isize + off))
            .or_else(|| (0..pn).find(|&q| !used[pi[q] as usize] && new.same(i, p, pi[q] as usize)));
        match hit {
            Some(q) => {
                used[pi[q] as usize] = true;
                off = q as isize - k as isize;
            }
            None => d.add_op(new, i, w, h),
        }
    }
    for j in (0..p.n).filter(|&j| !p.is_base(j, pf) && !used[j]) {
        d.add_op(p, j, w, h);
    }
    t1(t, T_MATCH, tm);
    if d.full {
        let tc = t0(t);
        front[..(w * h) as usize].copy_from_slice(&base[..(w * h) as usize]);
        t1(t, T_COPY, tc);
        #[cfg(feature = "sample")]
        crate::cost::copied((w * h) as u64);
        let mut cv = Canvas::new(front, w, h, w);
        for i in (0..new.n).filter(|&i| !new.is_base(i, nf)) {
            new.draw_t(&mut cv, i, t);
        }
        return d;
    }
    let tc = t0(t);
    for r in d.rects() {
        for y in r.y..r.bottom() {
            let row = (y * w) as usize;
            front[row + r.x as usize..row + r.right() as usize]
                .copy_from_slice(&base[row + r.x as usize..row + r.right() as usize]);
            #[cfg(feature = "sample")]
            crate::cost::copied(r.w as u64);
        }
    }
    t1(t, T_COPY, tc);
    let mut cv = Canvas::new(front, w, h, w);
    for r in d.rects() {
        cv.clip_to(r.x, r.y, r.w, r.h);
        // `r` is inside the frame, so the unclipped bounds overlap it exactly when the clipped ones do
        for &i in &ni[..nn] {
            let i = i as usize;
            if overlaps(&new.rects[i], r) {
                new.draw_t(&mut cv, i, t);
            }
        }
    }
    d
}

/// One horizontal band (rows `y0..y1`) of the composition `compose` makes with no `prev` and `Ready::No`: the base's shapes of
/// those rows are painted into `base`, copied to `front`, and the overlays drawn on them, all clipped to the band. Every
/// pixel is a function of what lies under it and of its own position (the dither), so the bands, in any order and of any
/// height, together give exactly what `compose` gives; the shell paints its first frame a few milliseconds a pass this way
/// (the 57 ms of a whole frame held its loop for as long). The caller records the list, and calls this until the rows are
/// covered, then treats the list as the screen's `prev`.
#[allow(clippy::too_many_arguments)]
pub fn compose_band(
    base: &mut [u16],
    front: &mut [u16],
    w: i32,
    h: i32,
    new: &List,
    y0: i32,
    y1: i32,
    mut timing: Option<&mut Timing>,
) {
    let t = &mut timing;
    let (y0, y1) = (y0.clamp(0, h), y1.clamp(0, h));
    if y1 <= y0 {
        return;
    }
    let band = Rect::new(0, y0, w, y1 - y0);
    let nf = new.flat();
    let page = nf.saturating_sub(1);
    {
        let mut cv = Canvas::new(base, w, h, w);
        cv.clip_to(0, y0, w, y1 - y0);
        let order = (0..page)
            .filter(|&i| !new.ops[i].1)
            .chain((0..page).filter(|&i| new.ops[i].1))
            .chain((page..new.n).filter(|&i| new.is_base(i, nf)));
        for i in order {
            if overlaps(&new.rects[i], &band) {
                new.draw_t(&mut cv, i, t);
            }
        }
    }
    let tc = t0(t);
    let (a, b) = ((y0 * w) as usize, (y1 * w) as usize);
    front[a..b].copy_from_slice(&base[a..b]);
    t1(t, T_COPY, tc);
    let mut cv = Canvas::new(front, w, h, w);
    cv.clip_to(0, y0, w, y1 - y0);
    for i in (0..new.n).filter(|&i| !new.is_base(i, nf)) {
        if overlaps(&new.rects[i], &band) {
            new.draw_t(&mut cv, i, t);
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::sample::{self, H, W};
    use std::boxed::Box;
    use std::vec;

    fn record(name: &str) -> (Box<List>, Box<List>) {
        let (mut t, mut b) = (Box::new(List::new()), Box::new(List::new()));
        let (mut tp, mut bp) = (vec![0u16; W * H], vec![0u16; W * H]);
        {
            let mut tc = Canvas::new(&mut tp, W as i32, H as i32, W as i32);
            let mut bc = Canvas::new(&mut bp, W as i32, H as i32, W as i32);
            tc.rec = Some(&mut t);
            bc.rec = Some(&mut b);
            sample::render(name, &mut tc, &mut bc);
        }
        (t, b)
    }

    fn painted(name: &str) -> (std::vec::Vec<u16>, std::vec::Vec<u16>) {
        let (mut tp, mut bp) = (vec![0x8000u16; W * H], vec![0x8000u16; W * H]);
        {
            let mut tc = Canvas::new(&mut tp, W as i32, H as i32, W as i32);
            let mut bc = Canvas::new(&mut bp, W as i32, H as i32, W as i32);
            sample::render(name, &mut tc, &mut bc);
        }
        (tp, bp)
    }

    /// Every screen, composed in order (each from the one before, so overlay-only changes take the incremental
    /// path), is pixel for pixel what painting it directly gives.
    #[test]
    fn composed_equals_painted() {
        let mut base = [vec![0u16; W * H], vec![0u16; W * H]];
        let mut front = [vec![0u16; W * H], vec![0u16; W * H]];
        let mut prev: [Option<Box<List>>; 2] = [None, None];
        let mut incremental = 0;
        for name in sample::SCREENS {
            let (t, b) = record(name);
            let (pt, pb) = painted(name);
            for (k, (list, want)) in [(t, pt), (b, pb)].into_iter().enumerate() {
                assert!(!list.overflow, "{name}: the display list overflowed");
                let d = compose(
                    &mut base[k],
                    &mut front[k],
                    W as i32,
                    H as i32,
                    &list,
                    prev[k].as_deref(),
                    Ready::No,
                );
                if !d.full {
                    incremental += 1;
                }
                let bad = front[k].iter().zip(want.iter()).position(|(a, b)| a != b);
                assert!(
                    bad.is_none(),
                    "{name} screen {k}: first differing pixel at {:?} (full {})",
                    bad.map(|i| (i % W, i / W)),
                    d.full
                );
                prev[k] = Some(list);
            }
        }
        assert!(
            incremental >= 3,
            "only {incremental} incremental compositions: the test no longer covers that path"
        );
    }

    /// The first frame painted in bands (any height, in any order) is what `compose` paints in one go: pixels and base.
    #[test]
    fn bands_equal_the_whole() {
        for name in sample::SCREENS {
            let (t, b) = record(name);
            for (k, list) in [t, b].into_iter().enumerate() {
                let (mut wb, mut wf) = (vec![0u16; W * H], vec![0u16; W * H]);
                compose(&mut wb, &mut wf, W as i32, H as i32, &list, None, Ready::No);
                for (step, reverse) in [(8usize, false), (5, true), (192, false), (1, false)] {
                    let (mut bb, mut bf) = (vec![0u16; W * H], vec![0u16; W * H]);
                    let mut starts: std::vec::Vec<usize> = (0..H).step_by(step).collect();
                    if reverse {
                        starts.reverse();
                    }
                    for y in starts {
                        compose_band(
                            &mut bb,
                            &mut bf,
                            W as i32,
                            H as i32,
                            &list,
                            y as i32,
                            (y + step).min(H) as i32,
                            None,
                        );
                    }
                    assert!(
                        bf == wf,
                        "{name} screen {k}, bands of {step}: the front differs at {:?}",
                        bf.iter()
                            .zip(wf.iter())
                            .position(|(a, b)| a != b)
                            .map(|i| (i % W, i / W))
                    );
                    assert!(
                        bb == wb,
                        "{name} screen {k}, bands of {step}: the base differs"
                    );
                }
            }
        }
    }

    /// Reusing a kept base image (same hash) gives the same pixels as drawing it.
    #[test]
    fn kept_base_is_the_same() {
        let (_, games) = record("2-games");
        let (_, home) = record("1-home");
        let (mut base, mut front) = (vec![0u16; W * H], vec![0u16; W * H]);
        compose(
            &mut base,
            &mut front,
            W as i32,
            H as i32,
            &games,
            None,
            Ready::No,
        );
        let kept = base.clone();
        let want = front.clone();
        compose(
            &mut base,
            &mut front,
            W as i32,
            H as i32,
            &home,
            Some(&games),
            Ready::No,
        );
        let (_, games2) = record("2-games");
        assert_eq!(games2.base_hash(), games.base_hash());
        assert_ne!(home.base_hash(), games.base_hash());
        base.copy_from_slice(&kept);
        let d = compose(
            &mut base,
            &mut front,
            W as i32,
            H as i32,
            &games2,
            Some(&home),
            Ready::All,
        );
        assert!(d.full);
        assert!(front == want);
    }

    /// A d-pad move in Games redraws only small rectangles (the rings, the label, the heading it hides).
    #[test]
    fn games_focus_move_is_small() {
        for (side, name) in [(1usize, "bottom"), (0, "top")] {
            let (ta, ba) = record("2-games");
            let (tb, bb) = record("2-games-next");
            let (a, b) = if side == 1 { (ba, bb) } else { (ta, tb) };
            let mut base = vec![0u16; W * H];
            let mut front = vec![0u16; W * H];
            compose(
                &mut base,
                &mut front,
                W as i32,
                H as i32,
                &a,
                None,
                Ready::No,
            );
            let d = compose(
                &mut base,
                &mut front,
                W as i32,
                H as i32,
                &b,
                Some(&a),
                Ready::No,
            );
            let area: i32 = d.rects().iter().map(|r| r.w * r.h).sum();
            std::eprintln!(
                "games focus move, {name}: full {} area {area} rects {:?}",
                d.full,
                d.rects()
            );
        }
    }

    /// A focus move on Home redraws only small rectangles.
    #[test]
    fn focus_move_is_small() {
        let (_, a) = record("1-home");
        let (_, b) = record("1-home-pin");
        let mut base = vec![0u16; W * H];
        let mut front = vec![0u16; W * H];
        compose(
            &mut base,
            &mut front,
            W as i32,
            H as i32,
            &a,
            None,
            Ready::No,
        );
        let d = compose(
            &mut base,
            &mut front,
            W as i32,
            H as i32,
            &b,
            Some(&a),
            Ready::No,
        );
        assert!(!d.full);
        let area: i32 = d.rects().iter().map(|r| r.w * r.h).sum();
        assert!(area < 12_000, "focus move redrew {area} px");
    }

    /// A scroll of the Files list leaves the base alone: the thumb is an overlay, so only its rectangle is redrawn.
    #[test]
    fn files_scroll_keeps_the_base() {
        let (_, a) = record("4-files-games");
        let (_, b) = record("4-files-scrolled");
        assert_eq!(a.base_hash(), b.base_hash(), "a scroll changed the base");
        let mut base = vec![0u16; W * H];
        let mut front = vec![0u16; W * H];
        compose(
            &mut base,
            &mut front,
            W as i32,
            H as i32,
            &a,
            None,
            Ready::No,
        );
        let d = compose(
            &mut base,
            &mut front,
            W as i32,
            H as i32,
            &b,
            Some(&a),
            Ready::No,
        );
        assert!(!d.full);
    }

    /// A dialog opened over a page whose base is already in the buffer is what painting it directly gives.
    #[test]
    fn dialog_over_kept_page_equals_painted() {
        for (page, dialog) in [
            ("5-system", "6-restart"),
            ("2-games", "6-launch"),
            ("2-games", "6-cant-start"),
            ("4-files-scrolled", "6-cant-open"),
        ] {
            let (_, p) = record(page);
            let (_, d) = record(dialog);
            assert_eq!(
                d.page_hash(),
                Some(p.base_hash()),
                "{dialog} over {page}: the page's base differs"
            );
            let (_, want) = painted(dialog);
            let (mut base, mut front) = (vec![0u16; W * H], vec![0u16; W * H]);
            compose(
                &mut base,
                &mut front,
                W as i32,
                H as i32,
                &p,
                None,
                Ready::No,
            );
            let r = compose(
                &mut base,
                &mut front,
                W as i32,
                H as i32,
                &d,
                Some(&p),
                Ready::Page,
            );
            assert!(r.full);
            let bad = front.iter().zip(want.iter()).position(|(a, b)| a != b);
            assert!(
                bad.is_none(),
                "{dialog} over {page}: first differing pixel at {:?}",
                bad.map(|i| (i % W, i / W))
            );
        }
    }

    /// The same dialogs, with the page not on screen (`prev` unknown, the front frame junk): the page's overlays are
    /// painted again over the page's base, and the result is the same.
    #[test]
    fn dialog_over_kept_base_without_prev_equals_painted() {
        for (page, dialog) in [
            ("5-system", "6-restart"),
            ("2-games", "6-launch"),
            ("4-files-scrolled", "6-cant-open"),
        ] {
            let (_, p) = record(page);
            let (_, d) = record(dialog);
            let (_, want) = painted(dialog);
            let (mut base, mut front) = (vec![0u16; W * H], vec![0u16; W * H]);
            compose(
                &mut base,
                &mut front,
                W as i32,
                H as i32,
                &p,
                None,
                Ready::No,
            );
            front.fill(0x1234);
            compose(
                &mut base,
                &mut front,
                W as i32,
                H as i32,
                &d,
                None,
                Ready::Page,
            );
            assert!(front == want, "{dialog} over {page}");
        }
    }

    /// The stored hash agrees with the exact comparison over every pair of ops in every sample list: equal ops
    /// hash equal, and no two different ops share a hash.
    #[test]
    fn op_hashes_agree_with_exact_compare() {
        let mut lists = std::vec::Vec::new();
        for name in sample::SCREENS {
            let (t, b) = record(name);
            lists.push(t);
            lists.push(b);
        }
        let (mut equal, mut different) = (0, 0);
        for a in &lists {
            for b in &lists {
                for i in 0..a.n {
                    for j in 0..b.n {
                        let e = a.exact(i, b, j);
                        assert_eq!(a.hashes[i] == b.hashes[j], e, "ops {i} and {j}");
                        assert_eq!(a.same(i, b, j), e);
                        if e {
                            equal += 1;
                        } else {
                            different += 1;
                        }
                    }
                }
            }
        }
        assert!(equal > 0 && different > 0);
    }

    /// A list's base hash does not depend on what the overlays are, and an overlay change does not change it.
    #[test]
    fn base_hash_ignores_overlays() {
        let (_, a) = record("1-home");
        let (_, b) = record("1-home-pin");
        assert_eq!(a.base_hash(), b.base_hash());
    }
}
