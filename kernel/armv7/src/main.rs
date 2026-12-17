//! LucinaOS ARMv7-A kernel, Phase 0: the arch layer an OSTD `armv7` port needs, booted on the Kindle
//! Paperwhite 3 (i.MX6SL, Cortex-A9) through lucina-kexec and on QEMU `sabrelite` (i.MX6Q, Cortex-A9) for CI.
//!
//! It brings up the MMU (short descriptors, 3G/1G split), the exception vectors, the GIC, the GPT tick and the
//! watchdog, runs self-tests of each, and then proves it is alive: on the PW3 it draws "Lucina" on the e-ink
//! panel through a minimal EPDC + MAX77696 path; on QEMU it renders the same screen into RAM and prints it.
//! Afterwards it resets the SoC through the watchdog (`lucina.reset=<s>` on the command line, 0 = stay).
//!
//! The third board is the starTIM1 handset (Qualcomm MSM7627A, Cortex-A5). It shares the CPU family and nothing
//! else: it boots by board file with ATAGs and no device tree, its interrupt controller is the MSM ICU and not a
//! GIC, and none of its peripherals sit below the 64 MiB I/O window `boot.S` maps. Phase 0 there is therefore the
//! arch layer only — MMU, vectors, the memory map read from ATAG_MEM — reporting into the DRAM the vendor reserves
//! for its last-kmsg console rather than into a UART this port has no register map for (`arch::ramcons`), and
//! ending by asking the modem for the warm reset Little Kernel itself uses (`arch::pcomm`) so the log comes back
//! as a file instead of browning out under a Power-key shutdown. See `docs/research/startim1-bring-up.md` for what
//! is still open (Q-UART, Q-ICU, Q-WDOG).

#![no_std]
#![no_main]

mod arch;
mod drivers;
mod gfx;

use arch::{MSM_USB_IO_VBASE, cpu, gic, hsusb, mm, pcomm, ramcons, serial, timer, trap};
use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use drivers::{ccm, epdc, i2c::I2c, max77696::Pmic, wdog};
use lucina_atag::{STARTIM1_RAM, Tags};
use lucina_fdt::Fdt;
use lucina_pcomm::REBOOT_NORMAL;
use lucina_ramcons::Mem;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
enum Board {
    /// Kindle Paperwhite 3 (Amazon "wario" base board, i.MX6SL, DRAM at 0x8000_0000).
    Pw3 = 1,
    /// QEMU `-M sabrelite` (i.MX6Q, DRAM at 0x1000_0000).
    Sabrelite = 2,
    /// Cellon starTIM1 handset (Qualcomm MSM7627A, Cortex-A5, DRAM at 0x0020_0000). Also what an ARMv7 board this
    /// port cannot place lands on: the branch writes one modem mailbox register and `boot.S` maps it only on this
    /// DRAM base, so an unknown board here gets no more of the handset than the log; the i.MX6 branch drives the
    /// wrong silicon.
    Startim1 = 3,
}

/// MIDR part number of the handset's Cortex-A5 (the device reports `CPU id 410fc051`), which neither of the two
/// Cortex-A9 boards this kernel was written for has. Read before anything touches a peripheral; `early_board`
/// says what it is and is not evidence of.
const CORTEX_A5: u32 = 0x0c05;

const fn cpu_part(midr: u32) -> u32 {
    (midr >> 4) & 0xfff
}

static BOARD: AtomicU8 = AtomicU8::new(0);
static RESET_SECS: AtomicU32 = AtomicU32::new(0);

const DTB_MAX: usize = 128 << 10;
static mut DTB_COPY: [u8; DTB_MAX] = [0; DTB_MAX];

/// The ATAG list the handset's Little Kernel leaves in r2, kept out of the way the same way the DTB is.
const ATAG_MAX: usize = lucina_atag::MAX_LIST_BYTES;
static mut ATAG_COPY: [u8; ATAG_MAX] = [0; ATAG_MAX];

const DEFAULT_RESET_PW3: u32 = 90;
const DEFAULT_RESET_QEMU: u32 = 1;

fn board() -> Board {
    match BOARD.load(Ordering::Relaxed) {
        b if b == Board::Pw3 as u8 => Board::Pw3,
        b if b == Board::Startim1 as u8 => Board::Startim1,
        _ => Board::Sabrelite,
    }
}

/// Stop: report, keep the watchdog fed for twice the reset delay (so a failure is told apart from a success by
/// how long the device stays away), then reset. QEMU resets at once.
pub fn fatal(why: &str) -> ! {
    cpu::disable_irq();
    // On the handset the RAM console is the only report that outlives the run, and a warm reset is the only way
    // to read it back without a Power-key shutdown that destroys it. So the failure path ends the way the clean
    // one does: the log goes to DRAM and the modem takes the chip. `finish` is deliberately not used — it closes
    // the log, and `pcomm::reset` has one more line to add.
    //
    // The reason is `REBOOT_NORMAL`, and only that reason, on this modem. See `arch::pcomm`: a reset requested
    // with any other word leaves the chip in the primary bootloader's flash-boot mode, which no host tool here
    // can talk to and nothing but a battery pull escapes.
    if board() == Board::Startim1 {
        ramcons::fail(why);
        pcomm::reset(REBOOT_NORMAL);
    }
    println!("LUCINA-ARMV7: FAIL {}", why);
    let secs = match board() {
        Board::Pw3 => RESET_SECS.load(Ordering::Relaxed).saturating_mul(2),
        Board::Sabrelite => 0,
        Board::Startim1 => 0,
    };
    if secs == 0 && board() == Board::Pw3 {
        cpu::halt();
    }
    for _ in 0..secs * 10 {
        timer::delay_ms(100);
        wdog::service();
    }
    wdog::reset()
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    if board() == Board::Startim1 {
        ramcons::log(format_args!("panic: {}\n", info.message()));
        if let Some(l) = info.location() {
            ramcons::log(format_args!("    at {}:{}\n", l.file(), l.line()));
        }
    } else {
        println!("panic: {}", info.message());
        if let Some(l) = info.location() {
            println!("    at {}:{}", l.file(), l.line());
        }
    }
    fatal("panic")
}

