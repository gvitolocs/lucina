//! One Wi-Fi station on Juno: [`lucina_ath10k::driver::Driver`] below, [`lucina_wifi_mac::Station`] above, and the order
//! between them that `net/mac80211` and `ath10k/mac.c` keep in Linux. `no_std` with `alloc`, no `unsafe`, no I/O beyond the
//! driver's [`Platform`], no clock of its own.
//!
//! The owner calls [`Wifi::poll`] in a loop, and between calls [`Wifi::scan`], [`Wifi::connect`], [`Wifi::disconnect`],
//! [`Wifi::tx_ethernet`] and [`Wifi::pop_rx`]. Outputs of the station run strictly in order, and two of them hold the rest
//! back until the driver has answered: a join (nothing may be sent before the vdev runs and the peer exists) and a key
//! (the port must not open before the key is in, `HTT_T2H_MSG_TYPE_SEC_IND`).
//!
//! The kernel keeps the join it was last asked for - on the derived key, never the passphrase, which is wiped once the
//! key is derived - and re-runs it on its own, bounded and logged, when a join never completed or when the link later
//! goes quiet: an associated station the firmware stops delivering to is the state mac80211's beacon monitor cannot see
//! (the rejoin watch in `poll`).
//!
//! A system sleep with no WoWLAN configured is mac80211's own path, in its order: [`Wifi::suspend_quiesce`] until
//! [`Wifi::quiet`], then [`Wifi::suspend_target`] until [`Wifi::suspended`], and on the way back
//! [`Wifi::resume_target`] after the copy engine lines are unmasked; the link rejoins from user space (patch 1352).
//!
//! `tests/session.rs` runs a whole session against the two crates' models. They are models: nothing here has met a modem,
//! a real access point or the WCN3990's firmware.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::{
    collections::VecDeque,
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::fmt::Write;

use lucina_ath10k::{
    driver::{
        Bandwidth, Cipher, Config, Decap, Disconnect, Driver, DriverError, Event, HtInfo,
        JoinParams, KeySpec, PeerAssoc, Platform, RxRate, ScanParams, VhtInfo,
    },
    htt, wmi_tlv as wmi,
};
use lucina_wifi_mac::{
    ChannelWidth, Credentials, GroupCipher, HwCaps, JoinInfo, Output, PeerHt, PeerInfo, PhyMode,
    RxFrame, RxMeta, ScanLeg, Security, Station, StationState, Stats,
    crypto::{hash::hmac_sha256, secret::SecretBytes},
    mlme::{use_11b, wmm_default},
    scan::SCAN_RESULT_EXPIRE_MS,
};

/// `IEEE80211_HT_MAX_AMPDU_FACTOR`.
const HT_MAX_AMPDU_FACTOR: u32 = 13;
/// Frame control's Protected bit.
const FC_PROTECTED: u16 = 0x4000;
/// What mac80211 gives EAPOL on a QoS peer: `skb->priority = 7`.
const EAPOL_TID: u8 = 7;
const BEST_EFFORT_TID: u8 = 0;
/// Frames from the network stack waiting for the driver. Beyond this [`Wifi::can_tx`] says no.
const TX_BACKLOG: usize = 32;
const RX_BACKLOG: usize = 256;

/// How many times the kernel re-joins a network on its own before it gives up and reports: the tool's five attempts.
const MAX_REJOINS: u32 = 5;
/// The wait before each re-join, in ms: the `lucina-wifi` tool's backoff, 2 s doubling to a 30 s cap.
const REJOIN_BACKOFF_MS: [u64; 5] = [2_000, 4_000, 8_000, 16_000, 30_000];
/// An associated station that receives no frame at all for this long has a firmware that stopped delivering: it
/// re-joins. Beacons normally arrive every ~100 ms, so this is not a quiet network, it is a dead one.
const REJOIN_SILENCE_MS: u64 = 90_000;

/// `chan_to_phymode` for what the station decided.
fn phymode(mode: PhyMode) -> u8 {
    match mode {
        PhyMode::B11 => wmi::phy_mode::MODE_11B,
        PhyMode::G11 => wmi::phy_mode::MODE_11G,
        PhyMode::A11 => wmi::phy_mode::MODE_11A,
        PhyMode::NgHt20 => wmi::phy_mode::MODE_11NG_HT20,
        PhyMode::NgHt40 => wmi::phy_mode::MODE_11NG_HT40,
        PhyMode::NaHt20 => wmi::phy_mode::MODE_11NA_HT20,
        PhyMode::NaHt40 => wmi::phy_mode::MODE_11NA_HT40,
        PhyMode::AcVht80 => wmi::phy_mode::MODE_11AC_VHT80,
    }
}

fn join_params(j: &JoinInfo) -> JoinParams {
    JoinParams {
        bssid: j.bssid,
        freq: u32::from(j.freq_mhz),
        center_freq1: u32::from(j.center_freq_mhz),
        phymode: phymode(j.phy_mode),
        max_power_dbm: j.max_power_dbm,
        beacon_interval: u32::from(j.beacon_interval_tu),
        dtim_period: u32::from(j.dtim_period),
        short_slot: j.short_slot,
        short_preamble: j.short_preamble,
    }
}

/// The inverse of `ath10k_parse_mpdudensity`, which the driver applies again.
fn density_code(usec: u8) -> u8 {
    match usec {
        0 => 0,
        1 => 3,
        2 => 4,
        4 => 5,
        8 => 6,
        _ => 7,
    }
}

/// The HT values as the driver takes them: the intersection the station computed, in the form of the IE.
fn ht_info(ht: &PeerHt) -> HtInfo {
    // max_mpdu is (1 << (13 + factor)) - 1.
    let bits = 32 - ht.max_mpdu.leading_zeros();
    let mut rx_mask = [0u8; 10];
    for mcs in &ht.mcs {
        if let Some(byte) = rx_mask.get_mut(usize::from(*mcs / 8)) {
            *byte |= 1 << (*mcs % 8);
        }
    }
    HtInfo {
        cap: ht.cap_info,
        ampdu_factor: bits.saturating_sub(HT_MAX_AMPDU_FACTOR).min(3) as u8,
        ampdu_density: density_code(ht.mpdu_density),
        rx_mask,
    }
}

/// `ath10k_conf_tx`, from what `ieee80211_sta_wmm_params` takes out of the AP's parameters: the contention window from its exponent, the
/// TXOP from units of 32 us.
fn wmm_ac(ac: lucina_wifi_mac::ie::AcParams) -> wmi::WmmAc {
    wmi::WmmAc {
        cwmin: (1u32 << ac.ecw_min.min(15)) - 1,
        cwmax: (1u32 << ac.ecw_max.min(15)) - 1,
        aifs: u32::from(ac.aifsn),
        txop: u32::from(ac.txop_limit) * 32,
    }
}

