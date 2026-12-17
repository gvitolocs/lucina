//! `lucina-initramfs overlay <in.cpio[.gz]> <out.cpio.gz> <dir>...`: the archive with each directory's tree added
//! on top (later directories win). `lucina-initramfs mk <out.cpio.gz> [--dev NAME,c|b,MAJOR,MINOR,MODE]...
//! <dir>...`: a new archive from the directories, with the named device nodes in it — a kernel with no
//! `devtmpfs` needs `/dev/console` from the archive, because PID 1 opens it before `/init` runs.
//! `lucina-initramfs list <archive>` prints mode, size (or major,minor for a node) and path of each entry.

use std::{path::Path, process::ExitCode};

use lucina_initramfs::{NodeKind, node};

/// `dev/console,c,5,1,620` as an entry. Mode is octal, as `mknod` takes it.
fn dev_entry(spec: &str) -> Result<lucina_initramfs::Entry, String> {
    let mut it = spec.split(',');
    let mut take = |what: &str| it.next().ok_or(format!("--dev {spec}: {what} is missing"));
    let name = take("name")?;
    let kind = match take("type")?.to_ascii_lowercase().as_str() {
        "c" => NodeKind::Char,
        "b" => NodeKind::Block,
        other => return Err(format!("--dev {spec}: type {other:?} is neither c nor b")),
    };
    let number = |s: &str, what: &str| -> Result<u32, String> {
        s.trim()
            .parse()
            .map_err(|_| format!("--dev {spec}: {what} {s} is not a number"))
    };
    let major = number(take("major")?, "major")?;
    let minor = number(take("minor")?, "minor")?;
    let mode_s = take("mode")?;
    let mode = u32::from_str_radix(mode_s, 8)
        .map_err(|_| format!("--dev {spec}: mode {mode_s} is not octal"))?;
    if mode & !0o777 != 0 {
        return Err(format!("--dev {spec}: mode {mode_s} has type bits in it"));
    }
    Ok(node(name, kind, major, minor, mode))
}

fn run(args: &[String]) -> Result<(), String> {
    match args {
        [cmd, input, output, dirs @ ..] if cmd == "overlay" && !dirs.is_empty() => {
            let bytes = std::fs::read(input).map_err(|e| format!("{input}: {e}"))?;
            let mut entries =
                lucina_initramfs::read_archive(&bytes).map_err(|e| format!("{input}: {e}"))?;
            for dir in dirs {
                let tree = lucina_initramfs::tree_entries(Path::new(dir))
                    .map_err(|e| format!("{dir}: {e}"))?;
                entries = lucina_initramfs::overlay(entries, tree);
            }
            let out = lucina_initramfs::write_gzip(&entries).map_err(|e| e.to_string())?;
            std::fs::write(output, out).map_err(|e| format!("{output}: {e}"))
        }
        [cmd, output, rest @ ..] if cmd == "mk" => {
            // Nodes come first, so a tree may replace one by shipping a file of the same path.
            let mut entries = Vec::new();
            let mut it = rest.iter();
            while let Some(arg) = it.next() {
                if arg == "--dev" {
                    entries.push(dev_entry(it.next().ok_or("--dev needs a value")?)?);
                } else {
                    let tree = lucina_initramfs::tree_entries(Path::new(arg))
                        .map_err(|e| format!("{arg}: {e}"))?;
                    entries = lucina_initramfs::overlay(entries, tree);
                }
            }
            let out = lucina_initramfs::write_gzip(&entries).map_err(|e| e.to_string())?;
            std::fs::write(output, out).map_err(|e| format!("{output}: {e}"))
        }
        [cmd, input] if cmd == "list" => {
            let bytes = std::fs::read(input).map_err(|e| format!("{input}: {e}"))?;
            for e in lucina_initramfs::read_archive(&bytes).map_err(|e| format!("{input}: {e}"))? {
                let size = match e.mode & 0o170000 {
                    lucina_initramfs::S_IFCHR | lucina_initramfs::S_IFBLK => {
                        format!("{},{}", e.rdevmajor, e.rdevminor)
                    }
                    _ => e.data.len().to_string(),
                };
                println!("{:06o} {:>9} {}", e.mode, size, e.name);
            }
            Ok(())
        }
        _ => Err(
            "usage: lucina-initramfs overlay <in> <out.cpio.gz> <dir>... | mk <out.cpio.gz> \
             [--dev NAME,c|b,MAJOR,MINOR,MODE]... <dir>... | list <archive>"
                .into(),
        ),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lucina-initramfs: {e}");
            ExitCode::FAILURE
        }
    }
}
