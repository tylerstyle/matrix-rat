use unicode_segmentation::UnicodeSegmentation;

use super::{from_html, shows_nothing};
use crate::rich::tests::{rows, texts};
use crate::rich::wrap;
use crate::text::width;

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
fn br_inside_pre_adds_newline_to_copied_code_block() {
    let rich = from_html("<pre><code>first<br>second<br/>third</code></pre>");
    assert_eq!(texts(&rich), ["first", "second", "third"]);
    assert_eq!(rich.code_blocks.len(), 1);
    assert_eq!(rich.code_blocks[0].text, "first\nsecond\nthird");

    // A trailing <br> before </pre> ends the block like a trailing '\n'.
    let trailing = from_html("<pre><code>alpha<br>beta<br></code></pre>");
    assert_eq!(trailing.code_blocks[0].text, "alpha\nbeta");
}
