//! `check-fast` on a machine that cannot give a step its memory-capped scope (ST-R003).
//!
//! The cap is a gate rule and stays one: a step never runs uncapped, and the tool never runs `sudo`. What must not
//! happen is the *run* ending without its summary line. The scope was probed at the first step exec, the failure
//! propagated out of `cmd_check_fast` with `?`, and `FastEnd::drop` printed `check-fast: aborted after 0s, no
//! summary: the run did not finish` — so a tooling refusal on the very first step looked like a tree that failed
//! eleven checks, and `scripts/check-fast` (which requires a summary line as the last word) had no number to
//! report. A scopeless machine must produce N failed steps and a summary; it must not produce silence.
//!
//! The scope is made unavailable here rather than hoped for: `systemctl` and `systemd-run` are stood in front of
//! PATH so they fail, which is the same answer the tool gives on a host with no user manager. That makes the test
//! deterministic on buildhost, in a container with no user bus, and on a runner that does have one — it never skips.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The cap every runner holds, as in `merge_gate_step_limits.rs`: this test judges what the run prints, not the RAM.
const MEM_CAP_GIB: &str = "1";

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        let (p, q) = (e.path(), to.join(e.file_name()));
        if p.is_dir() {
            copy_dir(&p, &q);
        } else {
            fs::copy(&p, &q).unwrap();
        }
    }
}

fn git(d: &Path, args: &[&str]) {
    let o = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(d)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// Stubs go in through a child, never from this thread: a file this thread still holds open for writing makes the
/// exec answer `Text file busy` when another thread forks at the same moment.
fn write_exec(path: &Path, script: &str) {
    let mut child = Command::new("sh")
        .args(["-c", "cat > \"$1\" && chmod 0755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut w = child.stdin.take().unwrap();
    w.write_all(script.as_bytes()).unwrap();
    drop(w);
    assert!(
        child.wait().unwrap().success(),
        "sh cannot write {}: the stand-in is never exec'd",
        path.display()
    );
}

fn stub(dir: &Path, name: &str, body: &str) {
    write_exec(&dir.join(name), &format!("#!/bin/sh\n{body}\n"));
}

/// A repository holding this crate on its work branch (so the source-id check passes and every fast step of this
/// crate is in play), and a bin directory whose `systemctl` and `systemd-run` both refuse.
fn setup(tag: &str) -> (PathBuf, PathBuf) {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("cfns-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo = d.join("repo");
    let dst = repo.join("tools/ci/lucina-ci");
    fs::create_dir_all(&dst).unwrap();
    copy_dir(&crate_dir.join("src"), &dst.join("src"));
    for f in ["Cargo.toml", "Cargo.lock"] {
        fs::copy(crate_dir.join(f), dst.join(f)).unwrap();
    }
    git(&repo, &["init", "-q", "-b", "main"]);
    git(
        &repo,
        &["commit", "-q", "--allow-empty", "-m", "empty base"],
    );
    git(&repo, &["checkout", "-q", "-b", "work"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "the crate"]);
    let bin = d.join("bin");
    fs::create_dir_all(&bin).unwrap();
    // The tools a step would run, so a step that got a scope would pass: the point of the test is the steps that
    // never reach their command, not the commands themselves.
    stub(&bin, "cargo", "exit 0");
    stub(&bin, "diffgate", "exit 0");
    stub(&bin, "gitleaks", "exit 0");
    // The two names `scope_prefix` asks. Non-root: the user-manager probe fails, which is the refusal this test is
    // about. Root skips the probe and execs the launcher, so the launcher refuses as well.
    stub(&bin, "systemctl", "exit 1");
    stub(
        &bin,
        "systemd-run",
        "echo 'stub: no scope here' >&2; exit 1",
    );
    (repo, bin)
}

fn run(repo: &Path, bin: &Path) -> (i32, String, String) {
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let o = Command::new(env!("CARGO_BIN_EXE_lucina-ci"))
        .args(["check-fast", "--base", "main", "--mem-cap-gib", MEM_CAP_GIB])
        .current_dir(repo)
        .env("PATH", path)
        .env_remove("LUCINA_CHECK_FAST_MERGE_CAP_S")
        .output()
        .unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).to_string(),
        String::from_utf8_lossy(&o.stderr).to_string(),
    )
}

fn is_root() -> bool {
    Command::new("id")
        .arg("-u")
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
}

/// The summary line is the run's last word on stdout, whatever else it printed.
fn summary(stdout: &str) -> String {
    stdout
        .lines()
        .rev()
        .find(|l| l.starts_with("check-fast: ") && l.contains(" failed, "))
        .unwrap_or_else(|| panic!("no summary line as the last word:\n{stdout}"))
        .to_string()
}

fn failed_count(line: &str) -> usize {
    line.split_whitespace()
        .nth(2)
        .and_then(|n| n.trim_end_matches(',').parse().ok())
        .unwrap_or_else(|| panic!("the summary names no failure count: {line}"))
}

/// A scopeless machine: the run finishes, counts its steps as failures and prints its summary. Before ST-R003 the
/// first step's refusal left the loop and `FastEnd` printed `aborted after 0s, no summary` instead.
#[test]
fn a_run_without_a_scope_fails_its_steps_and_still_prints_its_summary() {
    let (repo, bin) = setup("summary");
    let (code, stdout, stderr) = run(&repo, &bin);
    let all = format!("{stdout}{stderr}");

    assert!(
        !all.contains("no summary"),
        "the run ended without its summary line: {all}"
    );
    let line = summary(&stdout);
    let n = failed_count(&line);
    assert!(
        n >= 1,
        "a machine that gave no scope reported 0 failed steps: {all}"
    );
    assert_eq!(code, 1, "failed steps must fail the run: {all}");
    assert!(
        stdout.contains("FAIL"),
        "the failed steps are not printed: {all}"
    );
    if !is_root() {
        // The reason is named, once, in the run's own words and not only inside a step's log.
        assert!(
            all.contains("memory-capped scope"),
            "nothing says the scope was the problem: {all}"
        );
    }
    let _ = fs::remove_dir_all(repo.parent().unwrap());
}

/// Every step is still attempted: the loop does not stop at the first one, so the count covers the whole check and
/// a reader sees how much of the gate ran, not just where it died.
#[test]
fn a_run_without_a_scope_reports_every_step_and_not_only_the_first() {
    let (repo, bin) = setup("all-steps");
    let (_code, stdout, stderr) = run(&repo, &bin);
    let line = summary(&stdout);
    let n = failed_count(&line);
    // `diffgate`, the crate's fmt/clippy/unit-tests and the required steps: far more than the single first one the
    // old run managed to report before it aborted.
    assert!(
        n >= 4,
        "only {n} step(s) were reported, so the loop still stops early: {stdout}{stderr}"
    );
    assert_eq!(
        line.split_whitespace().nth(4).and_then(|s| s.parse().ok()),
        Some(
            stdout
                .lines()
                .filter(|l| l.starts_with("skipped  "))
                .count()
        ),
        "the summary's skip count does not match the skip lines: {line}"
    );
    let _ = fs::remove_dir_all(repo.parent().unwrap());
}
