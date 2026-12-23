//! One SSH connection: sunset's `Runner` driven by `poll(2)` over the socket and the sessions' programs.
//!
//! Authentication is public key only, for user `root`, against the keys of `authorized_keys`.
//!
//! A client that passes it asks the shell to hold the sleep off for as long as the connection stands
//! ([`acquire_sleep_inhibit`]): whoever is working on the machine from another computer must not be dropped by an idle
//! timer, and `docs/research/juno-power.md` measured what a standby saves to under 1 mA.

use std::{
    collections::HashMap,
    io::{self, ErrorKind, Read, Write},
    net::TcpStream,
    os::fd::{AsFd, OwnedFd},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

use log::{info, warn};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde_json::json;
use sunset::{ChanData, ChanHandle, ChanNum, Event, Runner, ServEvent, SignKey};

use crate::{
    keys::{AuthorizedKey, fingerprint},
    process::{self, Process, PtyRequest, ReadResult},
};

/// Where the shell listens for the machine's own control socket (`apps/lucina-shell/src/control.rs`). Root only, mode 0600,
/// and this program is root.
pub const SHELL_SOCKET: &str = "/run/lucina/shell.sock";
/// What the hold is asked for, as `{"op":"holds"}` shows it.
pub const INHIBITOR: &str = "lucina-sshd";
/// The shell answers out of its own poll loop, at once. A machine that is busy, or has no shell at all, must never hold up
/// or delay an SSH session: this is the most any part of the ask waits.
const INHIBIT_IO: Duration = Duration::from_millis(200);
/// The longest answer waited for. A hold's reply is one short line.
const INHIBIT_REPLY: usize = 256;

/// Who is on the machine, in the words the shell shows: the peer address, of which only printable ASCII is kept, and at most
/// this many characters of it. The socket's `why` takes 300; this stays far under, so a long or strange address cannot make
/// the ask invalid.
fn session_reason(peer: &str) -> String {
    let peer: String = peer
        .chars()
        .filter(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '.' | ':' | '-' | '_' | '@' | '[' | ']' | '/' | ' ')
        })
        .take(96)
        .collect();
    if peer.is_empty() {
        "ssh session".to_string()
    } else {
        format!("ssh session from {peer}")
    }
}

/// A sleep hold for one SSH session, from the shell over `sock_path`. The stream is the hold: while it lives the machine is
/// kept awake, and dropping it — the connection ending, this process dying, the client's cable being pulled — releases it.
///
/// None when there is no hold: no shell, no socket there, a refusal, an answer that does not arrive. The kernel answers an
/// AF_UNIX connect at once (nothing there is `ENOENT` or `ECONNREFUSED`, never a wait), and the write and the read are
/// bounded by [`INHIBIT_IO`], so a shell that is busy or missing costs this session no more than that. It fails quietly,
/// because SSH working without the hold is worth more than SSH waiting for one.
pub fn acquire_sleep_inhibit(sock_path: &Path, why: &str) -> Option<UnixStream> {
    let mut stream = UnixStream::connect(sock_path).ok()?;
    stream.set_write_timeout(Some(INHIBIT_IO)).ok()?;
    stream.set_read_timeout(Some(INHIBIT_IO)).ok()?;
    let ask = json!({
        "op": "inhibit",
        "what": "sleep",
        "who": INHIBITOR,
        "why": why,
    })
    .to_string();
    if stream.write_all(ask.as_bytes()).is_err() || stream.write_all(b"\n").is_err() {
        return None;
    }
    answered(&mut stream).then_some(stream)
}

