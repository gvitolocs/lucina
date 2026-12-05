//! The `secrets` step of `check-fast`: one `gitleaks dir` over the changed files, not one process per file (PF-R118, GATE-41).
//!
//! The changed files are staged into a directory of the run's own, each under its repo-relative path, so a single scan with the
//! stage as the current directory reports repo-relative paths and the anchored `paths` of `.gitleaks.toml` (`^evidence/`) match
//! as they did for `gitleaks dir <file>` from the repository root.
//!
//! What gitleaks does with a link, measured with 8.30: `gitleaks dir <symlink>` and a link met while walking a directory are NOT
//! followed (no `--follow-symlinks`), so the link is staged as a link with the same target text and stays unscanned, as today. A
//! directory (a submodule entry in the changed list) is scanned recursively; it is staged as a directory, its files copied
//! and its links recreated. Files are copied, never hard-linked: the stage is never a second name for a file of the checkout.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

/// A step that scans no more than this many files takes the base timeout; every ten files add a second.
pub const FILES_PER_EXTRA_SECOND: u64 = 10;

/// The step timeout for `files` staged entries: `min(base + files / 10, max)`.
pub fn timeout_s(files: usize, base: u64, max: u64) -> u64 {
    let extra = u64::try_from(files).unwrap_or(u64::MAX) / FILES_PER_EXTRA_SECOND;
    base.saturating_add(extra).min(max)
}

/// What `stage` did: how many regular files and links it put in the stage (those under a staged directory included), and one
/// line for every listed path it did not stage.
#[derive(Debug, Default)]
pub struct Staged {
    pub files: usize,
    pub skipped: Vec<String>,
}

impl PartialEq<usize> for Staged {
    fn eq(&self, n: &usize) -> bool {
        self.files == *n
    }
}

impl Staged {
    /// What two lists put into the same stage amount to: one count of what is in it, one report of what is not.
    pub fn joined(self, other: Staged) -> Staged {
        let mut skipped = self.skipped;
        skipped.extend(other.skipped);
        Staged {
            files: self.files + other.files,
            skipped,
        }
    }
}

/// Stages every path of `files` (repo-relative, under `root`) into the empty or absent directory `stage`. A path that cannot
/// be staged is an error naming it, with one exception: a path with a link among its ancestors under `root` is not part of the
/// tree git commits (git tracks nothing beyond a link), so it is not staged and `Staged::skipped` names it, for the caller to
/// report; the link itself is staged as a link. A directory named `.git`, at any depth, is never copied: gitleaks never scans
/// one, and a submodule's would only add the history of another repository.
///
/// Nothing is written through a link, and nothing already in the stage is opened for writing: a file is copied into a new
/// file (`create_new`), and an entry the stage already holds as the same kind (a directory over a directory, the same file or
/// link again) is left as it is.
pub fn stage(root: &Path, files: &[String], stage: &Path) -> Result<Staged, String> {
    stage_each(root, files.iter().map(Path::new), stage)
}

/// `stage` for the names no `String` can hold, carried as the bytes git reported them (finding GATE-42): the very same
/// checks into the very same stage, each name reported escaped, because that is the only way to write it in a message.
pub fn stage_raw(root: &Path, raw: &[OsString], stage: &Path) -> Result<Staged, String> {
    stage_each(root, raw.iter().map(Path::new), stage)
}

/// The checks and the copying, for paths of either kind: `rel` is how a path is named in a message.
fn stage_each<'p>(
    root: &Path,
    paths: impl Iterator<Item = &'p Path>,
    stage: &Path,
) -> Result<Staged, String> {
    fs::create_dir_all(stage).map_err(|e| format!("{}: {e}", stage.display()))?;
    let mut staged = Staged::default();
    for path in paths {
        let rel = crate::gitlist::show(path.as_os_str());
        if path.as_os_str().is_empty()
            || path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(format!("{rel}: not a path inside the repository"));
        }
        if let Some(link) = link_ancestor(root, path) {
            staged.skipped.push(format!(
                "secrets: {}: under the link {}, not part of the tree git commits; not scanned",
                rel,
                crate::gitlist::show(link.as_os_str())
            ));
            continue;
        }
        if path.components().any(|c| c.as_os_str() == ".git") {
            continue;
        }
        put(&root.join(path), stage, path, &rel, &mut staged.files)?;
    }
    Ok(staged)
}

