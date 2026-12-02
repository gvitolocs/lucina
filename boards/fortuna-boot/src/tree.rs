//! Fortuna's tree: every piece of work from power-on to idle, in four stages (docs/boot-stages.md has the table with
//! the measured costs). The list runs parents first. The kernel maps each id to its loader (`shell.rs stage_step`).
//!
//! - Stage 0, what the first visible page (Home) needs: the first frame. The pieces before it (clock, SD, log, the
//!   watchdog's boot report, the first battery question) are in `main.c` and the shell's first pass; they are not
//!   nodes because nothing can come before them.
//! - Stage 1, what makes Home interactive: input (every pass), the cached games index (the Continue card), the cover of
//!   the last game.
//! - Stage 2, the next likely pages: Files' listing of `sd:/`, Games' first covers. Loaded when the shell is idle, or at
//!   once when the tab is opened.
//! - Stage 3, background services: FTP (which starts Wi-Fi), Lucina, the index walk and its cache, the free-space count.
//!   Wi-Fi and FTP start last (PROGRAMMING.md sections 4 and 6): after stages 1 and 2, once the shell has been idle for
//!   a while, and no card work starts while Wi-Fi comes up (`not_while`), unless the owner opens a tab.

use crate::{bit, Kind, Spec, NEVER, NO_TAB};

/// The tabs, as `fortuna_look::layout` numbers them (a test holds the two together).
pub const TAB_HOME: u8 = 0;
pub const TAB_GAMES: u8 = 1;
pub const TAB_FILES: u8 = 2;
pub const TAB_LUCINA: u8 = 3;
pub const TAB_SYSTEM: u8 = 4;

pub const FIRST_FRAME: usize = 0;
pub const INTERACTIVE: usize = 1;
pub const INDEX_CACHE: usize = 2;
pub const BANNER_LAST: usize = 3;
pub const FILES_ROOT: usize = 4;
pub const GAMES_BANNERS: usize = 5;
pub const FTP_START: usize = 6;
pub const WIFI_UP: usize = 7;
pub const LUCINA_START: usize = 8;
pub const TLS_SESSION: usize = 9;
pub const INDEX_WALK: usize = 10;
pub const CACHE_WRITE: usize = 11;
pub const FREE_SPACE: usize = 12;

/// The time the shell's loading may take in one pass (microseconds): a few milliseconds, a quarter of a 60 Hz frame.
pub const TURN_BUDGET_US: u32 = 4_000;

const fn work(name: &'static str, stage: u8, parents: u32, tab: u8, est_us: u32) -> Spec {
    Spec {
        name,
        stage,
        kind: Kind::Work,
        parents,
        not_while: 0,
        tab,
        est_us,
        min_ms: 0,
        settle_ms: 0,
        deadline_ms: NEVER,
    }
}

const fn event(name: &'static str, stage: u8, parents: u32) -> Spec {
    Spec {
        name,
        stage,
        kind: Kind::Event,
        parents,
        not_while: 0,
        tab: NO_TAB,
        est_us: 0,
        min_ms: 0,
        settle_ms: 0,
        deadline_ms: NEVER,
    }
}

/// The card work of stage 2 does not start while Wi-Fi comes up.
const NOT_DURING_WIFI: u32 = bit(WIFI_UP);

pub const NODES: [Spec; 13] = [
    event("first-frame", 0, 0),
    event("interactive", 1, bit(FIRST_FRAME)),
    Spec {
        deadline_ms: 3_000,
        ..work("index-cache", 1, bit(FIRST_FRAME), NO_TAB, 6_000)
    },
    Spec {
        deadline_ms: 3_000,
        ..work("banner-last", 1, bit(INDEX_CACHE), NO_TAB, 2_000)
    },
    Spec {
        not_while: NOT_DURING_WIFI,
        settle_ms: 100,
        ..work("files-root", 2, bit(INTERACTIVE), TAB_FILES, 12_000)
    },
    Spec {
        not_while: NOT_DURING_WIFI,
        settle_ms: 100,
        ..work(
            "games-banners",
            2,
            bit(INTERACTIVE) | bit(INDEX_CACHE),
            TAB_GAMES,
            2_000,
        )
    },
    Spec {
        settle_ms: 400,
        deadline_ms: 6_000,
        ..work(
            "ftp-start",
            3,
            bit(INTERACTIVE) | bit(INDEX_CACHE),
            NO_TAB,
            3_000,
        )
    },
    event("wifi-up", 3, bit(FTP_START)),
    work("lucina-start", 3, bit(FTP_START), NO_TAB, 3_000),
    event("tls-session", 3, bit(WIFI_UP) | bit(LUCINA_START)),
    work(
        "index-walk",
        3,
        bit(INDEX_CACHE) | bit(WIFI_UP),
        NO_TAB,
        3_000,
    ),
    work("cache-write", 3, bit(INDEX_WALK), NO_TAB, 20_000),
    // the free-space count is a pass over the FAT that holds the card for hundreds of ms: not in the first 45 s
    Spec {
        min_ms: 45_000,
        ..work("free-space", 3, bit(WIFI_UP), NO_TAB, 1_000)
    },
];
