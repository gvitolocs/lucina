//! The redraw-time histogram (`rules::bucket`, shown by SITE LOOK): every edge lands in the bucket above it, the
//! bucket never goes down as the time goes up, and the last bucket holds everything from 256 ms.

use fortuna_look::rules::{bucket, EDGES};

const EDGE_US: [u32; EDGES] = [
    500, 1000, 2000, 4000, 8000, 16000, 32000, 64000, 128000, 256000,
];

#[test]
fn edges_open_the_next_bucket() {
    for (k, &e) in EDGE_US.iter().enumerate() {
        assert_eq!(bucket(e - 1), k, "just below {e}");
        assert_eq!(bucket(e), k + 1, "at {e}");
    }
    assert_eq!(bucket(0), 0);
    assert_eq!(bucket(u32::MAX), EDGES);
}

#[test]
fn never_goes_down_as_the_time_goes_up() {
    let mut last = 0;
    for us in (0..400_000).step_by(37) {
        let b = bucket(us);
        assert!(b >= last, "{us} us fell to bucket {b} after {last}");
        last = b;
    }
}