/// The first proper ancestor of `rel` that is a link under `root`, as a repo-relative path.
fn link_ancestor(root: &Path, rel: &Path) -> Option<PathBuf> {
    let mut p = PathBuf::new();
    let n = rel.components().count();
    for c in rel.components().take(n.saturating_sub(1)) {
        p.push(c);
        if fs::symlink_metadata(root.join(&p)).is_ok_and(|m| m.file_type().is_symlink()) {
            return Some(p);
        }
    }
    None
}

/// Makes every directory above `rel` in the stage, each created by itself; one that exists must be a real directory.
fn ensure_parents(stage: &Path, rel: &Path, shown: &str) -> Result<(), String> {
    let mut p = stage.to_path_buf();
    let n = rel.components().count();
    for c in rel.components().take(n.saturating_sub(1)) {
        p.push(c);
        match fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => {
                return Err(format!(
                    "{shown}: {} is not a real directory in the stage; refusing to write through it",
                    p.strip_prefix(stage).unwrap_or(&p).display()
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&p).map_err(|e| format!("{shown}: cannot stage: {e}"))?;
            }
            Err(e) => return Err(format!("{shown}: cannot stage: {e}")),
        }
    }
    Ok(())
}

fn put(src: &Path, stage: &Path, rel: &Path, shown: &str, count: &mut usize) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{shown}: cannot stage for the secret scan: {e}");
    let m = fs::symlink_metadata(src).map_err(err)?;
    let t = m.file_type();
    ensure_parents(stage, rel, shown)?;
    let dst = stage.join(rel);
    let have = match fs::symlink_metadata(&dst) {
        Ok(h) => Some(h.file_type()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(err(e)),
    };
    let clash =
        || format!("{shown}: already in the stage as something else; refusing to replace it");
    if t.is_symlink() {
        let target = fs::read_link(src).map_err(err)?;
        match have {
            None => {
                *count += 1;
                symlink(target, &dst).map_err(err)
            }
            Some(h) if h.is_symlink() && fs::read_link(&dst).ok().as_deref() == Some(&target) => {
                Ok(())
            }
            Some(_) => Err(clash()),
        }
    } else if t.is_dir() {
        match have {
            None => fs::create_dir(&dst).map_err(err)?,
            Some(h) if h.is_dir() => {}
            Some(_) => return Err(clash()),
        }
        for e in fs::read_dir(src).map_err(err)? {
            let e = e.map_err(err)?;
            let name = e.file_name();
            if name == ".git" {
                continue;
            }
            let child = format!("{shown}/{}", crate::gitlist::show(&name));
            put(&e.path(), stage, &rel.join(&name), &child, count)?;
        }
        Ok(())
    } else if t.is_file() {
        match have {
            None => {
                *count += 1;
                let mut from = fs::File::open(src).map_err(err)?;
                let mut to = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&dst)
                    .map_err(err)?;
                std::io::copy(&mut from, &mut to).map(|_| ()).map_err(err)
            }
            Some(h) if h.is_file() => Ok(()),
            Some(_) => Err(clash()),
        }
    } else {
        Err(format!(
            "{shown}: not a regular file, directory or link; cannot stage it for the secret scan"
        ))
    }
}

/// The shell command of the one scan (`--verbose` so a finding names its file, the secret itself redacted): the stage is the current directory and the target `.`; the repository's config and
/// `.gitleaksignore` (when they exist) are given by absolute path.
pub fn command(stage: &Path, config: Option<&Path>, ignore: Option<&Path>) -> String {
    let q = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
    let mut c = format!(
        "cd {} && gitleaks dir --no-banner --redact --verbose",
        q(stage)
    );
    if let Some(p) = config {
        c.push_str(&format!(" --config {}", q(p)));
    }
    if let Some(p) = ignore {
        c.push_str(&format!(" --gitleaks-ignore-path {}", q(p)));
    }
    c.push_str(" .");
    c
}

