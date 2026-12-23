//! Idle standby in the shell (`docs/research/juno-power.md`, "Idle standby"): the screen goes off after the idle minutes, and the
//! machine sleeps the same way as for the lid a minute later. The decisions are `lucina_standby`'s, proved by Verus; this module
//! only reads what holds the sleep off besides apps and inhibitors: audio playback and an open SSH session. The standby itself
//! leaves the network alone.
//!
//! The original for audio is ChromeOS's power manager: "audio activity (currently defined as active output streams)" lets the
//! screen dim and go off "but the system will not suspend" (`power_manager/docs/inactivity_delays.md`). Windows' Modern Standby
//! likewise lets audio run on with the screen off. Here the audio driver's status file says whether a stream runs; the
//! microphone counts too (adapt: a recording with the screen off must not be cut by a sleep; ChromeOS names output only).
//!
//! An SSH session holds the sleep off for the same reason and is read the same way, from the process table: whoever is on the
//! machine from another computer is using it, and a sleep in the middle of that drops them off. `lucina-sshd` asks the shell
//! for a hold of its own over the control socket (services/lucina-remote, `conn::acquire_sleep_inhibit`); reading the process
//! table here is what covers the case that hold cannot reach — a shell that starts again while the session is open, and an
//! older sshd that never asked.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Present while a standby has Wi-Fi down on purpose: lucina-watchd then neither retries Wi-Fi nor counts the network as dead.
/// The standby writes none any more (it keeps the network online); the path stays for lucina-watchd, and for a mark an older
/// generation left on disk.
pub const MARK: &str = "/run/lucina/standby";
/// The command lucina-watchd brings Wi-Fi back with.
const WIFI_COMMAND: &str = "/sbin/lucina-wifi";

/// Into standby: what can go down at runtime and come back without a restart. Nothing does: taking Wi-Fi off its network
/// measured under 1 mA (2.85 W against 2.84 W, `docs/research/juno-power.md`), and it left Juno unreachable for the person or
/// the agent already on it. The GPU, the keyboard and the touchpad are down already from the sleep; the modem Wi-Fi runs on
/// stays up (this kernel cannot stop and start it again), and so does the Ethernet adapter. Says what was done, for the log.
pub fn enter() -> String {
    "Wi-Fi kept connected (standby keeps network online)".to_string()
}

/// Whether a standby mark is there: only an older generation, which took Wi-Fi down, wrote one.
fn mark_left(mark: &Path) -> bool {
    fs::metadata(mark).is_ok()
}

/// Out of standby, at one mark file: this generation leaves the network alone, so there is nothing to put back unless an
/// older one left its mark behind. For a mark that is there: Wi-Fi to the saved network again, as lucina-watchd does it,
/// then the mark goes. The command runs on its own (a thread waits for it), so the wake does not wait for the association.
fn leave_at(mark: &Path, command: &str) -> String {
    if !mark_left(mark) {
        return "Wi-Fi stayed connected".to_string();
    }
    let started = crate::spawn::spawn(
        Command::new(command)
            .args(["connect", "--saved"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    );
    let _ = fs::remove_file(mark);
    match started {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
            "Wi-Fi connecting to the saved network".to_string()
        }
        Err(e) => format!("Wi-Fi not brought back: {command}: {e}"),
    }
}

/// Out of standby.
pub fn leave() -> String {
    leave_at(Path::new(MARK), WIFI_COMMAND)
}

/// A mark left behind (a shell of an older generation ended while in standby): Wi-Fi comes back as at a wake.
pub fn leave_if_left_behind() -> Option<String> {
    mark_left(Path::new(MARK)).then(leave)
}

/// The audio driver's status: one `key value` per line (kernel patch 0850, `/dev/lucina-audio-ctl`).
pub const AUDIO_CTL: &str = "/dev/lucina-audio-ctl";

/// While something holds the sleep off, how often it is looked at again to see whether it still holds. ChromeOS hears of
/// streams from its audio server at once; here the end of playback or of a session is noticed within this, and the sleep then
/// counts its whole delay again from that moment, so this only delays the sleep, never brings it sooner.
pub const BUSY_RECHECK: Duration = Duration::from_secs(10);

/// What the shell says in the log and in `{"op":"holds"}` when playback holds the sleep off.
pub const AUDIO_BUSY: &str = "audio playback";
/// ... and when someone is on the machine over SSH.
pub const SSH_BUSY: &str = "active SSH session";
/// The name `lucina-sshd` has in `/proc/<pid>/comm` and as `Name:` in its `status`.
pub const SSHD: &str = "lucina-sshd";
/// Where the running processes are.
pub const PROC: &str = "/proc";

/// Whether the status says a stream or the microphone runs: a `stream` or `mic` line whose state is not `idle`.
pub fn audio_busy(status: &str) -> bool {
    status.lines().any(|line| {
        let mut words = line.split_whitespace();
        matches!(words.next(), Some("stream" | "mic"))
            && words.next().is_some_and(|state| state != "idle")
    })
}

/// The status read now; a driver that is not there plays nothing.
pub fn read_audio_busy() -> bool {
    std::fs::read_to_string(AUDIO_CTL).is_ok_and(|s| audio_busy(&s))
}

/// A process's `Name:` and `PPid:` from its `/proc/<pid>/status`; None when either line is not there to read.
fn name_and_parent(status: &str) -> Option<(String, u32)> {
    let mut name = None;
    let mut ppid = None;
    for line in status.lines() {
        if let Some((key, value)) = line.split_once(':') {
            match key {
                "Name" => name = Some(value.trim().to_owned()),
                "PPid" => ppid = value.trim().parse().ok(),
                _ => {}
            }
        }
        if name.is_some() && ppid.is_some() {
            break;
        }
    }
    Some((name?, ppid?))
}

/// Whether `lucina-sshd` has a session open under `proc_root`: one of its processes has a child there. The daemon answers the
/// protocol itself and only gets a child for a shell or a command, so a child is someone working on the machine now — the
/// case where a sleep is not a rest but a dropped connection. `proc_root` is [`PROC`] on the device and a fixture in a test;
/// a process that ends while this reads is passed over, and a name that merely begins like the daemon's is not the daemon's.
pub fn ssh_session_active_in(proc_root: &Path) -> bool {
    let Ok(processes) = fs::read_dir(proc_root) else {
        return false;
    };
    // A process can end between one read and the next, so the two lists are gathered first and matched afterwards.
    let mut sshd = Vec::new();
    let mut parents = Vec::new();
    for entry in processes.flatten() {
        let dir = entry.path();
        let Some(pid) = dir
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(status) = fs::read_to_string(dir.join("status")) else {
            continue;
        };
        let Some((name, ppid)) = name_and_parent(&status) else {
            continue;
        };
        if name == SSHD {
            sshd.push(pid);
        }
        parents.push(ppid);
    }
    sshd.iter().any(|pid| parents.contains(pid))
}

/// Whether an SSH session is open on this machine now.
pub fn read_ssh_busy() -> bool {
    ssh_session_active_in(Path::new(PROC))
}

/// What holds the sleep off now besides apps and inhibitors, in words for the log and for `{"op":"holds"}`: playback, or
/// someone on the machine over SSH. Neither an app that has the screen nor a hold over the socket is counted here: those are
/// `lucina_standby`'s own, and playback is asked first because a recording and a session say the same thing about the sleep.
pub fn system_busy(audio: bool, ssh: bool) -> Option<&'static str> {
    if audio {
        Some(AUDIO_BUSY)
    } else if ssh {
        Some(SSH_BUSY)
    } else {
        None
    }
}