fn peer_assoc(p: &PeerInfo, freq: u32) -> PeerAssoc {
    PeerAssoc {
        bssid: p.addr,
        aid: p.aid,
        capability: p.capability,
        rates: p.legacy_rates.clone(),
        ht: p.ht.as_ref().map(ht_info),
        vht: p.vht.map(|v| VhtInfo {
            cap: v.cap,
            rx_mcs_map: v.rx_mcs_map,
            rx_highest: v.rx_highest,
            tx_mcs_map: v.tx_mcs_map,
            tx_highest: v.tx_highest,
        }),
        bandwidth: if p.vht.is_some() {
            Bandwidth::Bw80
        } else if p.ht.as_ref().is_some_and(|h| h.bw40) {
            Bandwidth::Bw40
        } else {
            Bandwidth::Bw20
        },
        wme: p.qos,
        rsn: p.need_ptk_4way,
        wpa: false,
        freq,
    }
}

/// `tid` as `ath10k_htt_tx_get_tid` gets it: a non-QoS peer has one queue, a QoS peer best effort, EAPOL highest.
fn tx_tid(qos: bool, eapol: bool) -> u8 {
    if !qos {
        htt::ext_tid::NON_QOS_MCAST_BCAST
    } else if eapol {
        EAPOL_TID
    } else {
        BEST_EFFORT_TID
    }
}

/// `ATH10K_SKB_F_NO_HWCRYPT`: EAPOL the station did not mark protected.
fn no_encrypt(frame: &[u8], eapol: bool) -> bool {
    let fc = frame
        .get(..2)
        .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
    eapol && fc & FC_PROTECTED == 0
}

fn credentials(secret: &[u8]) -> Result<Credentials, String> {
    if secret.is_empty() {
        return Ok(Credentials::open());
    }
    if secret.len() == 64 && secret.iter().all(u8::is_ascii_hexdigit) {
        return Credentials::psk_hex(secret)
            .map_err(|_| "the PSK is not 64 hex digits".to_string());
    }
    Credentials::passphrase(secret)
        .map_err(|_| "a passphrase is 8 to 63 printable characters".to_string())
}

fn security_name(s: Security) -> &'static str {
    match s {
        Security::Open => "open",
        Security::Wpa2Psk => "wpa2-psk",
        Security::Wpa2PskSha256 => "wpa2-psk-sha256",
        Security::Wpa3Only => "wpa3",
        Security::Other => "other",
    }
}

fn hex(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 2);
    for b in data {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok())
        .collect()
}

/// What a `connect` line of `/dev/lucina-wifi` carries after the word itself. Not `Debug`: it holds the passphrase.
pub struct ConnectArgs {
    pub ssid: Vec<u8>,
    pub secret: Vec<u8>,
    /// The channel the network was last on, in MHz.
    pub freq_mhz: Option<u16>,
}