/// Returns a message when the `[extend]` table of a `.gitleaks.toml` has a `path` whose value is not an absolute path,
/// or whose value cannot be read (fail closed). The scan runs gitleaks from a staged copy of the changed files, so a
/// relative extend path would not resolve there.
pub fn config_problem(toml_text: &str) -> Option<String> {
    let mut in_extend = false;
    for line in toml_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // A table header ends the [extend] section: the name is the text between the
        // brackets, after any trailing comment, trimmed (`[ extend ]`, `[extend] # c`).
        if trimmed.starts_with('[') {
            let inner = strip_trailing_comment(trimmed)
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim();
            in_extend = inner == "extend";
            continue;
        }
        if !in_extend {
            continue;
        }
        // A `path` key: `path`, optional spaces, then `=`. Anything else (e.g. `paths`) is not it.
        let Some(after_path) = trimmed.strip_prefix("path") else {
            continue;
        };
        let after_path = after_path.trim_start();
        if !after_path.starts_with('=') {
            return Some(message(trimmed)); // a `path` key with no value: unreadable, fail closed
        }
        let value_part = after_path[1..].trim_start();
        // Strip trailing comment: the first unquoted '#'.
        let val_no_comment = strip_trailing_comment(value_part).trim();
        if val_no_comment.is_empty() {
            return Some(message(""));
        }
        // The value must be a quoted string; anything else is unreadable (fail closed).
        let quote = val_no_comment.chars().next()?;
        if quote != '"' && quote != '\'' {
            return Some(message(val_no_comment));
        }
        let rest = &val_no_comment[1..];
        // No closing quote: the value cannot be read (fail closed).
        let end = match rest.find(quote) {
            Some(end) => end,
            None => return Some(message(rest)),
        };
        let value = &rest[..end];
        if !is_absolute(value) {
            return Some(message(value));
        }
    }
    None
}

fn message(value: &str) -> String {
    format!(
        ".gitleaks.toml: [extend] path = \"{}\" is relative; the secret scan runs gitleaks from a staged copy of \
         the changed files, so it would not resolve there: make it an absolute path or remove it",
        value
    )
}

/// An absolute path on Unix starts with `/`.
fn is_absolute(p: &str) -> bool {
    p.starts_with('/')
}

/// Remove a trailing `# ...` comment from a TOML value fragment, respecting the first quote character.
fn strip_trailing_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut in_str: Option<u8> = None;
    for (i, &b) in bytes.iter().enumerate() {
        match in_str {
            Some(q) => {
                if b == q {
                    in_str = None;
                }
            }
            None => {
                if b == b'"' || b == b'\'' {
                    in_str = Some(b);
                } else if b == b'#' {
                    return &s[..i];
                }
            }
        }
    }
    s
}

/// A unique scratch path for a test, beside the run directories, removed on drop (also on panic).
#[cfg(test)]
pub struct Scratch(pub PathBuf);

