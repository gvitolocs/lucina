//! Every sample screen as two numbers: what `sample::render` paints straight into a pair of buffers, hashed. A row
//! differs only when a look change moved a pixel, and the failure prints the whole current table, so an intended
//! change is a paste. The screens themselves are held by the contrast and compose tests; this pins the pixels.

use fortuna_look::canvas::Canvas;
use fortuna_look::sample;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a 64 over the buffer, one RGB555 pixel as its two bytes, little-endian.
fn hash(px: &[u16]) -> u64 {
    let mut h = FNV_OFFSET;
    for p in px {
        for b in p.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
    }
    h
}

/// The screen pair painted directly: no display list, no compose, the buffers cleared to black (0x8000) first.
fn painted(name: &str) -> (Vec<u16>, Vec<u16>) {
    let px = sample::W * sample::H;
    let (mut tp, mut bp) = (vec![0x8000u16; px], vec![0x8000u16; px]);
    {
        let (w, h) = (sample::W as i32, sample::H as i32);
        let mut tc = Canvas::new(&mut tp, w, h, w);
        let mut bc = Canvas::new(&mut bp, w, h, w);
        sample::render(name, &mut tc, &mut bc);
    }
    (tp, bp)
}

/// (screen, top hash, bottom hash), in the order SCREENS then STEPS.
const GOLDEN: &[(&str, u64, u64)] = &[
    ("1-home", 0x00721a6b5491290e, 0xf565b66601beed99),
    ("1-home-transfer", 0xfdfd484da206eef7, 0xf2b6a2ca6b6da631),
    ("1-home-trouble", 0x1ea64a9a67054fde, 0xf2b6a2ca6b6da631),
    ("1-home-pin", 0x00721a6b5491290e, 0xe5a95547f862f6bd),
    ("1-home-download", 0x60f106791aaf6693, 0xf2b6a2ca6b6da631),
    ("1-home-test", 0x00721a6b5491290e, 0x82b4bc4543374ab7),
    ("1-home-new", 0x00721a6b5491290e, 0x0c2444bf330192a7),
    ("1-home-worst", 0x3c9cb4c49b2551b0, 0xf2b6a2ca6b6da631),
    ("2-games", 0x398fa768971736c9, 0x41a611eb0ace77ed),
    ("2-games-next", 0x6b9946e31985046a, 0xc0e3b5234c8b8ca0),
    ("2-games-filter", 0xc3b934e4d3e47246, 0x690959811834b884),
    ("3-search", 0x9b4487c67d02083f, 0xfc426d593d179d04),
    ("4-files-root", 0x5bdb8e5052d5a63a, 0xc2cba6179324f217),
    ("4-files-games", 0x105098aba4a8bf98, 0x433ed0694fa4abd2),
    ("4-files-drive", 0x987028364053eeed, 0x7ed5ec2154d6ba3e),
    ("4-files-drive-get", 0x18df6b5c62aca9b0, 0x345698124fa79115),
    (
        "4-files-drive-empty",
        0x53f5d76daeef6c6c,
        0xec8814a7950e7fba,
    ),
    (
        "4-files-drive-games",
        0x61a98bc718623fdb,
        0x69b813a7036f0520,
    ),
    ("4-files-search-sd", 0xfba076e4660e99f1, 0xf1f596b0f820ec87),
    (
        "4-files-search-drive",
        0x55b596f5b60cb7d5,
        0x598086e61109043c,
    ),
    ("5-system", 0xd14cede3607e0438, 0xf5d79711560d7138),
    ("6-launch", 0xc3b934e4d3e47246, 0x614caaa45028a08b),
    ("6-cant-start", 0xc3b934e4d3e47246, 0x4693ca6fec2af535),
    ("6-cant-open", 0x3484a3f39713a49c, 0xdf5b71b825093e60),
    ("6-restart", 0xd14cede3607e0438, 0x3cc270d81356c4fd),
    ("7-boot", 0xa04ca603cc6fb084, 0x6d36e433fc352325),
    ("8-lucina", 0xb82f94b618a776c9, 0xeccce675c65a1ba5),
    ("2-games-down", 0x90d18b245ddbac40, 0x3a83bbbd8e276438),
    ("3-search-p", 0x5863bd2af82df39e, 0xe07674159ddb68f0),
    ("3-search-po", 0xcbf7fa4f5e057ed7, 0x345076317923e0bf),
    ("3-search-pok", 0x3fd5a19aafe1f144, 0x1bea5ab01fa71ea2),
    ("4-files-scrolled", 0x42c538005cacd02b, 0xb0896990ac753fdc),
];

/// SCREENS and STEPS in the order the table holds them.
fn names() -> Vec<&'static str> {
    sample::SCREENS
        .iter()
        .chain(sample::STEPS.iter())
        .copied()
        .collect()
}

/// The rows written the way GOLDEN reads, ready to paste.
fn source(rows: &[(&str, u64, u64)]) -> String {
    let mut s = String::from("const GOLDEN: &[(&str, u64, u64)] = &[\n");
    for (n, t, b) in rows {
        s.push_str(&format!("    ({n:?}, 0x{t:016x}, 0x{b:016x}),\n"));
    }
    s.push_str("];");
    s
}

#[test]
fn every_sample_screen_matches_its_golden_hash() {
    let mut actual = Vec::new();
    for name in names() {
        let (t, b) = painted(name);
        actual.push((name, hash(&t), hash(&b)));
    }
    assert_eq!(
        GOLDEN.len(),
        actual.len(),
        "the table is not one row per sample screen ({} vs {}):\n{}",
        GOLDEN.len(),
        actual.len(),
        source(&actual)
    );
    for (row, (name, _, _)) in GOLDEN.iter().zip(actual.iter()) {
        assert_eq!(
            row.0,
            *name,
            "the table is out of order, should be:\n{}",
            source(&actual)
        );
    }
    let mut bad = Vec::new();
    for ((name, gt, gb), (_, t, b)) in GOLDEN.iter().zip(actual.iter()) {
        if *gt != *t {
            bad.push(format!("{name} top: 0x{gt:016x}, now 0x{t:016x}"));
        }
        if *gb != *b {
            bad.push(format!("{name} bottom: 0x{gb:016x}, now 0x{b:016x}"));
        }
    }
    assert!(
        bad.is_empty(),
        "golden hashes differ for:\n{}\n\nthe current pixels:\n{}",
        bad.join("\n"),
        source(&actual)
    );
}