/// Copy the DTB out of the way (QEMU and kexec put it in memory this kernel will use) and parse it.
fn take_dtb(dtb_pa: usize) -> Option<Fdt<'static>> {
    if !mm::is_linear(dtb_pa, 40) {
        return None;
    }
    let src = mm::phys_to_virt(dtb_pa) as *const u8;
    // SAFETY: inside the linear map (checked above); the header is 40 bytes.
    let head = unsafe { core::slice::from_raw_parts(src, 40) };
    if head[..4] != lucina_fdt::MAGIC.to_be_bytes() {
        return None;
    }
    let size = u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if size > DTB_MAX || !mm::is_linear(dtb_pa, size) {
        println!("dtb: {} bytes, too big to keep", size);
        return None;
    }
    // SAFETY: DTB_COPY is written once, here, before anything reads it.
    let dst = unsafe { &mut *core::ptr::addr_of_mut!(DTB_COPY) };
    // SAFETY: source range checked above.
    dst[..size].copy_from_slice(unsafe { core::slice::from_raw_parts(src, size) });
    match Fdt::new(&dst[..size]) {
        Ok(f) => Some(f),
        Err(e) => {
            println!("dtb: invalid ({:?})", e);
            None
        }
    }
}

/// The board from the CPU and the DRAM base alone, before a peripheral is touched.
///
/// The DRAM base is the identification: `boot.S` derives it from the address it was entered at, and
/// `0x0020_0000` is the handset's, not either i.MX board's. The Cortex-A5 part is only a fail-safe, and not a
/// claim: it says this is not one of the two Cortex-A9 boards the i.MX6 path below drives, and this branch
/// touches no i.MX6 clock, GIC or UART address at all, while the i.MX branch would write those into whatever
/// silicon it landed on. The one thing the handset branch writes is the modem mailbox, and `boot.S` maps it on
/// the DRAM base only, so a board that is not the handset does not have it writable even here. Nothing selects
/// on the r1 machine type - `boot.S` does not keep r1.
fn early_board(midr: u32, dram: usize) -> Option<Board> {
    if cpu_part(midr) == CORTEX_A5 || dram == STARTIM1_RAM.start as usize {
        Some(Board::Startim1)
    } else {
        None
    }
}

/// Copy the ATAG list the handset's Little Kernel left in r2 out of the way and parse it. Nothing is printed
/// through here: on that board there is no console yet (Q-UART).
///
/// A tag list carries no total length — each header only sizes itself, and the end is `ATAG_NONE` — so the whole
/// window is kept and [`Tags::parse`] walks it. It stops at the terminator, and a header that reaches past the
/// window is a refusal, never a read past it.
fn take_tags(list_pa: usize) -> Option<Tags<'static>> {
    if !mm::is_linear(list_pa, ATAG_MAX) {
        return None;
    }
    let src = mm::phys_to_virt(list_pa) as *const u8;
    // SAFETY: inside the linear map (checked above); the first header is two words.
    let head = unsafe { core::slice::from_raw_parts(src, 8) };
    let words = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    let tag = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
    // A core tag first, as Linux requires; anything else is a device tree or nothing at all.
    if tag != lucina_atag::CORE || (words as usize) < 2 {
        return None;
    }
    // SAFETY: ATAG_COPY is written once, here, before anything reads it; the source range is the checked window.
    let dst = unsafe { &mut *core::ptr::addr_of_mut!(ATAG_COPY) };
    // SAFETY: `src + ATAG_MAX` is inside the linear map, checked above.
    dst.copy_from_slice(unsafe { core::slice::from_raw_parts(src, ATAG_MAX) });
    Tags::parse(dst).ok()
}

fn detect(fdt: Option<&Fdt>, dram: usize) -> Board {
    if let Some(f) = fdt {
        if let Ok(root) = f.root() {
            if let Ok(Some(c)) = root.property("compatible") {
                for s in c.strings().flatten() {
                    match s {
                        "amazon,wario" | "fsl,imx6sl" => return Board::Pw3,
                        "fsl,imx6q-sabrelite" | "fsl,imx6q" => return Board::Sabrelite,
                        _ => {}
                    }
                }
            }
        }
    }
    if dram == 0x8000_0000 { Board::Pw3 } else { Board::Sabrelite }
}

fn bootarg_u32(fdt: Option<&Fdt>, key: &str) -> Option<u32> {
    let args = fdt?.chosen().ok()??.bootargs?;
    args.split_ascii_whitespace()
        .find_map(|w| w.strip_prefix(key)?.strip_prefix('='))
        .and_then(|v| v.parse().ok())
}

