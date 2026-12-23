//! The handset's high-speed device core, as this kernel reaches it.
//!
//! `lucina-hsusb` owns the sequence — clocks through the modem, PHY selection, core reset, the queue head
//! array, device mode, EP0 — and refuses to own anything about *where* its registers and its DMA memory live.
//! This module is that half: the mapped register block, the non-cacheable queue carved out of the DMA pool, and
//! the memory writes the crate models but cannot make.
//!
//! Two facts make the register side easy and the memory side not:
//!
//! * every access `hsusb.c` makes is 32-bit, and `boot.S` maps the whole `0xA080_0000` block as one
//!   `SECT_DEVICE` section at [`MSM_USB_IO_VBASE`](super::MSM_USB_IO_VBASE), so [`Mmio`](super::Mmio) reaches it
//!   with the right memory type and [`ready`] can prove the mapping exists before the first access.
//! * the queue head array is **read by the controller, not by us**: `ENDPOINTLISTADDR` takes a bus address and
//!   the hardware walks it. [`Queue`] models its memory in Rust — that is what lets the crate carry
//!   `forbid(unsafe_code)` — so the model only describes the hardware if something writes it back out. That
//!   something is [`Core::sync`], driven off the register writes as they happen.
//!
//! [`Queue`]: lucina_hsusb::Queue

use super::{MSM_USB_IO_VBASE, Mmio, mm, ramcons};
use core::sync::atomic::{AtomicU32, Ordering};
pub use lucina_hsusb::ep0::request_name;
pub use lucina_hsusb::queue::{DTD_WORDS, HEAD_WORDS};
pub use lucina_hsusb::{
    Boot, Bus, Device, DeviceIds, GadgetIfc, Halt, Phase, Poll, Queue, Speed, StringSet, head_index, regs,
};
/// The register bit map, from the crate that documents it — never a local copy. IN is bit `num + 16` and OUT is
/// bit `num` (**[lk]** `hsusb.h:133-134`, applied at `hsusb.c:166-169`), which is *not* the `num * 2 + in` head
/// index at `hsusb.c:174`; a local definition that conflated the two made every `ENDPTPRIME` arm the wrong
/// endpoint, so the armed endpoint's words were never published and EP0-IN never ran.
pub use lucina_hsusb::bulk::{Bulk, Pump};
pub use lucina_hsusb::ep_bit;

/// The descriptor set type, so a caller can name what [`Core::descriptors`] returns without reaching into the
/// crate.
pub use lucina_hsusb::desc::Descriptors;

/// The register block, as the vendor's own resource declares it: `start 0xA0800000, end 0xA08003FF`
/// (**[lk]** `arch/arm/mach-msm/board-msm7627a_pangu.c:524-527`). The highest register the driver touches is
/// `ENDPTCTRL(15)` at `+0x1FC`, so the 1 KiB window is generous and nothing legitimate reaches past it.
const REG_WINDOW: u32 = 0x400;

/// The bytes reserved for the queue image: `Queue::SIZE` is 6 KiB, and the reservation has to be whole pages
/// from the top of the pool, so 8 KiB.
const QUEUE_ROOM: usize = 8192;

/// Register writes this boot made that fell outside the controller's own window, and the first offset that did.
///
/// The bus is the crate's only way to talk to the block, so an out-of-window offset is neither a hardware
/// failure nor a kernel bug: it is the crate reaching for something this module has not been told about.
/// Recording it, rather than dropping it, is what makes the next cycle's log sayable. Zero means none.
static STRAY: AtomicU32 = AtomicU32::new(0);
static STRAY_WRITES: AtomicU32 = AtomicU32::new(0);
/// `ENDPTPRIME` writes seen, so the log can say how many times this boot armed a transfer.
static PRIMES: AtomicU32 = AtomicU32::new(0);

/// Queue publishes this boot did, counting whole-queue, armed-endpoint and owned-word publishes together, so it
/// still says the words were in RAM before the arm — and, since usb11, it is compared against `primes` to check
/// that arming an endpoint no longer rewrites the other 31 heads.
static PUBLISHES: AtomicU32 = AtomicU32::new(0);

/// How many steps the bring-up sequence has, so the log can say `7/14` rather than `7`.
pub const STEPS: usize = lucina_hsusb::SEQUENCE.len();

/// Register writes this boot made that fell outside the controller's own window, and the first offset that
/// did, plus the `ENDPTPRIME` writes seen — the log's way of saying whether this boot got away with the
/// ordering caveat on [`Core::sync`].
pub fn counts() -> (u32, u32, u32) {
    (PRIMES.load(Ordering::Relaxed), STRAY_WRITES.load(Ordering::Relaxed), STRAY.load(Ordering::Relaxed))
}

