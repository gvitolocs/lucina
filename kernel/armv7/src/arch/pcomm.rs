//! The handset's way out of a parked boot: the proc_comm mailbox Little Kernel uses to reset the SoC.
//!
//! Phase 0 has no console driver and no timer, so the only way to read the RAM log is to end the boot and let
//! the next system hand the region back as `/proc/last_kmsg`. Until now the only way to end it was the Power
//! key: a PMIC power-down, which browns DRAM out and destroys the log — the failure it is meant to explain
//! reads exactly like a boot that never executed. This module replaces that with the reset the vendor's own
//! bootloader issues, on this handset branch only.
//!
//! **[vendor]** `platform/msm_shared/proc_comm.c` of the `msm7627a_2038_lk` tree: `reboot(reason)` calls
//! `msm_proc_comm(PCOM_RESET_CHIP, &reason, 0)` and then spins forever. The AP does not touch a reset register
//! at all — it leaves the mailbox page at physical `0x0010_0000` and rings a CSR doorbell, and the modem side
//! takes the chip. Every address, command and status value is `lucina-pcomm`'s, and the handshake's order is
//! pinned by that crate's host tests; what is here is the mapping and the logging.
//!
//! Two mappings are needed and neither is the one this port already uses for devices:
//!
//! * the mailbox page, PA `0x0010_0000`, *is* inside the fixed I/O window — `boot.S` maps `PA < 64 MiB` at
//!   `IO_VBASE + PA` as `SECT_DEVICE`, so [`super::io`] reaches it. That is also what makes it the right window:
//!   the page is DRAM that a second CPU reads, so it must not be cacheable here, and the linear map would not
//!   cover it anyway (`0x0010_0000` is below the handset's `System RAM` base of `0x0020_0000`).
//! * the doorbell, PA `0xC010_0418`, is above every window this port maps. `boot.S` adds one `SECT_DEVICE`
//!   section for the CSR block at `0xC010_0000`, at [`super::MSM_IO_VBASE`], and only after it has seen the
//!   handset's DRAM base — the i.MX6 and QEMU page tables do not contain the entry.
//!
//! [`ready`] is what keeps that arrangement from being an assumption: it asks the MMU, with `ATS1CPR`, whether
//! both addresses actually translate to themselves right now. A boot that entered with a different DRAM base,
//! or on a board whose LK never set up the modem, says so in the log and halts instead of taking a data abort
//! on a doorbell write.
//!
//! The order is the brief's, and it is the whole point: **log, clean, ring.** The request line goes into the
//! window, the window goes back to DRAM, and only then does the doorbell ring — after that the CPU may be gone
//! at any instant. So a log whose final line is the request is the success signature, and the outcome line
//! `reset_not_taken` adds afterwards exists only in the case where the modem did not comply.

use super::{Mmio, MSM_IO_VBASE, cpu, io, mm, ramcons};
use lucina_pcomm::{
    APP_DOORBELL, MSM_CSR_BASE, MSM_SHARED_BASE, MSM_SHARED_PAGE, PCOM_POWER_DOWN, PCOM_RESET_CHIP,
    proc_comm_retry, reason_name, Retry,
};

/// Polls spent waiting for `MDM_STATUS` to say the modem is there, and for `APP_COMMAND` to say it is done.
///
/// There is no timer on this branch (Q-ICU) and the boot must not hang before it can be observed, so the waits
/// are counted in accesses rather than in time: each is a volatile load off this core, so both are well under a
/// second.
const WAIT_READY: u32 = 200_000;
const WAIT_DONE: u32 = 200_000;

/// Rounds, and reads of `MDM_STATUS` between them.
///
/// A round whose `MDM_STATUS` never says READY asks nothing of the modem, so the round costs a little time and
/// nothing else, and the boot that gives up after one of them is the boot that parks a live handset with its
/// interrupts masked — unrecoverable without a battery, which is the one thing this channel cannot afford. The
/// total is therefore deliberately absurd: seconds, at worst, on a board whose modem answers in milliseconds.
const ROUNDS: u32 = 4_000;
const PACE: u32 = 100_000;

/// The CSR block the doorbell lives in, one 1 MiB section, as `boot.S` maps it.
const CSR_SIZE: usize = 1 << 20;

/// Whether both halves of the mailbox are mapped, as themselves, at this moment.
pub fn ready() -> bool {
    let mailbox = io(MSM_SHARED_BASE as usize);
    let doorbell = MSM_IO_VBASE + (APP_DOORBELL as usize - MSM_CSR_BASE as usize);
    mm::translate(mailbox) == Some(MSM_SHARED_BASE as usize)
        && mm::translate(doorbell) == Some(APP_DOORBELL as usize)
}

/// The warm reset Little Kernel issues: the chip goes and DRAM stays.
///
/// **Pass `REBOOT_NORMAL` and nothing else.** What `reason` is *meant* to be is LK's own boot word, read back
/// from `SMEM_APPS_BOOT_MODE` by `check_reboot_mode` (`target/msm7627a/init.c:364`): `0` returns to the vendor
/// system, `REBOOT_RECOVERY` re-enters recovery, `REBOOT_BOOTLOADER` stops in fastboot — and LK's
/// `reboot_device(reason)` (`:331`) passes the same word through the same `PCOM_RESET_CHIP`, so this call is
/// structurally the thing LK itself does. It is not the thing that happens. Measured on the handset on
/// 2026-12-04: a reset requested with `REBOOT_BOOTLOADER` came back as **LK DIAG mode** — USB `283b:2053`, no
/// serial number, the enumeration §7 of `docs/research/startim1-bring-up.md` already records as answering every
/// framed command with one canned body. `fastboot` and `adb` could not see it, Vol Down at power-on did not leave
/// it, and only pulling the battery did. Whatever the cause in LK's mode handling, a kernel has no business
/// choosing it: reach fastboot the supported way, with `adb reboot bootloader`.
///
/// What that costs is the only host-visible signal a boot with no console can give, the mode it lands in. It was
/// the instrument for this milestone, and losing it is why a durable sink (`docs/research/st-r006-sd-log.md`) is
/// the next milestone rather than the one after.
pub fn reset(reason: u32) -> ! {
    issue(PCOM_RESET_CHIP, reason)
}

