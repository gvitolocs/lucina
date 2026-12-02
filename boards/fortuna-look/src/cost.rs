//! Draw-cost counters for the host benchmark (`examples/cost.rs`): what each kind of drawing call writes and reads.
//! Compiled only with the `sample` feature, so the kernel's build carries none of it; the hooks in `canvas` and
//! `compose` are `cfg`'d the same way and change no pixel.
//!
//! Counted per kind of op: calls, pixels written to the frame, pixels read back (a blend reads what lies under it),
//! and for text the glyphs. A "pixel" here is one store or one load of an RGB555 value, the unit the ARM9 pays for.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use crate::compose::Op;

/// The kinds a drawing call is counted under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Opaque rectangles, rounded rectangles, clears.
    Fill,
    /// Translucent rectangles and rounded rectangles (a read and a blend a pixel).
    Blend,
    /// Panels: the glass material (rim, highlight, fill).
    Glass,
    /// Progress rings.
    Ring,
    /// The focus ring.
    Outline,
    Gradient,
    /// Text: one call is a run, its glyphs are counted apart.
    Text,
    Icon,
    /// Cover art (banner icons).
    Art,
}

pub const KINDS: [Kind; 9] = [
    Kind::Fill,
    Kind::Blend,
    Kind::Glass,
    Kind::Ring,
    Kind::Outline,
    Kind::Gradient,
    Kind::Text,
    Kind::Icon,
    Kind::Art,
];

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Fill => "fill",
            Kind::Blend => "blend",
            Kind::Glass => "glass",
            Kind::Ring => "ring",
            Kind::Outline => "focus ring",
            Kind::Gradient => "gradient",
            Kind::Text => "text",
            Kind::Icon => "icon",
            Kind::Art => "cover art",
        }
    }

    fn index(self) -> usize {
        KINDS.iter().position(|&k| k == self).unwrap_or(0)
    }

    /// The kind op `op` is counted under.
    pub fn of(op: &Op) -> Kind {
        match *op {
            Op::Clear(_) => Kind::Fill,
            Op::Fill(_, _, _, _, c) | Op::RoundRect(_, _, _, _, _, c) => {
                if c.a == 255 {
                    Kind::Fill
                } else {
                    Kind::Blend
                }
            }
            Op::Gradient(..) => Kind::Gradient,
            Op::Panel(..) => Kind::Glass,
            Op::Outline(..) => Kind::Outline,
            Op::Ring(..) => Kind::Ring,
            Op::Icon(..) => Kind::Icon,
            Op::Text(..) => Kind::Text,
            Op::Art(..) => Kind::Art,
            Op::Flatten => Kind::Fill,
        }
    }
}

const Z: AtomicU64 = AtomicU64::new(0);
static CURRENT: AtomicUsize = AtomicUsize::new(0);
static CALLS: [AtomicU64; 9] = [Z; 9];
static WRITTEN: [AtomicU64; 9] = [Z; 9];
static READ: [AtomicU64; 9] = [Z; 9];
static GLYPHS: AtomicU64 = Z;
/// Whole-frame copies (base to front, kept base in): pixels moved, not drawn.
static COPIED: AtomicU64 = Z;

/// What one measurement counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub calls: [u64; 9],
    pub written: [u64; 9],
    pub read: [u64; 9],
    pub glyphs: u64,
    pub copied: u64,
}

impl Counts {
    pub fn total_written(&self) -> u64 {
        self.written.iter().sum()
    }
    pub fn total_read(&self) -> u64 {
        self.read.iter().sum()
    }
    pub fn total_calls(&self) -> u64 {
        self.calls.iter().sum()
    }
    /// A rough ARM9 cost in cycles-per-pixel units, to sort the table: a store is 1, a read-blend-store 6, a glyph's
    /// coverage lookups ride on its pixels. The real cost is the sim's and the DSi's; this orders host results.
    pub fn weight(&self) -> u64 {
        self.total_written() + 5 * self.total_read() + self.copied / 4
    }
}

pub fn reset() {
    for k in 0..9 {
        CALLS[k].store(0, Relaxed);
        WRITTEN[k].store(0, Relaxed);
        READ[k].store(0, Relaxed);
    }
    GLYPHS.store(0, Relaxed);
    COPIED.store(0, Relaxed);
}

pub fn snapshot() -> Counts {
    let mut c = Counts::default();
    for k in 0..9 {
        c.calls[k] = CALLS[k].load(Relaxed);
        c.written[k] = WRITTEN[k].load(Relaxed);
        c.read[k] = READ[k].load(Relaxed);
    }
    c.glyphs = GLYPHS.load(Relaxed);
    c.copied = COPIED.load(Relaxed);
    c
}

/// A drawing call of this kind starts: later pixels count under it.
pub fn begin(op: &Op) {
    let k = Kind::of(op);
    CURRENT.store(k.index(), Relaxed);
    CALLS[k.index()].store(CALLS[k.index()].load(Relaxed) + 1, Relaxed);
}

/// `n` pixels stored, `r` of them read first (a blend).
pub fn pixels(n: u64, r: u64) {
    let k = CURRENT.load(Relaxed);
    WRITTEN[k].store(WRITTEN[k].load(Relaxed) + n, Relaxed);
    READ[k].store(READ[k].load(Relaxed) + r, Relaxed);
}

pub fn glyph() {
    GLYPHS.store(GLYPHS.load(Relaxed) + 1, Relaxed);
}

pub fn copied(n: u64) {
    COPIED.store(COPIED.load(Relaxed) + n, Relaxed);
}
