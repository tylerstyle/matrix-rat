use super::wrap;
use crate::rich::tests::rows;
use crate::rich::{EMOTE_BOX, Rich, Segment, from_html};
use crate::text::width;

#[test]
fn wrapping_keeps_prefixes_and_widths() {
    assert_eq!(
        rows("<blockquote>one two three four</blockquote>", 11),
        ["┃ one two", "┃ three", "┃ four"]
    );
    assert_eq!(
        rows("<ol><li>alpha beta gamma</li></ol>", 10),
        ["1. alpha", "   beta", "   gamma"]
    );
    assert_eq!(rows("<pre>abcdefgh</pre>", 4), ["abcd", "efgh"]);
    for max in 1..20 {
        for row in wrap(
            &from_html(
                "<blockquote>日本語 <b>bold</b> wörds 🐀 and <code>code</code></blockquote>",
            ),
            max,
        ) {
            let total =
                width(&row.prefix) + row.segments.iter().map(|s| width(&s.text)).sum::<usize>();
            assert!(total <= max.max(4), "{max}: {:?} {row:?}", row.prefix);
        }
    }
}

#[test]
fn a_custom_emoji_picture_takes_two_cells_and_its_name_until_then() {
    let html = "hi <img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":blobcat:\"> there";
    let mut rich = from_html(html);
    let shown = |rich: &Rich, max: usize| -> Vec<String> {
        wrap(rich, max)
            .iter()
            .map(|r| r.segments.iter().map(|s| s.text.as_str()).collect())
            .collect()
    };
    // Not there yet: its name, as before.
    assert_eq!(shown(&rich, 40), ["hi :blobcat: there"]);
    assert!(
        wrap(&rich, 40)[0]
            .segments
            .iter()
            .all(|s| s.emote_box().is_none())
    );

    rich.emotes[0].picture = true;
    let rows = wrap(&rich, 40);
    assert_eq!(shown(&rich, 40), [format!("hi {EMOTE_BOX} there")]);
    let boxes: Vec<usize> = rows[0]
        .segments
        .iter()
        .filter_map(Segment::emote_box)
        .collect();
    assert_eq!(boxes, [0]);
    // The two cells are never split, and are not taken for space at a row's end.
    assert_eq!(
        shown(&rich, 5),
        [format!("hi {EMOTE_BOX}"), "there".to_owned()]
    );
    let narrow = wrap(&rich, 4);
    assert_eq!(shown(&rich, 4)[0], "hi");
    assert_eq!(narrow[1].segments[0].emote_box(), Some(0));
    for max in 1..20 {
        for row in wrap(&rich, max) {
            let total: usize = row.segments.iter().map(|s| width(&s.text)).sum();
            assert!(total <= max, "{max}: {row:?}");
        }
    }
    // Where not even two cells fit, the name is shown, cut like any word.
    assert!(shown(&rich, 1).concat().contains("blobcat"));
}

#[test]
fn wrap_never_orphans_closing_punctuation_even_across_inline_formatting() {
    assert_eq!(
        rows("No, it is native in the homeserver now.", 38),
        ["No, it is native in the homeserver", "now."]
    );
    assert_eq!(
        rows(
            "Back-pagination also survives restarts, which is a big deal",
            38
        ),
        [
            "Back-pagination also survives",
            "restarts, which is a big deal",
        ]
    );
    // Inline formatting boundary right before closing punctuation (`<b>now</b>.`).
    assert_eq!(
        rows(
            "No, it is native in the homeserver <strong>now</strong>.",
            38
        ),
        ["No, it is native in the homeserver", "now."]
    );
}

#[test]
fn wrap_overlong_grouped_word_plus_punct_falls_back_to_parts() {
    // Word fits exact row width (11) but word + `.` is 12 > 11.
    assert_eq!(
        rows("see abcdefghijk. x", 11),
        ["see", "abcdefghijk", ". x"]
    );
    assert_eq!(
        rows("see <strong>abcdefghijk</strong>. x", 11),
        ["see", "abcdefghijk", ". x"]
    );
    assert_eq!(rows("abcdefghijk. x", 11), ["abcdefghijk", ". x"]);
    assert_eq!(rows("abcdefghij?! x", 11), ["abcdefghij?", "! x"]);
    assert_eq!(
        rows("see abcdefghij?! x", 11),
        ["see", "abcdefghij?", "! x"]
    );
    // Bare overlong word (12 > 11): unchanged grapheme-split behaviour.
    assert_eq!(rows("see abcdefghijkl", 11), ["see abcdefg", "hijkl"]);
    assert_eq!(rows("abcdefghijkl", 11), ["abcdefghijk", "l"]);
}
