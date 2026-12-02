//! What each sample screen and each typical transition costs to draw: draw calls by kind, pixels written and read,
//! the dirty area, and host nanoseconds (the median of many runs), as a Markdown table sorted by cost.
//!
//! `cargo run -p fortuna-look --features sample --example cost -- <out.md>`
//!
//! The host's time is relative: the ARM9 has no cache to speak of, no floating point and a 33 MHz bus, so pixels
//! written and read (the columns before it) are the figures that carry over. The transitions run the compositor
//! (`compose::compose`) the way the kernel's `Look::redraw` does, including the copy of a kept base image.

use std::fmt::Write as _;
use std::time::Instant;

use fortuna_look::canvas::Canvas;
use fortuna_look::compose::{compose, List, Ready};
use fortuna_look::cost::{self, Counts, KINDS};
use fortuna_look::sample::{self, H, W};

const RUNS: usize = 60;
const FRAME: u64 = (W * H) as u64;

/// A step the shell takes: the screen pair before, the pair after, and whether the shell has the new base kept
/// (a tab or filter seen before, a dialog closed): then it copies the image in and only draws the overlays.
struct Step {
    what: &'static str,
    from: &'static str,
    to: &'static str,
    kept: bool,
}

const STEPS: &[Step] = &[
    Step {
        what: "focus move, Home",
        from: "1-home",
        to: "1-home-pin",
        kept: false,
    },
    Step {
        what: "focus move, Games (d-pad right)",
        from: "2-games",
        to: "2-games-next",
        kept: false,
    },
    Step {
        what: "list scroll, Games (focus to the last line)",
        from: "2-games",
        to: "2-games-down",
        kept: false,
    },
    Step {
        what: "list scroll, Files (next page)",
        from: "4-files-root",
        to: "4-files-scrolled",
        kept: false,
    },
    Step {
        what: "tab switch Home to Games (first visit)",
        from: "1-home",
        to: "2-games",
        kept: false,
    },
    Step {
        what: "tab switch Games to Home (seen before)",
        from: "2-games",
        to: "1-home",
        kept: true,
    },
    Step {
        what: "tab switch Games to Files (first visit)",
        from: "2-games",
        to: "4-files-root",
        kept: false,
    },
    Step {
        what: "tab switch Files to System (first visit)",
        from: "4-files-root",
        to: "5-system",
        kept: false,
    },
    Step {
        what: "tab switch System to Lucina (first visit)",
        from: "5-system",
        to: "8-lucina",
        kept: false,
    },
    Step {
        what: "filter change, Games All to GBA (first visit)",
        from: "2-games",
        to: "2-games-filter",
        kept: false,
    },
    Step {
        what: "search opens (X)",
        from: "2-games",
        to: "3-search-p",
        kept: false,
    },
    Step {
        what: "typing a letter (p to po)",
        from: "3-search-p",
        to: "3-search-po",
        kept: false,
    },
    Step {
        what: "typing a letter (po to pok)",
        from: "3-search-po",
        to: "3-search-pok",
        kept: false,
    },
    Step {
        what: "typing a letter (pok to poke)",
        from: "3-search-pok",
        to: "3-search",
        kept: false,
    },
    Step {
        what: "dialog opens (Play?)",
        from: "2-games",
        to: "6-launch",
        kept: false,
    },
    Step {
        what: "dialog closes (back to Games)",
        from: "6-launch",
        to: "2-games",
        kept: true,
    },
    Step {
        what: "dialog opens (Restart?)",
        from: "5-system",
        to: "6-restart",
        kept: false,
    },
];

fn record(name: &str) -> [Box<List>; 2] {
    let (mut t, mut b) = (Box::new(List::new()), Box::new(List::new()));
    let (mut tp, mut bp) = (vec![0u16; W * H], vec![0u16; W * H]);
    {
        let mut tc = Canvas::new(&mut tp, W as i32, H as i32, W as i32);
        let mut bc = Canvas::new(&mut bp, W as i32, H as i32, W as i32);
        tc.rec = Some(&mut t);
        bc.rec = Some(&mut b);
        sample::render(name, &mut tc, &mut bc);
    }
    [t, b]
}

