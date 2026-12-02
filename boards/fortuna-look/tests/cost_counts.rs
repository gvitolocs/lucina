//! The draw-cost counters (`cost`, behind the `sample` feature) count what a fill and a blend write and read. The
//! counters are process-wide, so this is the only test of this binary: no other drawing runs beside it.

use fortuna_look::canvas::{Canvas, Rgba};
use fortuna_look::compose::{List, Op};
use fortuna_look::cost::{self, Kind};

fn index(k: Kind) -> usize {
    cost::KINDS.iter().position(|&x| x == k).unwrap()
}

#[test]
fn counts_what_a_fill_and_a_blend_write_and_read() {
    let mut px = vec![0x8000u16; 16 * 16];
    let mut cv = Canvas::new(&mut px, 16, 16, 16);
    let mut l = Box::new(List::new());
    cost::reset();
    l.push(Op::Fill(0, 0, 4, 3, Rgba::new(10, 20, 30, 255)), false);
    l.push(Op::Fill(2, 1, 4, 4, Rgba::new(10, 20, 30, 128)), false);
    l.paint_op(&mut cv, 0);
    l.paint_op(&mut cv, 1);
    let c = cost::snapshot();
    assert_eq!(c.calls[index(Kind::Fill)], 1);
    assert_eq!(c.written[index(Kind::Fill)], 12);
    assert_eq!(c.read[index(Kind::Fill)], 0);
    assert_eq!(c.calls[index(Kind::Blend)], 1);
    assert_eq!(c.written[index(Kind::Blend)], 16);
    assert_eq!(c.read[index(Kind::Blend)], 16);
    assert_eq!(c.total_written(), 28);
    assert_eq!(c.total_read(), 16);
    assert_eq!(c.weight(), 28 + 5 * 16);
    assert_eq!(Kind::of(&Op::Flatten), Kind::Fill);
    cost::reset();
    assert_eq!(cost::snapshot().total_calls(), 0);
}
