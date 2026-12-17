//! The handset's console: `lucina-ramcons`'s append-only log, pointed at the DRAM the vendor kernel reserves
//! for its own last-kmsg buffer.
//!
//! Physical `0x0a70_0000`, 256 KiB, **[device]** from `ram_console: got buffer at a700000, size 40000` and from
//! `/proc/iomem`, where it is reserved immediately above `System RAM = 00200000-0a6fffff`. It is ordinary DRAM,
//! not a device register: `boot.S` maps it `SECT_NORMAL` — write-back, write-allocate — like the rest of the
//! linear window, so this module is the whole difference between a log and bytes that never leave L1. Every
//! write here is cleaned back as it lands, not saved up for the end: the log has to survive a boot that never
//! reaches [`finish`], and a truncated log is a different answer from no log.
//!
//! Two things follow from that choice and are assumptions, not facts:
//!
//! * **Cleaning to the point of coherency is enough.** [`mm::clean_dcache_line`] is `DCCMVAC`, which carries a
//!   line out as far as any later reader sees it without a coherent walk. The handset is one Cortex-A5 with no
//!   outer cache in this port's map, and `boot.S` turns the D-cache on, so L1 is the only place our bytes can
//!   be hiding. If this SoC did have an enabled L2, `boot.S`'s PL310 check exists only on the i.MX branch and
//!   would not catch it — Q-BCACHE.
//! * **The reset that follows leaves DRAM alone.** That is what the vendor's own `ram_console: found existing
//!   buffer, size 41390, start 41390` says about *its* reboot, and it is why this channel was chosen over one
//!   that needs a peripheral (Q-UART, Q-WDOG). Whether a warm reset through `PCOM_RESET_CHIP` leaves the window
//!   the way that vendor reboot did is the open half of the milestone — Q-RESET — and the log is what answers
//!   it: a `last_kmsg` whose last line is the reset request, read back after the handset comes up, is the case
//!   where it does. A power cycle loses the log and reads exactly like a boot that never happened.
//!
//! The window is deliberately **not** checked against `ATAG_MEM`: it sits above the top of the reported System
//! RAM on purpose, and refusing it for that would refuse the only console this board has. The one address check
//! is [`mm::is_linear`], which is what makes the pointer below safe.

use super::{cpu, mm};
use core::fmt::{self, Write as _};
use lucina_ramcons::{Mem, Sink};

/// Cortex-A5 data-cache lines are 32 bytes, and the region is 1 MiB-aligned, so stepping by 32 reaches every
/// line the log touches. A larger line would be cleaned more than once, which is harmless; a larger stride
/// would not be.
const LINE: usize = 32;

/// The one log. Phase 0 is a single core with IRQs masked, and every caller — `startim1`, `fatal`, the panic
/// handler — runs with interrupts off, so no two borrows are ever alive at once and each one ends inside
/// [`with_sink`]. `None` until [`init`] succeeds, which is how a boot that failed before the MMU was set up
/// avoids writing through an address it has no translation for.
static mut SINK: Option<Sink<'static>> = None;

/// Point the log at the vendor's console region, in the shape its driver reads.
///
/// The clear is the priming: the region holds the *previous* system's console text until we overwrite it, and a
/// log that stops early has to read as ours-and-short rather than as whatever was there before. Only the text
/// area is cleared — the header belongs to [`lucina_ramcons::MAGIC`], and a window whose magic was erased reads
/// as a boot that never happened, which is the confusion this whole channel exists to avoid.
///
/// The seal right after the clear publishes an empty session, and every later write re-seals it. A header that
/// is written first and updated as it goes means the worst a hard death can cost is the lines that had not been
/// written yet, never the whole log.
pub fn init() -> bool {
    if !mm::is_linear(lucina_ramcons::STARTIM1_PHYS, lucina_ramcons::STARTIM1_CAP) {
        return false;
    }
    let va = mm::phys_to_virt(lucina_ramcons::STARTIM1_PHYS);
    // SAFETY: `is_linear` just said `va..va + 256 KiB` lies inside the linear map `boot.S` built as normal
    // sections and `mm::init` recorded. It is DRAM the vendor reserved, owned by nothing in this kernel.
    let mut sink = Sink::session(unsafe {
        core::slice::from_raw_parts_mut(va as *mut u8, lucina_ramcons::STARTIM1_CAP)
    });
    sink.clear();
    sink.seal();
    // The clear is 256 KiB of stores through a write-back mapping, so it has to go back before anything else
    // happens: this is the last moment at which the whole window is certain to be clean, and a fault right after
    // `init` should still read as an empty console rather than as the previous system's text.
    flush(0, lucina_ramcons::STARTIM1_CAP);
    // SAFETY: the only write to `SINK`, and it happens before any read of it.
    unsafe { core::ptr::write(core::ptr::addr_of_mut!(SINK), Some(sink)) };
    true
}