/// The median of `v`, in nanoseconds.
fn median(v: &mut [u64]) -> u64 {
    v.sort_unstable();
    v[v.len() / 2]
}

/// One row of the table: a screen or a step, both screens added up.
struct Row {
    what: String,
    counts: Counts,
    dirty: u64,
    compose_ns: u64,
    record_ns: u64,
}

/// Composes `from` (not counted), then times and counts the step to `to` on one screen.
fn one_screen(from: &List, to: &List, kept: bool, runs: usize) -> (Counts, u64, u64) {
    let (mut base, mut front) = (vec![0u16; W * H], vec![0u16; W * H]);
    let (mut kept_img, mut scratch) = (vec![0u16; W * H], vec![0u16; W * H]);
    compose(
        &mut kept_img,
        &mut scratch,
        W as i32,
        H as i32,
        to,
        None,
        Ready::No,
    );
    let (mut times, mut counts, mut dirty) = (Vec::new(), Counts::default(), 0u64);
    for _ in 0..runs {
        compose(
            &mut base,
            &mut front,
            W as i32,
            H as i32,
            from,
            None,
            Ready::No,
        );
        cost::reset();
        let t = Instant::now();
        // a dialog over the page just shown starts from the page's base, as the kernel does
        let mut ready = Ready::No;
        if kept {
            base.copy_from_slice(&kept_img);
            cost::copied(FRAME);
            ready = Ready::All;
        } else if to.page_hash() == Some(from.base_hash()) {
            ready = Ready::Page;
        }
        let d = compose(
            &mut base,
            &mut front,
            W as i32,
            H as i32,
            to,
            Some(from),
            ready,
        );
        times.push(t.elapsed().as_nanos() as u64);
        counts = cost::snapshot();
        dirty = if d.full {
            FRAME
        } else {
            d.rects().iter().map(|r| (r.w * r.h) as u64).sum()
        };
    }
    (counts, dirty, median(&mut times))
}

fn add(a: &mut Counts, b: &Counts) {
    for k in 0..KINDS.len() {
        a.calls[k] += b.calls[k];
        a.written[k] += b.written[k];
        a.read[k] += b.read[k];
    }
    a.glyphs += b.glyphs;
    a.copied += b.copied;
}

fn record_ns(name: &str, runs: usize) -> u64 {
    let mut times = Vec::new();
    for _ in 0..runs {
        let t = Instant::now();
        let _ = std::hint::black_box(record(name));
        times.push(t.elapsed().as_nanos() as u64);
    }
    median(&mut times)
}

fn step_row(what: &str, from: &str, to: &str, kept: bool) -> Row {
    let (f, t) = (record(from), record(to));
    let mut row = Row {
        what: what.to_string(),
        counts: Counts::default(),
        dirty: 0,
        compose_ns: 0,
        record_ns: record_ns(to, RUNS),
    };
    for side in 0..2 {
        let (c, d, ns) = one_screen(&f[side], &t[side], kept, RUNS);
        add(&mut row.counts, &c);
        row.dirty += d;
        row.compose_ns += ns;
    }
    row
}

/// A cold draw of a whole screen pair (no previous list: every shape and every overlay).
fn screen_row(name: &str) -> Row {
    let t = record(name);
    let mut row = Row {
        what: format!("screen {name} (cold)"),
        counts: Counts::default(),
        dirty: 2 * FRAME,
        compose_ns: 0,
        record_ns: record_ns(name, RUNS),
    };
    for list in &t {
        let (mut base, mut front) = (vec![0u16; W * H], vec![0u16; W * H]);
        let mut times = Vec::new();
        for _ in 0..RUNS {
            cost::reset();
            let s = Instant::now();
            compose(
                &mut base,
                &mut front,
                W as i32,
                H as i32,
                list,
                None,
                Ready::No,
            );
            times.push(s.elapsed().as_nanos() as u64);
        }
        add(&mut row.counts, &cost::snapshot());
        row.compose_ns += median(&mut times);
    }
    row
}

