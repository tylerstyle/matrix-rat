use super::beside_pill;

#[test]
fn the_words_beside_a_pill_get_shorter_before_the_pill_goes() {
    let words = |room| beside_pill(" ", ("Update available", "New build"), " Reload ", room);
    for (room, said) in [
        (27, Some(" Update available  ")),
        (26, Some(" New build  ")),
        (20, Some(" New build  ")),
        (19, Some(" New build ")),
        (18, Some(" New bui… ")),
        (11, Some(" … ")),
        (10, Some("")),
        (8, Some("")),
        (7, None),
    ] {
        assert_eq!(words(room).as_deref(), said, "{room} columns");
    }
}