/// Run `f` on the log, seal the session header to whatever it added, and write both back.
///
/// The flush is per call, not saved up for [`finish`]: a boot that dies hard — an exception that never reaches
/// `fatal`, a reset from outside — leaves whatever it had already written sitting in L1 otherwise, and the
/// difference between a truncated log and no log at all is the whole reason the sentinel exists.
fn with_sink<R>(f: impl FnOnce(&mut Sink<'static>) -> R) -> Option<R> {
    // SAFETY: single core with IRQs masked, so one caller at a time; the borrow ends when `f` returns.
    let sink = unsafe { &mut *core::ptr::addr_of_mut!(SINK) }.as_mut()?;
    let before = sink.cursor();
    let r = f(sink);
    sink.seal();
    let after = sink.cursor();
    if after > before {
        flush(before, after);
    }
    // `seal` wrote the text length at window offset 8, and once the log is past its first line that is a line
    // below `before` — outside the range the append just flushed. A reader that takes the length from the header
    // would then be reading the previous call's, so the header line goes back with every publication. It is one
    // line, whatever the log holds.
    flush(0, lucina_ramcons::HEADER);
    Some(r)
}

/// Clean `from..to` (offsets into the window, extended to their lines) to the point of coherency.
fn flush(from: usize, to: usize) {
    let base = mm::phys_to_virt(lucina_ramcons::STARTIM1_PHYS);
    for off in lucina_ramcons::clean_lines(from, to, LINE, lucina_ramcons::STARTIM1_CAP) {
        mm::clean_dcache_line(base + off);
    }
    cpu::dsb();
}

pub fn begin() {
    let _ = with_sink(|s| lucina_ramcons::begin(s));
}

pub fn log(args: fmt::Arguments) {
    let _ = with_sink(|s| s.write_fmt(args));
}

/// Who ran and where it was loaded, from the CPU and `boot.S` alone.
pub fn identity(midr: u32, dram: usize, load: usize, tags_pa: usize, board: &str) {
    let _ = with_sink(|s| lucina_ramcons::identity(s, midr, dram, load, tags_pa, board));
}

/// What the boot tags reported, and where the console sits against it.
pub fn memory(dram: usize, m: &Mem<'_>) {
    let _ = with_sink(|s| lucina_ramcons::memory(s, dram, m));
}

pub fn check(what: &str, ok: bool) {
    let _ = with_sink(|s| lucina_ramcons::check(s, what, ok));
}

/// The tag list as delivered, and the command line in it.
pub fn tags(count: usize, list_bytes: usize, unknown: usize, cmdline: Option<&str>) {
    let _ = with_sink(|s| lucina_ramcons::tags(s, count, list_bytes, unknown, cmdline));
}

pub fn fail(why: &str) {
    let _ = with_sink(|s| lucina_ramcons::fail(s, why));
}

/// Where the text of the log starts in physical memory: the window, past its session header.
///
/// This is what a DMA reads, so the number has to be the bus address and not the linear-map one -- and it is
/// honest here only because [`with_sink`] cleans every range it writes back before returning, so a byte the log
/// has reported is a byte the controller can already fetch.
pub const TEXT_PHYS: usize = lucina_ramcons::STARTIM1_PHYS + lucina_ramcons::HEADER;

/// Bytes of text the log holds now, counted from [`TEXT_PHYS`]. The offset a reader stops at, and the end of the
/// range a bulk IN may hand over.
pub fn tail() -> usize {
    with_sink(|s| s.tail()).unwrap_or(0)
}

/// The sentinel line, and nothing else: the sink stays open.
///
/// [`finish`] is the ordinary close, and it cannot be used before a reset because it terminates the log — after
/// which the outcome line the modem's answer would need is dropped. So the reset path ends its own log here and
/// adds the request on top of it.
pub fn sentinel() -> Option<usize> {
    with_sink(|s| {
        let body = s.tail();
        let _ = lucina_ramcons::sentinel(s, body);
        s.tail()
    })
}

/// The last line of a boot that got its reset. Written after [`sentinel`], so a reader sees both that the writer
/// reached its end and that it asked to go.
pub fn reset_requested(cmd: u32, reason: u32, name: &str) -> Option<usize> {
    with_sink(|s| {
        let _ = lucina_ramcons::reset_requested(s, cmd, reason, name);
        s.tail()
    })
}

/// Only reachable when the chip is still up: the handshake stopped without taking it.
pub fn reset_not_taken(stage: &str, last: u32) -> Option<usize> {
    with_sink(|s| {
        let _ = lucina_ramcons::reset_not_taken(s, stage, last);
        s.tail()
    })
}

/// Write the whole window back without closing it, for a caller about to do something that may end the boot.
/// This is what makes the request line reach DRAM: after the doorbell there is no telling how long the CPU has.
///
/// A boot that never got a sink has no translation for the region either, and cleaning lines through an address
/// it has no map for would take an abort — so this says nothing in that case.
pub fn clean() {
    if with_sink(|_| ()).is_none() {
        return;
    }
    flush(0, lucina_ramcons::STARTIM1_CAP);
}

/// Close the log with the terminating NUL and write it back to DRAM. After this the region holds everything
/// this boot will ever say, whatever happens next to the CPU.
///
/// The sentinel is not this function's business: [`sentinel`] writes it. That split is what lets the reset path
/// close its log and still have the request line — and, if the modem refuses, the outcome line — land after it,
/// which a terminated sink would drop.
pub fn finish() -> Option<usize> {
    let tail = with_sink(|s| {
        s.terminate();
        s.tail()
    })?;
    // One more pass over the whole window, whatever the per-call flushes did. It costs microseconds and it is the
    // step that makes the sentence above true unconditionally: a reader that trusts the platform's capacity
    // rather than a scan sees our bytes to the end of the region, not stale text after ours.
    flush(0, lucina_ramcons::STARTIM1_CAP);
    Some(tail)
}
