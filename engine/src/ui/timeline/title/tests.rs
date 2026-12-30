use super::timeline_title;
use crate::text::width;

#[test]
fn timeline_title_keeps_via_label_at_narrow_widths() {
    let signal = vec!["Signal".to_owned()];
    let both = vec!["Signal".to_owned(), "IRC".to_owned()];

    assert_eq!(timeline_title("@", "Alice", &[], false, 40), "@Alice");
    assert_eq!(timeline_title("#", "rust", &[], true, 40), "Thread · #rust");
    assert_eq!(
        timeline_title("@", "Alice", &signal, false, 40),
        "@Alice · via Signal"
    );
    assert_eq!(
        timeline_title("#", "ops", &both, false, 40),
        "#ops · via Signal, IRC"
    );
    assert_eq!(
        timeline_title("@", "Alice", &signal, true, 40),
        "Thread · @Alice · via Signal"
    );

    // Phone width: room name shortens first so " · via Signal" stays intact.
    let narrow = timeline_title("@", "A Very Long Contact Name", &signal, false, 24);
    assert!(narrow.ends_with(" · via Signal"), "{narrow:?}");
    assert!(narrow.starts_with('@'), "{narrow:?}");
    assert!(width(&narrow) <= 24, "{narrow:?}");

    // Narrow thread title still preserves " · via Signal".
    let narrow_thread = timeline_title("#", "engineering-updates", &signal, true, 30);
    assert!(narrow_thread.starts_with("Thread · #"), "{narrow_thread:?}");
    assert!(
        narrow_thread.ends_with(" · via Signal"),
        "{narrow_thread:?}"
    );
    assert!(width(&narrow_thread) <= 30, "{narrow_thread:?}");

    // Extremely small budget never exceeds max_width.
    for max in [0, 4, 8, 12] {
        let tiny = timeline_title("@", "Alice", &signal, false, max);
        assert!(width(&tiny) <= max, "{max}: {tiny:?}");
    }
}