/// `<SSID in hex> <passphrase or PSK in hex> [frequency in MHz]`. The frequency is optional, so the two-field form of older
/// tools stays valid; one that is not a number is not a command.
pub fn parse_connect<'a>(mut words: impl Iterator<Item = &'a str>) -> Option<ConnectArgs> {
    let ssid = unhex(words.next()?)?;
    let secret = unhex(words.next()?)?;
    let freq_mhz = match words.next() {
        None => None,
        Some(word) => Some(word.parse::<u16>().ok().filter(|f| *f != 0)?),
    };
    Some(ConnectArgs {
        ssid,
        secret,
        freq_mhz,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Wait {
    None,
    /// [`Driver::join`] until `VdevStarted` or `JoinFailed`.
    Join,
    /// [`Driver::install_key`] until `KeyInstalled` or `KeyFailed`.
    Key,
}

/// A connection asked for and waiting for its scan. Not `Debug`: it holds the credentials.
struct Pending {
    ssid: Vec<u8>,
    creds: Credentials,
    entropy: [u8; 32],
}

/// The join the kernel keeps to re-run on its own, bounded: what a saved network's join is made of, after the
/// passphrase was wiped. Not `Debug`: it holds the derived key.
struct Intent {
    ssid: Vec<u8>,
    /// The derived PMK, or `None` for an open network. [`Credentials::psk`] runs it back.
    pmk: Option<SecretBytes<32>>,
    /// The entropy of the first attempt; each re-join mixes it with the clock, so no SNonce repeats.
    entropy: [u8; 32],
    /// The channel the owner gave, for one directed scan instead of a sweep.
    freq_mhz: Option<u16>,
    /// Re-joins scheduled of [`MAX_REJOINS`], fresh for each episode: the port opening resets it.
    tries: u32,
    /// When the next re-join goes out, if one is scheduled.
    next: Option<u64>,
    /// The bounded give-up is logged once per kept network.
    gave_up: bool,
}

pub struct Wifi<P: Platform> {
    driver: Driver<P>,
    station: Option<Station>,
    mac: [u8; 6],
    now: u64,
    outbox: VecDeque<Output>,
    wait: Wait,
    legs: VecDeque<ScanLeg>,
    ssids: Vec<Vec<u8>>,
    scanning: bool,
    /// The running scan is the one-channel leg of a join: if it hears nothing, a full sweep follows.
    directed: bool,
    pending: Option<Pending>,
    /// The join to re-run on its own when it never completed, or the link goes quiet: cleared by [`Wifi::disconnect`]
    /// and replaced by every [`Wifi::connect`].
    intent: Option<Intent>,
    ssid: Vec<u8>,
    join_freq: u32,
    qos: bool,
    /// While associated: `use_11b` of that association, for mac80211's defaults at disassociation (the channel
    /// context is still assigned when `ieee80211_set_disassoc` sets them).
    assoc_11b: Option<bool>,
    link_up: bool,
    failed: Option<String>,
    fatal: bool,
    /// The last frame received (management or data) and the last frame handed to the driver, for the alive line and
    /// the silence watch. `0`: never.
    last_rx_ms: u64,
    last_tx_ms: u64,
    /// Frames and bytes through the network stack, rx and tx.
    counters: [u64; 4],
    /// `lucina.wifi.vht=off`: join as HT.
    no_vht: bool,
    no_wmm: bool,
    /// Data frames per rate the air used towards this station, for telling a slow radio from a slow host.
    rx_rates: Vec<(RxRate, u64)>,
    rx: VecDeque<Vec<u8>>,
    log: VecDeque<String>,
}

impl<P: Platform> Wifi<P> {
    pub fn new(plat: P, cfg: Config) -> Result<Self, DriverError> {
        Ok(Self {
            no_vht: !cfg.vht,
            no_wmm: !cfg.wmm,
            driver: Driver::new(plat, cfg)?,
            station: None,
            mac: [0; 6],
            now: 0,
            outbox: VecDeque::new(),
            wait: Wait::None,
            legs: VecDeque::new(),
            ssids: Vec::new(),
            scanning: false,
            directed: false,
            pending: None,
            intent: None,
            ssid: Vec::new(),
            join_freq: 0,
            qos: false,
            assoc_11b: None,
            link_up: false,
            failed: None,
            fatal: false,
            last_rx_ms: 0,
            last_tx_ms: 0,
            counters: [0; 4],
            rx_rates: Vec::new(),
            rx: VecDeque::new(),
            log: VecDeque::new(),
        })
    }

    /// `ath10k_core_start` and the rest of the bring-up, which goes on through [`Wifi::poll`].
    pub fn start(&mut self) -> Result<(), DriverError> {
        self.driver.start()
    }

    /// The stack may send, and frames are coming.
    pub fn link_up(&self) -> bool {
        self.link_up
    }

    pub fn is_ready(&self) -> bool {
        self.station.is_some()
    }

    /// The address the firmware gave, once [`Wifi::is_ready`].
    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    pub fn can_tx(&self) -> bool {
        self.link_up && self.outbox.len() < TX_BACKLOG && self.driver.can_tx()
    }

    pub fn pop_rx(&mut self) -> Option<Vec<u8>> {
        let frame = self.rx.pop_front()?;
        self.counters[0] += 1;
        self.counters[1] += frame.len() as u64;
        Some(frame)
    }

    /// MSDUs the firmware has not finished with: more work comes without any new frame.
    pub fn tx_pending(&self) -> usize {
        self.driver.tx_pending()
    }

    /// The next line for the kernel log. No line holds a key or a passphrase.
    pub fn pop_log(&mut self) -> Option<String> {
        self.log.pop_front()
    }

    /// One Ethernet frame from the network stack. False if it was not taken.
    pub fn tx_ethernet(&mut self, frame: &[u8]) -> bool {
        // The stack that ignores `can_tx` is held back here: nothing grows without limit, and nothing goes out ahead
        // of the port opening, which the station already knows of while the keys are still on their way.
        if !self.can_tx() {
            return false;
        }
        let Some(station) = self.station.as_mut() else {
            return false;
        };
        if station.tx_ethernet(frame).is_err() {
            return false;
        }
        self.counters[2] += 1;
        self.counters[3] += frame.len() as u64;
        self.pull_outputs();
        true
    }

    /// Scans every channel the regulatory rules allow. The results land in [`Wifi::status`].
    pub fn scan(&mut self) {
        if self.scanning || self.fatal {
            return;
        }
        self.failed = None;
        self.begin_scan(None);
    }

    /// Joins `ssid`, the best BSS of it. `secret` is a passphrase or 64 hex digits, empty for an open network. `entropy` is
    /// 32 random bytes. `freq_mhz` is the channel it was last on, if known.
    ///
    /// The order is wpa_supplicant's over cfg80211: a BSS heard within `IEEE80211_SCAN_RESULT_EXPIRE` (`net/wireless/scan.c`)
    /// is joined at once; else, with a channel, one directed scan of that channel; else (or if that hears nothing) a sweep of
    /// every channel with the SSID in the probes.
    ///
    /// The join is kept on its derived key - the passphrase is wiped once the station has the key, as before - so that
    /// [`Wifi::poll`] re-runs it on its own when it never completed, and the link when it later goes quiet. The next
    /// [`Wifi::connect`] replaces what is kept; [`Wifi::disconnect`] ends the keeping.
    pub fn connect(
        &mut self,
        ssid: &[u8],
        secret: &[u8],
        entropy: [u8; 32],
        freq_mhz: Option<u16>,
    ) {
        if self.fatal {
            return;
        }
        self.failed = None;
        let creds = match credentials(secret) {
            Ok(creds) => creds,
            Err(why) => {
                self.failed = Some(why);
                return;
            }
        };
        self.intent = Some(Intent {
            ssid: ssid.to_vec(),
            pmk: creds.pmk(ssid),
            entropy,
            freq_mhz,
            tries: 0,
            next: None,
            gave_up: false,
        });
        self.last_rx_ms = 0;
        self.last_tx_ms = 0;
        self.start_join(ssid, creds, entropy, freq_mhz);
    }

    /// Hands one join to the scan/join machinery, in the order above. The first attempt and every re-join run on it.
    fn start_join(
        &mut self,
        ssid: &[u8],
        creds: Credentials,
        entropy: [u8; 32],
        freq_mhz: Option<u16>,
    ) {
        self.failed = None;
        self.pending = Some(Pending {
            ssid: ssid.to_vec(),
            creds,
            entropy,
        });
        if self.scanning {
            // A sweep is on its way and the network is already known: the sweep is no reason to wait. `ath10k_scan_abort`
            // ends it, and its `ScanDone` finds no leg left and hands the join to the station.
            if self.heard_recently(ssid) {
                self.legs.clear();
                self.directed = false;
                let _ = self.driver.stop_scan();
            }
            return;
        }
        if self.heard_recently(ssid) {
            self.join_pending();
        } else if !freq_mhz.is_some_and(|freq| self.begin_directed(ssid, freq)) {
            self.begin_scan(Some(ssid.to_vec()));
        }
    }

    pub fn disconnect(&mut self) {
        self.pending = None;
        // What the owner left is not kept: nothing re-joins it on its own afterwards (and a system sleep ends the
        // keeping the same way, the link rejoins from user space as patch 1352 has it).
        self.intent = None;
        // The flag says what the running scan is for, and its join is gone with the pending one. Left set, the scan's end
        // would take a later join's sweep for the one leg of this one and sweep the bands again for nothing.
        self.directed = false;
        if let Some(station) = self.station.as_mut() {
            station.disconnect();
        }
        self.pull_outputs();
    }

    /// The first half of a system sleep with no WoWLAN configured, what mac80211's `__ieee80211_suspend` does before it
    /// stops the device: the scan is cancelled (`pm.c:34` `ieee80211_scan_cancel`, and the driver's `ath10k_scan_finish`
    /// in `ath10k_halt`, `mac.c:4790`) and the interface goes (`pm.c:156` `ieee80211_mgd_quiesce`, `pm.c:164`
    /// `drv_remove_interface`, which for ath10k is `ath10k_stop`'s `ath10k_drain_tx` (`mac.c:5371`) and
    /// `ath10k_peer_cleanup_all` (`mac.c:4791`)). It is [`Wifi::disconnect`] for the link, plus the scan's remaining legs.
    /// What is already on its way out - the deauth, the peer delete - goes through [`Wifi::poll`] in the order the driver
    /// queued it, so it cannot fall behind the suspend command [`Wifi::suspend_target`] adds afterwards.
    pub fn suspend_quiesce(&mut self) {
        self.legs.clear();
        if self.scanning
            && let Err(err) = self.driver.stop_scan()
        {
            self.log.push_back(format!("scan stop for sleep: {err:?}"));
        }
        self.disconnect();
    }

    /// Whether [`Wifi::suspend_quiesce`] has worked out, as far as this crate can see: no scan the firmware still runs,
    /// no link, nothing of ours left to send or waiting for an answer. mac80211's `synchronize_net` and
    /// `flush_workqueue` (`pm.c:61,69`) over the queues it stopped (`pm.c:57`) are what this stands in for; the driver's
    /// own tx completions are counted too, since a suspended target does not complete what it never got.
    pub fn quiet(&self) -> bool {
        !self.scanning
            && !self.link_up
            && self.wait == Wait::None
            && self.outbox.is_empty()
            && self.driver.tx_pending() == 0
    }

    /// The second half of the sleep, `ath10k_core_stop`'s try to suspend the target (`core.c:3291-3294`): the WMI
    /// pdev-suspend and the wait for the target's message. The wait runs in [`Wifi::poll`], which the caller keeps
    /// calling until [`Wifi::suspended`] says the block sleeps; it ends on its own if the target never answers, as
    /// Linux lets it (`core.c:3294`).
    pub fn suspend_target(&mut self) -> Result<(), DriverError> {
        self.driver.suspend_target()
    }

    /// Whether the target sleeps: [`Wifi::poll`] touches nothing of it now, and [`Wifi::resume_target`] is the way back.
    pub fn suspended(&self) -> bool {
        self.driver.suspended()
    }

    /// The reverse of [`Wifi::suspend_target`], the WMI pdev-resume (`wmi-ops.h:566-579`); see
    /// [`Driver::resume_target`] for why Linux has no caller for it. The caller unmasks the copy engine lines first, as
    /// `ath10k_snoc_hif_start` does (`snoc.c:940`). The link does not come back here: with no WoWLAN mac80211 lets the
    /// supplicant rejoin, so the caller tells user space the link is down and [`Wifi::connect`] runs again.
    pub fn resume_target(&mut self) -> Result<(), DriverError> {
        self.driver.resume_target()
    }

    fn begin_scan(&mut self, ssid: Option<Vec<u8>>) {
        let now = self.now;
        let Some(station) = self.station.as_mut() else {
            self.failed = Some("the firmware is not ready".to_string());
            self.pending = None;
            return;
        };
        let req = station.start_scan(ssid.as_deref(), now);
        self.ssids = req.ssids;
        self.legs = req.legs.into();
        self.scanning = true;
        self.next_leg();
    }

    /// Each leg is one `ath10k_start_scan`: mac80211 scans a band at a time.
    fn next_leg(&mut self) {
        let Some(leg) = self.legs.pop_front() else {
            self.scan_finished();
            return;
        };
        let params = ScanParams {
            ssids: self.ssids.clone(),
            channels: leg.channels.iter().map(|c| c.freq_mhz).collect(),
            ie: leg.ies,
        };
        if let Err(err) = self.driver.start_scan(&params) {
            self.log.push_back(format!("scan: {err:?}"));
            self.next_leg();
        }
    }

    fn scan_finished(&mut self) {
        self.scanning = false;
        let directed = core::mem::take(&mut self.directed);
        let Some(station) = self.station.as_mut() else {
            return;
        };
        station.scan_done();
        // The one channel heard nothing: the network moved, or the remembered channel is wrong. A full sweep knows.
        if directed
            && let Some(ssid) = self.pending.as_ref().map(|p| p.ssid.clone())
            && !self.heard_recently(&ssid)
        {
            self.begin_scan(Some(ssid));
            return;
        }
        self.join_pending();
    }

    /// Hands the waiting join to the station, which picks the best BSS in its table.
    fn join_pending(&mut self) {
        let now = self.now;
        let Some(station) = self.station.as_mut() else {
            return;
        };
        if let Some(p) = self.pending.take() {
            self.ssid = p.ssid.clone();
            let err = station.connect(&p.ssid, p.creds, p.entropy, now).err();
            if let Some(err) = err {
                let why = format!("connect: {err:?}");
                // An attempt that could not even start is a failed join: the kernel re-runs it, bounded. A scheduled
                // re-join keeps `failed` clear (whoever waits for `connected` must not read a retry as terminal);
                // a give-up, or no kept join at all, keeps the cause.
                if !self.schedule_rejoin(why.clone()) && self.failed.is_none() {
                    self.failed = Some(why);
                }
            }
            self.pull_outputs();
        }
    }

    /// Whether the table holds a BSS of `ssid` younger than `IEEE80211_SCAN_RESULT_EXPIRE`: `cfg80211_get_bss` ignores older.
    fn heard_recently(&self, ssid: &[u8]) -> bool {
        self.station.as_ref().is_some_and(|s| {
            s.scan_results().iter().any(|b| {
                b.ssid == ssid
                    && b.is_ess()
                    && self.now.saturating_sub(b.last_seen_ms) < SCAN_RESULT_EXPIRE_MS
            })
        })
    }

    /// A scan of one channel with `ssid` in the probes (an `NL80211_CMD_TRIGGER_SCAN` with one frequency and one SSID). False,
    /// with nothing started, if the station is not up or the regulatory rules give no such channel.
    fn begin_directed(&mut self, ssid: &[u8], freq: u16) -> bool {
        let now = self.now;
        let Some(station) = self.station.as_mut() else {
            return false;
        };
        let mut req = station.start_scan(Some(ssid), now);
        for leg in &mut req.legs {
            leg.channels.retain(|c| c.freq_mhz == freq);
        }
        req.legs.retain(|leg| !leg.channels.is_empty());
        if req.legs.is_empty() {
            station.scan_done();
            return false;
        }
        self.ssids = req.ssids;
        self.legs = req.legs.into();
        self.scanning = true;
        self.directed = true;
        self.next_leg();
        true
    }

    /// One pass: the driver's events, the station's clock, the outputs. Call often: the driver polls here.
    /// When [`Wifi::poll`] must run again by itself: the driver's timers, and the station's while no join is on its way (its
    /// clock stops then, as in `poll`). `None`: nothing until the device or a command moves it.
    pub fn next_deadline(&self) -> Option<u64> {
        let joining =
            self.wait == Wait::Join || matches!(self.outbox.front(), Some(Output::JoinBss(_)));
        let station = if joining {
            None
        } else {
            self.station.as_ref().and_then(|s| s.next_deadline())
        };
        let mut deadline = match (self.driver.next_deadline(), station) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, None) => a,
            (None, b) => b,
        };
        // The kept join's scheduled re-join, and the silence window of an associated link the firmware has stopped
        // delivering to: both wake the kernel to act on its own, bounded and logged.
        if let Some(next) = self.intent.as_ref().and_then(|i| i.next) {
            deadline = Some(deadline.map_or(next, |d| d.min(next)));
        }
        let quiet = self.link_up
            && self
                .station
                .as_ref()
                .is_some_and(|s| s.state() == StationState::Connected)
            && self.last_rx_ms != 0;
        if quiet {
            let due = self.last_rx_ms + REJOIN_SILENCE_MS;
            deadline = Some(deadline.map_or(due, |d| d.min(due)));
        }
        deadline
    }

    /// Whether the last [`Wifi::poll`] left work the next one does at once (see `Driver::has_work`).
    pub fn has_work(&self) -> bool {
        self.driver.has_work()
    }

    /// The copy engines whose interrupt came (bit per engine): acknowledged before their lines are unmasked.
    pub fn ack_interrupts(&mut self, mask: u32) {
        self.driver.ack_interrupts(mask);
    }

    pub fn poll(&mut self, now_ms: u64) {
        self.now = now_ms;
        for event in self.driver.poll(now_ms) {
            self.on_event(event);
        }
        // The station's clock stops while a join is on its way: see `Station::on_joined`.
        let joining =
            self.wait == Wait::Join || matches!(self.outbox.front(), Some(Output::JoinBss(_)));
        if !joining && let Some(station) = self.station.as_mut() {
            station.tick(now_ms);
        }
        self.pull_outputs();
        self.rejoin_watch(now_ms);
    }

    /// The kernel's own recoveries, both bounded and logged: a scheduled re-join of the kept network goes out when the
    /// link is free of everything else, and an associated station the firmware has stopped delivering to re-joins -
    /// the state mac80211's beacon monitor cannot see when the hardware reports nothing (`HwCaps::connection_monitor`).
    fn rejoin_watch(&mut self, now_ms: u64) {
        if self.fatal || self.intent.is_none() {
            return;
        }
        if let Some(due) = self.intent.as_ref().and_then(|i| i.next) {
            let free = self.wait == Wait::None && !self.scanning && self.outbox.is_empty();
            if now_ms >= due && free {
                self.fire_rejoin();
            }
            return;
        }
        let quiet = self.link_up
            && self
                .station
                .as_ref()
                .is_some_and(|s| s.state() == StationState::Connected)
            && self.last_rx_ms != 0
            && now_ms.saturating_sub(self.last_rx_ms) >= REJOIN_SILENCE_MS;
        if !quiet {
            return;
        }
        if self.intent.as_ref().is_some_and(|i| i.tries >= MAX_REJOINS) {
            self.rejoin_gave_up(format!(
                "nothing received for {} s after {MAX_REJOINS} re-joins",
                REJOIN_SILENCE_MS / 1000
            ));
            return;
        }
        self.log.push_back(format!(
            "associated but nothing received for {} s: re-joining",
            REJOIN_SILENCE_MS / 1000
        ));
        // Re-anchor: the attempt gets its own silence window, so one that fails at once does not spin.
        self.last_rx_ms = now_ms;
        self.fire_rejoin();
    }

    /// Schedules a re-join of the kept network after a link ended or an attempt failed. Returns whether the kernel
    /// will try again. A scheduled re-join keeps `failed` clear: whoever waits for `connected` must not read a
    /// failure the kernel is already working on as terminal. Bounded: after [`MAX_REJOINS`] re-joins it gives up,
    /// once, and says so.
    fn schedule_rejoin(&mut self, why: String) -> bool {
        if self.fatal || self.intent.is_none() {
            return false;
        }
        if self.intent.as_ref().is_some_and(|i| i.next.is_some()) {
            return true;
        }
        if self.intent.as_ref().is_some_and(|i| i.tries >= MAX_REJOINS) {
            self.rejoin_gave_up(format!("{why} after {MAX_REJOINS} re-joins"));
            return false;
        }
        let (tries, secs) = {
            let intent = self.intent.as_mut().expect("checked above");
            intent.tries += 1;
            let backoff = REJOIN_BACKOFF_MS[(intent.tries - 1) as usize];
            intent.next = Some(self.now + backoff);
            (intent.tries, backoff / 1000)
        };
        self.failed = None;
        self.log.push_back(format!(
            "re-joining in {secs} s after {why} (attempt {tries} of {MAX_REJOINS})"
        ));
        true
    }

    /// Runs the kept join again: entropy mixed with the clock and the attempt count, so no SNonce repeats across the
    /// attempts, the derived key, and the channel the last join ended on when the owner did not give one.
    fn fire_rejoin(&mut self) {
        let (ssid, creds, entropy, freq) = {
            let Some(intent) = self.intent.as_mut() else {
                return;
            };
            intent.next = None;
            let mut data = [0u8; 12];
            data[..8].copy_from_slice(&self.now.to_le_bytes());
            data[8..12].copy_from_slice(&intent.tries.to_le_bytes());
            let entropy = hmac_sha256(&intent.entropy, &data);
            let creds = match &intent.pmk {
                Some(pmk) => Credentials::psk(*pmk.expose()),
                None => Credentials::open(),
            };
            let freq = intent
                .freq_mhz
                .or((self.join_freq != 0).then_some(self.join_freq as u16));
            (intent.ssid.clone(), creds, entropy, freq)
        };
        self.start_join(&ssid, creds, entropy, freq);
    }

    /// The bounded give-up, logged once per kept network: what the owner reads when the kernel has tried everything
    /// it keeps and the link is still not up. The cause reported is the one that ended the last attempt, with the
    /// bounded retry count.
    fn rejoin_gave_up(&mut self, why: String) {
        let Some(intent) = self.intent.as_mut() else {
            return;
        };
        if intent.gave_up {
            return;
        }
        intent.gave_up = true;
        self.log.push_back(format!("{why}: giving up"));
        self.failed = Some(why);
    }

    fn on_event(&mut self, event: Event) {
        let now = self.now;
        match event {
            Event::Ready { mac, caps } => {
                self.mac = mac;
                let chains = caps.num_rf_chains.clamp(1, 8) as u8;
                let mask = ((1u16 << chains) - 1) as u8;
                self.log.push_back(format!(
                    "firmware ready: address {}, {} chains, HT caps {:#x}, regulatory {:#x}",
                    hex(&mac),
                    chains,
                    caps.ht_cap_info,
                    caps.regdomain
                ));
                let mut hw =
                    HwCaps::from_wmi(caps.ht_cap_info, caps.vht_cap_info, chains, mask, mask);
                if self.no_vht {
                    hw.vht = None;
                }
                self.station = Some(Station::new(hw, mac));
                // ieee80211_do_open after drv_add_interface: ieee80211_set_wmm_default without QoS and with no
                // channel context (aifs 2, cw 15..1023, txop 0 for every AC)
                if !self.no_wmm
                    && let Err(err) = self.driver.set_wmm(&wmm_default(false, false).map(wmm_ac))
                {
                    self.log.push_back(format!("wmm: {err:?}"));
                }
            }
            Event::MgmtRx { frame, rssi, freq } => {
                self.last_rx_ms = now;
                if let Some(s) = self.station.as_mut() {
                    s.on_mgmt_rx(&frame, rssi.clamp(-128, 127) as i8, freq as u16, now);
                }
            }
            Event::ScanDone { aborted } => {
                if aborted {
                    self.log.push_back("scan aborted".to_string());
                }
                if self.scanning {
                    self.next_leg();
                }
            }
            Event::VdevStarted => {
                if self.wait == Wait::Join {
                    self.wait = Wait::None;
                    if let Some(s) = self.station.as_mut() {
                        s.on_joined(now);
                    }
                }
            }
            Event::JoinFailed => {
                self.log
                    .push_back("the vdev did not start or its peer did not appear".to_string());
                self.wait = Wait::None;
                self.fail_link("the join failed");
            }
            Event::PeerAssocDone => {}
            Event::KeyInstalled { .. } => {
                if self.wait == Wait::Key {
                    self.wait = Wait::None;
                }
            }
            Event::KeyFailed { pairwise } => {
                self.wait = Wait::None;
                self.fail_link(if pairwise {
                    "the pairwise key did not go in"
                } else {
                    "the group key did not go in"
                });
            }
            Event::MgmtTxDone { ok } => {
                if let Some(s) = self.station.as_mut() {
                    s.on_mgmt_tx_status(ok, now);
                }
            }
            Event::TxFree { .. } => {}
            Event::DataRx(frame) => {
                self.last_rx_ms = now;
                self.note_rx_rate(frame.rate);
                let meta = RxMeta {
                    decrypted: frame.decrypted,
                };
                let form = match frame.decap {
                    Decap::NativeWifi => Some(RxFrame::NativeWifi(&frame.frame)),
                    Decap::Raw => Some(RxFrame::Raw80211 {
                        frame: &frame.frame,
                        crypto_header: 0,
                    }),
                    Decap::Ethernet2 | Decap::Snap8023 => None,
                };
                if let (Some(s), Some(form)) = (self.station.as_mut(), form) {
                    s.on_data_rx(form, meta);
                }
            }
            Event::BeaconLoss => {
                if let Some(s) = self.station.as_mut() {
                    s.on_beacon_loss(now);
                }
            }
            Event::Disconnected(Disconnect::Kickout) => {
                // Linux does not drop the link on this: `ath10k_wmi_event_peer_sta_kickout` is
                // `ieee80211_report_low_ack`, a CQM event wpa_supplicant ignores on a station. Frames went unacked, so
                // ask the AP: the probes end the link if it is really gone.
                self.log
                    .push_back("the firmware kicked the AP out: probing it".to_string());
                if let Some(s) = self.station.as_mut() {
                    s.on_beacon_loss(now);
                }
            }
            Event::Disconnected(Disconnect::Left) => {}
            Event::FwError(fault) => {
                self.fatal = true;
                self.link_up = false;
                self.failed = Some(format!("firmware: {fault:?}"));
                self.log.push_back(format!("firmware fault: {fault:?}"));
                // Nothing the firmware owed an answer to will get one.
                self.wait = Wait::None;
                self.outbox.clear();
                self.scanning = false;
                self.directed = false;
                self.legs.clear();
                self.pending = None;
                if let Some(s) = self.station.as_mut() {
                    s.scan_done();
                    s.on_connection_lost();
                }
            }
        }
    }

    /// The driver cannot carry the link any further. What was waiting behind the failed step is for a link that will
    /// not be: an authentication after a join that did not happen, or the rest of the keys and the port opening after a
    /// key that did not go in. A leave already on its way stays, and with it the reason it gave: the first cause is the
    /// one reported, not what followed from it.
    fn fail_link(&mut self, why: &str) {
        let leaving = self.outbox.iter().any(|o| matches!(o, Output::LeaveBss));
        // A link the kernel is already re-joining is not failed: a step of the attempt the deauthentication or beacon
        // loss ended can still time out late (a key that never went in), and that is not a new terminal cause.
        let retrying = self.intent.as_ref().is_some_and(|i| i.next.is_some());
        if !leaving && !retrying && self.failed.is_none() {
            self.failed = Some(why.to_string());
        }
        self.outbox
            .retain(|o| matches!(o, Output::LeaveBss | Output::Disconnected { .. }));
        if let Some(s) = self.station.as_mut() {
            s.on_connection_lost();
        }
    }

    fn pull_outputs(&mut self) {
        if let Some(station) = self.station.as_mut() {
            while let Some(output) = station.poll_output() {
                match output {
                    // Receive does not wait for transmit: nothing ahead of it in the queue is what it depends on, and
                    // the station only lets frames through once the port is open.
                    Output::RxEthernet(frame) => {
                        if self.rx.len() < RX_BACKLOG {
                            self.rx.push_back(frame);
                        }
                    }
                    // What has not gone out yet is for a link that is ending, and a full ring must not hold that up:
                    // mac80211 flushes or drops on `ieee80211_set_disassoc`.
                    Output::LeaveBss => {
                        self.outbox.retain(|o| !matches!(o, Output::TxData { .. }));
                        self.outbox.push_back(Output::LeaveBss);
                    }
                    other => self.outbox.push_back(other),
                }
            }
        }
        while self.wait == Wait::None
            && let Some(output) = self.outbox.pop_front()
        {
            if let Some(again) = self.act(output) {
                self.outbox.push_front(again);
                break;
            }
        }
    }

    /// Does one output. Gives it back if the driver is busy now.
    fn act(&mut self, output: Output) -> Option<Output> {
        match output {
            // A full queue drops the frame (`ath10k_mac_tx_wmi_mgmt`: "wmi mgmt tx queue is full"), and the station's
            // timers do what they do about a frame that got no answer. Holding it would stop everything behind it for
            // as long as the firmware owes completions.
            Output::TxMgmt(frame) => match self.driver.tx_mgmt(&frame) {
                Ok(()) => self.last_tx_ms = self.now,
                Err(err) => self.log.push_back(format!("management frame: {err:?}")),
            },
            Output::TxData { frame, eapol } => {
                let sent =
                    self.driver
                        .tx_data(&frame, tx_tid(self.qos, eapol), no_encrypt(&frame, eapol));
                match sent {
                    Err(DriverError::Busy) => return Some(Output::TxData { frame, eapol }),
                    Err(err) => self.log.push_back(format!("data frame: {err:?}")),
                    Ok(_) => self.last_tx_ms = self.now,
                }
            }
            Output::JoinBss(info) => {
                self.join_freq = u32::from(info.freq_mhz);
                let width = match info.width {
                    ChannelWidth::NoHt20 => "20 MHz, no HT",
                    ChannelWidth::Ht20 => "HT20",
                    ChannelWidth::Ht40 => "HT40",
                    ChannelWidth::Vht80 => "VHT80",
                };
                self.log.push_back(format!(
                    "joining {} on {} MHz, {}",
                    hex(&info.bssid),
                    info.freq_mhz,
                    width
                ));
                match self.driver.join(&join_params(&info)) {
                    Err(DriverError::Busy) => return Some(Output::JoinBss(info)),
                    Err(err) => self.fail_link(&format!("join: {err:?}")),
                    Ok(()) => self.wait = Wait::Join,
                }
            }
            Output::PeerAssoc(info) => {
                self.qos = info.qos;
                self.log.push_back(format!(
                    "associated: AID {}, {} rates, HT {}, QoS {}",
                    info.aid,
                    info.legacy_rates.len(),
                    info.ht.is_some(),
                    info.qos
                ));
                // ieee80211_assoc_success: the AP's checked WMM parameters, or, when it sent none or an invalid set,
                // ieee80211_set_wmm_default with QoS on ("we might have HT/VHT")
                let b11 = use_11b(self.join_freq < 3000, &info.legacy_rates);
                if !self.no_wmm {
                    let acs = info
                        .wmm_params
                        .unwrap_or_else(|| wmm_default(true, b11))
                        .map(wmm_ac);
                    match self.driver.set_wmm(&acs) {
                        Err(DriverError::Busy) => return Some(Output::PeerAssoc(info)),
                        Err(err) => self.fail_link(&format!("wmm: {err:?}")),
                        Ok(()) => {}
                    }
                }
                self.assoc_11b = Some(b11);
                match self.driver.peer_assoc(&peer_assoc(&info, self.join_freq)) {
                    Err(DriverError::Busy) => return Some(Output::PeerAssoc(info)),
                    Err(err) => self.fail_link(&format!("peer assoc: {err:?}")),
                    Ok(()) => {
                        if let Err(err) = self.driver.up(info.aid, &info.addr) {
                            self.fail_link(&format!("vdev up: {err:?}"));
                        }
                    }
                }
            }
            Output::InstallPairwise { peer, tk } => {
                let spec = KeySpec {
                    pairwise: true,
                    key_idx: 0,
                    cipher: Cipher::Ccmp,
                    key: tk.expose().to_vec(),
                };
                match self.driver.install_key(&spec) {
                    Err(DriverError::Busy) => return Some(Output::InstallPairwise { peer, tk }),
                    Err(err) => self.fail_link(&format!("pairwise key: {err:?}")),
                    Ok(()) => self.wait = Wait::Key,
                }
            }
            Output::InstallGroup {
                idx,
                key,
                cipher,
                rsc,
            } => {
                let spec = KeySpec {
                    pairwise: false,
                    key_idx: idx,
                    cipher: match cipher {
                        GroupCipher::Ccmp => Cipher::Ccmp,
                        GroupCipher::Tkip => Cipher::Tkip,
                    },
                    key: key.expose().to_vec(),
                };
                match self.driver.install_key(&spec) {
                    Err(DriverError::Busy) => {
                        return Some(Output::InstallGroup {
                            idx,
                            key,
                            cipher,
                            rsc,
                        });
                    }
                    Err(err) => self.fail_link(&format!("group key: {err:?}")),
                    Ok(()) => self.wait = Wait::Key,
                }
            }
            Output::PortAuthorized => {
                self.link_up = true;
                // The link opened: a fresh silence window and a fresh re-join budget, so a quiet network does not inherit
                // the attempts of the join that led here.
                self.last_rx_ms = self.now;
                if let Some(intent) = self.intent.as_mut() {
                    intent.tries = 0;
                }
                self.log.push_back("the port is open".to_string());
            }
            // `pull_outputs` takes these before they get here.
            Output::RxEthernet(_) => {}
            Output::MicFailureReported { group } => {
                self.log
                    .push_back(format!("Michael MIC failure reported, group {group}"));
            }
            Output::SetWmm(params) => {
                if !self.no_wmm
                    && let Err(err) = self.driver.set_wmm(&params.map(wmm_ac))
                {
                    self.log.push_back(format!("wmm: {err:?}"));
                }
            }
            Output::LeaveBss => {
                self.link_up = false;
                if let Err(err) = self.driver.leave() {
                    self.log.push_back(format!("leave: {err:?}"));
                }
                // ieee80211_set_disassoc: the defaults without QoS; the driver holds them until vdev_down
                if let Some(b11) = self.assoc_11b.take()
                    && !self.no_wmm
                    && let Err(err) = self.driver.set_wmm(&wmm_default(false, b11).map(wmm_ac))
                {
                    self.log.push_back(format!("wmm: {err:?}"));
                }
            }
            Output::Disconnected { reason } => {
                self.link_up = false;
                self.log.push_back(format!("disconnected: {reason:?}"));
                // The first cause stays: what the driver said failed the link (`fail_link`) beats the synthetic
                // `BeaconLost` the teardown that follows it reports. A link that ended on its own is a failed join the
                // kernel re-runs, bounded; `schedule_rejoin` keeps `failed` clear while it works, and the give-up keeps
                // the cause.
                if !matches!(reason, lucina_wifi_mac::DisconnectReason::Requested) {
                    let why = self.failed.clone().unwrap_or_else(|| format!("{reason:?}"));
                    if !self.schedule_rejoin(why.clone()) && self.failed.is_none() {
                        self.failed = Some(why);
                    }
                }
            }
        }
        None
    }

    /// The word on the status's first line. The owner of the status text publishes it the moment this changes: whoever reads
    /// it waits for a state, and a state that shows late is a wait that lasts as long.
    pub fn state(&self) -> &'static str {
        match self.station.as_ref().map(Station::state) {
            None => "starting",
            Some(_) if self.scanning => "scanning",
            Some(StationState::Idle) if self.pending.is_some() => "scanning",
            Some(StationState::Idle) => "idle",
            Some(StationState::Scanning) => "scanning",
            Some(
                StationState::Authenticating
                | StationState::Associating
                | StationState::Handshaking,
            ) => "connecting",
            Some(StationState::Connected) => "connected",
        }
    }

    /// The text `/dev/lucina-wifi` reads, one `key value` per line.
    pub fn status(&self) -> String {
        let mut out = String::new();
        let state = self.state();
        let _ = writeln!(out, "state {state}");
        let _ = writeln!(out, "mac {}", hex(&self.mac));
        let _ = writeln!(
            out,
            "rx {} frames {} bytes",
            self.counters[0], self.counters[1]
        );
        let _ = writeln!(
            out,
            "tx {} frames {} bytes",
            self.counters[2], self.counters[3]
        );
        if let Some(why) = &self.failed {
            let _ = writeln!(out, "failed {why}");
        }
        if !self.ssid.is_empty() {
            let _ = writeln!(out, "ssid {}", hex(&self.ssid));
        }
        // The channel the join ended on: what a tool asks for when it joins this network again, so that the next join needs
        // one leg rather than a sweep.
        if state == "connected" && self.join_freq != 0 {
            let _ = writeln!(out, "freq {}", self.join_freq);
        }
        if let Some(station) = self.station.as_ref() {
            for bss in station.scan_results() {
                let _ = writeln!(
                    out,
                    "bss {} {} {} {} {}",
                    hex(&bss.bssid),
                    bss.freq_mhz,
                    bss.rssi_dbm,
                    security_name(bss.security),
                    hex(&bss.ssid),
                );
            }
        }
        out
    }

    /// Whether the firmware has gone away and only a restart of the modem can help.
    pub fn is_dead(&self) -> bool {
        self.fatal
    }

    /// A scan is running or waiting.
    pub fn is_scanning(&self) -> bool {
        self.scanning
    }

    /// One readable line per network heard. Network names are public; they may hold any bytes.
    pub fn scan_lines(&self) -> Vec<String> {
        let Some(station) = self.station.as_ref() else {
            return Vec::new();
        };
        station
            .scan_results()
            .iter()
            .map(|bss| {
                let name: String = String::from_utf8_lossy(&bss.ssid)
                    .chars()
                    .map(|c| if c.is_control() { '?' } else { c })
                    .collect();
                format!(
                    "{} {} MHz {} dBm {} \"{}\"",
                    hex(&bss.bssid),
                    bss.freq_mhz,
                    bss.rssi_dbm,
                    security_name(bss.security),
                    name
                )
            })
            .collect()
    }

    /// For a log: how the driver is doing. The link's own state comes first: the alive line is truncated, and what the
    /// lead needs to tell a stuck station apart from a quiet one - association state, key state, how long ago a frame
    /// last crossed, the bounded re-join count, and the per-class drop counters - has to survive the cut. No network
    /// name, no address, no key bytes.
    pub fn health(&self) -> String {
        let keys = match self.station.as_ref().map(Station::state) {
            Some(StationState::Connected) => "open",
            Some(StationState::Handshaking) => "installing",
            _ => "none",
        };
        let rx_age = frame_age(self.last_rx_ms, self.now);
        let tx_age = frame_age(self.last_tx_ms, self.now);
        let rejoins = self.intent.as_ref().map_or(0, |i| i.tries);
        let drops = self
            .station
            .as_ref()
            .map_or_else(Stats::default, Station::stats);
        format!(
            "state {}, keys {}, rx {}, tx {}, rejoins {rejoins}/{MAX_REJOINS}, frames rx {} tx {}, drops closed {} unprotected {} foreign {} malformed {} full {}, tx pending {}, rx fill {}, backlog {}, {:?}, rx rates {:?}",
            self.state(),
            keys,
            rx_age,
            tx_age,
            self.counters[0],
            self.counters[2],
            drops.rx_port_closed,
            drops.rx_unprotected,
            drops.rx_foreign,
            drops.rx_malformed,
            drops.rx_queue_full,
            self.driver.tx_pending(),
            self.driver.rx_fill(),
            self.outbox.len(),
            self.driver.stats(),
            self.rx_rates,
        )
    }

    fn note_rx_rate(&mut self, rate: RxRate) {
        const MOST_RATES: usize = 32;
        if let Some((_, count)) = self.rx_rates.iter_mut().find(|(known, _)| *known == rate) {
            *count += 1;
        } else if self.rx_rates.len() < MOST_RATES {
            self.rx_rates.push((rate, 1));
        }
    }

    /// See `Driver::ce_report`.
    pub fn ce_report(&mut self) -> Vec<String> {
        self.driver.ce_report()
    }

    /// The platform, for a look.
    pub fn platform(&self) -> &P {
        self.driver.platform()
    }

    /// The platform, for the owner's teardown.
    pub fn platform_mut(&mut self) -> &mut P {
        self.driver.platform_mut()
    }
}

