//! The division-free blend equals the division it replaced, for every input.

use fortuna_look::canvas::Rgba;
use fortuna_look::rules::{round255, MAX_BLEND};

#[test]
fn round255_is_the_rounded_division() {
    for x in 0..=MAX_BLEND {
        assert_eq!(round255(x), (x + 127) / 255, "x = {x}");
    }
}

#[test]
fn over_equals_the_division_for_every_f_b_a() {
    for f in 0..=255u32 {
        for b in 0..=255u32 {
            for a in 0..=255u32 {
                let want = ((f * a + b * (255 - a) + 127) / 255) as u8;
                let got = Rgba::new(f as u8, 0, 0, a as u8).over(Rgba::new(b as u8, 0, 0, 255));
                assert_eq!(got.r, want, "f={f} b={b} a={a}");
            }
        }
    }
}