/// The blob lucina-kexec (`--initrd`) or QEMU (`-initrd`) left in memory, from `/chosen`.
fn initrd(fdt: Option<&Fdt>) -> Option<&'static [u8]> {
    let (s, e) = fdt?.chosen().ok()??.initrd?;
    let (s, e) = (s as usize, e as usize);
    if e <= s || !mm::is_linear(s, e - s) {
        return None;
    }
    // SAFETY: inside the linear map and not used by this kernel (above the DMA pool on both boards).
    Some(unsafe { core::slice::from_raw_parts(mm::phys_to_virt(s) as *const u8, e - s) })
}

#[unsafe(no_mangle)]
extern "C" fn kernel_main(dtb_pa: usize, dram: usize, load_pa: usize) -> ! {
    // Everything below this line drives i.MX6 registers (the UART, the CCM gates, the PL310 probe, the GIC, the
    // GPT, the WDOG). On the starTIM1 they are other devices at other addresses, so the board is chosen from the
    // CPU and the DRAM base first and that branch never comes back here.
    if let Some(b) = early_board(cpu::midr(), dram) {
        BOARD.store(b as u8, Ordering::Relaxed);
        startim1(dtb_pa, dram, load_pa);
    }

    serial::init();
    println!();
    println!("Lucina Minerva (LucinaOS), ARMv7 phase 0");
    println!("  midr {:#010x} cbar {:#010x} sctlr {:#010x} cpsr {:#x}", cpu::midr(), cpu::cbar(), cpu::sctlr(), cpu::cpsr());
    println!("  dram {:#010x}, loaded at {:#010x}, r2 {:#010x}", dram, load_pa, dtb_pa);

    mm::init(dram);
    let fdt = take_dtb(dtb_pa);
    let b = detect(fdt.as_ref(), dram);
    BOARD.store(b as u8, Ordering::Relaxed);
    let reset = bootarg_u32(fdt.as_ref(), "lucina.reset").unwrap_or(match b {
        Board::Pw3 => DEFAULT_RESET_PW3,
        Board::Sabrelite => DEFAULT_RESET_QEMU,
        Board::Startim1 => 0,
    });
    RESET_SECS.store(reset, Ordering::Relaxed);
    let model = fdt
        .as_ref()
        .and_then(|f| f.property("/", "model").ok().flatten())
        .and_then(|p| p.as_str().ok())
        .unwrap_or("(no device tree)");
    println!("  board {:?}: {}; reset after {} s", b, model, reset);

    // Gates for what this kernel drives (the previous OS may have left them off).
    ccm::ungate(ccm::CCGR1, 20); // gpt
    ccm::ungate(ccm::CCGR1, 22); // gpt_serial
    ccm::ungate(ccm::CCGR5, 24); // uart
    ccm::ungate(ccm::CCGR5, 26); // uart_serial

    // The boot tables were written with caches off, so a live PL310 could hold stale lines for them. Linux's
    // single-CPU kexec (`_soft_restart`) and U-Boot leave it disabled; refuse to go on otherwise.
    const PL310_CTRL: usize = 0x00a0_2100;
    let l2_on = arch::Mmio::at(PL310_CTRL).read(0) & 1 != 0;
    println!("l2c: PL310 {}", if l2_on { "ENABLED" } else { "off" });
    if l2_on {
        fatal("PL310 L2 cache left enabled by the previous kernel");
    }

    match mm::self_test() {
        Ok(()) => println!("mm: short-descriptor L1+L2 walk ok (linear {:#x}, vmalloc page {:#x})",
            mm::section_attrs(mm::KERNEL_VBASE), mm::VMALLOC_BASE),
        Err(e) => fatal(e),
    }
    if !trap::self_test() {
        fatal("undefined-instruction trap did not resume");
    }
    println!("trap: undefined instruction caught and resumed");

    let periph = gic::init();
    println!("gic: periphbase {:#010x}, {} lines", periph, gic::lines());
    let wd = wdog::init();
    println!("wdog: {}", if wd { "running, serviced from the tick" } else { "not started" });
    timer::init();
    cpu::enable_irq();
    let ok = timer::poll_until(1000, || timer::ticks() >= 20);
    println!("timer: {} ticks in {} counts (32768 Hz), {}", timer::ticks(), timer::now(), if ok { "ok" } else { "NO IRQ" });
    if !ok {
        fatal("no timer interrupt");
    }

    match b {
        Board::Pw3 => pw3(fdt.as_ref()),
        Board::Sabrelite => qemu(fdt.as_ref()),
        // Unreachable: `kernel_main` leaves for `startim1` before the first i.MX register is touched. Were it
        // ever reached, the handset would already have had its clocks and watchdog driven as if it were an i.MX6.
        Board::Startim1 => fatal("reached the i.MX branch on the handset"),
    }

    println!("LUCINA-ARMV7: PASS");
    if reset == 0 {
        println!("staying up (lucina.reset=0)");
        loop {
            cpu::wfi();
        }
    }
    let deadline = timer::ticks() + reset * timer::HZ;
    while timer::ticks() < deadline {
        cpu::wfi();
    }
    println!("reset through the watchdog");
    wdog::reset()
}

/// The screen both boards render.
fn draw_screen(c: &mut gfx::Canvas, title_y: usize) {
    c.fill(gfx::WHITE);
    let (lw, lh) = c.logical_size();
    c.rect(40, 40, lw - 80, 8, gfx::BLACK);
    c.rect(40, lh - 48, lw - 80, 8, gfx::BLACK);
    c.text_centred(title_y, 24, "Lucina", gfx::BLACK);
    c.text_centred(title_y + 300, 8, "Lucina Minerva", gfx::BLACK);
    c.text_centred(title_y + 420, 8, "Phase 0 - PW3", gfx::BLACK);
}

