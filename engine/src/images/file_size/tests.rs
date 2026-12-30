use super::{human_size, human_size_down, human_size_up, round_shown};

#[test]
fn sizes_read_well() {
    assert_eq!(human_size(0), "0 B");
    assert_eq!(human_size(999), "999 B");
    assert_eq!(human_size(1500), "1.5 kB");
    assert_eq!(human_size(34_000_000), "34 MB");
    assert_eq!(human_size(1_200_000), "1.2 MB");
}

/// In a refusal the size over a limit is rounded up and the limit down, so the two
/// never read the same, nor the size less: the browser's 100 MiB, a file just over
/// it and one of 105,000,000 bytes.
#[test]
fn a_size_over_a_limit_never_reads_as_the_limit() {
    let limit = crate::files::BROWSER_SEND_LIMIT;
    assert_eq!(limit, 104_857_600);
    assert_eq!(human_size(limit), "105 MB");
    assert_eq!(human_size_down(limit), "104 MB");
    assert_eq!(human_size_up(limit + 1), "105 MB");
    assert_eq!(human_size_up(105_000_000), "105 MB");
    assert_eq!(human_size_down(105_000_000), "105 MB");
    assert_eq!(human_size_up(105_000_001), "106 MB");
    // A tenth of the unit below ten of it; exact values stay as they are.
    assert_eq!(human_size_down(1999), "1.9 kB");
    assert_eq!(human_size_up(2000), "2.0 kB");
    assert_eq!(human_size_up(2001), "2.1 kB");
    assert_eq!(human_size_up(1100), "1.1 kB");
    assert_eq!(human_size_down(1100), "1.1 kB");
    assert_eq!(human_size_down(20 * 1024 * 1024), "20 MB");
    // Rounding up into the next digit or unit reads as it.
    assert_eq!(human_size_up(9_950_001), "10 MB");
    assert_eq!(human_size_up(999_500_001), "1.0 GB");
    assert_eq!(human_size_down(999_999_999), "999 MB");
    // Bytes are shown as they are; so are the largest sizes, without overflow.
    assert_eq!(human_size_up(999), "999 B");
    assert_eq!(human_size_down(999), "999 B");
    assert_eq!(human_size_up(0), "0 B");
    assert!(human_size_up(u64::MAX).ends_with(" GB"));
    assert!(human_size_down(u64::MAX).ends_with(" GB"));
    // Over the limit, at every size around the step: never the same, never less.
    for limit in [
        999,
        1000,
        1999,
        9_999,
        10_001,
        104_857_600,
        999_999_999,
        20_971_520,
    ] {
        for size in limit + 1..limit + 3000 {
            let (shown, most) = (round_shown(size, true), round_shown(limit, false));
            assert!(shown > most, "{size} over {limit}");
            assert_ne!(
                human_size_up(size),
                human_size_down(limit),
                "{size} over {limit}"
            );
        }
    }
}
