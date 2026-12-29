use super::{MIN_ACTIVITY_HIT_W, packed_item_hit_rects};

#[test]
fn packed_item_hit_rects_centres_single_short_item() {
    // "@2" alone centred at 41 wide sits at columns [19, 21).
    let rects = packed_item_hit_rects(&[(19, 2)], 0, 41);
    let (hx, hw) = rects[0].expect("hit rect");
    assert!(
        hw >= MIN_ACTIVITY_HIT_W,
        "width {hw} < {MIN_ACTIVITY_HIT_W}"
    );
    assert_eq!((hx, hw), (17, 6));
    // Centred on [19, 21): 2 cells left and 2 cells right of text.
    assert_eq!(hx + hw / 2, 20);
    assert!(hx <= 19 && hx + hw >= 21);
}

#[test]
fn packed_item_hit_rects_splits_gaps_without_overlap() {
    // Two adjacent short items separated by a 2-cell gap: [16, 18) and [20, 22).
    let rects = packed_item_hit_rects(&[(16, 2), (20, 2)], 0, 41);
    let (x0, w0) = rects[0].unwrap();
    let (x1, w1) = rects[1].unwrap();
    assert_eq!((x0, w0), (14, 5));
    assert_eq!((x1, w1), (19, 5));
    assert!(x0 + w0 <= x1, "adjacent rects must not overlap");

    // Three adjacent short items: middle item cannot exceed gap midpoints.
    let three = packed_item_hit_rects(&[(10, 2), (14, 2), (18, 2)], 0, 41);
    let (a0, aw0) = three[0].unwrap();
    let (a1, aw1) = three[1].unwrap();
    let (a2, aw2) = three[2].unwrap();
    assert_eq!((a0, aw0), (8, 5));
    assert_eq!((a1, aw1), (13, 4));
    assert_eq!((a2, aw2), (17, 5));
    assert!(a0 + aw0 <= a1 && a1 + aw1 <= a2);
}

#[test]
fn packed_item_hit_rects_clamps_to_row_edges() {
    // Item flush with left edge.
    let left = packed_item_hit_rects(&[(0, 2)], 0, 41);
    assert_eq!(left[0], Some((0, 5)));

    // Item flush with right edge.
    let right = packed_item_hit_rects(&[(39, 2)], 0, 41);
    assert_eq!(right[0], Some((36, 5)));

    // Row narrower than MIN_ACTIVITY_HIT_W clamps to the row.
    let tiny = packed_item_hit_rects(&[(2, 2)], 2, 5);
    assert_eq!(tiny[0], Some((2, 3)));

    // Monitor left area capped before right-side buttons (row_right = 20).
    let mon = packed_item_hit_rects(&[(1, 2), (18, 2)], 0, 20);
    let (m0x, m0w) = mon[0].unwrap();
    let (m1x, m1w) = mon[1].unwrap();
    assert!(m0x == 0 && m0x + m0w <= m1x && m1x + m1w == 20);
}