const TITLE_Y: usize = 400;
/// A multiple of 8: the clock line is a partial update, and its native x (= logical y) stays 8-pixel aligned.
const CLOCK_Y: usize = 1096;

fn clock_line(c: &mut gfx::Canvas, secs: u32) -> (usize, usize, usize, usize) {
    let (lw, _) = c.logical_size();
    let (x, y, w, h) = (40, CLOCK_Y, lw - 80, 7 * 8);
    c.rect(x, y, w, h, gfx::WHITE);
    let mut d = [0u8; 10];
    let n = gfx::fmt_u32(secs, &mut d);
    let mut line = [0u8; 32];
    let parts = ["t = ", n, " s"];
    let mut len = 0;
    for p in parts {
        line[len..len + p.len()].copy_from_slice(p.as_bytes());
        len += p.len();
    }
    c.text_centred(y, 8, core::str::from_utf8(&line[..len]).unwrap_or(""), gfx::BLACK);
    c.native_rect(x, y, w, h)
}

fn pw3(fdt: Option<&Fdt>) {
    let clk = ccm::epdc_on();
    println!("ccm: epdc axi_sel {} pix_sel {}, parents {}, DISPLAY domain {}",
        clk.axi_sel, clk.pix_sel, if clk.parents_ok { "on" } else { "NOT LOCKED" },
        if clk.domain_ok { "up" } else { "TIMEOUT" });
    ccm::ungate(ccm::CCGR2, 6); // i2c1
    let bus = I2c::i2c1();
    bus.init();
    let pmic = Pmic { bus: &bus };
    match pmic.epdcnfg() {
        Ok(v) => println!("max77696: EPDCNFG {:#04x}", v),
        Err(e) => {
            println!("max77696: {:?}", e);
            fatal("PMIC not answering on I2C1");
        }
    }
    let Some(fw) = initrd(fdt) else { fatal("no waveform: pass epdc.fw with lucina-kexec --initrd") };
    let e = match epdc::Epdc::init(fw, 20) {
        Ok(e) => e,
        Err(err) => {
            println!("epdc: {:?}", err);
            fatal("EPDC init")
        }
    };
    println!("epdc: rev {}, waveform {} bytes, fw[16] {:#x}, {} temperature ranges, index {}, {}",
        e.rev, e.info.data_len, e.info.mode_version, e.info.trt_entries, e.info.temp_index,
        if e.info.five_bit { "5-bit" } else { "4-bit" });

    let mut c = gfx::Canvas { buf: e.update_buffer(), w: epdc::WIDTH, h: epdc::HEIGHT, portrait: true };
    draw_screen(&mut c, TITLE_Y);
    clock_line(&mut c, timer::ticks() / timer::HZ);

    let st = match pmic.epd_on() {
        Ok(s) => s,
        Err(err) => {
            println!("max77696: {:?}", err);
            fatal("EPD power-up")
        }
    };
    println!("max77696: vcom code {}{}, power good {}, faults {:#04x}", st.vcom_code,
        if st.vcom_written { " (written)" } else { "" }, st.power_good, st.faults);
    for (name, mode, fixed) in [("INIT", epdc::MODE_INIT, Some(0xff)), ("GC16", epdc::MODE_GC16, None)] {
        match e.update(0, 0, epdc::WIDTH, epdc::HEIGHT, mode, true, fixed) {
            Ok(t) => println!("epdc: {} full screen, wb {} us, done {} us{}", name, t.wb_us, t.total_us,
                if t.collision { ", collision" } else { "" }),
            Err(err) => {
                let _ = pmic.epd_off();
                println!("epdc: {} {:?}", name, err);
                fatal("EPDC update")
            }
        }
    }
    let _ = pmic.epd_off();

    // A second, partial update a little later shows the tick kept running on the device.
    let until = timer::ticks() + 10 * timer::HZ;
    while timer::ticks() < until {
        cpu::wfi();
    }
    let (x, y, w, h) = clock_line(&mut c, timer::ticks() / timer::HZ);
    if pmic.epd_on().is_ok() {
        match e.update(x, y, w, h, epdc::MODE_GC16, false, None) {
            Ok(t) => println!("epdc: clock line, done {} us", t.total_us),
            Err(err) => println!("epdc: clock line {:?}", err),
        }
        let _ = pmic.epd_off();
    }
    e.clock_gate();
    ccm::epdc_off();
}

