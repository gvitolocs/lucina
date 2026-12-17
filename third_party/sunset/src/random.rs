//! Where the server's randomness comes from.
//!
//! With the `vendor-urandom` feature -- which is how the starTIM1 image is built -- the draws come from
//! `/dev/urandom` and nothing else. The `getrandom` crate's Linux fallback does something else, and it is what
//! stops an SSH handshake dead on the handset: when `getrandom(2)` answers `ENOSYS` (added in Linux 3.17, and
//! the handset runs 2.6.38.6), `backends/use_file.rs:wait_until_rng_ready` opens `/dev/random` and `poll()`s it
//! with a timeout of -1 *before it will read `/dev/urandom`*. This kernel's `random_poll` reports `POLLIN` only
//! at `input_pool.entropy_count >= random_read_wakeup_thresh` (64 in this build), and nothing on the board
//! reaches 64 -- see `docs/research/startim1-vendor-random-kernel.md`, which has the disassembly of both
//! functions and the measurements. So `lucina-sshd` sent its identification, took the client's `KEXINIT`, drew
//! its cookie and never replied.
//!
//! `/dev/urandom` is what the platform itself uses: bionic has no `/dev/random` wait, and the system `ssh` on
//! this handset completes a key exchange without noticing. A read of it never blocks here -- 2.6.38's
//! `secondary_pool` has `pull == NULL`, so `xfer_secondary_pool` returns without waiting for anything.
//!
//! What the feature gives up is the promise the crate makes instead: *no output before the pool has been
//! credited*. That promise is why the wait exists. On this kernel it cannot be kept -- the pool is never
//! credited, so keeping it means never answering -- and `lucina-random-check seed` is run at boot to raise the
//! count anyway, for whatever else reads `/dev/random`. Off, the crate's behaviour stands, which is what a
//! kernel with `getrandom(2)` and a real seeding signal wants; the option exists so that this file can say
//! which bargain a given build made rather than hiding it in a fallback path.

use rand_core::{CryptoRng, UnwrapErr};
// The try-RNG trio, for this file's `Urandom` alone: without this gate the default-features build -- the one
// `cargo clippy` runs, and the merge gate fails on any warning -- reports them unused, but deleting them
// outright breaks the handset image, which selects `vendor-urandom` (`scripts/diana-startim1.sh`).
#[cfg(feature = "vendor-urandom")]
use rand_core::{Infallible, TryCryptoRng, TryRng};
#[allow(unused_imports)]
use {
    crate::error::{Error, Result, TrapBug},
    log::{debug, error, info, log, trace, warn},
};

#[cfg(not(feature = "vendor-urandom"))]
pub(crate) fn rng() -> impl CryptoRng {
    UnwrapErr(getrandom::SysRng)
}

#[cfg(not(feature = "vendor-urandom"))]
pub fn fill_random(buf: &mut [u8]) -> Result<(), Error> {
    getrandom::fill(buf).map_err(|_| Error::msg("RNG failed"))
}

/// The kernel's CSPRNG, through the file every other program on this handset reads.
#[cfg(feature = "vendor-urandom")]
struct Urandom;

/// Opened once and kept: the descriptor, not the file, is the expensive part, and `read_exact` on it cannot
/// short-change us. Nothing here needs a lock-free path -- a key exchange draws a few dozen bytes.
#[cfg(feature = "vendor-urandom")]
static POOL: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);

#[cfg(feature = "vendor-urandom")]
impl Urandom {
    fn bytes(dest: &mut [u8]) -> Result<(), std::io::Error> {
        use std::io::Read;
        let mut held = POOL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if held.is_none() {
            *held = Some(std::fs::File::open("/dev/urandom")?);
        }
        // `Some` on the line above, and nothing else takes it.
        match held.as_mut() {
            Some(file) => file.read_exact(dest),
            None => Err(std::io::Error::from(std::io::ErrorKind::Other)),
        }
    }
}

/// `Rng::fill_bytes` is the infallible face of `try_fill_bytes`, so the error type has to be `Infallible`, and
/// the only way out of a real failure is to stop. A server that cannot read `/dev/urandom` has no key to
/// exchange and says so in its log rather than handing out zeroes.
#[cfg(feature = "vendor-urandom")]
impl TryRng for Urandom {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        let mut b = [0u8; 4];
        Urandom::bytes(&mut b).expect("no /dev/urandom on this system");
        Ok(u32::from_le_bytes(b))
    }

    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        let mut b = [0u8; 8];
        Urandom::bytes(&mut b).expect("no /dev/urandom on this system");
        Ok(u64::from_le_bytes(b))
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), Infallible> {
        Urandom::bytes(dest).expect("no /dev/urandom on this system");
        Ok(())
    }
}

#[cfg(feature = "vendor-urandom")]
impl TryCryptoRng for Urandom {}

#[cfg(feature = "vendor-urandom")]
pub(crate) fn rng() -> impl CryptoRng {
    UnwrapErr(Urandom)
}

#[cfg(feature = "vendor-urandom")]
pub fn fill_random(buf: &mut [u8]) -> Result<(), Error> {
    Urandom::bytes(buf).map_err(|_| Error::msg("RNG failed"))
}