/// Whether the shell's one answer line came and said yes. A timeout, a closed peer or an answer that is not JSON all say no;
/// a hold that was taken and not answered is not possible, since the shell answers and keeps the connection together.
fn answered(stream: &mut UnixStream) -> bool {
    let mut got = Vec::new();
    let mut chunk = [0u8; 64];
    while got.len() < INHIBIT_REPLY && !got.contains(&b'\n') {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => got.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    serde_json::from_slice::<serde_json::Value>(&got)
        .ok()
        .is_some_and(|v| v["ok"].as_bool() == Some(true))
}

pub struct Config {
    pub host_key: SignKey,
    pub authorized: Vec<AuthorizedKey>,
    pub shell: String,
}

struct Session {
    chan: ChanHandle,
    pty: Option<PtyRequest>,
    env: Vec<(String, String)>,
    proc: Option<Process>,
    /// Channel data waiting for the program's stdin.
    pending_in: Vec<u8>,
    out_eof: bool,
    err_eof: bool,
    exit_sent: bool,
}

impl Session {
    fn new(chan: ChanHandle) -> Self {
        Session {
            chan,
            pty: None,
            env: Vec::new(),
            proc: None,
            pending_in: Vec::new(),
            out_eof: false,
            err_eof: false,
            exit_sent: false,
        }
    }
}

/// Environment variables a client may set (as OpenSSH's default `AcceptEnv`).
fn accept_env(name: &str) -> bool {
    name == "TERM" || name == "LANG" || name.starts_with("LC_")
}

pub fn serve(mut sock: TcpStream, cfg: &Config) -> io::Result<()> {
    let peer = sock.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    sock.set_nodelay(true)?;
    sock.set_nonblocking(true)?;
    let mut runner = Runner::new_server_owned();
    let mut sessions: HashMap<ChanNum, Session> = HashMap::new();
    let mut rx = vec![0u8; 16384];
    let (mut rx_start, mut rx_end) = (0usize, 0usize);
    let mut buf = vec![0u8; 32768];
    // The command of a limited key this client has offered. It never goes away, in whichever order keys are offered: a client
    // that holds a full key has no reason to offer a limited one first.
    let mut forced: Option<String> = None;
    // The sleep hold for this session, asked once a key is accepted. The connection is the hold, so it ends here with the
    // session, whatever way the session ends.
    let mut hold: Option<UnixStream> = None;
    let mut net_eof = false;
    let err = |e: sunset::Error| io::Error::other(format!("ssh: {e}"));

    loop {
        // Whether this pass moved anything; only a pass that did not may block in poll(), since sunset's own
        // readiness (input accepted again once a channel was read) has no file descriptor.
        let mut busy = false;

        // 1. Bytes from the client into sunset.
        if rx_start == rx_end && !net_eof && runner.is_input_ready() {
            match sock.read(&mut rx) {
                Ok(0) => {
                    net_eof = true;
                    busy = true;
                    runner.close_input();
                }
                Ok(n) => {
                    (rx_start, rx_end) = (0, n);
                    busy = true;
                }
                Err(e)
                    if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    net_eof = true;
                    runner.close_input();
                }
            }
        }
        while rx_start < rx_end && runner.is_input_ready() {
            let n = runner.input(&rx[rx_start..rx_end]).map_err(err)?;
            if n == 0 {
                break;
            }
            rx_start += n;
            busy = true;
        }

        // 2. Protocol events.
        loop {
            let ev = runner.progress().map_err(err)?;
            busy |= !matches!(ev, Event::None);
            match ev {
                Event::Serv(ev) => match ev {
                    ServEvent::Hostkeys(h) => h.hostkeys(&[&cfg.host_key]).map_err(err)?,
                    ServEvent::FirstAuth(mut a) => {
                        a.set_auth_methods(false, true).map_err(err)?;
                        a.reject().map_err(err)?;
                    }
                    ServEvent::PasswordAuth(a) => a.reject().map_err(err)?,
                    ServEvent::PubkeyAuth(a) => {
                        let user_ok = a.username().is_ok_and(|u| u == "root");
                        let key = match a.pubkey() {
                            Ok(sunset::PubKey::Ed25519(k)) => Some(k.key.0),
                            _ => None,
                        };
                        match key
                            .and_then(|k| cfg.authorized.iter().find(|ak| ak.key == k).map(|_| k))
                        {
                            Some(k) if user_ok => {
                                if let Some(ak) = cfg.authorized.iter().find(|ak| ak.key == k)
                                    && ak.command.is_some()
                                {
                                    forced = ak.command.clone();
                                }
                                info!(
                                    "{peer}: key {} ({}) accepted",
                                    fingerprint(&k),
                                    comment(cfg, &k)
                                );
                                a.allow().map_err(err)?;
                                // Someone is on the machine now: the sleep waits until this connection ends. Once is
                                // enough — a client may offer several keys before it is through.
                                if hold.is_none() {
                                    hold = acquire_sleep_inhibit(
                                        Path::new(SHELL_SOCKET),
                                        &session_reason(&peer),
                                    );
                                    match &hold {
                                        Some(_) => info!("{peer}: sleep held off for the session"),
                                        None => info!("{peer}: no sleep hold from the shell"),
                                    }
                                }
                            }
                            _ => a.reject().map_err(err)?,
                        }
                    }
                    ServEvent::Authenticated => info!("{peer}: authenticated as root"),
                    ServEvent::OpenSession(s) => {
                        let chan = s.accept().map_err(err)?;
                        sessions.insert(chan.num(), Session::new(chan));
                    }
                    ServEvent::SessionPty(p) => {
                        let req = p.term_size().ok().map(|(term, cols, rows)| PtyRequest {
                            term: term.to_string(),
                            cols: cols.min(u16::MAX as u32) as u16,
                            rows: rows.min(u16::MAX as u32) as u16,
                        });
                        match (sessions.get_mut(&p.channel()), req) {
                            (Some(s), Some(req)) if s.proc.is_none() && forced.is_none() => {
                                s.pty = Some(req);
                                p.succeed().map_err(err)?
                            }
                            _ => p.fail().map_err(err)?,
                        }
                    }
                    ServEvent::SessionEnv(e) => {
                        let kv = e
                            .name()
                            .ok()
                            .zip(e.value().ok())
                            .map(|(k, v)| (k.to_string(), v.to_string()));
                        match (sessions.get_mut(&e.channel()), kv) {
                            (Some(s), Some((k, v))) if accept_env(&k) && forced.is_none() => {
                                s.env.push((k, v));
                                e.succeed().map_err(err)?
                            }
                            _ => e.fail().map_err(err)?,
                        }
                    }
                    ServEvent::SessionShell(r) => {
                        let ok = start(&mut sessions, r.channel(), forced.as_deref(), cfg, &peer);
                        if ok { r.succeed() } else { r.fail() }.map_err(err)?
                    }
                    ServEvent::SessionExec(r) => {
                        let command = r.command().map(str::to_string);
                        let ok = match command {
                            Ok(c) => {
                                let c = forced.as_deref().unwrap_or(&c);
                                start(&mut sessions, r.channel(), Some(c), cfg, &peer)
                            }
                            Err(_) => false,
                        };
                        if ok { r.succeed() } else { r.fail() }.map_err(err)?
                    }
                    ServEvent::SessionSubsystem(r) => r.fail().map_err(err)?,
                    ServEvent::Defunct => {
                        info!("{peer}: connection closed");
                        for s in sessions.values_mut() {
                            if let Some(p) = s.proc.as_mut() {
                                p.kill();
                            }
                        }
                        return Ok(());
                    }
                    ServEvent::PollAgain => {}
                },
                Event::Progressed => {}
                Event::None => break,
                Event::Cli(_) => unreachable!("server runner"),
            }
        }

        // 3. Channel data to the programs, and programs' output to the channels.
        while let Some((num, dt, _)) = runner.read_channel_ready() {
            let Some(s) = sessions.get_mut(&num) else {
                break;
            };
            if dt != ChanData::Normal
                || s.proc.is_none()
                || s.proc.as_ref().is_some_and(|p| p.stdin.is_none())
            {
                runner.discard_read_channel(&s.chan).map_err(err)?;
                busy = true;
                continue;
            }
            if !s.pending_in.is_empty() {
                break;
            }
            let n = runner
                .read_channel(&s.chan, ChanData::Normal, &mut buf)
                .map_err(err)?;
            s.pending_in.extend_from_slice(&buf[..n]);
            busy |= n > 0;
            if n == 0 {
                break;
            }
        }
        let mut finished = Vec::new();
        for (num, s) in sessions.iter_mut() {
            let Some(p) = s.proc.as_mut() else { continue };
            if let Some(fd) = &p.stdin {
                if !s.pending_in.is_empty() {
                    match process::write_nb(fd, &s.pending_in) {
                        Ok(n) => {
                            busy |= n > 0;
                            s.pending_in.drain(..n);
                        }
                        Err(_) => {
                            s.pending_in.clear();
                            p.stdin = None;
                        }
                    }
                }
                // The client's EOF closes the program's stdin (not with a pty: the shell keeps the master).
                if s.pending_in.is_empty() && runner.is_channel_eof(&s.chan) && s.pty.is_none() {
                    p.stdin = None;
                    busy = true;
                }
            }
            busy |= pump(
                &mut runner,
                &s.chan,
                ChanData::Normal,
                p.stdout.as_ref(),
                &mut s.out_eof,
                &mut buf,
            )
            .map_err(err)?;
            if p.stderr.is_some() {
                busy |= pump(
                    &mut runner,
                    &s.chan,
                    ChanData::Stderr,
                    p.stderr.as_ref(),
                    &mut s.err_eof,
                    &mut buf,
                )
                .map_err(err)?;
            } else {
                s.err_eof = true;
            }
            if s.out_eof
                && s.err_eof
                && !s.exit_sent
                && let Some(code) = p.try_exit()
                && matches!(runner.write_channel_ready(&s.chan, ChanData::Normal), Ok(Some(n)) if n > 0)
            {
                runner.channel_exit_status(&s.chan, code).map_err(err)?;
                s.exit_sent = true;
                finished.push(*num);
            }
            if runner.is_channel_closed(&s.chan) && !s.exit_sent {
                // The client closed the channel first.
                p.kill();
                s.exit_sent = true;
                finished.push(*num);
            }
        }
        busy |= !finished.is_empty();
        for num in finished {
            if let Some(s) = sessions.remove(&num) {
                runner.channel_done(s.chan).map_err(err)?;
            }
        }

        // 4. sunset's output to the client.
        loop {
            let out = runner.output_buf();
            if out.is_empty() {
                break;
            }
            match sock.write(out) {
                Ok(n) => {
                    busy |= n > 0;
                    runner.consume_output(n);
                }
                Err(e)
                    if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted =>
                {
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        // 5. Wait for something to do.
        if !busy {
            wait(&sock, &runner, &sessions, rx_start < rx_end, net_eof)?;
        }
    }
}

fn comment<'a>(cfg: &'a Config, key: &[u8; 32]) -> &'a str {
    cfg.authorized
        .iter()
        .find(|a| &a.key == key)
        .map_or("", |a| a.comment.as_str())
}

fn start(
    sessions: &mut HashMap<ChanNum, Session>,
    num: ChanNum,
    command: Option<&str>,
    cfg: &Config,
    peer: &str,
) -> bool {
    let Some(s) = sessions.get_mut(&num) else {
        return false;
    };
    if s.proc.is_some() {
        return false;
    }
    match process::spawn(&cfg.shell, command, s.pty.as_ref(), &s.env) {
        Ok(p) => {
            info!(
                "{peer}: {} started{}",
                command.map_or("shell".to_string(), |c| format!("{c:?}")),
                if s.pty.is_some() { " on a pty" } else { "" }
            );
            s.proc = Some(p);
            true
        }
        Err(e) => {
            warn!(
                "{peer}: cannot start {}: {e}",
                command.unwrap_or(&cfg.shell)
            );
            false
        }
    }
}

/// Moves what the program wrote on `fd` to the channel, as much as the channel window allows; returns whether
/// anything moved or ended.
fn pump(
    runner: &mut Runner<'static, sunset::Server>,
    chan: &ChanHandle,
    dt: ChanData,
    fd: Option<&OwnedFd>,
    eof: &mut bool,
    buf: &mut [u8],
) -> sunset::Result<bool> {
    let Some(fd) = fd else {
        *eof = true;
        return Ok(false);
    };
    let mut moved = false;
    while !*eof {
        let space = match runner.write_channel_ready(chan, dt)? {
            Some(n) if n > 0 => n.min(buf.len()),
            Some(_) => return Ok(moved),
            None => {
                *eof = true;
                return Ok(true);
            }
        };
        match process::read_nb(fd, &mut buf[..space]) {
            ReadResult::Data(n) => {
                let mut off = 0;
                while off < n {
                    let w = runner.write_channel(chan, dt, &buf[off..n])?;
                    if w == 0 {
                        // Cannot happen: write_channel_ready reported the space.
                        return sunset::Error::bug();
                    }
                    off += w;
                }
                moved = true;
            }
            ReadResult::WouldBlock => return Ok(moved),
            ReadResult::Eof => {
                *eof = true;
                moved = true;
            }
        }
    }
    Ok(moved)
}

fn wait(
    sock: &TcpStream,
    runner: &Runner<'static, sunset::Server>,
    sessions: &HashMap<ChanNum, Session>,
    rx_pending: bool,
    net_eof: bool,
) -> io::Result<()> {
    let mut sock_flags = PollFlags::empty();
    if !net_eof && !rx_pending && runner.is_input_ready() {
        sock_flags |= PollFlags::IN;
    }
    if runner.is_output_pending() {
        sock_flags |= PollFlags::OUT;
    }
    let mut fds = vec![PollFd::from_borrowed_fd(sock.as_fd(), sock_flags)];
    let mut need_exit_poll = false;
    for s in sessions.values() {
        let Some(p) = &s.proc else { continue };
        let window =
            matches!(runner.write_channel_ready(&s.chan, ChanData::Normal), Ok(Some(n)) if n > 0);
        if let (Some(fd), false, true) = (&p.stdout, s.out_eof, window) {
            fds.push(PollFd::from_borrowed_fd(fd.as_fd(), PollFlags::IN));
        }
        if let (Some(fd), false, true) = (&p.stderr, s.err_eof, window) {
            fds.push(PollFd::from_borrowed_fd(fd.as_fd(), PollFlags::IN));
        }
        if let (Some(fd), false) = (&p.stdin, s.pending_in.is_empty()) {
            fds.push(PollFd::from_borrowed_fd(fd.as_fd(), PollFlags::OUT));
        }
        // There is no fd for the program's exit; look again soon once its output has ended.
        need_exit_poll |= s.out_eof && s.err_eof && !s.exit_sent;
    }
    // Wake up regularly anyway: sunset state that has no fd (a channel that became readable while its program's
    // stdin was full) is rechecked on the next pass.
    let timeout = if need_exit_poll {
        Duration::from_millis(20)
    } else {
        Duration::from_millis(500)
    };
    let ts = Timespec {
        tv_sec: timeout.as_secs() as _,
        tv_nsec: timeout.subsec_nanos() as _,
    };
    match poll(&mut fds, Some(&ts)) {
        Ok(_) | Err(rustix::io::Errno::INTR) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::time::Instant;
    use std::{fs, thread};

    /// A socket of this test run; `tag` is unique to the test that uses it.
    fn socket_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("lucina-remote-{tag}-{}.sock", std::process::id()))
    }

    fn bind(tag: &str) -> (UnixListener, PathBuf) {
        let path = socket_path(tag);
        let _ = fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("bind");
        (listener, path)
    }

    /// One ask's line, bounded so a test cannot hang on a peer that stays quiet.
    fn read_line(peer: &mut UnixStream) -> String {
        peer.set_read_timeout(Some(Duration::from_millis(500)))
            .expect("read timeout");
        let mut line = Vec::new();
        let mut chunk = [0u8; 256];
        while !line.contains(&b'\n') {
            match peer.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => line.extend_from_slice(&chunk[..n]),
            }
        }
        String::from_utf8_lossy(&line).into_owned()
    }

    /// A shell that takes the ask and hands the connection back to the test, which is how `control.rs` keeps a hold.
    fn accepting(listener: UnixListener) -> (UnixStream, String) {
        let (mut peer, _) = listener.accept().expect("accept");
        let asked = read_line(&mut peer);
        peer.write_all(b"{\"ok\":true,\"id\":1}\n").expect("answer");
        peer.set_read_timeout(Some(INHIBIT_IO))
            .expect("read timeout");
        (peer, asked)
    }

    /// The hold is a connection: the shell is asked in its own words, it is kept while the guard lives, and it ends with it.
    #[test]
    fn a_hold_is_asked_once_and_ends_with_the_connection() {
        let (listener, path) = bind("hold");
        let asked = thread::spawn(move || accepting(listener));
        let guard = acquire_sleep_inhibit(&path, "ssh session from 10.0.0.5:22")
            .expect("no hold against a shell that answers");
        let (mut peer, line) = asked.join().unwrap();
        let v: serde_json::Value = serde_json::from_str(line.trim_end()).expect("one JSON line");
        assert_eq!(v["op"], "inhibit");
        assert_eq!(v["what"], "sleep");
        assert_eq!(v["who"], INHIBITOR);
        assert_eq!(v["why"], "ssh session from 10.0.0.5:22");
        assert!(line.ends_with('\n'));
        // The hold stands: the shell's side is open and has read nothing.
        assert!(
            peer.read(&mut [0u8; 8]).is_err(),
            "the shell saw its connection close while the hold was held"
        );
        // And the moment the guard goes the hold ends with it.
        drop(guard);
        let mut rest = [0u8; 8];
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            match peer.read(&mut rest) {
                Ok(0) => break,
                Ok(_) => panic!("the hold wrote to the shell"),
                Err(_) if Instant::now() >= until => {
                    panic!("dropping the guard did not close the connection")
                }
                Err(_) => thread::sleep(Duration::from_millis(10)),
            }
        }
        let _ = fs::remove_file(&path);
    }

    /// There is no shell to ask (the socket is not there): no hold, and no wait worth naming.
    #[test]
    fn no_socket_means_no_hold_and_no_wait() {
        let path = socket_path("absent");
        let _ = fs::remove_file(&path);
        assert!(!path.exists());
        let at = Instant::now();
        assert!(acquire_sleep_inhibit(&path, "ssh session").is_none());
        assert!(
            at.elapsed() < Duration::from_secs(1),
            "asking a socket that is not there took {:?}",
            at.elapsed()
        );
    }

    /// A shell that never answers, and one that refuses, both leave the session alone: bounded by the timeout, not by the
    /// other side.
    #[test]
    fn a_shell_that_does_not_hold_back_is_passed_over() {
        // Bound and never accepted: the ask goes into the queue and no answer ever comes.
        let (listener, path) = bind("deaf");
        let at = Instant::now();
        assert!(acquire_sleep_inhibit(&path, "ssh session").is_none());
        assert!(
            at.elapsed() < Duration::from_secs(2),
            "a deaf shell held the ask for {:?}",
            at.elapsed()
        );
        drop(listener);
        let _ = fs::remove_file(&path);
        // Answered, but with a refusal: `{"ok":false,...}` is not a hold.
        let (listener, path) = bind("refused");
        let answered = thread::spawn(move || {
            let (mut peer, _) = listener.accept().expect("accept");
            let asked = read_line(&mut peer);
            assert!(asked.contains("\"inhibit\""), "{asked}");
            let _ = peer.write_all(b"{\"ok\":false,\"error\":\"too many holds\"}\n");
        });
        assert!(acquire_sleep_inhibit(&path, "ssh session").is_none());
        answered.join().unwrap();
        let _ = fs::remove_file(&path);
    }

    /// The words around the peer: printable ASCII only, and short whatever the address was.
    #[test]
    fn the_reason_names_the_peer_and_stays_short() {
        assert_eq!(session_reason(""), "ssh session");
        assert_eq!(
            session_reason("[2001:db8::1]:22"),
            "ssh session from [2001:db8::1]:22"
        );
        // A newline, a brace and a non-ASCII name would reach the shell's log as they are, and the first two could shape an
        // answer; only plain characters pass, so what is sent can only ever be words.
        assert_eq!(
            session_reason("1.2.3.4\n{\"op\":\"x\"} værdi"),
            "ssh session from 1.2.3.4op:x vrdi"
        );
        let why = session_reason(&"9".repeat(400));
        assert!(why.chars().count() < 120, "{why}");
        // The whole ask stays under the shell's limit for `why`.
        let ask =
            json!({"op": "inhibit", "what": "sleep", "who": INHIBITOR, "why": why}).to_string();
        assert!(ask.chars().count() < 300, "{ask}");
    }
}