fn qemu(fdt: Option<&Fdt>) {
    // The waveform parser runs on whatever -initrd the test passed (a synthetic header, never Amazon's file).
    if let Some(fw) = initrd(fdt) {
        match epdc::parse_waveform(fw, 20) {
            Ok(i) => println!("waveform: {} ranges, index {} at 20 C, {}, data {} bytes", i.trt_entries,
                i.temp_index, if i.five_bit { "5-bit" } else { "4-bit" }, i.data_len),
            Err(e) => println!("waveform: {:?}", e),
        }
    }
    let buf = epdc::Buffers::new().update_buffer();
    let mut c = gfx::Canvas { buf, w: epdc::WIDTH, h: epdc::HEIGHT, portrait: true };
    draw_screen(&mut c, TITLE_Y);
    clock_line(&mut c, 0);
    // Sample the title back through the rotation: one character per font pixel.
    let s = 24;
    let tw = gfx::Canvas::text_width("Lucina", s);
    let x0 = (c.logical_size().0 - tw) / 2;
    for row in 0..7 {
        let y = TITLE_Y + row * s + s / 2;
        let mut line = [b' '; 40];
        for (i, ch) in line.iter_mut().enumerate().take(tw / s + 1) {
            let x = x0 + i * s + s / 2;
            let (nx, ny) = (y, c.h - 1 - x);
            *ch = if c.buf[ny * c.w + nx] == gfx::BLACK { b'#' } else { b'.' };
        }
        println!("  {}", core::str::from_utf8(&line[..tw / s + 1]).unwrap_or(""));
    }
    println!("canvas: {}x{} portrait on {}x{} native, fnv1a {:#010x}", c.logical_size().0, c.logical_size().1,
        c.w, c.h, gfx::checksum(c.buf));
}