/// Queue publishes this boot did, for the log line that has to distinguish an armed-but-empty head from a
/// transfer that was never built.
pub fn publishes() -> u32 {
    PUBLISHES.load(Ordering::Relaxed)
}

/// Kept for log format compatibility; `Bus::sync_queue` passes `&Queue` directly so no rebinds occur.
pub fn binds() -> u32 {
    0
}

/// The ordering the vendor brackets every device access with, and which `read_volatile` does not provide: the
/// register write that arms a transfer must not overtake the DMA words it is arming it with.
fn barrier() {
    unsafe { core::arch::asm!("dmb sy", options(nostack, preserves_flags)) };
}

fn log(args: core::fmt::Arguments<'_>) {
    ramcons::log(args);
}


/// Rounds, and counted accesses between them.
///
/// The host needs a hundred milliseconds of debounce after the D+ pullup before it resets the port and
/// enumerates, so this window has to be *seconds*, not a count that merely looks large. The anchor is the
/// handset's own delay calibration: `Calibrating delay loop... 398.95 BogoMIPS (lpj=1994752)`
/// (**[kimage]** `meta/dmesg-current.txt`) is 1 994 752 empty loops per jiffy at HZ=100, i.e. roughly 2×10^5
/// loops per millisecond, and a `fetch_add` is the heavier kind of loop. So one round of `PACE` counted adds is
/// of the order of ten milliseconds and [`POLL_ROUNDS`] of them is a few seconds.
///
/// It is deliberately generous: a boot that waits and hears nothing costs the owner nothing, and a boot that
/// gives up early reads on the cable exactly like a dead PHY. Bounded, because it is a count and not a clock.
pub const POLL_ROUNDS: u32 = 600;
pub const PACE: u32 = 2_000_000;

/// Polls allowed for each of the three bounded waits inside `boot`.
///
/// **[port]** nothing like the crate's defaults (`RESET_POLL_BUDGET`/`FLUSH_POLL_BUDGET` 2000,
/// `ULPI_POLL_BUDGET` 1000, `seq.rs:133-137`), which are right for a host test and wrong here: with
/// `SETTLE` behind them, 2000 polls is seconds per wait, and a boot can spend minutes inside a loop that is
/// only ever going to fail. Twenty-four is the LK's own allowance — `thread_sleep(20)` at `hsusb.c:659` and
/// `:669` — expressed as a count of polls that each cost about a millisecond.
pub const TIGHT_BUDGET: u32 = 24;

