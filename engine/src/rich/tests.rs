use super::*;

pub(super) fn texts(rich: &Rich) -> Vec<String> {
    rich.lines
        .iter()
        .map(|l| {
            format!(
                "{}{}",
                l.prefix,
                l.segments
                    .iter()
                    .map(|s| s.text.as_str())
                    .collect::<String>()
            )
        })
        .collect()
}

pub(super) fn rows(html: &str, max: usize) -> Vec<String> {
    wrap(&from_html(html), max)
        .iter()
        .map(|r| {
            format!(
                "{}{}",
                r.prefix,
                r.segments
                    .iter()
                    .map(|s| s.text.as_str())
                    .collect::<String>()
            )
        })
        .collect()
}

#[test]
fn malformed_input_never_panics_and_keeps_text() {
    for html in [
        "a < b and c > d",
        "<b>unclosed",
        "</b>stray close",
        "<",
        "<<<>>>",
        "<a href=>x</a>",
        "<span data-mx-color=\"#zzzzzz\">x</span>",
        "&unknown; &#xZZ; &#99999999; &amp",
        "<p><ul><li>a</p></ul></li>",
        "<pre>",
        "tab\there",
    ] {
        let rich = from_html(html);
        let _ = wrap(&rich, 5);
        let _ = wrap(&rich, 1);
    }
    assert_eq!(texts(&from_html("a < b and c > d")), ["a < b and c > d"]);
    assert_eq!(texts(&from_html("<b>unclosed")), ["unclosed"]);
    assert_eq!(
        decode_entities("&unknown; &amp; &#65;&#x42;"),
        "&unknown; & AB"
    );
}

#[test]
fn control_characters_never_reach_the_screen() {
    for rich in [
        from_html("<b>a\u{1b}[2Jb</b>&#27;&#x1b;c\u{9b}d\u{202e}e<pre>x\ty\u{1b}[0m\rz</pre>"),
        from_html("<table><tr><th>h\u{1b}[31m1</th></tr><tr><td>v\u{202e}1\u{7}</td></tr></table>"),
        Rich::plain("a\u{1b}[2Jb\u{7}\tc\u{202e}d"),
    ] {
        for segment in rich.all_segments() {
            assert!(
                !segment
                    .text
                    .contains(|c: char| c.is_control() || c == '\u{202e}'),
                "{segment:?}"
            );
        }
    }
}

pub(super) fn wrapped_texts(rich: &Rich, max: usize) -> Vec<String> {
    wrap(rich, max)
        .into_iter()
        .map(|r| {
            let mut s = r.prefix;
            for seg in r.segments {
                s.push_str(&seg.text);
            }
            s
        })
        .collect()
}

#[test]
fn rich_limits_fall_back_to_plain_body() {
    let base = RichLimits {
        max_input_bytes: 256,
        max_segments: 32,
        max_links: 8,
        max_emotes: 8,
        max_format_depth: 16,
        max_lines: 16,
    };
    let fallback = "plain fallback";

    // Empty HTML falls back to plain body in Rich::of_with_limits.
    assert_eq!(
        texts(&Rich::of_with_limits(Some(""), fallback, base)),
        [fallback]
    );
    assert_eq!(texts(&Rich::of(Some(""), fallback)), [fallback]);

    // Input bytes limit.
    let input_cap = RichLimits {
        max_input_bytes: 12,
        ..base
    };
    assert_eq!(
        texts(&Rich::of_with_limits(
            Some("<p>hello world</p>"),
            fallback,
            input_cap
        )),
        [fallback]
    );

    // Segments limit (including table cell segments).
    let seg_cap = RichLimits {
        max_segments: 3,
        ..base
    };
    assert_eq!(
        from_html_checked("<b>a</b><i>b</i><u>c</u><s>d</s>", seg_cap),
        None
    );
    assert_eq!(
        texts(&Rich::of_with_limits(
            Some("<b>a</b><i>b</i><u>c</u><s>d</s>"),
            fallback,
            seg_cap
        )),
        [fallback]
    );
    assert_eq!(
        from_html_checked(
            "<table><tr><td>a</td><td>b</td><td>c</td><td>d</td></tr></table>",
            seg_cap
        ),
        None
    );

    // Links limit.
    let link_cap = RichLimits {
        max_links: 2,
        ..base
    };
    let links_html = r#"<a href="https://example.org/1">1</a> <a href="https://example.org/2">2</a> <a href="https://example.org/3">3</a>"#;
    assert_eq!(from_html_checked(links_html, link_cap), None);
    assert_eq!(
        texts(&Rich::of_with_limits(Some(links_html), fallback, link_cap)),
        [fallback]
    );

    // Emotes limit.
    let emote_cap = RichLimits {
        max_emotes: 1,
        ..base
    };
    let emotes_html = r#"<img data-mx-emoticon src="mxc://example.org/a" alt=":a:"><img data-mx-emoticon src="mxc://example.org/b" alt=":b:">"#;
    assert_eq!(from_html_checked(emotes_html, emote_cap), None);
    assert_eq!(
        texts(&Rich::of_with_limits(
            Some(emotes_html),
            fallback,
            emote_cap
        )),
        [fallback]
    );

    // Format depth limit.
    let depth_cap = RichLimits {
        max_format_depth: 3,
        ..base
    };
    assert_eq!(
        from_html_checked("<b><i><u><s>x</s></u></i></b>", depth_cap),
        None
    );
    assert_eq!(
        texts(&Rich::of_with_limits(
            Some("<b><i><u><s>x</s></u></i></b>"),
            fallback,
            depth_cap
        )),
        [fallback]
    );

    // Lines limit.
    let line_cap = RichLimits {
        max_lines: 2,
        ..base
    };
    assert_eq!(from_html_checked("a<br>b<br>c", line_cap), None);
    assert_eq!(
        texts(&Rich::of_with_limits(
            Some("a<br>b<br>c"),
            fallback,
            line_cap
        )),
        [fallback]
    );

    // Within limits parses formatted text normally.
    let ok = Rich::of_with_limits(Some("<p><b>hi</b></p>"), fallback, base);
    assert_eq!(texts(&ok), ["hi"]);
    assert!(ok.lines[0].segments[0].format.bold);
}