/// The two read now: the audio driver's status and the process table.
pub fn read_system_busy() -> Option<&'static str> {
    system_busy(read_audio_busy(), read_ssh_busy())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("lucina-shell-standby-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The standby keeps Juno on the network: no mark is written, so nothing tells lucina-watchd the network is down on
    /// purpose, and no one has to be logged back in.
    #[test]
    fn the_standby_leaves_wifi_connected() {
        assert_eq!(
            enter(),
            "Wi-Fi kept connected (standby keeps network online)"
        );
        assert!(
            !Path::new(MARK).exists(),
            "the standby wrote {MARK}: the network would be read as down on purpose"
        );
    }

    /// A mark of an older generation is still recovered: the reconnect is started and the mark goes with it, so
    /// lucina-watchd stops treating the network as down on purpose.
    #[test]
    fn a_mark_of_an_older_generation_is_cleared() {
        let dir = temp_dir("mark");
        let mark = dir.join("standby");
        // No mark: the wake starts nothing.
        assert_eq!(leave_at(&mark, "/bin/true"), "Wi-Fi stayed connected");
        fs::write(&mark, b"standby\n").unwrap();
        assert_eq!(
            leave_at(&mark, "/bin/true"),
            "Wi-Fi connecting to the saved network"
        );
        assert!(!mark.exists());
        // A command that is not there clears the mark all the same, and says why Wi-Fi stays as it is.
        fs::write(&mark, b"standby\n").unwrap();
        assert!(
            leave_at(&mark, "/nonexistent/lucina-shell-standby-wifi")
                .starts_with("Wi-Fi not brought back:")
        );
        assert!(!mark.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn idle_audio_holds_nothing() {
        let laptop = "state ready\nwhy \nstream idle\nvolume -30\nceiling -12\nplayed_frames 0\nqueued_bytes 0\nmic idle\nmic_bytes 0\n";
        assert!(!audio_busy(laptop));
        assert!(!audio_busy(""));
        // Before patch 0894 there is no mic line.
        assert!(!audio_busy("state ready\nstream idle\n"));
    }

    /// The proved rule turns the screen off when the shell's earlier timer did, for every input time, hold end, hold and
    /// choice of minutes: moving to `lucina_standby` changed when the screen goes off in no case.
    #[test]
    fn the_screen_goes_off_as_it_did_before() {
        use lucina_standby::{Kind, Screen};
        for minutes in crate::backlight::SCREEN_OFF_CHOICES {
            for (input, ended) in [
                (0, 0),
                (5, 0),
                (0, 7),
                (90_000_000, 30_000_000),
                (30_000_000, 90_000_000),
            ] {
                for held in [false, true] {
                    let mut s = lucina_standby::start(0);
                    s = lucina_standby::input(s, input);
                    s = lucina_standby::give(
                        lucina_standby::take(s, Kind::Display),
                        Kind::Display,
                        ended,
                    );
                    if held {
                        s = lucina_standby::take(s, Kind::Display);
                    }
                    s.screen = Screen::Lit;
                    let before = crate::backlight::screen_off_at(input, ended, held, minutes);
                    // The screen-off alone (no sleep, no standby), as the earlier timer knew it.
                    let t = lucina_standby::Times {
                        off: minutes,
                        sleep: 0,
                        standby: 0,
                    };
                    assert_eq!(
                        lucina_standby::deadline(s, t),
                        before,
                        "{minutes} min, {input}, {ended}, {held}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_stream_or_the_microphone_holds_the_sleep() {
        assert!(audio_busy("state ready\nstream running\nmic idle\n"));
        assert!(audio_busy("state ready\nstream idle\nmic capturing\n"));
        // Keys that only start with the words do not count.
        assert!(!audio_busy("streams running\nmic_bytes 10\n"));
    }

    /// One process in a fixture's `/proc`: `<pid>/status` with the `Name:` and `PPid:` the real one leads with.
    fn proc(dir: &Path, pid: u32, name: &str, ppid: u32) {
        let d = dir.join(pid.to_string());
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("status"),
            format!(
                "Name:\t{name}\nUmask:\t0077\nState:\tS (sleeping)\nTgid:\t{pid}\nPPid:\t{ppid}\n"
            ),
        )
        .unwrap();
    }

    /// A session is a child: the daemon holds the connection, and the shell or command it started for it is the person working.
    #[test]
    fn an_sshd_with_a_child_holds_the_sleep() {
        let dir = temp_dir("ssh-open");
        proc(&dir, 1, "init", 0);
        proc(&dir, 40, SSHD, 1);
        proc(&dir, 41, "sh", 40);
        assert!(ssh_session_active_in(&dir));
        // A daemon that forked a handler of its own is a session too.
        let forked = temp_dir("ssh-forked");
        proc(&forked, 40, SSHD, 1);
        proc(&forked, 41, SSHD, 40);
        assert!(ssh_session_active_in(&forked));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&forked);
    }

    /// Nothing to hold: the daemon alone, other people's processes, and a table that cannot be read at all.
    #[test]
    fn no_session_holds_nothing() {
        // The daemon is up but nobody is on it: its only parent is init.
        let idle = temp_dir("ssh-idle");
        proc(&idle, 1, "init", 0);
        proc(&idle, 40, SSHD, 1);
        proc(&idle, 41, "lucina-watchd", 1);
        assert!(!ssh_session_active_in(&idle));
        // Children that are not the daemon's, and a name that only begins like it.
        let others = temp_dir("ssh-others");
        proc(&others, 1, "init", 0);
        proc(&others, 40, SSHD, 1);
        proc(&others, 41, "lucina-sshd-helper", 1);
        proc(&others, 42, "sh", 41);
        proc(&others, 43, "lucina-shell", 1);
        proc(&others, 44, "sh", 43);
        assert!(!ssh_session_active_in(&others));
        // A table that is not there, and one with no processes in it; the names in it that are not numbers, a process
        // that ended before its status could be read, and a status without its lines, are passed over.
        let mixed = temp_dir("ssh-noise");
        fs::create_dir_all(mixed.join("net")).unwrap();
        fs::create_dir_all(mixed.join("99")).unwrap();
        fs::create_dir_all(mixed.join("0x10")).unwrap();
        fs::create_dir_all(mixed.join("98")).unwrap();
        fs::write(mixed.join("98").join("status"), "Name:\tlucina-sshd\n").unwrap();
        assert!(!ssh_session_active_in(&mixed));
        assert!(!ssh_session_active_in(Path::new(
            "/nonexistent/lucina-shell-standby-proc"
        )));
        let _ = fs::remove_dir_all(&idle);
        let _ = fs::remove_dir_all(&others);
        let _ = fs::remove_dir_all(&mixed);
    }

    /// Playback is named first, and an idle machine is held off by nothing.
    #[test]
    fn the_sleep_is_held_off_by_playback_then_by_a_session() {
        assert_eq!(system_busy(false, false), None);
        assert_eq!(system_busy(false, true), Some(SSH_BUSY));
        assert_eq!(system_busy(true, false), Some(AUDIO_BUSY));
        assert_eq!(system_busy(true, true), Some(AUDIO_BUSY));
        assert_eq!(
            (AUDIO_BUSY, SSH_BUSY),
            ("audio playback", "active SSH session")
        );
    }

    /// The read of the machine this runs on: no driver here, and no session unless someone is on the host.
    #[test]
    fn reading_the_running_machine_holds_what_is_really_there() {
        assert!(!read_audio_busy(), "there is no /dev/lucina-audio-ctl here");
        assert_eq!(
            read_system_busy(),
            if read_ssh_busy() {
                Some(SSH_BUSY)
            } else {
                None
            }
        );
    }
}