fn kinds_cell(c: &Counts) -> String {
    let mut parts = Vec::new();
    for (k, kind) in KINDS.iter().enumerate() {
        if c.calls[k] > 0 {
            parts.push(format!("{} {}", kind.name(), c.calls[k]));
        }
    }
    parts.join(", ")
}

fn table(rows: &mut [Row]) -> String {
    rows.sort_by(|a, b| {
        b.counts
            .weight()
            .cmp(&a.counts.weight())
            .then(a.what.cmp(&b.what))
    });
    let mut s = String::new();
    let _ = writeln!(
        s,
        "| what | draw calls by kind | glyphs | px written | px read | px copied | dirty px | compose host ns | record host ns | weight |"
    );
    let _ = writeln!(
        s,
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );
    for r in rows.iter() {
        let c = &r.counts;
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            r.what,
            kinds_cell(c),
            c.glyphs,
            c.total_written(),
            c.total_read(),
            c.copied,
            r.dirty,
            r.compose_ns,
            r.record_ns,
            c.weight()
        );
    }
    s
}

/// Pixels written and read per kind, summed over the steps: what the redraws spend by kind of drawing.
fn by_kind(rows: &[Row]) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "| kind | calls | px written | px read |");
    let _ = writeln!(s, "| --- | ---: | ---: | ---: |");
    let mut tot = Counts::default();
    for r in rows {
        add(&mut tot, &r.counts);
    }
    let mut order: Vec<usize> = (0..KINDS.len()).collect();
    order.sort_by_key(|&k| std::cmp::Reverse(tot.written[k] + 5 * tot.read[k]));
    for k in order {
        if tot.calls[k] > 0 {
            let _ = writeln!(
                s,
                "| {} | {} | {} | {} |",
                KINDS[k].name(),
                tot.calls[k],
                tot.written[k],
                tot.read[k]
            );
        }
    }
    s
}

fn main() {
    let out = std::env::args().nth(1).expect("usage: cost <out.md>");
    let mut steps: Vec<Row> = STEPS
        .iter()
        .map(|s| step_row(s.what, s.from, s.to, s.kept))
        .collect();
    let mut screens: Vec<Row> = sample::SCREENS
        .iter()
        .chain(sample::STEPS.iter())
        .map(|n| screen_row(n))
        .collect();
    let mut md = String::new();
    let _ = writeln!(md, "# Fortuna look: draw cost on the host\n");
    let _ = writeln!(
        md,
        "Generated by `cargo run -p fortuna-look --features sample --example cost -- <out.md>`. Counts are exact and repeat run to run; \
         host ns is the median of {RUNS} runs and only orders things (the ARM9 is far slower and has no cache). \
         Weight = px written + 5 x px read + px copied / 4, the sort key. Top and bottom screens are added up.\n"
    );
    let _ = writeln!(
        md,
        "## Transitions (compose from the previous list to the new one)\n"
    );
    let _ = write!(md, "{}", table(&mut steps));
    let _ = writeln!(
        md,
        "\n### By kind of drawing, summed over the transitions\n"
    );
    let _ = write!(md, "{}", by_kind(&steps));
    let _ = writeln!(md, "\n## Screens (cold: everything drawn from nothing)\n");
    let _ = write!(md, "{}", table(&mut screens));
    let _ = writeln!(md, "\n### By kind of drawing, summed over the screens\n");
    let _ = write!(md, "{}", by_kind(&screens));
    std::fs::write(&out, md).expect("write the table");
    eprintln!("wrote {out}");
}