/// How long ago a frame last crossed, for the alive line: whole seconds, or `never` when none has.
fn frame_age(ms: u64, now: u64) -> String {
    if ms == 0 {
        "never".to_string()
    } else {
        format!("{}s", now.saturating_sub(ms) / 1000)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use alloc::vec;

    use lucina_wifi_mac::caps::PeerHt;

    use super::*;

    fn peer_ht() -> PeerHt {
        PeerHt {
            cap_info: 0x1234,
            max_mpdu: (1 << 15) - 1,
            mpdu_density: 8,
            mcs: vec![0, 1, 7, 8, 15],
            ldpc: false,
            bw40: true,
            stbc: false,
            rate_caps: 0,
            num_spatial_streams: 2,
        }
    }

    // Whatever the driver computes from HtInfo must come back to what the station intersected.
    #[test]
    fn ht_values_survive_the_way_through_the_ie_form() {
        let info = ht_info(&peer_ht());
        assert_eq!(info.cap, 0x1234);
        assert_eq!(
            (1u32 << (13 + u32::from(info.ampdu_factor))) - 1,
            (1 << 15) - 1
        );
        assert_eq!(info.ampdu_density, 6);
        assert_eq!(info.rx_mask[0], 0b1000_0011);
        assert_eq!(info.rx_mask[1], 0b1000_0001);
        assert_eq!(info.rx_mask[2], 0);
    }

    #[test]
    fn every_density_maps_back() {
        for (usec, code) in [(0, 0), (1, 3), (2, 4), (4, 5), (8, 6), (16, 7)] {
            assert_eq!(density_code(usec), code);
        }
    }

    #[test]
    fn eapol_goes_clear_only_when_not_marked_protected_and_at_the_right_tid() {
        assert!(no_encrypt(&[0x08, 0x01], true));
        assert!(!no_encrypt(&[0x08, 0x41], true));
        assert!(!no_encrypt(&[0x08, 0x01], false));
        assert_eq!(tx_tid(true, true), 7);
        assert_eq!(tx_tid(true, false), 0);
        assert_eq!(tx_tid(false, true), htt::ext_tid::NON_QOS_MCAST_BCAST);
    }

    #[test]
    fn credentials_tell_passphrase_from_psk() {
        assert!(credentials(b"short").is_err());
        assert!(credentials(b"long enough passphrase").is_ok());
        assert!(credentials([b'a'; 64].as_slice()).is_ok());
        assert!(credentials(b"").is_ok());
    }
}