/// Take the handset off. Kept because it is the second half of the same evidence — and because it is the one
/// command that says what a warm reset must *not* do: it browns DRAM out, and the log with it.
#[allow(dead_code)] // the milestone needs the reset, not the power-down; the host tests cover both
pub fn power_down() -> ! {
    issue(PCOM_POWER_DOWN, 0)
}

fn issue(cmd: u32, reason: u32) -> ! {
    cpu::disable_irq();
    if !ready() {
        // No translation, so no write to the mailbox and no doorbell: an address this kernel has no mapping for
        // is a data abort, and an abort is a worse description of this boot than the line below is. Nothing is
        // going to end this run, so the log is closed the ordinary way and the handset stays parked.
        ramcons::reset_not_taken("mapping", 0);
        ramcons::finish();
        cpu::halt();
    }
    // The request first, then the whole window back to DRAM. `reset_requested` returns `None` when there is no
    // log at all — a boot that died before `ramcons::init` — and the reset is still what this caller asked for,
    // so the answer is not acted on.
    let _ = ramcons::reset_requested(cmd, reason, reason_name(reason));
    // The last flush that is guaranteed to happen: from the doorbell write on, the CPU may be gone at any
    // instruction, and a request line still sitting in L1 is the failure this whole path exists to avoid.
    ramcons::clean();

    let mut bus = Mailbox::new();
    let (out, rounds) = proc_comm_retry(
        &mut bus,
        cmd,
        reason,
        &Retry { rounds: ROUNDS, wait_ready: WAIT_READY, wait_done: WAIT_DONE, pace: PACE },
    );
    // A doorbell that rang is not a failure: for `PCOM_RESET_CHIP` the ordinary end of a *working* exchange is
    // that the SoC falls before `APP_COMMAND` says done, and writing a "not taken" line in that case would put a
    // lie at the end of the log the next boot reads back. Only two things deserve the line — a modem that never
    // let the command out, and a modem that answered `PCOM_CMD_FAIL`.
    if !out.rung() || out.refused() {
        // How long we asked, said only when asking did not work: it is the difference between "the modem was
        // never there" and "the modem was there and said no", and the round count is the only measure of the
        // first one this branch has.
        ramcons::log(format_args!("reset asked {rounds} rounds\n"));
        if bus.stray != 0 {
            ramcons::reset_not_taken("window", bus.stray);
        } else {
            ramcons::reset_not_taken(out.stage(), out.value());
        }
        ramcons::finish();
    }
    cpu::halt();
}

/// The mailbox, for an exchange that is not a reset.
///
/// The USB clocks are RPCs too (`hsusb.c:633` → `acpuclock.c:268-272`), so the driver needs this type. Calling
/// it is gated on [`ready`] by the caller: `boot.S` maps the CSR section only after it has seen the handset's
/// DRAM base, and outside that guard the doorbell is unmapped and ringing it is a data abort.
pub fn mailbox() -> Mailbox {
    Mailbox::new()
}

/// The two mapped blocks, addressed by the physical numbers `lucina-pcomm` works in.
pub struct Mailbox {
    shared: Mmio,
    csr: Mmio,
    /// The first address asked for that falls outside both blocks. Zero means none: every address here is a
    /// register, and the handshake never reads register 0 of either block.
    stray: u32,
}

impl Mailbox {
    fn new() -> Self {
        Self {
            // `Mmio::at` is a compile-time assert that the mailbox page is inside the 64 MiB device window;
            // `ready()` is the run-time half, and it is what a caller has checked before this is built.
            shared: Mmio::at(MSM_SHARED_BASE as usize),
            csr: Mmio::at_va(MSM_IO_VBASE),
            stray: 0,
        }
    }

    fn window(&self, pa: u32) -> Option<(Mmio, usize)> {
        let pa = pa as usize;
        let shared = MSM_SHARED_BASE as usize..MSM_SHARED_BASE as usize + MSM_SHARED_PAGE as usize;
        let csr = MSM_CSR_BASE as usize..MSM_CSR_BASE as usize + CSR_SIZE;
        if shared.contains(&pa) {
            Some((self.shared, pa - MSM_SHARED_BASE as usize))
        } else if csr.contains(&pa) {
            Some((self.csr, pa - MSM_CSR_BASE as usize))
        } else {
            None
        }
    }
}

impl lucina_pcomm::Bus for Mailbox {
    fn read(&mut self, pa: u32) -> u32 {
        // An unmapped address reads as zero, which the handshake reports as a modem that is not there. Guessing
        // a value would be worse than the wait ending early, and `issue` logs which one it was.
        match self.window(pa) {
            Some((block, off)) => block.read(off),
            None => {
                self.stray = pa;
                0
            }
        }
    }

    fn write(&mut self, pa: u32, val: u32) {
        if let Some((block, off)) = self.window(pa) {
            // Order prior SMEM DRAM mailbox writes before ringing the CSR doorbell on a separate slave.
            super::cpu::dsb();
            block.write(off, val);
            super::cpu::dsb();
        } else {
            self.stray = pa;
        }
    }
}
