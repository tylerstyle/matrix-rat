use super::language;
use crate::rich::tests::texts;
use crate::rich::{EMOTICON_PLACEHOLDER, from_html};
use crate::text::width;

#[test]
fn code_language_tags_are_checked_and_trailing_newlines_kept_once() {
    for (class, expected) in [
        ("language-c++", Some("c++")),
        ("foo language-py bar", Some("py")),
        ("language-", None),
        ("language-a b", Some("a")),
        ("language-x\u{202e}y", None),
        ("hljs", None),
    ] {
        assert_eq!(language(class).as_deref(), expected, "{class}");
    }
    // Only the one newline that ends the block is not content.
    let rich = from_html("<pre><code>a\n\n</code></pre>");
    assert_eq!(rich.code_blocks[0].text, "a\n");
}

#[test]
fn a_custom_emoji_is_known_by_its_name_when_its_mark_was_cleaned_away() {
    // What the SDK leaves of one: no `data-mx-emoticon`.
    let rich = from_html(
        "hello <img src=\"mxc://e.org/x\" alt=\":ratwave:\" title=\":ratwave:\" height=\"32\"> there",
    );
    let text: String = rich.lines[0]
        .segments
        .iter()
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(text, "hello :ratwave: there");
    // An ordinary picture in a message is still not shown.
    for html in [
        "a <img src=\"mxc://e.org/x\" alt=\"a photo\"> b",
        "a <img src=\"mxc://e.org/x\" alt=\"::\"> b",
        "a <img src=\"mxc://e.org/x\" alt=\":two words:\"> b",
        "a <img src=\"mxc://e.org/x\"> b",
    ] {
        let rich = from_html(html);
        let text: String = rich.lines[0]
            .segments
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(text, "a b", "{html}");
    }
}

#[test]
fn a_hostile_custom_emoji_name_is_cleaned_and_kept_short() {
    let rich = from_html(&format!(
        "<img data-mx-emoticon src=\"mxc://e.org/x\" alt=\"\u{1b}[31m{}\nevil\">",
        "a".repeat(500)
    ));
    let text = texts(&rich).concat();
    assert!(!text.contains('\u{1b}'), "{text:?}");
    assert!(!text.contains('\n'));
    assert!(
        text.starts_with(":[31maaa") && text.ends_with("…:"),
        "{text}"
    );
    assert!(width(&text) <= 34, "{text}");

    for html in [
        "<img data-mx-emoticon src=\"mxc://e.org/x\">",
        "<img data-mx-emoticon alt=\"::\" title=\"\u{200b}\">",
        "<img data-mx-emoticon alt=\"   \">",
    ] {
        assert_eq!(texts(&from_html(html)), [EMOTICON_PLACEHOLDER], "{html}");
    }
}