/// A counted wait between polls.
///
/// **[port]** the LK sleeps (`thread_sleep(20)`, `hsusb.c:669`); this branch has no timer driver running and no
/// interrupt delivery — `timer::init` is on the other board paths — so a wait can only be counted in work. An
/// atomic add is a real read-modify-write the compiler cannot delete, and unlike a device read it cannot abort.
pub fn pace(n: u32) {
    for _ in 0..n {
        POLL_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

/// How much pacing this boot actually spent, which is the only timing figure the log can honestly carry.
static POLL_COUNT: AtomicU32 = AtomicU32::new(0);

/// Arms traced, so the read-back lines stay inside the log ring.
static ARM_TRACE: AtomicU32 = AtomicU32::new(0);

/// Prove, at the moment of the arm, whether the words this module published are in the memory it wrote.
///
/// usb13 settled that the model and descriptor RAM disagree: `modnext 021fe820 want 021fe820` against
/// `ramnext 00000001 ramdtd 00000000 00000000 00000000`, with 609 publishes counted. That leaves two failures with
/// identical logs, and only one number separates them. Reading the head back *here*, immediately after
/// [`publish_armed`] wrote it, says which side is wrong: a read-back that matches means the CPU wrote the right
/// words and the controller is not fetching them (bus address or cache type), and a read-back that still holds the
/// idle terminator means our own store never reached the bytes we are reading.
///
/// **[lk]** the vendor does neither read-back nor assumption: `udc_request_queue` calls
/// `arch_clean_invalidate_cache_range` on the endpoint, the head, the request, the buffer and the item
/// (`hsusb.c:278-287`) *before* `writel(ept->bit, USB_ENDPTPRIME)` (`:291`), and again after completion (`:306-331`).
/// The queue itself comes from `memalign(4096, 4096)` (`:640`) — ordinary cacheable LK heap — which is why the
/// driver maintains it by hand. This port carved the array out of a pool it believes is mapped non-cacheable and
/// so skipped those calls; if that belief is wrong, this line is where it shows.
fn arm_trace(q: &Queue, pa: usize, bits: u32) {
    let n = ARM_TRACE.fetch_add(1, Ordering::Relaxed);
    if n >= 6 {
        return;
    }
    let mut first = true;
    for num in 0..16u32 {
        for is_in in [false, true] {
            if bits & ep_bit(num, is_in) == 0 {
                continue;
            }
            let h = ram_head_at(pa, num, is_in);
            let d = ram_dtd_at(pa, num, is_in);
            // `want` beside `next` is the whole question; the model's copy says whether we ever meant otherwise.
            log(format_args!(
                "usbarm {} {}/{} mem {:08x}/{:08x} ram {:08x}/{:08x} {:08x} {:08x} model {:08x}\n",
                if first { "trace" } else { "     " },
                num,
                if is_in { "in" } else { "out" },
                pa + Queue::OFF_HEADS as usize + head_index(num, is_in) * HEAD_WORDS * 4,
                pa + Queue::OFF_DTD as usize + head_index(num, is_in) * DTD_WORDS * 4,
                h[0],
                h[2],
                d[0],
                d[2],
                q.head(num, is_in)[2],
            ));
            first = false;
        }
    }
}

/// [`Core::ram_head`] without a `Core`, for the bus path that has only the published base.
fn ram_head_at(pa: usize, num: u32, is_in: bool) -> [u32; HEAD_WORDS] {
    load(pa + head_index(num, is_in) * HEAD_WORDS * 4)
}

/// [`Core::ram_dtd`] without a `Core`.
fn ram_dtd_at(pa: usize, num: u32, is_in: bool) -> [u32; DTD_WORDS] {
    load(pa + Queue::OFF_DTD as usize + head_index(num, is_in) * DTD_WORDS * 4)
}

/// Write a word we can recognise, read it back through the same path, and log the pair.
///
/// This is the queue-memory equivalent of [`arm_trace`], taken before any of the bring-up has had a chance to
/// matter: if the round trip itself fails, nothing downstream in this file can be trusted, and the log says so in
/// the first lines instead of after 600 polls.
fn mem_selftest(pa: usize, size: usize) {
    const PAT: u32 = 0x5A5A_1234;
    // The last word of the carve, past `Queue::SIZE`: the queue never uses it, so the test cannot corrupt it.
    let at = pa + size - 4;
    store(at, &[PAT]);
    barrier();
    let back = load::<1>(at);
    log(format_args!(
        "usbmem carvecache w {:08x} r {:08x} {}\n",
        PAT,
        back[0],
        if back[0] == PAT { "ok" } else { "MISMATCH" },
    ));
    store(at, &[0]);
}

fn store(pa: usize, words: &[u32]) {
    let va = mm::phys_to_virt(pa);
    for (i, w) in words.iter().enumerate() {
        // SAFETY: the caller's `pa` is inside the DMA pool, which `boot.S` maps non-cacheable over the 16 MiB
        // above `DRAM + 16 MiB`, and `Core::new` proved the first byte of the range translates.
        unsafe { core::ptr::write_volatile((va + i * 4) as *mut u32, *w) };
    }
}

/// The read half of [`Core::sync`]: the words as the controller last left them.
fn load<const N: usize>(pa: usize) -> [u32; N] {
    let va = mm::phys_to_virt(pa);
    let mut out = [0u32; N];
    for (i, w) in out.iter_mut().enumerate() {
        // SAFETY: the same carved, non-cacheable range `store` writes, and `N` is the caller's word count for a
        // region wholly inside it.
        *w = unsafe { core::ptr::read_volatile((va + i * 4) as *const u32) };
    }
    barrier();
    out
}

/// Counted work added to a poll of the three registers the vendor *sleeps* on rather than reads.
///
/// **[lk]** `hsusb.c:659` and `:669` are `thread_sleep(20)` after the core reset and after `ENDPTFLUSH`, and
/// `ulpi_read`/`ulpi_write` (`:549`, `:561`) spin on `ULPI_RUN` unbounded. The crate bounds these waits in
/// polls, which behind a `Device` mapping on this Cortex-A5 is a few microseconds each: a generous count is an impatient
/// duration, and the bring-up can fail by asking the question too soon. One `SETTLE` per poll makes
/// `TIGHT_BUDGET` a wait of roughly the twenty milliseconds LK gives the same three points, and it stays a
/// count rather than a clock, because this boot has no timer.
const SETTLE: u32 = 100_000;


/// Write the whole model into the memory the controller walks: 32 heads, their descriptors, EP0's buffer.
///
/// **Why this is a free function and not a method.** `Device::setup_tx` primes `ENDPTPRIME` inside the same call
/// in which it builds the descriptor, and the controller fetches the head *at the prime* — a primed head whose
/// `next` still reads `TERMINATE` in RAM is an endpoint with nothing to send, which answers the host's IN tokens
/// with NAK until it gives up. So the publish cannot live on the caller's side of `poll`; it has to happen at the
/// register write. [`Core::sync`] used to be the only publisher, one whole step late, and the boot it produced is
/// the host-side `device descriptor read/64, error -110` beside a handset log that says six SETUP packets were
/// decoded and thirteen primes were written (`install/last_kmsg-cycle.txt`, usb7).
///
/// **And why it is now called from one place only.** usb11 added the second half of the picture. Head words
/// above `config`, and `info`/`current` inside a dTD, belong to the controller from the moment it fetches a
/// descriptor: `hsusb.h:80` annotates `current` read-only, and the LK's `_ep_reset_value` (`hsusb.c:120-130`)
/// initialises `next`+`token` only for an endpoint it is *idling*, never for one it is arming twice. Publishing
/// all 64 words on every prime therefore rewrote the in-flight queue from a snapshot taken at the top of the
/// round, which is what `complete 00000000 epstat 00000000 nak 00010000` across 600 polls with 5 primes means:
/// the descriptor kept being pushed back to a state the hardware had already advanced past, so EP0-IN never
/// completed. This call is for `ENDPOINTLISTADDR` — the one moment in a boot when nothing is in flight — plus the
/// reset path, where the model has just been cleared and everything must be rewritten.
///
/// No-ops before [`Core::new`] returns, which is the state during the queue's own zeroing.
fn publish(q: &Queue, pa: usize) {
    for num in 0..16u32 {
        for is_in in [false, true] {
            write_head(q, pa, num, is_in, HEAD_WORDS);
        }
    }
    publish_ep0(q, pa);
    PUBLISHES.fetch_add(1, Ordering::Relaxed);
    barrier();
}

/// Publish only the endpoints `bits` is arming, in full, and only their words.
///
/// An endpoint being primed is by definition not mid-transfer — the LK primes an idle head after building its
/// descriptor (`_udc_start_tx`/`_ep_reset_value`, `hsusb.c:120-130`, `:846-860`) — so writing its head and dTD
/// here is both safe and the point: the controller reads `next` at the prime. Every other endpoint's words are
/// left to the hardware, which is the difference between this and [`publish`].
fn publish_armed(q: &Queue, pa: usize, bits: u32) {
    let mut armed = 0u32;
    for num in 0..16u32 {
        for is_in in [false, true] {
            if bits & ep_bit(num, is_in) == 0 {
                continue;
            }
            write_head(q, pa, num, is_in, HEAD_WORDS);
            armed += 1;
        }
    }
    // EP0's buffer is model-owned (we fill it before priming EP0-IN) and small, so it travels with the arm.
    if armed != 0 {
        publish_ep0(q, pa);
        PUBLISHES.fetch_add(1, Ordering::Relaxed);
        barrier();
    }
}

/// Publish the parts of the queue that are *only ever* ours: `config` in each head (the max-packet and ZLT/IOS
/// bits, written by `alloc_endpoint`) and EP0's buffer. This is what a poll may safely do at the end of a round,
/// after which the hardware may have advanced anything else.
fn publish_owned(q: &Queue, pa: usize) {
    for num in 0..16u32 {
        for is_in in [false, true] {
            write_head(q, pa, num, is_in, 1);
        }
    }
    publish_ep0(q, pa);
    PUBLISHES.fetch_add(1, Ordering::Relaxed);
    barrier();
}

/// One head, and its descriptor, at the model's current values. `words` is how much of the head to write:
/// [`HEAD_WORDS`] when the controller has not touched it, 1 when only `config` is ours to give back.
fn write_head(q: &Queue, pa: usize, num: u32, is_in: bool, words: usize) {
    let i = head_index(num, is_in);
    let head = q.head(num, is_in);
    // Descriptor before head: **[lk]** `udc_request_queue` builds the whole `ept_queue_item` (`hsusb.c:261-271`)
    // and only then points the head at it (`:274`). Written the other way round, the controller can fetch a
    // `next` whose descriptor still holds the previous transfer's words.
    if words > 1 {
        store(pa + Queue::OFF_DTD as usize + i * DTD_WORDS * 4, q.dtd(num, is_in));
    }
    store(pa + i * HEAD_WORDS * 4, &head[..words]);
}

/// EP0's setup/data buffer, as the model holds it.
fn publish_ep0(q: &Queue, pa: usize) {
    let va = mm::phys_to_virt(pa + Queue::OFF_EP0 as usize);
    for (i, b) in q.ep0_bytes().iter().enumerate() {
        // SAFETY: inside the same carved, non-cacheable range `store` writes.
        unsafe { core::ptr::write_volatile((va + i) as *mut u8, *b) };
    }
}

/// The bus: `lucina_hsusb::Bus` over the mapped block, publishing the queue via [`Bus::sync_queue`].
struct Regs {
    block: Mmio,
    queue_pa: usize,
}

impl Bus for Regs {
    fn read32(&mut self, off: u32) -> u32 {
        if off >= REG_WINDOW {
            self.stray(off);
            return 0;
        }
        barrier();
        let v = self.block.read(off as usize);
        barrier();
        if matches!(off, regs::USB_USBCMD | regs::USB_ENDPTFLUSH | regs::USB_ULPI_VIEWPORT) {
            pace(SETTLE);
        }
        v
    }

    fn write32(&mut self, off: u32, val: u32) {
        if off >= REG_WINDOW {
            self.stray(off);
            return;
        }
        barrier();
        self.block.write(off as usize, val);
        barrier();
        if off == regs::USB_ENDPTPRIME {
            PRIMES.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn sync_queue(&mut self, queue: &Queue, armed_bits: Option<u32>) {
        match armed_bits {
            Some(bits) => {
                publish_armed(queue, self.queue_pa, bits);
                arm_trace(queue, self.queue_pa, bits);
            }
            None => publish(queue, self.queue_pa),
        }
    }

    // **[lk]** the widths the header annotates are widths of the *fields*, not of the accesses: `hsusb.c`
    // reaches this block with `readl`/`writel` alone, never a halfword or byte access. A sub-word device
    // access on this bridge is a transaction the fabric may never finish, so every width here is a 32-bit
    // read-modify-write, which is both what the vendor does and what a `Device` section guarantees.
    fn read16(&mut self, off: u32) -> u16 {
        ((self.read32(off & !3) >> ((off & 2) * 8)) & 0xffff) as u16
    }

    fn write16(&mut self, off: u32, val: u16) {
        let word = off & !3;
        let sh = (off & 2) * 8;
        let cur = self.read32(word);
        self.write32(word, (cur & !(0xffff << sh)) | ((val as u32) << sh));
    }

    fn read8(&mut self, off: u32) -> u8 {
        (self.read32(off & !3) >> ((off & 3) * 8)) as u8
    }

    fn write8(&mut self, off: u32, val: u8) {
        // The only 8-bit register is read-only `CAPLENGTH`, so this path is a read-modify-write of the whole
        // word: a byte store to a `Device` address is not defined for this block.
        let word = off & !3;
        let cur = self.read32(word);
        self.write32(word, (cur & !(0xff << ((off & 3) * 8))) | ((val as u32) << ((off & 3) * 8)));
    }
}

impl Regs {
    fn stray(&mut self, off: u32) {
        STRAY_WRITES.fetch_add(1, Ordering::Relaxed);
        STRAY.compare_exchange(0, off, Ordering::Relaxed, Ordering::Relaxed).ok();
    }
}

/// Polls allowed to each of the two waits *inside* a clock RPC.
///
/// **[port]** deliberately not [`TIGHT_BUDGET`], and generous in the opposite direction from it. `TIGHT_BUDGET`
/// bounds a poll of a register — a few microseconds each — whereas these bound the wait for the modem's answer
/// across the `proc_comm` mailbox, which is the DSP's side of an RPC and not ours. The crate's own defaults are
/// 1000/1000 (`seq.rs:141`, `:143`); matching them here is the one wait on this path that should not be tighter
/// than the reference, since the cost of running out is not a slow boot but the whole boot.
pub const CLOCK_BUDGET: u32 = 1000;

/// How hard to ask the modem for the three USB clocks, in the shape `lucina_pcomm::Retry` wants.
///
/// `CLOCK_BUDGET` reads of `MDM_STATUS` per command, re-issued this many times with this many reads between.
/// The numbers are the reboot path's (`arch/pcomm.rs:46-56`, which is the one exchange on this handset that is
/// *known* to reach the modem — `lucina-usb6` logged `mdm_status` refusals for its clocks and then rebooted the
/// handset through `proc_comm_retry` thirty seconds later in the same boot), with the round count trimmed so
/// that a modem that never answers costs the boot a few seconds rather than a minute. The rounds actually used
/// are logged, so the next boot calibrates the real delay instead of this guess.
pub const CLOCK_ROUNDS: u32 = 1_500;
pub const CLOCK_PACE: u32 = 60_000;

/// Counted work between the last clock RPC and the first access to the register block.
///
/// **[lk]** `hsusb.c:633` calls `usb_clock_init` and `:659` is a `thread_sleep(20)` before the block is written;
/// the LK never *checks* that a clock enable worked, because on a board whose modem is alive it always does. An
/// RPC that was accepted a few microseconds ago is not necessarily *ramped* — a ULPI PHY in particular — so this
/// is the vendor's twenty milliseconds, expressed at the same anchor as [`PACE`]: 1 994 752 loops per jiffy
/// (**[kimage]** `meta/dmesg-current.txt`, `lpj=1994752`) is about 2×10^5 per millisecond, so 4×10^6 counted
/// adds is of the order of twenty milliseconds.
pub const RAMP: u32 = 4_000_000;

/// Clock the block, and answer whether this boot may touch it at all.
///
/// The order is the vendor's — `hsusb.c:633` enables the clocks and only then, at `:647`, does the
/// `readl(USB_ID)` that shipped commented out — and the reason to do the read here, separately from
/// [`Core::boot`], is that it is the cheapest possible probe of the one question this milestone has: does a
/// first access to `0xA0800000` return?
///
/// Reading an unclocked block is not a safe experiment on this interconnect. A core with no clock can answer
/// zero, and can also fail to answer at all, which for a `Device` load means the transaction never returns and
/// the CPU is gone with nothing further in the log — and, unlike every other board, there is no apps watchdog
/// here to reset it (**[port]** see `super::pcomm`). So the RPCs go first, through a mailbox the caller has
/// already gated on `pcomm::ready`, and the read happens only if the modem *answered* all three of them.
///
/// `false` is not "the USB is broken". It is "this boot cannot find out whether the USB is broken without
/// costing you the handset", and it is what lets the caller reach `ramcons::sentinel` and the reset with its log
/// intact. A log that ends `usbclocks app_status app_status app_status ... usbprobe id ...` says the block
/// answers and the halt is inside the sequence; one that ends before `usbprobe` says the block itself is the
/// wall; one that says `skipped` names the modem as the wall.
pub fn probe<M: lucina_pcomm::Bus>(mailbox: &mut M) -> bool {
    let policy = lucina_pcomm::Retry {
        rounds: CLOCK_ROUNDS,
        wait_ready: CLOCK_BUDGET,
        wait_done: CLOCK_BUDGET,
        pace: CLOCK_PACE,
    };
    let (c, used) = lucina_hsusb::clocks::usb_clock_init_retry(mailbox, &policy);
    log(format_args!(
        "usbclocks {} {} {} values {:#08x} {:#08x} {:#08x} rounds {} {} {}\n",
        c.pbus.stage(),
        c.core.stage(),
        c.phy_core.stage(),
        c.pbus.value(),
        c.core.value(),
        c.phy_core.value(),
        used[0],
        used[1],
        used[2]
    ));
    if !(c.pbus.accepted() && c.core.accepted() && c.phy_core.accepted()) {
        log(format_args!("usbprobe skipped unclocked\n"));
        return false;
    }
    pace(RAMP);
    let block = Mmio::at_va(MSM_USB_IO_VBASE);
    barrier();
    let id = block.read(regs::USB_ID as usize);
    barrier();
    log(format_args!("usbprobe id {id:08x}\n"));
    true
}

/// The device core with its queue, as `main.rs` drives it.
pub struct Core {
    dev: Device<Regs>,
    queue_pa: usize,
}

impl Core {
    /// Carve the queue off the DMA pool and build the driver over it.
    ///
    /// `Queue::new` wants a *bus* address, so the number handed to it is the physical one and the same range is
    /// what [`Core::sync`] writes through the linear map. It has to be page-aligned (`ENDPOINTLISTADDR` is
    /// taken as written) and inside the non-cacheable part of the pool, or the head array the controller walks
    /// is a cached copy of one — the failure `queue.rs` describes as a device that attaches and then answers
    /// nothing.
    ///
    /// It is taken from the *end* of the pool because `drivers::epdc::Buffers::new` owns everything from
    /// `pool + 6 MiB` to its end for the waveforms. Nothing on this board initialises the EPDC, and the two
    /// ranges do overlap: a board with both controllers needs the pool split before this moves past Phase 0.
    pub fn new() -> Option<Self> {
        let (pool, size) = mm::dma_pool();
        if size < (8 << 20) + QUEUE_ROOM {
            log(format_args!("usb no dma room {size}\n"));
            return None;
        }
        let queue_pa = pool + size - QUEUE_ROOM;
        if queue_pa < pool {
            log(format_args!("usb queue underflow {queue_pa:08x}\n"));
            return None;
        }
        if mm::translate(mm::phys_to_virt(queue_pa)) != Some(queue_pa)
            || mm::translate(mm::phys_to_virt(queue_pa + Queue::SIZE - 1)) != Some(queue_pa + Queue::SIZE - 1)
        {
            log(format_args!("usb queue not mapped {queue_pa:08x}\n"));
            return None;
        }
        let queue = match Queue::new(queue_pa as u32) {
            Ok(q) => q,
            Err(h) => {
                log(format_args!("usb queue {queue_pa:08x} {}\n", h.stage()));
                return None;
            }
        };
        // The array is zeroed before it is published, as `hsusb.c:643` does, so the first fetch of a head that
        // `boot` has not configured yet reads a terminated, inactive descriptor rather than pool residue.
        let words = [0u32; HEAD_WORDS];
        let stride = HEAD_WORDS * 4;
        let mut off = 0usize;
        while off + stride <= Queue::SIZE {
            store(queue_pa + off, &words);
            off += stride;
        }
        while off < Queue::SIZE {
            store(queue_pa + off, &[0u32]);
            off += 4;
        }
        log(format_args!("usb queue {queue_pa:08x}+{:x}\n", Queue::SIZE));
        mem_selftest(queue_pa, QUEUE_ROOM);

        let core = Self {
            dev: Device::new(Regs { block: Mmio::at_va(MSM_USB_IO_VBASE), queue_pa }, queue),
            queue_pa,
        };
        Some(core)
    }

    /// Write back the parts of the memory the controller reads that are ours alone: each head's `config` word and
    /// EP0's buffer. Not the heads' `next`/`token`/`current` or a dTD's `info` — those are the controller's once a
    /// transfer is in flight, and usb11's `complete 00000000` across 5 primes and 600 polls is what writing them
    /// back looked like. An endpoint about to be armed gets its full head from [`publish_armed`] instead.
    pub fn sync(&self) {
        publish_owned(self.dev.queue(), self.queue_pa);
    }

    /// Pull the controller's writes back into the model: 32 heads, their descriptors, EP0's first packet.
    ///
    /// [`Core::sync`] makes the model visible to the hardware; without this, nothing the hardware did is
    /// visible to the model, and the specific thing that would be missed is the eight bytes of a SETUP packet
    /// the host sent. EP0's buffer is read back too, because an OUT data stage lands there rather than in a
    /// head; 64 bytes is what a control transfer can carry before this driver copies it somewhere.
    pub fn refresh(&mut self) {
        for num in 0..16 {
            for is_in in [false, true] {
                let i = head_index(num, is_in);
                let h = load::<HEAD_WORDS>(self.queue_pa + i * HEAD_WORDS * 4);
                let d = load::<DTD_WORDS>(self.queue_pa + Queue::OFF_DTD as usize + i * DTD_WORDS * 4);
                self.dev.queue_mut().absorb(num, is_in, &h, &d);
            }
        }
        let va = mm::phys_to_virt(self.queue_pa + Queue::OFF_EP0 as usize);
        let mut b = [0u8; 64];
        for (i, x) in b.iter_mut().enumerate() {
            // SAFETY: inside the same carved range as the heads above.
            *x = unsafe { core::ptr::read_volatile((va + i) as *const u8) };
        }
        let _ = self.dev.queue_mut().write_ep0(0, &b);
        barrier();
    }

    /// Register the gadget: identity, interface class, strings.
    ///
    /// **[lk]** `udc_register_gadget` (`hsusb.c:783-791`), which is what `aboot.c:91-97` calls with
    /// `surf_udc_device` before `udc_start`. Without it the descriptor set this kernel answers with carries
    /// `idVendor 0000`, and a host that sees 0000:0000 with no strings cannot tell our gadget from a dead one.
    /// The strings have to be `'static` because `Descriptors` copies them into its own slots and the crate
    /// allocates nothing.
    ///
    /// It must happen before [`Core::start`], since the `Descriptors` step of the sequence is what builds the set
    /// (`hsusb.c:848-878`) and the pullup goes up right after it.
    /// The set this kernel answers `GET_DESCRIPTOR` with, for the log line that has to distinguish "registered"
    /// from "registered and the right length".
    pub fn descriptors(&self) -> &Descriptors {
        self.dev.descriptors()
    }

    pub fn gadget(&mut self, ids: DeviceIds, ifc: GadgetIfc, strings: StringSet<'static>) -> Result<(), Halt> {
        let r = self.dev.set_gadget(ids, ifc, strings);
        self.sync();
        r
    }

    /// Allocate the bulk endpoint pair, so the configuration the host reads has somewhere to put file data.
    ///
    /// **[lk]** `fastboot.c:357-362` calls `udc_endpoint_alloc(UDC_TYPE_BULK_IN/OUT, 512)` *before*
    /// `aboot.c:1288`'s `udc_start()`, and that order is the whole reason it works: the descriptor set is built
    /// inside `udc_start` (`hsusb.c:848-878`) from the endpoints that exist at that moment. usb15 proved the
    /// consequence of the other order — it enumerated and configured, and the log said
    /// `usbid 283b:7627 descs 7 bytes config 18 endpoints 0`, i.e. an interface with no bulk endpoint at all, so
    /// there was nothing to carry a session. Both directions land on endpoint 1 (`bulk.rs:74-79`), which is what
    /// makes `hsusb.c:491`'s hardcoded `ENDPTCTRL(1)` at `SET_CONFIGURATION` correct.
    pub fn open_bulk(&mut self, max_packet: u16) -> Result<Bulk, Halt> {
        let r = self.dev.open_bulk(max_packet);
        self.sync();
        r
    }

    /// Prime a bulk transfer: the first chunk of `fastboot.c`'s `usb_write`/`usb_read` loop, as state.
    ///
    /// `addr` is a **bus** address, because the controller DMA-es from it and nothing copies the bytes: the log
    /// streams out of the RAM console's own window. [`Core::poll`] reports the finish in `Poll::completed`, and
    /// the caller then calls [`Core::pump_next`] for the following chunk.
    pub fn bulk_start(
        &mut self,
        bulk: Bulk,
        is_in: bool,
        addr: u32,
        len: usize,
        zlp: bool,
    ) -> Result<Pump, Halt> {
        let r = self.dev.bulk_start(bulk, is_in, addr, len, zlp);
        self.sync();
        r
    }

    /// The chunk after a completion, and whether the transfer is now over. See [`crate::bulk`].
    pub fn pump_next(&mut self, bulk: Bulk, is_in: bool, pump: &mut Pump) -> Result<bool, Halt> {
        let r = self.dev.pump_next(bulk, is_in, pump);
        self.sync();
        r
    }

    /// A raw read of the block, for the autopsy lines: the crate only exposes what its model needs, and the
    /// registers that say why a transfer did not happen (`ENDPTCOMPLETE`, `ENDPTSTATUS`, a head's token word) are
    /// not part of that model.
    pub fn peek(&self, off: u32) -> u32 {
        barrier();
        let v = Mmio::at_va(MSM_USB_IO_VBASE).read(off as usize);
        barrier();
        v
    }

    /// The head array as the model holds it, i.e. what the last [`Core::sync`] *tried* to put in RAM. Compare with
    /// [`Core::ram_head`] to tell a publish that never happened from one the controller has since consumed.
    pub fn head_words(&self, num: u32, is_in: bool) -> [u32; HEAD_WORDS] {
        *self.dev.queue().head(num, is_in)
    }

    /// A head read straight from descriptor RAM, not from the model.
    ///
    /// [`Core::head_words`] is the model, so comparing it with the register state only proves what we *intended*.
    /// When a transfer does not happen the question is what the controller found at `ENDPOINTLISTADDR`, and that
    /// is only answerable by reading the bytes.
    pub fn ram_head(&self, num: u32, is_in: bool) -> [u32; HEAD_WORDS] {
        let i = head_index(num, is_in);
        load(self.queue_pa + i * HEAD_WORDS * 4)
    }

    /// A transfer descriptor read straight from descriptor RAM, as [`Core::ram_head`] for the head.
    pub fn ram_dtd(&self, num: u32, is_in: bool) -> [u32; DTD_WORDS] {
        let i = head_index(num, is_in);
        load(self.queue_pa + Queue::OFF_DTD as usize + i * DTD_WORDS * 4)
    }

    /// The bus address the model's descriptor for an endpoint should occupy, so the log can put it beside the
    /// `next` word the controller actually holds and say whether the link was ever made.
    pub fn ram_dtd_addr(&self, num: u32, is_in: bool) -> usize {
        let i = head_index(num, is_in);
        self.queue_pa + Queue::OFF_DTD as usize + i * DTD_WORDS * 4
    }

    pub fn boot<M: lucina_pcomm::Bus>(&mut self, mailbox: &mut M) -> Result<Boot, Halt> {
        let r = self
            .dev
            .boot_with_budgets(mailbox, TIGHT_BUDGET, TIGHT_BUDGET, TIGHT_BUDGET);
        self.sync();
        r
    }

    /// `USBCMD` bit 0: the D+ pullup, which is what the host sees as a connect.
    pub fn start(&mut self) -> Result<(), Halt> {
        let r = self.dev.start();
        self.sync();
        r
    }

    /// Adopt the hardware's words before asking the model what happened, then hand the model back to memory.
    ///
    /// The read is not optional: a SETUP packet arrives in the head array the controller was given, and
    /// `Device::poll` looks for it in the model.
    pub fn poll(&mut self) -> Result<Poll, Halt> {
        self.refresh();
        let r = self.dev.poll();
        self.sync();
        r
    }

    pub fn phase(&self) -> Phase {
        self.dev.phase()
    }

    pub fn speed(&self) -> Speed {
        self.dev.speed()
    }

    pub fn online(&self) -> bool {
        self.dev.online()
    }

    /// The queue's bus address, for the log line: it is what `ENDPOINTLISTADDR` should read back as, and if it
    /// does not, the descriptor memory the controller walked was not the one this module wrote.
    pub fn queue_addr(&self) -> u32 {
        self.queue_pa as u32
    }
}
