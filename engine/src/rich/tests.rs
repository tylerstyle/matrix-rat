use super::*;

fn texts(rich: &Rich) -> Vec<String> {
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

fn rows(html: &str, max: usize) -> Vec<String> {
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
fn inline_formatting() {
    let rich =
        from_html("plain <strong>bold <em>both</em></strong> <del>gone</del> <code>x&lt;y</code>");
    assert_eq!(texts(&rich), ["plain bold both gone x<y"]);
    let s = &rich.lines[0].segments;
    assert!(!s[0].format.bold);
    assert!(s[1].format.bold && !s[1].format.italic);
    assert!(s[2].format.bold && s[2].format.italic);
    assert!(s.iter().any(|x| x.format.strike && x.text == "gone"));
    assert!(s.last().unwrap().format.code);
}

#[test]
fn blocks_breaks_and_whitespace() {
    // Two paragraphs are parted by a blank line, as a line break is not.
    assert_eq!(
        texts(&from_html("<p>one</p>\n<p>two<br>three</p>")),
        ["one", "", "two", "three"]
    );
    assert_eq!(texts(&from_html("a  \n  b")), ["a b"]);
    assert_eq!(texts(&from_html("a<br/><br/>b")), ["a", "", "b"]);
    assert_eq!(texts(&from_html("")), [""]);
    assert_eq!(texts(&from_html("<h1>Title</h1>text")), ["Title", "text"]);
}

#[test]
fn quotes_and_lists() {
    assert_eq!(
        texts(&from_html(
            "<blockquote><p>quoted</p><blockquote>deep</blockquote></blockquote>after"
        )),
        ["┃ quoted", "┃ ┃ deep", "after"]
    );
    assert_eq!(
        texts(&from_html(
            "<ul><li>a</li><li>b<ul><li>nested</li></ul></li></ul><ol start=\"3\"><li>x</li><li>y</li></ol>"
        )),
        ["• a", "• b", "  • nested", "3. x", "4. y"]
    );
}

/// A message typed with a blank line between its paragraphs (and Markdown in one of
/// them, so it was sent with HTML) was shown with the blank lines gone: `<p>` ended a
/// line but parted nothing. Every formatted message of more than one paragraph lost
/// them; one without formatting is sent as plain text and kept them.
#[test]
fn a_blank_line_typed_between_paragraphs_is_shown() {
    let rich = from_html(
        "<p>Verstehe.<br />\nDas verstehe ich wirklich.</p>\n<p>Heute fühlte sich \
         <em>anders</em> an. Irgendwie. Ich kann nicht sagen warum oder wie. Aber es ist \
         dennoch so gewesen.</p>\n<p>DANKE!!!!!</p>",
    );
    assert_eq!(
        texts(&rich),
        [
            "Verstehe.",
            "Das verstehe ich wirklich.",
            "",
            "Heute fühlte sich anders an. Irgendwie. Ich kann nicht sagen warum oder wie. \
             Aber es ist dennoch so gewesen.",
            "",
            "DANKE!!!!!",
        ]
    );
    let emphasised: Vec<&str> = rich.lines[3]
        .segments
        .iter()
        .filter(|s| s.format.italic)
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(emphasised, ["anders"]);
    // The blank lines are rows of their own when wrapped, too.
    assert_eq!(
        rows("<p>one two</p><p>three</p>", 5),
        ["one", "two", "", "three"]
    );
}

/// The blank line between two quoted paragraphs keeps the quote's bars; the one after
/// a quote is at the level outside it.
#[test]
fn quoted_paragraphs_keep_the_quote_bar_on_the_blank_line_between_them() {
    let html = "<blockquote>\n<p>a</p>\n<p>b</p>\n</blockquote>\n<p>after</p>";
    assert_eq!(texts(&from_html(html)), ["┃ a", "┃ ", "┃ b", "", "after"]);
    assert_eq!(rows(html, 10), ["┃ a", "┃ ", "┃ b", "", "after"]);
    assert_eq!(
        texts(&from_html(
            "<blockquote><blockquote><p>a</p><p>b</p></blockquote></blockquote>"
        )),
        ["┃ ┃ a", "┃ ┃ ", "┃ ┃ b"]
    );
}

/// Markdown goes on with a list item or a quote on the next line (`- a` then `after`
/// is one item), so a paragraph after a list or a quote is where a blank line was typed.
#[test]
fn a_paragraph_after_a_list_or_a_quote_is_parted_from_it() {
    assert_eq!(
        texts(&from_html("<ul>\n<li>a</li>\n</ul>\n<p>after</p>")),
        ["• a", "", "after"]
    );
    assert_eq!(
        texts(&from_html("<ol><li>a</li><li>b</li></ol><p>after</p>")),
        ["1. a", "2. b", "", "after"]
    );
    assert_eq!(
        texts(&from_html(
            "<blockquote>\n<p>q</p>\n</blockquote>\n<p>after</p>"
        )),
        ["┃ q", "", "after"]
    );
    // Only the quote that closed: the blank line is at the level around it.
    assert_eq!(
        texts(&from_html(
            "<blockquote><blockquote><p>q</p></blockquote><p>after</p></blockquote>"
        )),
        ["┃ ┃ q", "┃ ", "┃ after"]
    );
    assert_eq!(
        texts(&from_html(
            "<blockquote><blockquote><p>q</p></blockquote></blockquote><p>after</p>"
        )),
        ["┃ ┃ q", "", "after"]
    );
    // A list inside an item, then more of that item.
    assert_eq!(
        texts(&from_html(
            "<ul><li><p>a</p><ul><li>b</li></ul><p>c</p></li></ul>"
        )),
        ["• a", "  • b", "", "  c"]
    );
    // A closing tag with nothing open is not a list or a quote that ended.
    assert_eq!(
        texts(&from_html("<p>a</p>x</ul></blockquote><p>b</p>")),
        ["a", "x", "b"]
    );
    assert_eq!(texts(&from_html("<p>a</p>x</ul><p>b</p>")), ["a", "x", "b"]);
    assert_eq!(texts(&from_html("<p>a</p>x</ol><p>b</p>")), ["a", "x", "b"]);
}

/// Only a paragraph (or an item's text) takes the next line in, so only after a list
/// or a quote that ended with one does a paragraph mean a typed blank line. After one
/// that ended with code, a heading, a rule, a table or nothing it comes either way.
#[test]
fn a_list_or_a_quote_ending_with_code_a_heading_a_rule_a_table_or_nothing_is_not_parted() {
    assert_eq!(
        texts(&from_html(
            "<blockquote>\n<pre><code>x\n</code></pre>\n</blockquote>\n<p>after</p>"
        )),
        ["┃ x", "after"]
    );
    assert_eq!(
        texts(&from_html(
            "<ul>\n<li>\n<h1>T</h1>\n</li>\n</ul>\n<p>after</p>"
        )),
        ["• T", "after"]
    );
    assert_eq!(
        texts(&from_html("<blockquote><p>a</p><hr></blockquote><p>b</p>")),
        ["┃ a", "┃ ───", "b"]
    );
    let table = from_html("<ul><li><table><tr><td>x</td></tr></table></li></ul><p>b</p>");
    assert_eq!(table.lines.len(), 2);
    assert_eq!(table.lines[0].table, Some(0));
    let table =
        from_html("<blockquote><p>a</p><table><tr><td>x</td></tr></table></blockquote><p>b</p>");
    assert_eq!(table.lines.len(), 3);
    assert_eq!(table.lines[1].table, Some(0));
    assert_eq!(
        texts(&from_html(
            "<p>a</p>\n<blockquote>\n</blockquote>\n<p>b</p>"
        )),
        ["a", "b"]
    );
    assert_eq!(
        texts(&from_html("<p>a</p><ul><li></li></ul><p>b</p>")),
        ["a", "b"]
    );
    assert_eq!(texts(&from_html("<p>a</p><ul></ul><p>b</p>")), ["a", "b"]);
    assert_eq!(texts(&from_html("<p>a</p><ol></ol><p>b</p>")), ["a", "b"]);
    assert_eq!(
        texts(&from_html("<ul><li>a</li><li></li></ul><p>b</p>")),
        ["• a", "b"]
    );
    // What counts is the last block: a paragraph after code, or the text of an item
    // inside a quote, still takes the next line in.
    assert_eq!(
        texts(&from_html(
            "<ul><li><pre><code>x\n</code></pre><p>y</p></li></ul><p>b</p>"
        )),
        ["• x", "  y", "", "b"]
    );
    assert_eq!(
        texts(&from_html(
            "<blockquote><ul><li>a</li></ul></blockquote><p>b</p>"
        )),
        ["┃ • a", "", "b"]
    );
    // A custom emoji is such text.
    assert_eq!(
        texts(&from_html(
            "<ul><li><img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":x:\"></li>\
             </ul><p>b</p>"
        )),
        ["• :x:", "", "b"]
    );
    // Text that ends a table left open is such text too.
    assert_eq!(
        texts(&from_html(
            "<blockquote><table><tr><td>x</td></tr>y</blockquote><p>b</p>"
        ))[1..],
        ["┃ y", "", "b"]
    );
}

/// `> a`, a blank line, `> b`: without the blank line it would be one quote. The blank
/// line between them is outside both, so it has no bar of theirs.
#[test]
fn two_quotes_in_a_row_are_parted_by_a_blank_line_without_their_bars() {
    assert_eq!(
        texts(&from_html(
            "<blockquote>\n<p>a</p>\n</blockquote>\n<blockquote>\n<p>b</p>\n</blockquote>"
        )),
        ["┃ a", "", "┃ b"]
    );
    assert_eq!(
        texts(&from_html(
            "<blockquote><blockquote><p>a</p></blockquote>\
             <blockquote><p>b</p></blockquote></blockquote>"
        )),
        ["┃ ┃ a", "┃ ", "┃ ┃ b"]
    );
    // Whatever the second quote starts with.
    assert_eq!(
        texts(&from_html(
            "<blockquote><p>a</p></blockquote><blockquote><ul><li>b</li></ul></blockquote>"
        )),
        ["┃ a", "", "┃ • b"]
    );
    assert_eq!(
        texts(&from_html(
            "<blockquote><p>a</p></blockquote>\
             <blockquote><pre><code>x\n</code></pre></blockquote>"
        )),
        ["┃ a", "", "┃ x"]
    );
    let table = from_html(
        "<blockquote><p>a</p></blockquote>\
         <blockquote><table><tr><td>x</td></tr></table></blockquote>",
    );
    assert_eq!(texts(&table)[..2], ["┃ a", ""]);
    assert_eq!(table.lines[2].table, Some(0));
    // Whatever the first quote ended with: the second quote's `>` lines would have
    // gone on with it. A paragraph after such a quote is not parted (it comes either
    // way), a quote is.
    assert_eq!(
        texts(&from_html(
            "<blockquote><pre><code>x\n</code></pre></blockquote>\
             <blockquote><p>b</p></blockquote>"
        )),
        ["┃ x", "", "┃ b"]
    );
    assert_eq!(
        texts(&from_html(
            "<blockquote><h1>T</h1></blockquote><blockquote><p>b</p></blockquote>"
        )),
        ["┃ T", "", "┃ b"]
    );
    assert_eq!(
        texts(&from_html(
            "<blockquote><hr></blockquote><blockquote><p>b</p></blockquote>"
        )),
        ["┃ ───", "", "┃ b"]
    );
    assert_eq!(
        texts(&from_html(
            "<p>z</p><blockquote></blockquote><blockquote><p>b</p></blockquote>"
        )),
        ["z", "", "┃ b"]
    );
    assert_eq!(
        texts(&from_html(
            "<blockquote><blockquote><pre><code>x\n</code></pre></blockquote>\
             <blockquote><p>b</p></blockquote></blockquote>"
        )),
        ["┃ ┃ x", "┃ ", "┃ ┃ b"]
    );
    assert_eq!(
        texts(&from_html(
            "<blockquote><pre><code>x\n</code></pre></blockquote><p>b</p>"
        )),
        ["┃ x", "b"]
    );
    // Text between the quotes parts them already, and a line break first in the second
    // quote is the sender's own blank line.
    assert_eq!(
        texts(&from_html(
            "<blockquote><p>a</p></blockquote>x<blockquote><p>b</p></blockquote>"
        )),
        ["┃ a", "x", "┃ b"]
    );
    assert_eq!(
        texts(&from_html(
            "<blockquote><p>a</p></blockquote><blockquote><p><br>b</p></blockquote>"
        )),
        ["┃ a", "┃ ", "┃ b"]
    );
    // An empty quote takes the blank line waiting for it away with it, so none is left
    // to fall outside it with the bars of a quote that has ended.
    assert_eq!(
        texts(&from_html(
            "<blockquote><blockquote><p>a</p></blockquote><blockquote></blockquote>\
             </blockquote><p>b</p>"
        )),
        ["┃ ┃ a", "b"]
    );
}

/// A loose list (`- a`, a blank line, `- b`) has its items' text in paragraphs: its
/// items are parted, and so are the paragraphs of one item. A tight list is as it was.
#[test]
fn the_items_and_paragraphs_of_a_loose_list_are_parted() {
    assert_eq!(
        texts(&from_html(
            "<ul>\n<li>\n<p>a</p>\n</li>\n<li>\n<p>b</p>\n</li>\n</ul>"
        )),
        ["• a", "", "• b"]
    );
    assert_eq!(
        texts(&from_html(
            "<ul>\n<li>\n<p>a</p>\n<p>b</p>\n</li>\n<li>\n<p>c</p>\n</li>\n</ul>"
        )),
        ["• a", "", "  b", "", "• c"]
    );
    assert_eq!(
        texts(&from_html(
            "<ol start=\"2\"><li><p>a</p><p>b</p></li><li><p>c</p></li></ol>"
        )),
        ["2. a", "", "  b", "", "3. c"]
    );
    // The blank line takes the nesting indent, never the marker.
    assert_eq!(
        texts(&from_html(
            "<ul><li>x<ul><li><p>a</p></li><li><p>b</p></li></ul></li></ul>"
        )),
        ["• x", "  • a", "  ", "  • b"]
    );
    // Tight lists, nested too, are as they were.
    assert_eq!(
        texts(&from_html(
            "<ul><li>a</li><li>b<ul><li>c</li></ul></li><li>d</li></ul>"
        )),
        ["• a", "• b", "  • c", "• d"]
    );
}

#[test]
fn a_loose_list_in_a_quote_keeps_the_bars_on_its_blank_lines() {
    assert_eq!(
        texts(&from_html(
            "<blockquote><ul><li><p>a</p></li><li><p>b</p></li></ul></blockquote>"
        )),
        ["┃ • a", "┃ ", "┃ • b"]
    );
    // `> - a`, `>`, `>   - b`, `>`, `>   - c`
    assert_eq!(
        texts(&from_html(
            "<blockquote>\n<ul>\n<li>\n<p>a</p>\n<ul>\n<li>\n<p>b</p>\n</li>\n<li>\n\
             <p>c</p>\n</li>\n</ul>\n</li>\n</ul>\n</blockquote>"
        )),
        ["┃ • a", "┃   • b", "┃   ", "┃   • c"]
    );
}

/// Where the same HTML comes with or without a typed blank line, none is shown: a
/// list, a quote, a heading or code can follow a paragraph straight away, anything can
/// follow a heading or code; and text between two paragraphs makes them not next to
/// each other.
#[test]
fn after_a_heading_or_code_and_before_a_list_quote_heading_or_code_no_blank_line() {
    assert_eq!(
        texts(&from_html(
            "<p>a</p>\n<ul>\n<li>x</li>\n</ul>\n<p>b</p>\n<p>c</p>\n<h2>T</h2>\n<p>d</p>\n\
             <blockquote>q</blockquote>\n<p>e</p>\n<pre><code>f\n</code></pre>\n<p>g</p>\n\
             <h3>U</h3>\n<ul><li>h</li></ul>"
        )),
        [
            "a", "• x", "", "b", "", "c", "T", "d", "┃ q", "", "e", "f", "g", "U", "• h"
        ]
    );
    let table = from_html("<p>a</p><table><tr><td>x</td></tr></table><p>b</p>");
    assert_eq!(table.lines.len(), 3);
    assert_eq!(table.lines[1].table, Some(0));
    assert_eq!(texts(&from_html("<p>a</p>x<p>b</p>")), ["a", "x", "b"]);
    assert_eq!(texts(&from_html("<p>a</p><br><p>b</p>")), ["a", "", "b"]);
    // `<div>` is as it was.
    assert_eq!(
        texts(&from_html("<p>a</p><div>b</div><div>c</div><p>d</p>")),
        ["a", "b", "c", "d"]
    );
    // A block opened inside the next paragraph (not valid HTML) takes the gap away.
    assert_eq!(
        texts(&from_html("<p>a</p><p><ul><li>x</li></ul></p>")),
        ["a", "• x"]
    );
}

/// Empty paragraphs (none from Markdown, but any sender may write them) neither stack
/// blank lines nor add one at either end: a message is at most one row taller for
/// each paragraph that follows one with text.
#[test]
fn empty_paragraphs_never_stack_blank_lines_nor_add_them_at_the_ends() {
    assert_eq!(
        texts(&from_html(
            "<p></p><p> </p><p>a</p><p></p><p><b> </b></p><p></p><p>b</p><p></p><p>\n</p>"
        )),
        ["a", "", "b"]
    );
    assert_eq!(texts(&from_html("<p>a</p>\n")), ["a"]);
    assert_eq!(texts(&from_html("<p></p><p></p>")), [""]);
    // A line break's blank line is not doubled.
    assert_eq!(
        texts(&from_html("<p>a<br><br></p><p>b</p>")),
        ["a", "", "b"]
    );
    // A paragraph that starts with a line break or with invisible text (what some
    // composers send for an empty line, or a blank Braille cell) has the sender's own
    // empty line: that is the blank line, in the middle and at the end, as before.
    assert_eq!(
        texts(&from_html("<p>a</p><p><br></p><p>b</p>")),
        ["a", "", "b"]
    );
    assert_eq!(texts(&from_html("<p>a</p><p><br></p>")), ["a", ""]);
    assert_eq!(texts(&from_html("<p>a</p><p><br>b</p>")), ["a", "", "b"]);
    assert_eq!(
        texts(&from_html("<p>a</p><p>&#8203;</p><p>b</p>")),
        ["a", "\u{200b}", "b"]
    );
    assert_eq!(
        texts(&from_html("<p>a</p><p>\u{2800}</p><p>b</p>")),
        ["a", "\u{2800}", "b"]
    );
    assert_eq!(
        texts(&from_html("<p>a</p><p>\u{2800}</p>")),
        ["a", "\u{2800}"]
    );
    assert_eq!(
        texts(&from_html(
            "<blockquote><p>a</p><p><br></p><p>b</p></blockquote>"
        )),
        ["┃ a", "┃ ", "┃ b"]
    );
    // Invisible text first on a row that goes on with text: the blank line goes above
    // that row.
    assert_eq!(
        texts(&from_html("<p>a</p><p><b>&#8203;</b>b</p>")),
        ["a", "", "\u{200b}b"]
    );
    let many = from_html(&"<p>a</p><p></p>\n".repeat(1000));
    assert_eq!(many.lines.len(), 1999);
    assert!(
        many.lines
            .windows(2)
            .all(|pair| !(shows_nothing(&pair[0]) && shows_nothing(&pair[1])))
    );
    for html in [
        "<p>a</p><p><br></p>",
        "<p>a</p><p>&#8203;</p>",
        "<blockquote><p>a</p></blockquote><blockquote><p><br></p></blockquote>",
    ] {
        let many = from_html(&html.repeat(1000));
        assert_eq!(many.lines.len(), 2000, "{html}");
        assert!(
            many.lines
                .windows(2)
                .all(|pair| !(shows_nothing(&pair[0]) && shows_nothing(&pair[1]))),
            "{html}"
        );
    }
    assert_eq!(
        from_html(&format!(
            "{}<p>a</p>{}",
            "<p></p>".repeat(1000),
            "<p> </p>".repeat(1000)
        ))
        .lines
        .len(),
        1
    );
}

#[test]
fn paragraphs_in_a_table_cell_stay_compact_and_a_reply_fallback_adds_no_blank_line() {
    let cell = from_html("<table><tr><td><p>a</p><p>b</p></td></tr></table>");
    let lines: Vec<String> = cell.tables[0].rows[0].cells[0]
        .lines
        .iter()
        .map(|line| line.iter().map(|s| s.text.as_str()).collect())
        .collect();
    assert_eq!(lines, ["a", "b"]);
    // The quoted message is not read: none of its paragraphs or its quote is one the
    // next paragraph is parted from, at the top or after text before it.
    assert_eq!(
        texts(&from_html(
            "<mx-reply><blockquote><p>q</p><p>r</p></blockquote></mx-reply><p>a</p><p>b</p>"
        )),
        ["a", "", "b"]
    );
    assert_eq!(
        texts(&from_html(
            "<p>x</p><mx-reply><blockquote><p>q</p></blockquote></mx-reply><p>a</p><p>b</p>"
        )),
        ["x", "a", "", "b"]
    );
    assert_eq!(
        texts(&from_html(
            "<blockquote><p>x</p></blockquote><mx-reply><blockquote><p>q</p></blockquote>\
             </mx-reply><blockquote><p>a</p></blockquote>"
        )),
        ["┃ x", "┃ a"]
    );
}

/// The sender's `start` was counted on from as it was: one item past `u32::MAX`
/// overflowed (a panic in debug builds and under the fuzzer, "0." in release).
#[test]
fn an_ordered_list_starting_at_the_largest_number_counts_on_without_overflow() {
    assert_eq!(
        texts(&from_html(
            "<ol start=\"4294967295\"><li>a</li><li>b</li></ol>"
        )),
        ["1000000000. a", "1000000001. b"]
    );
    assert_eq!(
        texts(&from_html("<ol start=\"99999999999\"><li>a</li></ol>")),
        ["1. a"]
    );
}

#[test]
fn code_blocks_keep_their_layout() {
    let rich = from_html(
        "<pre><code class=\"language-rust\">fn main() {\n    let x = 1;\n}\n</code></pre>",
    );
    assert_eq!(texts(&rich), ["fn main() {", "    let x = 1;", "}"]);
    assert!(rich.lines.iter().all(|l| l.preformatted));
    assert!(rich.lines[1].segments[0].format.code);
}

#[test]
fn code_blocks_are_kept_raw_for_copying() {
    let rich = from_html(
        "<p>before</p><pre><code class=\"language-rust\">fn main() {\n    let x = 1;\n\n}\n</code></pre>\
         <p>between</p><pre>plain &lt;b&gt;\n\tkept</pre><pre><code class=\"language-x y\"></code></pre>",
    );
    assert_eq!(rich.code_blocks.len(), 3);
    // Indentation and the empty line stay; one trailing newline goes.
    assert_eq!(rich.code_blocks[0].text, "fn main() {\n    let x = 1;\n\n}");
    assert_eq!(rich.code_blocks[0].lang.as_deref(), Some("rust"));
    // A tab stays a tab in what is copied, though it is shown as spaces.
    assert_eq!(rich.code_blocks[1].text, "plain <b>\n\tkept");
    assert_eq!(rich.code_blocks[1].lang, None);
    assert!(rich.code_blocks[2].text.is_empty());
    // Every row of a block says which it is; the text around says nothing.
    let blocks: Vec<Option<usize>> = rich.lines.iter().map(|l| l.block).collect();
    assert_eq!(
        blocks,
        [
            None,
            Some(0),
            Some(0),
            Some(0),
            Some(0),
            None,
            Some(1),
            Some(1)
        ]
    );
    // Wrapping keeps it, also for rows cut at the edge.
    assert_eq!(
        wrap(&rich, 6)
            .iter()
            .filter(|row| row.block == Some(0))
            .count(),
        // "fn mai" "n() {" "    le" "t x = " "1;" "" "}"
        7
    );
}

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
fn links_spoilers_and_colours() {
    let rich = from_html(
        "<a href=\"https://example.org/?a=1&amp;b=2\">site</a> <a href=\"javascript:alert(1)\">bad</a> \
         <span data-mx-spoiler>secret</span> <span data-mx-color=\"#ff0000\">red</span>",
    );
    assert_eq!(rich.links, ["https://example.org/?a=1&b=2"]);
    let s = &rich.lines[0].segments;
    assert_eq!(s[0].format.link, Some(0));
    // An unsafe address is shown as text but is not a link.
    assert!(
        s.iter()
            .any(|x| x.text.contains("bad") && x.format.link.is_none())
    );
    assert!(s.iter().any(|x| x.text == "secret" && x.format.spoiler));
    assert!(
        s.iter()
            .any(|x| x.text == "red" && x.format.color == Some((255, 0, 0)))
    );
}

#[test]
fn reply_fallback_is_dropped() {
    let html = "<mx-reply><blockquote><a href=\"https://matrix.to/#/!r/$e\">In reply to</a> <b>x</b><br>old</blockquote></mx-reply>new text";
    let rich = from_html(html);
    assert_eq!(texts(&rich), ["new text"]);
    assert!(rich.links.is_empty());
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

/// Each piece of text between tags is made safe on its own, and pieces of one format
/// are joined: a `<span>` around every sixteen marks put 3,200 on one letter, in a
/// paragraph, a code block and a table cell alike (found in review).
#[test]
fn marks_split_by_tags_are_capped_where_the_pieces_join() {
    let marks = format!("<span>{}</span>", "\u{0301}".repeat(16)).repeat(200);
    let capped = format!("a{}", "\u{0301}".repeat(crate::text::MAX_JOINED));
    for html in [
        format!("a{marks}"),
        format!("<p>x a{marks} b</p>"),
        format!("<pre>a{marks}</pre>"),
        format!("<table><tr><td>a{marks}</td></tr></table>"),
        format!("<table><tr><td><b>x</b> a{marks}</td></tr></table>"),
    ] {
        let rich = from_html(&html);
        let mut letters = 0;
        for segment in rich.all_segments() {
            for grapheme in segment.text.graphemes(true) {
                assert!(
                    grapheme.chars().count() <= crate::text::MAX_JOINED + 1,
                    "{html:.40}: {} marks",
                    grapheme.chars().count()
                );
                letters += usize::from(grapheme == capped);
            }
        }
        assert_eq!(letters, 1, "{html:.40}");
    }
}

#[test]
fn plain_text_passes_through() {
    let rich = Rich::plain("a <b> &amp;\nsecond");
    assert_eq!(texts(&rich), ["a <b> &amp;", "second"]);
    assert!(rich.links.is_empty());
}

#[test]
fn plain_text_addresses_become_links() {
    let rich = Rich::plain(
        "see https://example.org/a?b=1, or (http://x.test). https:// alone\nhttps://last.example",
    );
    assert_eq!(
        rich.links,
        [
            "https://example.org/a?b=1",
            "http://x.test",
            "https://last.example"
        ]
    );
    assert_eq!(
        texts(&rich),
        [
            "see https://example.org/a?b=1, or (http://x.test). https:// alone",
            "https://last.example"
        ]
    );
    let linked: Vec<&str> = rich.lines[0]
        .segments
        .iter()
        .filter(|s| s.format.link.is_some())
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(linked, ["https://example.org/a?b=1", "http://x.test"]);

    let matrix = Rich::plain(
        "foo_matrix:skip (matrix:u/bob:example.org?action=chat). matrix: alone\nsee matrix:r/rust:matrix.org!",
    );
    assert_eq!(
        matrix.links,
        [
            "matrix:u/bob:example.org?action=chat",
            "matrix:r/rust:matrix.org"
        ]
    );
}

#[test]
fn tables_and_deep_nesting() {
    assert_eq!(
        rows(
            "<table><tr><th>a</th><th>b</th></tr><tr><td>1</td><td>2</td></tr></table>",
            40,
        ),
        [
            "┌───┬───┐",
            "│ a │ b │",
            "├───┼───┤",
            "│ 1 │ 2 │",
            "└───┴───┘",
        ]
    );
    let deep = format!(
        "{}x{}",
        "<blockquote>".repeat(100),
        "</blockquote>".repeat(100)
    );
    for row in wrap(&from_html(&deep), 20) {
        assert!(width(&row.prefix) <= 8, "{:?}", row.prefix);
    }
    let rich =
        from_html("<a href=\" https://ok.example \">x</a><a href=\"https://bad example\">y</a>");
    assert_eq!(rich.links, ["https://ok.example"]);
}

#[test]
fn geo_uris_are_validated_and_linked() {
    assert!(safe_geo_uri("geo:51.5074,-0.1278"));
    assert!(safe_geo_uri("geo:-33.8688,151.2093,12.5;crs=wgs84;u=35"));
    assert!(!safe_geo_uri("geo:95.0,0.0"));
    assert!(!safe_geo_uri("geo:0.0,185.0"));
    assert!(!safe_geo_uri("geo:51.5,-0.1;u=evil<script>"));
    assert!(!safe_geo_uri("geo:bad"));

    let plain = Rich::plain(
        "Meet at geo:51.5074,-0.1278;u=35. Skip geo:bad and still link https://example.org",
    );
    assert_eq!(
        plain.links,
        ["geo:51.5074,-0.1278;u=35", "https://example.org"]
    );

    let html =
        from_html("<a href=\"geo:48.8566,2.3522\">Paris</a> <a href=\"geo:999,0\">Nowhere</a>");
    assert_eq!(html.links, ["geo:48.8566,2.3522"]);
}

/// Each `geo:` of a word was read to the word's end (and checked from there), and
/// each link found read the rest of the line again for every scheme: a body of 1 MB
/// took minutes, room after room, and froze the browser's tab.
/// (The limits leave room for other builds on the machine.)
#[test]
fn plain_bodies_full_of_addresses_or_geo_are_read_in_one_pass() {
    let started = crate::time::Instant::now();
    let geo = Rich::plain(&"geo:;".repeat(200_000));
    assert!(geo.links.is_empty());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );

    let started = crate::time::Instant::now();
    let web = Rich::plain(&"http://a ".repeat(100_000));
    assert_eq!(web.links.len(), 100_000);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );

    // After a long word of candidates, a real one is still found.
    let after = format!("{} geo:1,2", "geo:;".repeat(1000));
    assert_eq!(Rich::plain(&after).links, ["geo:1,2"]);
    // The end of a sentence is cut off once for all candidates of a word.
    let trailing = format!("geo:1,2{}", ";".repeat(10_000));
    assert_eq!(Rich::plain(&trailing).links, ["geo:1,2"]);
    // Longer than any real one: no link, in plain text, in HTML, or as a location.
    let long = format!("geo:1,2;x={}", "a".repeat(GEO_MAX));
    assert!(!safe_geo_uri(&long));
    assert!(Rich::plain(&long).links.is_empty());
}

#[test]
fn custom_emoji_show_as_their_shortcodes_and_other_pictures_as_nothing() {
    let rich = from_html(
        "hi <img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":blobcat:\" \
         title=\":blobcat:\" height=\"32\" /> and <b><img data-mx-emoticon \
         src=\"mxc://example.org/b\" title=\"party\"></b> <img src=\"mxc://example.org/pic\" \
         alt=\"a photo\">done",
    );
    assert_eq!(texts(&rich), ["hi :blobcat: and :party: done"]);
    assert!(
        rich.lines[0]
            .segments
            .iter()
            .any(|s| s.text == ":party:" && s.format.bold)
    );
    // The address itself is never shown.
    assert!(!texts(&rich)[0].contains("mxc"));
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
fn custom_emoji_keep_their_address_for_the_picture_but_never_show_it() {
    let rich = from_html(
        "a <img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":blob:\"> b \
         <img src=\"https://example.org/x.png\" alt=\":web:\"> \
         <img src=\"mxc://example.org/a&quot;b\" alt=\":quote:\"> \
         <code><img data-mx-emoticon src=\"mxc://example.org/inline\" alt=\":inline:\"></code> \
         <tt><img data-mx-emoticon src=\"mxc://example.org/tt\" alt=\":tt:\"></tt> \
         <pre><img src=\"mxc://example.org/code\" alt=\":code:\"></pre>",
    );
    // Only a plain `mxc://` address outside code counts; the others are names.
    assert_eq!(rich.emotes.len(), 1);
    assert_eq!(rich.emotes[0].url, "mxc://example.org/blob");
    assert!(!rich.emotes[0].picture);
    assert_eq!(
        texts(&rich),
        ["a :blob: b :web: :quote: :inline: :tt:", ":code:"]
    );
    let emotes: Vec<(&str, Option<usize>)> = rich
        .lines
        .iter()
        .flat_map(|line| &line.segments)
        .filter(|s| s.format.emote.is_some())
        .map(|s| (s.text.as_str(), s.format.emote))
        .collect();
    assert_eq!(emotes, [(":blob:", Some(0))]);
    let debug = format!("{rich:?}");
    assert!(!debug.contains("mxc"), "{debug}");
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

#[test]
fn br_inside_pre_adds_newline_to_copied_code_block() {
    let rich = from_html("<pre><code>first<br>second<br/>third</code></pre>");
    assert_eq!(texts(&rich), ["first", "second", "third"]);
    assert_eq!(rich.code_blocks.len(), 1);
    assert_eq!(rich.code_blocks[0].text, "first\nsecond\nthird");

    // A trailing <br> before </pre> ends the block like a trailing '\n'.
    let trailing = from_html("<pre><code>alpha<br>beta<br></code></pre>");
    assert_eq!(trailing.code_blocks[0].text, "alpha\nbeta");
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

#[test]
fn table_wide_aligned_with_column_alignment_and_inline_formats() {
    let html = "<table>\
        <thead><tr>\
            <th align=\"left\">Name</th>\
            <th style=\"text-align: center\">Status</th>\
            <th align=\"right\">Count</th>\
        </tr></thead>\
        <tbody>\
            <tr><td><strong>Alice</strong></td><td style=\"text-align: center\"><code>ok</code></td><td align=\"right\">42</td></tr>\
            <tr><td><a href=\"https://example.org\">Bob</a></td><td style=\"text-align: center\"><em>wait</em></td><td align=\"right\">7</td></tr>\
        </tbody>\
    </table>";
    let rich = from_html(html);
    assert_eq!(rich.tables.len(), 1);
    assert_eq!(rich.links, ["https://example.org"]);
    assert_eq!(
        rows(html, 60),
        [
            "┌───────┬────────┬───────┐",
            "│ Name  │ Status │ Count │",
            "├───────┼────────┼───────┤",
            "│ Alice │   ok   │    42 │",
            "│ Bob   │  wait  │     7 │",
            "└───────┴────────┴───────┘",
        ]
    );
    // Inline styles and muted border chrome survive wrapping.
    let wrapped = wrap(&rich, 60);
    assert!(wrapped[0].segments.iter().all(|s| s.format.muted));
    assert!(
        wrapped[1]
            .segments
            .iter()
            .any(|s| s.text == "Name" && s.format.bold)
    );
    assert!(
        wrapped[3]
            .segments
            .iter()
            .any(|s| s.text == "Alice" && s.format.bold)
    );
    assert!(
        wrapped[3]
            .segments
            .iter()
            .any(|s| s.text == "ok" && s.format.code)
    );
    assert!(
        wrapped[4]
            .segments
            .iter()
            .any(|s| s.text == "Bob" && s.format.link == Some(0))
    );
    assert!(
        wrapped[4]
            .segments
            .iter()
            .any(|s| s.text == "wait" && s.format.italic)
    );
}

#[test]
fn table_wraps_long_cells_and_separates_multiline_body_rows() {
    let html = "<table>\
        <tr><th>ID</th><th>Notes</th></tr>\
        <tr><td>1</td><td>A longer note that wraps neatly inside its column</td></tr>\
        <tr><td>2</td><td>Short</td></tr>\
    </table>";
    let out = rows(html, 28);
    assert_eq!(
        out,
        [
            "┌────┬─────────────────────┐",
            "│ ID │ Notes               │",
            "├────┼─────────────────────┤",
            "│ 1  │ A longer note that  │",
            "│    │ wraps neatly inside │",
            "│    │ its column          │",
            "├────┼─────────────────────┤",
            "│ 2  │ Short               │",
            "└────┴─────────────────────┘",
        ]
    );
    assert!(out.iter().all(|r| width(r) == 28));
}

#[test]
fn table_falls_back_to_header_value_blocks_when_narrow() {
    let html = "<table>\
        <thead><tr><th>Server</th><th>Version</th><th>Memory</th><th>Notes</th></tr></thead>\
        <tbody>\
            <tr><td>Continuwuity</td><td>26.11</td><td>512 MB</td><td>Handles small rooms cleanly</td></tr>\
            <tr><td>Tuwunel</td><td>2.1.0</td><td>640 MB</td><td>Live homeserver</td></tr>\
        </tbody>\
    </table>";
    // Four wide columns need 13 + 24 = 37 cols; at 34 cols it flips to blocks.
    let out = rows(html, 34);
    assert_eq!(
        out,
        [
            "Server: Continuwuity",
            "Version: 26.11",
            "Memory: 512 MB",
            "Notes: Handles small rooms cleanly",
            "───",
            "Server: Tuwunel",
            "Version: 2.1.0",
            "Memory: 640 MB",
            "Notes: Live homeserver",
        ]
    );
    // Narrower still: wrapped values indent cleanly under their label.
    let tighter = rows(html, 24);
    assert!(tighter.iter().all(|r| width(r) <= 24), "{tighter:#?}");
    assert!(
        tighter.iter().any(|r| r.starts_with("  ")),
        "expected hanging indent on wrapped value: {tighter:#?}"
    );
}

#[test]
fn table_ragged_rows_empty_cells_and_headerless_tables() {
    let ragged = "<table>\
        <tr><th>A</th><th>B</th><th>C</th></tr>\
        <tr><td>1</td></tr>\
        <tr><td>2</td><td></td><td>three</td><td>extra</td></tr>\
    </table>";
    assert_eq!(
        rows(ragged, 40),
        [
            "┌───┬───┬───────┬───────┐",
            "│ A │ B │ C     │       │",
            "├───┼───┼───────┼───────┤",
            "│ 1 │   │       │       │",
            "│ 2 │   │ three │ extra │",
            "└───┴───┴───────┴───────┘",
        ]
    );
    // Narrow fallback on ragged + empty cells: empty values show "B:", extra col without header shows bare value.
    let ragged_wide = "<table>\
        <tr><th>Alpha</th><th>Beta</th><th>Gamma</th></tr>\
        <tr><td>first value</td></tr>\
        <tr><td>second</td><td></td><td>third value</td><td>fourth value</td></tr>\
    </table>";
    assert_eq!(
        rows(ragged_wide, 20),
        [
            "Alpha: first value",
            "Beta:",
            "Gamma:",
            "───",
            "Alpha: second",
            "Beta:",
            "Gamma: third value",
            "fourth value",
        ]
    );
    // Headerless table (all `<td>`): no header divider in grid, bare values in narrow fallback.
    let headerless = "<table>\
        <tr><td>alpha beta</td><td>gamma delta</td><td>epsilon zeta</td></tr>\
        <tr><td>one two</td><td>three four</td><td>five six</td></tr>\
    </table>";
    assert!(
        !rows(headerless, 60).iter().any(|r| r.starts_with('├')),
        "headerless 1-line table should have no divider"
    );
    assert_eq!(
        rows(headerless, 18),
        [
            "alpha beta",
            "gamma delta",
            "epsilon zeta",
            "───",
            "one two",
            "three four",
            "five six",
        ]
    );
}

#[test]
fn table_wide_cjk_emoji_and_custom_emote_widths_stay_aligned() {
    let html = "<table>\
        <tr><th>言語</th><th>状態</th><th>絵文字</th></tr>\
        <tr><td>日本語</td><td>確認済</td><td>🦀</td></tr>\
        <tr><td>Rust</td><td>OK</td><td><img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":blobcat:\"></td></tr>\
    </table>";
    let mut rich = from_html(html);
    // Before custom emote picture loads: `:blobcat:` (width 9).
    let text_rows = rows(html, 50);
    let expected_w = width(&text_rows[0]);
    assert!(
        text_rows.iter().all(|r| width(r) == expected_w),
        "borders misaligned before picture:\n{}",
        text_rows.join("\n")
    );
    // After custom emote picture loads: 2-cell EMOTE_BOX keeps every row aligned.
    rich.emotes[0].picture = true;
    let pic_rows = wrap(&rich, 50);
    let pic_w: usize = pic_rows[0].segments.iter().map(|s| width(&s.text)).sum();
    for r in &pic_rows {
        let rw: usize = r.segments.iter().map(|s| width(&s.text)).sum();
        assert_eq!(rw, pic_w, "borders misaligned with picture: {r:?}");
    }
    assert!(
        pic_rows
            .iter()
            .flat_map(|r| &r.segments)
            .any(|s| s.emote_box() == Some(0))
    );
    // Sweep widths 1..60: never panics and never exceeds max (except single wide char at max=1).
    for max in 1..60 {
        for row in wrap(&rich, max) {
            let total =
                width(&row.prefix) + row.segments.iter().map(|s| width(&s.text)).sum::<usize>();
            assert!(total <= max.max(2), "max={max}: {row:?}");
        }
    }
}

#[test]
fn table_hostile_huge_bounds_and_malformed_html() {
    // Too many columns + links inside dropped columns must not leak into `rich.links`.
    let many_cols = format!(
        "<table><tr>{}</tr><tr>{}</tr></table>",
        (0..50)
            .map(|i| format!("<th>H{i}</th>"))
            .collect::<String>(),
        (0..50)
            .map(|i| format!("<td><a href=\"https://example.org/{i}\">v{i}</a></td>"))
            .collect::<String>(),
    );
    let rich_cols = from_html(&many_cols);
    assert_eq!(rich_cols.tables[0].rows[0].cells.len(), MAX_TABLE_COLS);
    assert_eq!(rich_cols.tables[0].dropped_cols, 50 - MAX_TABLE_COLS);
    assert_eq!(rich_cols.links.len(), MAX_TABLE_COLS);
    let rendered_cols = wrap(&rich_cols, 60)
        .iter()
        .map(|r| {
            r.segments
                .iter()
                .map(|s| s.text.as_str())
                .collect::<String>()
        })
        .collect::<Vec<_>>();
    assert!(
        rendered_cols
            .last()
            .is_some_and(|line| line.contains("18 more columns omitted")),
        "{rendered_cols:?}"
    );

    // Too many rows + emotes in dropped rows must not leak into `rich.emotes`.
    let many_rows = format!(
        "<table><tr><th>K</th></tr>{}</table>",
        (0..MAX_TABLE_ROWS + 25)
            .map(|i| format!(
                "<tr><td>r{i} <img data-mx-emoticon src=\"mxc://e.org/{i}\" alt=\":e{i}:\"></td></tr>"
            ))
            .collect::<String>(),
    );
    let rich_rows = from_html(&many_rows);
    assert_eq!(rich_rows.tables[0].rows.len(), MAX_TABLE_ROWS);
    assert_eq!(rich_rows.tables[0].dropped_rows, 26);
    assert_eq!(rich_rows.emotes.len(), MAX_TABLE_ROWS - 1);

    // Oversized cell text (UTF-8 multi-byte boundary) and too many `<br>` lines.
    let huge_cell = format!(
        "<table><tr><td>{}</td><td>{}</td></tr></table>",
        "日".repeat(MAX_TABLE_CELL_BYTES),
        "x<br>".repeat(MAX_TABLE_CELL_LINES + 20),
    );
    let rich_cell = from_html(&huge_cell);
    let cell0_bytes: usize = rich_cell.tables[0].rows[0].cells[0]
        .lines
        .iter()
        .flatten()
        .map(|s| s.text.len())
        .sum();
    assert!(cell0_bytes <= MAX_TABLE_CELL_BYTES + "…".len());
    assert!(
        rich_cell.tables[0].rows[0].cells[0].lines[0]
            .last()
            .is_some_and(|s| s.text.ends_with('…'))
    );
    assert_eq!(
        rich_cell.tables[0].rows[0].cells[1].lines.len(),
        MAX_TABLE_CELL_LINES
    );

    // Total rows capped across multiple tables in one message.
    let table_200 = format!(
        "<table>{}</table>",
        "<tr><td>x</td></tr>".repeat(MAX_TABLE_ROWS)
    );
    let multi = format!("{table_200}{table_200}{table_200}");
    let rich_multi = from_html(&multi);
    let kept_total: usize = rich_multi.tables.iter().map(|t| t.rows.len()).sum();
    assert_eq!(kept_total, MAX_MESSAGE_TABLE_ROWS);

    // Malformed / unclosed / nested / quoted tables never panic and don't bleed styles.
    let tricky = "<blockquote><table><caption>Title</caption>\
        <tr><td><b>unclosed</p><td>plain<br>line2\
        <tr><td><table><tr><td>nested1</td><td>nested2</td></tr></table></td></tr>\
    </table></blockquote>";
    let rich_tricky = from_html(tricky);
    let out = wrap(&rich_tricky, 40);
    assert!(out.iter().all(|r| r.prefix == "┃ "));
    // Unclosed `<b>` in cell 0 must not bleed into cell 1 ("plain") or row 1.
    let plain_seg = rich_tricky.tables[0].rows[0].cells[1].lines[0]
        .iter()
        .find(|s| s.text.contains("plain"))
        .unwrap();
    assert!(!plain_seg.format.bold);
    let row1_seg = rich_tricky.tables[0].rows[1].cells[0].lines[0]
        .iter()
        .find(|s| s.text.contains("nested1"))
        .unwrap();
    assert!(!row1_seg.format.bold);

    // Empty table produces a harmless empty message without panicking.
    assert_eq!(texts(&from_html("<table></table>")), [""]);
}

#[test]
fn table_debug_output_never_leaks_cell_text() {
    let rich =
        from_html("<table><tr><th>SecretHeader</th></tr><tr><td>TopSecretValue</td></tr></table>");
    let table_dbg = format!("{:?}", rich.tables[0]);
    assert!(!table_dbg.contains("SecretHeader"), "{table_dbg}");
    assert!(!table_dbg.contains("TopSecretValue"), "{table_dbg}");
    assert!(table_dbg.contains("rows: 2"), "{table_dbg}");
}

#[test]
fn table_dropped_cells_stray_markup_and_caption_do_not_leak_formats() {
    // Unclosed spoiler and bold in column 33 must not leak into the next row.
    let mut row0 = String::from("<tr>");
    for i in 0..MAX_TABLE_COLS {
        row0.push_str(&format!("<td>c{i}</td>"));
    }
    row0.push_str("<td><span data-mx-spoiler><b><font color=\"#ff0000\">dropped</td></tr>");
    let html = format!("<table>{row0}<tr><td>plain</td></tr></table>");
    let rich = from_html(&html);
    let seg = &rich.tables[0].rows[1].cells[0].lines[0][0];
    assert_eq!(seg.text, "plain");
    assert!(
        !seg.format.spoiler && !seg.format.bold && seg.format.color.is_none(),
        "{:?}",
        seg.format
    );

    // Unclosed spoiler and bold in a dropped row must not leak into a later table.
    let mut rows = String::new();
    for i in 0..MAX_TABLE_ROWS {
        rows.push_str(&format!("<tr><td>r{i}</td></tr>"));
    }
    rows.push_str("<tr><td><span data-mx-spoiler><b>dropped row</td></tr>");
    let after_dropped_row = format!("<table>{rows}</table><table><tr><td>after</td></tr></table>");
    let rich_after = from_html(&after_dropped_row);
    let seg_after = &rich_after.tables[1].rows[0].cells[0].lines[0][0];
    assert_eq!(seg_after.text, "after");
    assert!(!seg_after.format.spoiler && !seg_after.format.bold);

    // Stray markup inside `<tr>` before `<td>` must not leak into kept cells.
    let stray = from_html("<table><tr><b><span data-mx-spoiler><td>x</td><td>y</td></tr></table>");
    for cell in &stray.tables[0].rows[0].cells {
        let seg = &cell.lines[0][0];
        assert!(!seg.format.bold && !seg.format.spoiler, "{:?}", seg.format);
    }

    // Unclosed `<b>` inside `<caption>` must not bold cells.
    let cap = from_html("<table><caption><b>Caption</caption><tr><td>plain</td></tr></table>");
    let cap_seg = &cap.tables[0].rows[0].cells[0].lines[0][0];
    assert_eq!(cap_seg.text, "plain");
    assert!(!cap_seg.format.bold);
}

fn wrapped_texts(rich: &Rich, max: usize) -> Vec<String> {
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
fn unclosed_outer_and_nested_tables_preserve_following_text() {
    // Non-whitespace text after an unclosed outer `<table>`.
    let r1 = from_html("<table><tr><td>a</td></tr> Thanks!");
    let t1 = wrapped_texts(&r1, 40);
    assert!(t1.iter().any(|l| l.contains('a')), "{t1:?}");
    assert!(t1.last().is_some_and(|l| l.contains("Thanks!")), "{t1:?}");

    // Block element after an unclosed outer `<table>` (even without `</tr>`).
    let r2 = from_html("<table><tr><td>a</td><p>After paragraph</p>");
    let t2 = wrapped_texts(&r2, 40);
    assert!(t2.iter().any(|l| l.contains('a')), "{t2:?}");
    assert!(
        t2.last().is_some_and(|l| l.contains("After paragraph")),
        "{t2:?}"
    );

    // Unclosed nested `<table>` inside a cell: outer `</td>`, `</tr>`, `</table>` and
    // trailing text still recover cleanly.
    let r3 =
        from_html("<table><tr><td><table><tr><td>x</td></tr></td><td>y</td></tr></table> After");
    let t3 = wrapped_texts(&r3, 40);
    assert!(
        t3.iter().any(|l| l.contains('x') && l.contains('y')),
        "{t3:?}"
    );
    assert!(t3.last().is_some_and(|l| l.contains("After")), "{t3:?}");
}

#[test]
fn table_colspan_aligns_following_cells_and_rowspan_is_safe() {
    let html = "<table>\
        <tr><th>Service</th><th>Memory</th><th>Version</th></tr>\
        <tr><td colspan=\"2\">wide</td><td>26.11</td></tr>\
    </table>";
    let rich = from_html(html);
    assert_eq!(rich.tables[0].rows[1].cells.len(), 3);
    assert!(rich.tables[0].rows[1].cells[1].lines.is_empty());
    // Narrow fallback pairs "26.11" with "Version", not "Memory".
    let narrow = wrapped_texts(&rich, 20);
    assert!(narrow.iter().any(|l| l == "Version: 26.11"), "{narrow:?}");
    assert!(
        !narrow.iter().any(|l| l.contains("Memory: 26.11")),
        "{narrow:?}"
    );

    // Huge colspan is bounded to MAX_TABLE_COLS; huge rowspan does not panic or blow up.
    let hostile = from_html(
        "<table><tr><td colspan=\"999999\" rowspan=\"999999\">hi</td><td>extra</td></tr></table>",
    );
    assert_eq!(hostile.tables[0].rows[0].cells.len(), MAX_TABLE_COLS);
    assert!(hostile.tables[0].dropped_cols >= 1);
    let _ = wrapped_texts(&hostile, 40);
}

#[test]
fn table_width_sweep_sanitization_alignment_two_tables_and_exact_byte_boundary() {
    let unquoted_inputs = [
        "<table><tr><th>Name</th><th align=\"right\">Count</th><th align=\"center\">Tag</th></tr>\
         <tr><td>alpha</td><td align=\"right\">12</td><td align=\"center\">ok</td></tr>\
         <tr><td>日本語</td><td align=\"right\">🚀</td><td align=\"center\">中</td></tr></table>",
        "<table><tr><th>H1</th><th>H2</th></tr><tr><td></td><td>only-second</td></tr>\
         <tr><td>ragged-one</td></tr></table>",
        "<table><tr><td colspan=\"2\">spanning</td><td>tail</td></tr></table>",
        "<table><tr><th>Only header</th></tr></table>",
    ];
    // Widths 2..=80: every rendered row of every unquoted table fits within max_width.
    for html in unquoted_inputs {
        let rich = from_html(html);
        for max_w in 2..=80 {
            for row in wrap(&rich, max_w) {
                let row_w =
                    width(&row.prefix) + row.segments.iter().map(|s| width(&s.text)).sum::<usize>();
                assert!(
                    row_w <= max_w,
                    "overflow at width {max_w}: row_w={row_w} prefix={:?} segs={:?}",
                    row.prefix,
                    row.segments.iter().map(|s| &s.text).collect::<Vec<_>>()
                );
            }
        }
        // Width 1 never panics; like plain wrapping, a single 2-cell grapheme may occupy 2 cells.
        for row in wrap(&rich, 1) {
            let row_w =
                width(&row.prefix) + row.segments.iter().map(|s| width(&s.text)).sum::<usize>();
            assert!(row_w <= 2, "width 1 overflow: {row_w}");
        }
    }
    // Quoted table (`┃ ` prefix of width 2): fits within max_w once room >= 2 (max_w >= 4),
    // and never panics at widths 1..=3.
    let quoted = from_html(
        "<blockquote><table><tr><th>Q</th><th>Val</th></tr>\
         <tr><td>a</td><td>long words wrapping inside cell</td></tr></table></blockquote>",
    );
    for max_w in 4..=80 {
        for row in wrap(&quoted, max_w) {
            let row_w =
                width(&row.prefix) + row.segments.iter().map(|s| width(&s.text)).sum::<usize>();
            assert!(row_w <= max_w, "quoted overflow at {max_w}: {row_w}");
        }
    }
    for max_w in 1..=3 {
        let _ = wrap(&quoted, max_w);
    }

    // Control, bidi, and tab payloads inside cells are sanitised.
    let hostile = from_html("<table><tr><td>esc\u{1b}[31m\u{7}bidi\u{202e}a\tb</td></tr></table>");
    let cell_text: String = hostile.tables[0].rows[0].cells[0].lines[0]
        .iter()
        .map(|s| s.text.as_str())
        .collect();
    assert!(!cell_text.contains('\u{1b}'), "{cell_text:?}");
    assert!(!cell_text.contains('\u{7}'), "{cell_text:?}");
    assert!(!cell_text.contains('\u{202e}'), "{cell_text:?}");
    assert!(!cell_text.contains('\t'), "{cell_text:?}");

    // Right and center alignment with wide characters pad by display width.
    let wide_align = from_html(
        "<table>\
         <tr><th>12345678</th><th>12345678</th></tr>\
         <tr><td align=\"right\">日本</td><td align=\"center\">日本</td></tr>\
         </table>",
    );
    let aligned_rows = wrapped_texts(&wide_align, 40);
    let data_line = aligned_rows
        .iter()
        .find(|l| l.contains("日本"))
        .expect("data row");
    // "日本" has display width 4 inside an 8-cell column: right => 4 leading spaces,
    // center => 2 leading + 2 trailing spaces.
    assert!(
        data_line.contains("│     日本 │   日本   │"),
        "{data_line:?}"
    );

    // Two tables with text before, between, and after keep their exact order.
    let two = from_html(
        "<p>Before</p><table><tr><td>T1</td></tr></table>\
         <p>Between</p><table><tr><td>T2</td></tr></table><p>After</p>",
    );
    let lines = wrapped_texts(&two, 40);
    let pos_before = lines.iter().position(|l| l == "Before").unwrap();
    let pos_t1 = lines.iter().position(|l| l.contains("T1")).unwrap();
    let pos_between = lines.iter().position(|l| l == "Between").unwrap();
    let pos_t2 = lines.iter().position(|l| l.contains("T2")).unwrap();
    let pos_after = lines.iter().position(|l| l == "After").unwrap();
    assert!(
        pos_before < pos_t1 && pos_t1 < pos_between && pos_between < pos_t2 && pos_t2 < pos_after,
        "{lines:?}"
    );

    // Exact 4096-byte cell has no ellipsis; 4097-byte cell is cut with "…".
    let exact = format!(
        "<table><tr><td>{}</td><td>{}</td></tr></table>",
        "a".repeat(MAX_TABLE_CELL_BYTES),
        "b".repeat(MAX_TABLE_CELL_BYTES + 1),
    );
    let rich_exact = from_html(&exact);
    let c0: String = rich_exact.tables[0].rows[0].cells[0].lines[0]
        .iter()
        .map(|s| s.text.as_str())
        .collect();
    let c1: String = rich_exact.tables[0].rows[0].cells[1].lines[0]
        .iter()
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(c0.len(), MAX_TABLE_CELL_BYTES);
    assert!(!c0.ends_with('…'));
    assert!(c1.ends_with('…'));
    assert_eq!(c1.len(), MAX_TABLE_CELL_BYTES + "…".len());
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