/// The handset's Phase 0: the arch layer, the memory map read from its ATAGs, a log that outlives the run, and
/// then a warm reset so that log comes back.
///
/// The log is what makes this branch observable, and it is not a driver. `0x0a70_0000` is the 256 KiB of DRAM
/// this handset's own vendor kernel reserves for its last-kmsg buffer, above the top of the System RAM the board
/// reports; the next boot hands those bytes back as `/proc/last_kmsg`, readable without root. So Q-UART (`msm_serial`)
/// and Q-ICU stay open questions: nothing here needs a peripheral to report itself. What it does need is an end to
/// the run that leaves DRAM up, and that is `arch::pcomm` — the proc_comm mailbox this LK's own `reboot()` writes,
/// the one reset path this board has evidence for. No i.MX6 or other-generation register is involved, and the CSR
/// section the doorbell needs is mapped only after `boot.S` has seen the handset's DRAM base.
///
/// So what is proved here is that this kernel executes on this handset and what it saw: the CPU it is on, where
/// it was loaded, the memory its bootloader described, the short-descriptor walk, the exception vectors, and that
/// it could hand the boot back to the vendor system with its report intact. What is not proved is anything about
/// the panel, the flash or the clock. `arch::ramcons` says what is assumed about the cache write-back and about
/// the reset that follows. The parsing this branch depends on is proven on the host, in `crates/lucina-atag`,
/// `crates/lucina-ramcons` and `crates/lucina-pcomm`.
fn startim1(list_pa: usize, dram: usize, load_pa: usize) -> ! {
    mm::init(dram);

    // Everything after this point is in DRAM the moment it is written, and `fatal` closes the log. A region with
    // no BEGIN line in it says the boot died before or inside `mm::init`, which is a different answer from a
    // BEGIN with nothing after it.
    if !ramcons::init() {
        // No translation for the window, so no report of any kind is possible: the DRAM base this kernel was
        // entered with is not the handset's, and then nothing above about where that address leads is true.
        //
        // Halting here was a bug. A boot that cannot write its log is exactly the boot that needs to be noticed,
        // and `cpu::halt` makes it indistinguishable from one that never started: parked, dark, off the bus. The
        // reset needs a different mapping (the device window and the CSR block, which `pcomm::ready` checks for
        // itself), so this path can still hand the handset back to the vendor system even with no log at all.
        pcomm::reset(REBOOT_NORMAL);
    }
    ramcons::begin();
    ramcons::identity(cpu::midr(), dram, load_pa, list_pa, "Startim1");

    // Little Kernel passes ATAGs (CONFIG_OF is not set on this board), so r2 is a tag list, not a device tree.
    let Some(tags) = take_tags(list_pa) else {
        fatal("starTIM1: no ATAG list where the bootloader should have left one");
    };
    let mem = tags.memory_or(STARTIM1_RAM);
    // The console window is not checked against this map and never will be: it is above the reported System RAM
    // on purpose, because that is where the vendor put its persistent buffer. The log states the relationship
    // rather than leaving the reader to notice it.
    ramcons::memory(
        dram,
        &Mem {
            banks: mem.regions(),
            from_tags: !mem.is_fallback(),
            console_phys: lucina_ramcons::STARTIM1_PHYS,
            console_cap: lucina_ramcons::STARTIM1_CAP,
            linear_size: mm::LINEAR_SIZE,
        },
    );
    ramcons::tags(
        tags.count(),
        tags.list_bytes(),
        tags.unknown(),
        tags.cmdline().and_then(|c| core::str::from_utf8(c).ok()),
    );
    if mem.top() > dram as u64 + mm::LINEAR_SIZE as u64 {
        fatal("starTIM1: ATAG_MEM reaches past what the linear map covers");
    }
    if !mem.contains(load_pa as u64, 4096) {
        fatal("starTIM1: loaded outside the memory the bootloader reported");
    }
    if let Some(rd) = tags.initrd()
        && !mem.contains(rd.start as u64, rd.size as u64)
    {
        fatal("starTIM1: the ATAG_INITRD2 payload is outside the reported RAM");
    }
    // The packer puts `lucinaos.board=startim1` in ATAG_CMDLINE for whoever reads the tags next. This branch does
    // not select on it: a board-file boot can carry no command line at all, and the tags are already what says
    // where the RAM is. It is logged above all the same, because whether it arrived is a fact about LK here.
    match mm::self_test() {
        Ok(()) => ramcons::check("mmu", true),
        Err(e) => {
            ramcons::check("mmu", false);
            fatal(e);
        }
    }
    if trap::self_test() {
        ramcons::check("trap", true);
    } else {
        ramcons::check("trap", false);
        fatal("starTIM1: undefined-instruction trap did not resume");
    }
    // Whether a reset is possible at all, asked of the MMU rather than assumed from the arithmetic. The answer
    // belongs in the log above the request: `check pcomm FAILED` with no request line means this kernel never
    // wrote a modem register, and `check pcomm ok` with a request and no outcome line means it did.
    let reachable = pcomm::ready();
    ramcons::check("pcomm", reachable);
    // The device core, then the pullup, then the bus. The block is only mapped on this board (`boot.S` guards
    // the section on the DRAM base), so the first failure mode is "there is nothing to build a driver over",
    // which is a mapping bug and is said as one rather than as a driver halt.
    match hsusb::Core::new() {
        Some(mut usb) => {
            // The clocks and the core reset are modem RPCs, so this needs the same mailbox the reset uses, and
            // `pcomm::ready` above is what makes handing it out honest. Each step is named *before* it runs: if
            // the first access to a gated block stalls the interconnect, the CPU is gone before any line can be
            // written after it, and the last line before is the only record of where it happened.
            ramcons::log(format_args!("usbboot enter clocks\n"));
            // Whether this boot may touch `0xA0800000` at all: the answer of `probe`, which is the three clock
            // RPCs plus the first read. Two boots ended with `usbboot enter clocks` as their last line, and the
            // difference between this driver and the LK there is that `hsusb.c:633` cannot fail — LK never looks
            // at whether its clock enable worked, because on a board with a working modem it always does. An
            // access to an unclocked core on this fabric is a transaction that may never return, and there is no
            // apps watchdog to recover from it (**[port]** see the note in `arch::pcomm`), so the price of asking
            // is a handset that has to be power-cycled and a log that goes with the RAM. Refusing to ask is free.
            let mut mbox = pcomm::mailbox();
            let clocked = hsusb::probe(&mut mbox);
            let enumerated;
            // Assigned by whichever arm of `boot` runs, and read below; left uninitialized so the compiler checks
            // that no path reaches the pullup without having decided.
            // Out here because the closing log line reports them whatever happened below.
            let mut events = 0u32;
            let mut rounds = 0u32;
            // SETUP packets decoded, and the number whose per-packet autopsy lines this boot is allowed to write.
            let mut setups = 0u32;
            // S4, the log out over bulk IN: `sent` is how far the host has been given, `inflight` the chunk whose
            // completion is still owed. Out here because the closing line reports `sent` whatever happened below.
            // Nothing waits: a completion is noticed in the same `Poll::completed` word a SETUP is read from, and
            // the next chunk is primed in the same call, so the stream advances one poll at a time.
            let mut sent = 0usize;
            let mut inflight: Option<hsusb::Pump> = None;
            let mut bulk_halted = false;
            if !clocked {
                // Nothing below this touches the register block, which is the whole point of the gate: a boot
                // that cannot prove the clocks answered still reaches `ramcons::sentinel` and the reset request,
                // so its log survives and the handset comes back on its own rather than needing a power cut.
                ramcons::log(format_args!("usbboot skipped unclocked\n"));
            } else {
                match usb.boot(&mut mbox) {
                    Ok(b) => {
                        let s = b.survey;
                        ramcons::log(format_args!(
                            "usbboot {}/{} clocks {:?}/{:?}/{:?} reset {} flush {} speed {:?}\n",
                            b.done,
                            hsusb::STEPS,
                            b.clocks.pbus,
                            b.clocks.core,
                            b.clocks.phy_core,
                            b.reset_polls,
                            b.flush_polls,
                            b.speed,
                        ));
                        ramcons::log(format_args!(
                            "usbphy 31 {:02x}->{:02x} 32 {:02x}->{:02x} 36 {:02x}->{:02x}\n",
                            b.phy.r31_before,
                            b.phy.r31_after,
                            b.phy.r32_before,
                            b.phy.r32_after,
                            b.phy.r36_before,
                            b.phy.r36_after,
                        ));
                        ramcons::log(format_args!(
                            "usbcap id {:08x} hwgeneral {:08x} hwdevice {:08x} caplen {:02x} hcparams {:08x} dciversion {:04x}\n",
                            s.id, s.hwgeneral, s.hwdevice, s.caplength as u8, s.hcparams, s.dciversion
                        ));
                        enumerated = true;
                    }
                    Err(h) => {
                        // Stop here rather than trying the pullup anyway. A halt inside `boot` means the core never
                        // came out of reset or the PHY never answered the viewport, and `USBCMD` bit 0 on such a core
                        // cannot enumerate: all it adds is writes to a block this boot has already failed to prove it
                        // can talk to. Getting the log back intact outranks seeing an attach.
                        ramcons::log(format_args!("usbboot halted {}\n", h.stage()));
                        enumerated = false;
                    }
                }
                if enumerated {
                    // Before the pullup goes up: the descriptor set. `udc_register_gadget` (`hsusb.c:783-791`) is
                    // what `aboot.c:91-97` calls for `surf_udc_device`, and without it the sequence's `Descriptors`
                    // step builds an identity of `0000:0000` with no strings, which on the cable is indistinguishable
                    // from a gadget that never came up.
                    //
                    // `idVendor 283b` is the handset's own — what Android enumerates as, in the same host's journal —
                    // so the two are directly comparable. `idProduct 7627` names the chipset, so this can never be
                    // mistaken for one of Android's modes.
                    match usb.gadget(
                        hsusb::DeviceIds { vendor_id: 0x283b, product_id: 0x7627, version_id: 0x0100 },
                        hsusb::GadgetIfc { class: 0xff, subclass: 0x42, protocol: 0x03 },
                        hsusb::StringSet {
                            manufacturer: Some("LucinaOS"),
                            product: Some("startim1"),
                            serial: Some("phase0"),
                            interface: Some("Lucina console"),
                        },
                    ) {
                        Ok(()) => ramcons::log(format_args!(
                            "usbid 283b:7627 descs {} bytes config {} endpoints {}
",
                            usb.descriptors().len(),
                            usb.descriptors().config_len(),
                            (usb.descriptors().config_len() as usize - 18) / 7,
                        )),
                        Err(h) => ramcons::log(format_args!("usbid halted {}
", h.stage())),
                    }
                    // The bulk pair, allocated before the pullup for the reason in [`hsusb::Core::open_bulk`]:
                    // `udc_start` freezes the descriptor set, so endpoints that appear after it are invisible to a
                    // host that reads the configuration. `config 32 endpoints 2` is the line that says a session
                    // has a channel; `config 18 endpoints 0` is usb15's, where nothing but EP0 existed.
                    let bulk_pipe = match usb.open_bulk(512) {
                        Ok(b) => {
                            ramcons::log(format_args!(
                                "usbeps bulk in {}/{} out {}/{} config {} endpoints {}\n",
                                b.in_num,
                                b.max_packet,
                                b.out_num,
                                b.max_packet,
                                usb.descriptors().config_len(),
                                (usb.descriptors().config_len() as usize - 18) / 7,
                            ));
                            Some(b)
                        }
                        Err(h) => {
                            ramcons::log(format_args!("usbeps halted {}\n", h.stage()));
                            None
                        }
                    };
                    // `USBCMD` bit 0: the D+ pullup. This is the line the host-side capture exists to confirm. With
                    // the set above registered, GET_DESCRIPTOR has an answer, so a journal that shows an attach and
                    // then a *successful* enumeration is the milestone; a `-110` beside decoded SETUP packets means
                    // the descriptor is queued but never reaches the wire.
                    match usb.start() {
                        Ok(()) => {
                            ramcons::log(format_args!("usbstart online {} phase {:?}\n", usb.online(), usb.phase()))
                        }
                        Err(h) => ramcons::log(format_args!("usbstart halted {}\n", h.stage())),
                    }
                    // Bounded, and counted in accesses: no timer driver runs on this branch and IRQs stay masked, so
                    // there is nothing to sleep through and nothing to be woken by. `Poll::status` is the bits that
                    // survived the mask, so an all-zero read is the common case and is not worth a line.
                    for _ in 0..hsusb::POLL_ROUNDS {
                        rounds += 1;
                        if rounds % 200 == 0 {
                            ramcons::log(format_args!("usblive {rounds}/{}\n", hsusb::POLL_ROUNDS));
                        }
                        hsusb::pace(hsusb::PACE);
                        match usb.poll() {
                            Ok(p) => {
                                if p.status != 0 || p.setup.is_some() {
                                    events += 1;
                                    if events <= 12 {
                                        ramcons::log(format_args!(
                                            "usbpoll sts {:08x} reset {} suspend {} setup {} speed {:?}\n",
                                            p.status,
                                            p.bus_reset,
                                            p.suspended,
                                            p.setup.is_some(),
                                            usb.speed(),
                                        ));
                                    }
                                }
                                // What the host asked, and what the controller was left holding. `setup_tx` writes
                                // `ENDPTPRIME` in the same call that builds the descriptor, so this is the only place
                                // the ordering can be observed: `dtd0` with bit 7 set and `complete` without EP0-IN's
                                // bit means the transfer was armed and never ran.
                                // The controller's own view, on the rounds that *did* something. usb10 printed this
                                // every round — 600 × 150 bytes through a 16 KiB ring — and the wrap ate the tails
                                // of the very lines it was meant to explain, so `usbpoll` arrived cut at
                                // "reset true suspe" and the `setup` field of each event was unreadable.
                                // `setup` is ENDPTSETUPSTAT (bit 0: a SETUP is latched), `ramhead0` is EP0-OUT's
                                // queue head *in descriptor RAM* — word 2 is `next`, word 3 the token.
                                if (p.status != 0 || p.setup.is_some()) && events <= 4 {
                                    let h = usb.ram_head(0, false);
                                    ramcons::log(format_args!(
                                        "usbregs setup {:08x} complete {:08x} nak {:08x} list {:08x} addr {:08x} portsc {:08x} cmd {:08x} ctrl0 {:08x} prime {:08x} ramhead0 {:08x} {:08x} {:08x} {:08x}\n",
                                        usb.peek(hsusb::regs::USB_ENDPTSETUPSTAT),
                                        usb.peek(hsusb::regs::USB_ENDPTCOMPLETE),
                                        usb.peek(hsusb::regs::USB_ENDPTNAK),
                                        usb.peek(hsusb::regs::USB_ENDPOINTLISTADDR),
                                        usb.peek(hsusb::regs::USB_DEVICEADDR),
                                        usb.peek(hsusb::regs::USB_PORTSC),
                                        usb.peek(hsusb::regs::USB_USBCMD),
                                        usb.peek(hsusb::regs::usb_endptctrl(0)),
                                        usb.peek(hsusb::regs::USB_ENDPTPRIME),
                                        h[0],
                                        h[1],
                                        h[2],
                                        h[3],
                                    ));
                                }
                                if let Some(s) = p.setup {
                                    setups += 1;
                                    if setups <= 6 {
                                        // RAM, not the model: `ramnext` is EP0-IN's head word 2 as the controller
                                        // reads it and `want` is where this boot put EP0-IN's descriptor, so the
                                        // pair says whether the link was made at all. `modnext` is what the model
                                        // holds, which separates a publish that never happened from a descriptor
                                        // the controller has already walked. `complete`'s EP0-IN bit is
                                        // 1 << 16 (`EPT_TX(0)`, hsusb.h:133), not bit 1.
                                        let d = usb.ram_dtd(0, true);
                                        let h = usb.ram_head(0, true);
                                        ramcons::log(format_args!(
                                            "usbsetup {} type {:02x} req {:02x} value {:04x} index {:04x} len {}\n",
                                            hsusb::request_name(s.request),
                                            s.request_type,
                                            s.request,
                                            s.value,
                                            s.index,
                                            s.length,
                                        ));
                                        ramcons::log(format_args!(
                                            "usbep0 ramnext {:08x} modnext {:08x} want {:08x} ramdtd {:08x} {:08x} {:08x} ramhead {:08x} {:08x} complete {:08x} epstat {:08x} nak {:08x} setupstat {:08x} ctrl0 {:08x} devaddr {:08x}\n",
                                            h[2],
                                            usb.head_words(0, true)[2],
                                            usb.ram_dtd_addr(0, true) as u32,
                                            d[0],
                                            d[1],
                                            d[2],
                                            h[0],
                                            h[3],
                                            usb.peek(hsusb::regs::USB_ENDPTCOMPLETE),
                                            usb.peek(hsusb::regs::USB_ENDPTSTAT),
                                            usb.peek(hsusb::regs::USB_ENDPTNAK),
                                            usb.peek(hsusb::regs::USB_ENDPTSETUPSTAT),
                                            usb.peek(hsusb::regs::usb_endptctrl(0)),
                                            usb.peek(hsusb::regs::USB_DEVICEADDR),
                                        ));
                                    }
                                }
                                if let Some(b) = bulk_pipe {
                                    // A chunk the controller has finished with. `pump_next` accounts for it and
                                    // primes the following 16 KiB, or says the whole transfer is over.
                                    if p.completed & hsusb::ep_bit(b.in_num, true) != 0 {
                                        if let Some(mut pump) = inflight.take() {
                                            let before = pump.done;
                                            match usb.pump_next(b, true, &mut pump) {
                                                Ok(finished) => {
                                                    sent += pump.done - before;
                                                    if !finished {
                                                        inflight = Some(pump);
                                                    }
                                                }
                                                Err(h) => {
                                                    if !bulk_halted {
                                                        bulk_halted = true;
                                                        ramcons::log(format_args!(
                                                            "usbbulk next halted {} at {sent}\n",
                                                            h.stage()
                                                        ));
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    // New log bytes, nothing in flight, and a host that has configured us --
                                    // `bulk_start` refuses before `SET_CONFIGURATION`, and the LK's own
                                    // `SET_CONFIGURATION` is what arms endpoint 1 (`hsusb.c:712`).
                                    //
                                    // The address is the console window itself: [`ramcons`] writes every line back
                                    // to DRAM before its call returns, so a byte `tail()` has reported is a byte
                                    // the controller can fetch. That is the difference between streaming a log
                                    // and streaming whatever was in the DRAM before it.
                                    if inflight.is_none()
                                        && !bulk_halted
                                        && usb.phase() == hsusb::Phase::Configured
                                    {
                                        let have = ramcons::tail();
                                        if have > sent {
                                            let addr = (ramcons::TEXT_PHYS + sent) as u32;
                                            match usb.bulk_start(b, true, addr, have - sent, false) {
                                                Ok(pump) => inflight = Some(pump),
                                                Err(h) => {
                                                    bulk_halted = true;
                                                    ramcons::log(format_args!(
                                                        "usbbulk start halted {} at {sent}\n",
                                                        h.stage()
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            Err(h) => {
                                ramcons::log(format_args!("usbpoll halted {}\n", h.stage()));
                                break;
                            }
                        }
                    }
                }
            }
            let (primes, strays, stray_off) = hsusb::counts();
            ramcons::log(format_args!(
                "usb end phase {:?} online {} queue {:08x} events {events} setups {setups} sent {sent} primes {primes} publishes {} binds {} strays {strays}@{stray_off:08x}\n",
                usb.phase(),
                usb.online(),
                usb.queue_addr(),
                hsusb::publishes(),
                hsusb::binds(),
            ));
        }
        None => ramcons::log(format_args!("usbmap {MSM_USB_IO_VBASE:08x} unusable\n")),
    }

    // The sentinel, then the write-back. After this the region holds everything this boot will say about itself;
    // what follows is the reset request, and the handset is expected to be gone before anything else is written.
    //
    // Normal, deliberately: the next vendor boot is the system that reads this log back, and it is the only
    // landing this modem is known to produce without taking the handset somewhere unrecoverable (`arch::pcomm`).
    ramcons::sentinel();
    pcomm::reset(REBOOT_NORMAL);
}
