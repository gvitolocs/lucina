# nds-bootstrap — vendored upstream source

| | |
|---|---|
| Project | nds-bootstrap — the loader that runs retail DS games from the DSi SD card |
| URL | https://github.com/DS-Homebrew/nds-bootstrap |
| Tag | `v2.17.0` |
| Commit | `b9044ff2e66d5a522f9678c185f421a603f97d7a` |
| Licence | GPL-3.0 — upstream's own `LICENSE` file sits beside this one and applies to this whole directory |
| Vendored | 2026-12-01, `git -C <clone> archive b9044ff2 \| tar -x -C third_party/nds-bootstrap` |
| Size | 2085 files, 14 MB |

## The rule

This directory is a **read-only oracle: never edited**. The port in `ndsboot/` copies its behaviour.

Nothing here is edited, reformatted, renamed or deleted by anything in LucinaOS — not a comment, not
a line ending. It is the reference a porter reads when the C is unclear, and the thing a Rust
behaviour is checked against. Where the port deliberately differs from upstream, the difference is
written in `ndsboot/README.md` and in the port, never here: an edited oracle stops being one.

## What was left out

Four paths and two files were removed from the exported tree. All of them are media or upstream's own
CI, none is read by the build:

| left out | what it is |
|---|---|
| `images/` | release art (4.6 MB) |
| `screenshots/` | old screenshots (6.7 MB) |
| `xcf/` | GIMP sources for the above (25 MB) |
| `.github/` | upstream's issue templates and workflows |
| `logo.png`, `logo_old.png` | logos |

47 files in total. Everything under `retail/`, `hb/`, and every top-level build file (`Makefile`,
`LICENSE`, `README.md`, `crowdin.yml`, `lzss.c`, `.gitignore`, `.gitattributes`) is vendored as is.

## Byte-identity, and why the commit is staged by hand

Every blob here is identical to upstream's blob at `b9044ff2`, byte for byte. Check a file with:

```sh
git -C <clone-of-upstream> show b9044ff2:retail/Makefile | cmp - third_party/nds-bootstrap/retail/Makefile
```

Upstream ships its own `.gitattributes` whose first rule is `* text=auto`, and that rule wins over
anything set higher in this repository, because git reads attributes from the deepest directory up.
A plain `git add` in this directory therefore normalises line endings: `lzss.c` is the one file here
that is text with CRLF, and git would have committed it with LF, changing the vendored bytes. So the
vendor commit was staged from the raw files (`git hash-object -w --no-filters`, then
`git update-index --index-info`) and verified against `git ls-tree -r b9044ff2` — every path, mode and
blob hash equal, with only the 47 removed files absent.

If you re-export this directory, stage it the same way. If you need to ask whether the tree still
matches upstream, that comparison is the check.