#[cfg(test)]
impl Scratch {
    pub fn new(tag: &str) -> Scratch {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "secrets-scan-test-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }
}

#[cfg(test)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn have_gitleaks() -> bool {
        Command::new("gitleaks")
            .arg("version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// A fake GitHub-style token assembled at run time, so no scanner finds a literal in this source.
    fn fake_secret() -> String {
        let tok = ["gh", "p_", "k3Jd8Qm2Zx9Lp4", "Vb7Nc1Rt5Yw6Hs0Fa8GeUi"].concat();
        format!("token = \"{tok}\"\n")
    }

    fn write(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }

    /// Stages `files` of `root` and runs the one scan; (exit ok, combined output).
    fn scan(root: &Path, files: &[String], tag: &str) -> (bool, String) {
        let st = Scratch::new(tag);
        let dir = st.0.join("secrets-scan");
        stage(root, files, &dir).unwrap();
        let cfg = root.join(".gitleaks.toml");
        let cfg = cfg.exists().then_some(cfg);
        let cmd = command(&dir, cfg.as_deref(), None);
        let o = Command::new("sh").arg("-c").arg(&cmd).output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        (o.status.success(), text)
    }

    fn clean_files(root: &Path, n: usize) -> Vec<String> {
        (0..n)
            .map(|i| {
                let rel = format!("src/d{}/f{i}.txt", i % 7);
                write(root, &rel, &format!("fn f{i}() {{}}\nnothing to see {i}\n"));
                rel
            })
            .collect()
    }

    #[test]
    fn timeout_formula() {
        assert_eq!(timeout_s(0, 60, 120), 60);
        assert_eq!(timeout_s(189, 60, 120), 78);
        assert_eq!(timeout_s(500, 60, 120), 110);
        assert_eq!(timeout_s(100_000, 60, 120), 120);
        assert_eq!(timeout_s(usize::MAX, 60, 120), 120);
    }

    #[test]
    fn command_quotes_every_path() {
        let c = command(
            Path::new("/a b/it's"),
            Some(Path::new("/c'd/.gitleaks.toml")),
            Some(Path::new("/e f/.gitleaksignore")),
        );
        assert_eq!(
            c,
            "cd '/a b/it'\\''s' && gitleaks dir --no-banner --redact --verbose --config '/c'\\''d/.gitleaks.toml' --gitleaks-ignore-path '/e f/.gitleaksignore' ."
        );
    }

    #[test]
    fn five_hundred_clean_files_pass_in_one_scan() {
        if !have_gitleaks() {
            println!("skipped: gitleaks is not installed");
            return;
        }
        let root = Scratch::new("clean");
        let files = clean_files(&root.0, 500);
        let t = std::time::Instant::now();
        let (ok, out) = scan(&root.0, &files, "clean-stage");
        assert!(ok, "{out}");
        assert!(t.elapsed().as_secs() < timeout_s(500, 60, 120), "too slow");
    }

    #[test]
    fn a_planted_secret_among_many_files_names_its_path() {
        if !have_gitleaks() {
            println!("skipped: gitleaks is not installed");
            return;
        }
        let root = Scratch::new("plant");
        let mut files = clean_files(&root.0, 200);
        write(&root.0, "crates/x/leak.env", &fake_secret());
        files.push("crates/x/leak.env".into());
        let (ok, out) = scan(&root.0, &files, "plant-stage");
        assert!(!ok, "{out}");
        assert!(out.contains("crates/x/leak.env"), "{out}");
    }

    #[test]
    fn an_anchored_allowlist_path_holds_in_the_batch_scan() {
        if !have_gitleaks() {
            println!("skipped: gitleaks is not installed");
            return;
        }
        let root = Scratch::new("allow");
        write(
            &root.0,
            ".gitleaks.toml",
            "[extend]\nuseDefault = true\n[allowlist]\npaths = ['''^evidence/''']\n",
        );
        write(&root.0, "evidence/log.txt", &fake_secret());
        let (ok, out) = scan(&root.0, &["evidence/log.txt".into()], "allow-a");
        assert!(ok, "{out}");
        write(&root.0, "other/log.txt", &fake_secret());
        let files = vec!["evidence/log.txt".to_string(), "other/log.txt".to_string()];
        let (ok, out) = scan(&root.0, &files, "allow-b");
        assert!(!ok, "{out}");
        assert!(out.contains("other/log.txt"), "{out}");
        assert!(!out.contains("evidence/log.txt"), "{out}");
    }

    #[test]
    fn a_path_with_a_space_and_a_quote_is_scanned() {
        if !have_gitleaks() {
            println!("skipped: gitleaks is not installed");
            return;
        }
        let root = Scratch::new("quote");
        let rel = "my dir/it's here.txt";
        write(&root.0, rel, &fake_secret());
        let (ok, out) = scan(&root.0, &[rel.into()], "quote-stage");
        assert!(!ok, "{out}");
        assert!(out.contains(rel), "{out}");
    }

    #[test]
    fn links_stay_links_and_directories_are_staged_whole() {
        let root = Scratch::new("kinds");
        write(&root.0, "real/a.txt", "a\n");
        write(&root.0, "sub/deep/b.txt", "b\n");
        symlink("real/a.txt", root.0.join("flink")).unwrap();
        let st = Scratch::new("kinds-stage");
        let dir = st.0.join("s");
        let files: Vec<String> = ["real/a.txt", "flink", "sub"].map(String::from).into();
        assert_eq!(stage(&root.0, &files, &dir).unwrap(), 3);
        assert!(
            fs::symlink_metadata(dir.join("flink"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_to_string(dir.join("sub/deep/b.txt")).unwrap(),
            "b\n"
        );
        assert_eq!(fs::read_to_string(dir.join("real/a.txt")).unwrap(), "a\n");
    }

    /// Entries that overlap (a directory and a file inside it, the same path twice) must not touch the source files.
    #[test]
    fn overlapping_entries_leave_the_source_untouched() {
        let root = Scratch::new("overlap");
        write(&root.0, "sub/f.txt", "keep me\n");
        write(&root.0, "one.txt", "one\n");
        let st = Scratch::new("overlap-stage");
        let dir = st.0.join("s");
        let files: Vec<String> = ["sub", "sub/f.txt", "one.txt", "one.txt", "sub/"]
            .map(String::from)
            .into();
        let r = stage(&root.0, &files, &dir);
        assert_eq!(
            fs::read_to_string(root.0.join("sub/f.txt")).unwrap(),
            "keep me\n"
        );
        assert_eq!(fs::read_to_string(root.0.join("one.txt")).unwrap(), "one\n");
        r.unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("sub/f.txt")).unwrap(),
            "keep me\n"
        );
    }

    /// A directory replaced by a link: the list holds the link and the old file under it. Nothing is written through the link,
    /// and the file the link leads to is not emptied. The link target is inside the test's own scratch directory.
    #[test]
    fn a_file_under_a_link_is_not_staged_and_nothing_is_written_through_the_link() {
        let root = Scratch::new("thru");
        let outside = Scratch::new("thru-outside");
        write(&outside.0, "b", "the real content\n");
        symlink(&outside.0, root.0.join("a")).unwrap();
        let st = Scratch::new("thru-stage");
        let dir = st.0.join("s");
        let files: Vec<String> = ["a", "a/b"].map(String::from).into();
        let r = stage(&root.0, &files, &dir);
        assert_eq!(
            fs::read_to_string(outside.0.join("b")).unwrap(),
            "the real content\n"
        );
        assert_eq!(fs::read_dir(&outside.0).unwrap().count(), 1);
        assert_eq!(r.unwrap(), 1);
        assert!(
            fs::symlink_metadata(dir.join("a"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    /// A stage that already holds a link where a directory is needed is an error naming the path, not a way out of the stage.
    #[test]
    fn a_link_in_the_stage_is_never_written_through() {
        let root = Scratch::new("stagelink");
        write(&root.0, "x/y.txt", "y\n");
        let st = Scratch::new("stagelink-stage");
        let out = Scratch::new("stagelink-out");
        let dir = st.0.join("s");
        fs::create_dir_all(&dir).unwrap();
        symlink(&out.0, dir.join("x")).unwrap();
        let e = stage(&root.0, &["x/y.txt".into()], &dir).unwrap_err();
        assert!(e.contains("x"), "{e}");
        assert_eq!(fs::read_dir(&out.0).unwrap().count(), 0);
    }

    /// A path under a link is reported back, not skipped quietly, and the count holds only what went into the stage.
    #[test]
    fn a_path_under_a_link_is_reported_as_not_scanned() {
        let root = Scratch::new("report");
        let outside = Scratch::new("report-outside");
        write(&outside.0, "x.txt", "x\n");
        write(&root.0, "real.txt", "r\n");
        symlink(&outside.0, root.0.join("a")).unwrap();
        let st = Scratch::new("report-stage");
        let files: Vec<String> = ["a", "a/x.txt", "real.txt"].map(String::from).into();
        let s = stage(&root.0, &files, &st.0.join("s")).unwrap();
        assert_eq!(s.files, 2);
        assert_eq!(s.skipped.len(), 1, "{:?}", s.skipped);
        assert!(s.skipped[0].starts_with("secrets: a/x.txt: under the link a,"));
        assert!(s.skipped[0].ends_with("not scanned"));
    }

    /// A directory named `.git` is never copied, at any depth; the files beside it are, and they are what is counted.
    #[test]
    fn a_dot_git_directory_is_never_staged() {
        let root = Scratch::new("dotgit");
        write(&root.0, "mod/src/lib.txt", "lib\n");
        write(&root.0, "mod/.git/config", "[core]\n");
        write(&root.0, "mod/inner/.git/HEAD", "ref\n");
        write(&root.0, "mod/inner/keep.txt", "keep\n");
        let st = Scratch::new("dotgit-stage");
        let dir = st.0.join("s");
        let s = stage(&root.0, &["mod".into()], &dir).unwrap();
        assert_eq!(s.files, 2);
        assert!(dir.join("mod/src/lib.txt").is_file());
        assert!(dir.join("mod/inner/keep.txt").is_file());
        assert!(!dir.join("mod/.git").exists());
        assert!(!dir.join("mod/inner/.git").exists());
    }

    #[test]
    fn a_file_that_cannot_be_staged_is_an_error_naming_it() {
        let root = Scratch::new("fail");
        write(&root.0, "ok.txt", "x\n");
        let st = Scratch::new("fail-stage");
        let e = stage(
            &root.0,
            &["ok.txt".into(), "gone/missing.txt".into()],
            &st.0.join("s"),
        )
        .unwrap_err();
        assert!(e.contains("gone/missing.txt"), "{e}");
        let e = stage(&root.0, &["../escape".into()], &st.0.join("t")).unwrap_err();
        assert!(e.contains("../escape"), "{e}");
    }

    /// Finding GATE-42: a name no `String` can hold reaches the scan by its bytes, and every check of `stage` holds for it
    /// — the copy, the link that is no part of the tree, the path that leaves the repository — each one named escaped.
    #[test]
    fn a_name_that_is_not_utf8_is_staged_and_reported_by_its_bytes() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let bytes = |b: &[u8]| OsString::from_vec(b.to_vec());
        let root = Scratch::new("raw");
        fs::write(root.0.join(bytes(b"bad\xff.txt")), "raw name\n").unwrap();
        let st = Scratch::new("raw-stage");
        let dir = st.0.join("s");
        let s = stage_raw(&root.0, &[bytes(b"bad\xff.txt")], &dir).unwrap();
        assert_eq!(s.files, 1);
        assert_eq!(s.skipped, Vec::<String>::new());
        assert_eq!(
            fs::read_to_string(dir.join(bytes(b"bad\xff.txt"))).unwrap(),
            "raw name\n"
        );
        // an ancestor that is a link: reported, not staged, and nothing written through the link
        let outside = Scratch::new("raw-outside");
        fs::write(outside.0.join("in.txt"), "in\n").unwrap();
        symlink(&outside.0, root.0.join(bytes(b"dir\xff"))).unwrap();
        let s = stage_raw(&root.0, &[bytes(b"dir\xff/in.txt")], &dir).unwrap();
        assert_eq!(s.files, 0);
        assert_eq!(s.skipped.len(), 1, "{:?}", s.skipped);
        assert!(
            s.skipped[0].starts_with("secrets: \"dir\\xFF/in.txt\": under the link \"dir\\xFF\","),
            "{:?}",
            s.skipped
        );
        assert!(s.skipped[0].ends_with("not scanned"), "{:?}", s.skipped);
        // out of the repository, in either direction: a refusal that names the bytes
        let e = stage_raw(&root.0, &[bytes(b"/abs\xff.txt")], &dir).unwrap_err();
        assert!(e.contains("\"/abs\\xFF.txt\""), "{e}");
        let e = stage_raw(&root.0, &[bytes(b"../\xffescape")], &dir).unwrap_err();
        assert!(e.contains("\"../\\xFFescape\""), "{e}");
        assert_eq!(fs::read_dir(&outside.0).unwrap().count(), 1);
        assert!(
            bytes(b"bad\xff.txt").as_os_str().as_bytes().contains(&0xff),
            "the fixture is not a name that is not UTF-8"
        );
    }

    // --- config_problem tests ---

    #[test]
    fn config_problem_no_extend_table() {
        let toml = "[allowlist]\npaths = ['''^evidence/''']\n";
        assert_eq!(config_problem(toml), None);
    }

    #[test]
    fn config_problem_use_default_only() {
        let toml = "[extend]\nuseDefault = true\n\n[allowlist]\ndescription = \"x\"\n";
        assert_eq!(config_problem(toml), None);
    }

    #[test]
    fn config_problem_relative_path_double_quotes() {
        let toml = "[extend]\npath = \"./extra.toml\"\nuseDefault = true\n";
        let msg = config_problem(toml).unwrap();
        assert!(msg.contains("path = \"./extra.toml\""), "{msg}");
        assert!(msg.contains("is relative"), "{msg}");
    }

    #[test]
    fn config_problem_relative_path_single_quotes() {
        let toml = "[extend]\npath = 'relative/config.toml'\n";
        let msg = config_problem(toml).unwrap();
        assert!(msg.contains("path = \"relative/config.toml\""), "{msg}");
    }

    #[test]
    fn config_problem_relative_path_extra_spaces() {
        let toml = "[extend]\n  path   =    \"./sub/x.toml\"\n";
        let msg = config_problem(toml).unwrap();
        assert!(msg.contains("path = \"./sub/x.toml\""), "{msg}");
    }

    #[test]
    fn config_problem_absolute_path_is_fine() {
        let toml = "[extend]\npath = \"/opt/gitleaks/extra.toml\"\nuseDefault = true\n";
        assert_eq!(config_problem(toml), None);
    }

    #[test]
    fn config_problem_path_in_another_table_is_ignored() {
        let toml = "[extend]\nuseDefault = true\n[allowlist]\npaths = ['''^evidence/''']\n[[rules]]\npath = \"relative.rs\"\n";
        assert_eq!(config_problem(toml), None);
    }

    #[test]
    fn config_problem_commented_out_path_is_ignored() {
        let toml = "[extend]\n# path = \"x.toml\"\nuseDefault = true\n";
        assert_eq!(config_problem(toml), None);
    }

    #[test]
    fn config_problem_unreadable_value_is_flagged() {
        let toml = "[extend]\npath =\nuseDefault = true\n";
        let msg = config_problem(toml).unwrap();
        assert!(msg.contains("is relative"), "{msg}");
    }

    #[test]
    fn config_problem_unterminated_quote_is_flagged() {
        let toml = "[extend]\npath = \"./never-closed.toml\nuseDefault = true\n";
        let msg = config_problem(toml).unwrap();
        assert!(msg.contains("is relative"), "{msg}");
    }

    #[test]
    fn config_problem_path_without_equals_is_flagged() {
        let toml = "[extend]\npath\nuseDefault = true\n";
        let msg = config_problem(toml).unwrap();
        assert!(msg.contains("is relative"), "{msg}");
    }

    #[test]
    fn config_problem_spaced_header_is_recognised() {
        let toml = "[ extend ]\npath = \"./x.toml\"\n";
        let msg = config_problem(toml).unwrap();
        assert!(msg.contains("path = \"./x.toml\""), "{msg}");
    }

    #[test]
    fn config_problem_header_with_trailing_comment_is_recognised() {
        let toml = "[extend] # the extend table\npath = 'y.toml'\n";
        let msg = config_problem(toml).unwrap();
        assert!(msg.contains("path = \"y.toml\""), "{msg}");
    }

    #[test]
    fn config_problem_real_repo_config_has_no_problem() {
        // CARGO_MANIFEST_DIR is tools/ci/lucina-ci; three levels up is the repo root.
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let root = manifest
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .unwrap();
        let toml = fs::read_to_string(root.join(".gitleaks.toml")).unwrap();
        assert_eq!(config_problem(&toml), None);
    }
}
