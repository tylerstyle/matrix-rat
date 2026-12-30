//! Width-aware text helpers.

use std::borrow::{Borrow, Cow};
use std::fmt::Display;

use ratatui::buffer::CellWidth;
use ratatui::text::Line;
use unicode_segmentation::UnicodeSegmentation;

/// The columns `s` takes when ratatui draws it (`Buffer::set_stringn`): each character
/// as the reader sees it (a grapheme) on its own, those holding a control character not
/// at all. Measured as one string, unicode-width joins some neighbours into one column
/// (Arabic lam-alef, letters with a joiner between them) that are drawn in two, so rows
/// measured that way were wider than they seemed and lost their end to the clipping.
/// The browser's grid draws ratatui's cells, so it agrees too.
pub fn width(s: &str) -> usize {
    if s.is_ascii() {
        return s.bytes().filter(|byte| !byte.is_ascii_control()).count();
    }
    s.graphemes(true)
        .filter(|grapheme| !grapheme.contains(char::is_control))
        .map(|grapheme| usize::from(grapheme.cell_width()))
        .sum()
}

/// The columns `line` takes when drawn: the [`width`] of each of its spans. (ratatui's
/// own `Line::width` measures each span as one string; see [`width`].)
pub fn line_width(line: &Line<'_>) -> usize {
    line.spans.iter().map(|span| width(&span.content)).sum()
}

/// The characters kept on one character as it is drawn (a grapheme): combining marks,
/// joiners, variation selectors. Real text and emoji stack a few; "zalgo" text stacks
/// thousands on one letter, which fill one cell and are sent to the terminal again on
/// every redraw.
pub(crate) const MAX_JOINED: usize = 16;

/// Makes text from outside safe to put on the screen: control characters (which could
/// carry terminal escape sequences) are removed, tabs become spaces, and a character
/// keeps at most [`MAX_JOINED`] marks. Newlines stay.
pub fn sanitize(text: &str) -> String {
    if !text.contains(|c: char| unsafe_char(c) && c != '\n') {
        return cap_marks(text).into_owned();
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if unsafe_char(c) => {}
            c => out.push(c),
        }
    }
    // Capped after what is removed is gone: a control character between two marks
    // made each of them a character of its own, and removing it joined them again.
    if let Cow::Owned(capped) = cap_marks(&out) {
        return capped;
    }
    out
}

/// `text` with at most [`MAX_JOINED`] marks on each character (see [`sanitize`], which
/// does this too). For text that is put together from pieces each made safe on its own:
/// the marks of two pieces can join on one character.
pub fn cap_marks(text: &str) -> Cow<'_, str> {
    // ASCII stacks nothing: a combining mark is never ASCII.
    if text.is_ascii()
        || !text
            .graphemes(true)
            .any(|grapheme| grapheme.chars().nth(MAX_JOINED + 1).is_some())
    {
        return Cow::Borrowed(text);
    }
    // Each character is weighed against what is kept so far, not against the text it
    // came from: once marks are dropped, what follows could join the character before
    // it (a joiner kept, the emoji after it), and capping the text again would change
    // it again.
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut kept = 0;
    let mut probe = String::new();
    for c in text.chars() {
        probe.clear();
        probe.push_str(out.get(last..).unwrap_or_default());
        probe.push(c);
        let joins = !out.is_empty() && probe.graphemes(true).nth(1).is_none();
        if !joins {
            last = out.len();
            kept = 0;
        } else if kept > MAX_JOINED {
            continue;
        }
        out.push(c);
        kept += 1;
    }
    Cow::Owned(out)
}

/// Like [`sanitize`], for text that must stay on one line (names, reaction keys).
pub fn sanitize_line(text: &str) -> String {
    sanitize(text).replace('\n', " ")
}

/// Whether text shows nothing at all: empty, or only spaces and characters that take
/// no room or draw nothing (zero-width spaces and joiners, fillers, the blank Braille
/// cell). A name like that needs a stand-in.
pub fn is_blank(text: &str) -> bool {
    use unicode_width::UnicodeWidthChar;
    text.chars().all(|c| {
        c.is_whitespace()
            || c.width().unwrap_or(0) == 0
            || matches!(
                c,
                '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{ffa0}' | '\u{2800}' | '\u{00ad}'
            )
    })
}

/// Control characters, and the invisible direction overrides that can reorder the rest
/// of a terminal row.
pub(crate) fn unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                | '\u{2028}' | '\u{2029}'
        )
}

/// Whether a `split_word_bounds()` token consists purely of closing / trailing
/// punctuation that must stay glued to the preceding non-whitespace word when wrapping
/// (never orphaned at the start of the next line).
pub(crate) fn is_closing_punct(token: &str) -> bool {
    !token.is_empty()
        && token.chars().all(|c| {
            matches!(
                c,
                ',' | '.'
                    | ';'
                    | ':'
                    | '!'
                    | '?'
                    | ')'
                    | ']'
                    | '}'
                    | '>'
                    | '%'
                    | '"'
                    | '\''
                    | '…'
                    | '’'
                    | '”'
                    | '»'
                    | '›'
                    | '′'
                    | '″'
                    | '°'
                    | '、'
                    | '。'
                    | '，'
                    | '．'
                    | '；'
                    | '：'
                    | '！'
                    | '？'
                    | '）'
                    | '］'
                    | '｝'
                    | '」'
                    | '』'
                    | '】'
                    | '》'
                    | '〉'
            )
        })
}

enum WrapToken<'a> {
    Whitespace(&'a str),
    /// A non-whitespace word together with any trailing closing punctuation pieces kept as
    /// separate parts so a grouped token wider than the row can fall back to its parts.
    Word {
        parts: Vec<&'a str>,
        width: usize,
    },
}

/// Groups `split_word_bounds()` pieces so any closing punctuation stays attached to its
/// preceding non-whitespace word (e.g. `"restarts"` + `","` -> `["restarts", ","]`).
fn wrap_tokens(paragraph: &str) -> Vec<WrapToken<'_>> {
    let mut tokens: Vec<WrapToken<'_>> = Vec::new();
    for piece in paragraph.split_word_bounds() {
        if piece.trim().is_empty() {
            tokens.push(WrapToken::Whitespace(piece));
        } else if is_closing_punct(piece)
            && let Some(WrapToken::Word { parts, width: ww }) = tokens.last_mut()
        {
            *ww += width(piece);
            parts.push(piece);
        } else {
            tokens.push(WrapToken::Word {
                width: width(piece),
                parts: vec![piece],
            });
        }
    }
    tokens
}

fn push_wrap_part(
    part: &str,
    max: usize,
    line: &mut String,
    line_width: &mut usize,
    lines: &mut Vec<String>,
) {
    let part_width = width(part);
    if *line_width + part_width <= max {
        line.push_str(part);
        *line_width += part_width;
        return;
    }
    if part_width <= max {
        lines.push(std::mem::take(line).trim_end().to_owned());
        line.push_str(part);
        *line_width = part_width;
        return;
    }
    // A single bare word wider than the line: split by grapheme.
    for g in part.graphemes(true) {
        let gw = width(g);
        if *line_width + gw > max && !line.is_empty() {
            lines.push(std::mem::take(line));
            *line_width = 0;
        }
        line.push_str(g);
        *line_width += gw;
    }
}

/// Word-wraps `text` to `max` columns. Explicit newlines are kept; bare words longer than
/// a line are split by grapheme. Closing punctuation stays attached to its preceding word
/// whenever the combined token fits on a line; if a grouped word+punctuation exceeds `max`
/// on its own, it falls back to its individual parts rather than splitting the word mid-row.
/// Always returns at least one line.
pub fn wrap(text: &str, max: usize) -> Vec<String> {
    let max = max.max(1);
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        let mut line_width = 0;
        for token in wrap_tokens(paragraph) {
            match token {
                WrapToken::Whitespace(ws) => {
                    let ww = width(ws);
                    if line_width + ww <= max {
                        line.push_str(ws);
                        line_width += ww;
                    } else {
                        // Whitespace at a wrap point is dropped.
                        lines.push(std::mem::take(&mut line));
                        line_width = 0;
                    }
                }
                WrapToken::Word { parts, width: ww } => {
                    if line_width + ww <= max {
                        for part in parts {
                            line.push_str(part);
                        }
                        line_width += ww;
                    } else if ww <= max {
                        lines.push(std::mem::take(&mut line).trim_end().to_owned());
                        for part in parts {
                            line.push_str(part);
                        }
                        line_width = ww;
                    } else {
                        // Grouped token wider than the row: fall back to individual parts
                        // (so a fitting word moves to a fresh row instead of grapheme-splitting
                        // on the current row; a bare overlong word splits by grapheme as before).
                        for part in parts {
                            push_wrap_part(part, max, &mut line, &mut line_width, &mut lines);
                        }
                    }
                }
            }
        }
        lines.push(line.trim_end().to_owned());
    }
    lines
}

/// The names one after the other: `state`, `state and crypto`, `state, crypto and event cache`.
pub(crate) fn join_and<S: Borrow<str> + Display>(names: &[S]) -> String {
    match names {
        [] => String::new(),
        [one] => one.to_string(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

/// The first line of a message that has something on it and is not the quote of what
/// it answers, made safe for the terminal and cut to `max` columns. Empty if there is
/// no such line.
pub fn first_line(text: &str, max: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !is_blank(line) && !line.starts_with('>'))
        .unwrap_or_default();
    // Made safe before it is cut: a tab becomes four spaces, which a cut made before
    // would not have counted.
    truncate(sanitize_line(line).trim(), max)
}

/// Cuts `s` to at most `max` columns, ending with `…` when something was removed.
pub fn truncate(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for g in s.graphemes(true) {
        let gw = width(g);
        if used + gw > max - 1 {
            break;
        }
        out.push_str(g);
        used += gw;
    }
    out.push('…');
    out
}

/// Like [`wrap`], but a line ends only at a space: `Alt-Enter` and `--profile` stay in
/// one piece. Only what is wider than a line by itself (a long path) is split.
pub fn wrap_at_spaces(text: &str, max: usize) -> Vec<String> {
    let max = max.max(1);
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split(' ').filter(|word| !word.is_empty()) {
            let gap = usize::from(!line.is_empty());
            if width(&line) + gap + width(word) <= max {
                if gap == 1 {
                    line.push(' ');
                }
                line.push_str(word);
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            if width(word) <= max {
                line.push_str(word);
                continue;
            }
            let mut parts = wrap(word, max);
            line = parts.pop().unwrap_or_default();
            lines.extend(parts);
        }
        lines.push(line);
    }
    lines
}

/// `s` in two: what fits into `max` columns, and the rest. Nothing is added or dropped.
pub fn split_at_width(s: &str, max: usize) -> (&str, &str) {
    let mut used = 0;
    for (at, g) in s.grapheme_indices(true) {
        used += width(g);
        if used > max {
            return s.split_at(at);
        }
    }
    (s, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_that_shows_nothing_is_blank() {
        for blank in [
            "",
            "  \t",
            "\u{200b}",
            "\u{200c}\u{200d}\u{feff}",
            " \u{2060} ",
            "\u{3164}",
            "\u{2800}\u{00ad}",
            "\u{fe0f}",
        ] {
            assert!(is_blank(blank), "{blank:?}");
        }
        for shown in ["a", " . ", "日", "🐀", "a\u{200b}", "e\u{301}"] {
            assert!(!is_blank(shown), "{shown:?}");
        }
    }

    #[test]
    fn wraps_on_words() {
        assert_eq!(
            wrap("hello brave new world", 11),
            ["hello brave", "new world"]
        );
        assert_eq!(wrap("", 10), [""]);
        assert_eq!(wrap("a\n\nb", 10), ["a", "", "b"]);
    }

    #[test]
    fn splits_long_words_and_respects_wide_chars() {
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        for line in wrap("日本語のテキストを折り返す", 6) {
            assert!(width(&line) <= 6, "{line}");
        }
    }

    #[test]
    fn no_line_exceeds_width() {
        let text = "The quick brown fox — jumps over the lazy dog 🦊 again and again";
        for max in 1..30 {
            for line in wrap(text, max) {
                assert!(width(&line) <= max.max(2), "{max}: {line:?}");
            }
        }
    }

    #[test]
    fn sanitize_removes_escape_sequences() {
        assert_eq!(sanitize("plain\ntext"), "plain\ntext");
        assert_eq!(
            sanitize("a\u{1b}[31mred\u{7}\tb\r\u{9b}x\u{0}"),
            "a[31mred    bx"
        );
        assert_eq!(sanitize("abc\u{202e}def\u{2066}"), "abcdef");
        assert_eq!(sanitize_line("a\nb\tc"), "a b    c");
    }

    /// Text was measured as one string, where unicode-width joins lam-alef (and letters
    /// with a joiner between them) into one column; ratatui draws them in two. Rows of
    /// such text were wider than measured, and their end was cut off.
    #[test]
    fn widths_are_the_columns_ratatui_draws() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::style::Style;
        let drawn = |s: &str| {
            let mut buffer = Buffer::empty(Rect::new(0, 0, 200, 1));
            let (end, _) = buffer.set_stringn(0, 0, s, 200, Style::default());
            usize::from(end)
        };
        for s in [
            "plain",
            "لا",
            "سلام لا لا",
            "א\u{200d}ל",
            "日本語",
            "e\u{0301}",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
            "\u{1f1e9}\u{1f1ea}",
            "\u{ff76}\u{ff9e}",
            "a\u{200b}b",
            "tab\there\r\n",
            "",
        ] {
            assert_eq!(width(s), drawn(s), "{s:?}");
        }
        assert_eq!(width("لا"), 2);
        let line = Line::from(vec!["ab".into(), "لا".into()]);
        assert_eq!(line_width(&line), 4);
    }

    /// Wrapped to a row of 20 cells, each row of Arabic text is drawn whole on it.
    #[test]
    fn wrapped_arabic_text_is_drawn_whole() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::widgets::Paragraph;
        let text = "لا ".repeat(50);
        let rows = wrap(&text, 20);
        let mut terminal = Terminal::new(TestBackend::new(20, rows.len() as u16)).unwrap();
        terminal
            .draw(|frame| {
                let lines: Vec<Line> = rows.iter().map(|row| Line::from(row.as_str())).collect();
                frame.render_widget(Paragraph::new(lines), frame.area());
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let mut shown = String::new();
        for (y, row) in rows.iter().enumerate() {
            let drawn: String = (0..20)
                .map(|x| buffer[(x, y as u16)].symbol())
                .collect::<String>();
            assert_eq!(drawn.trim_end(), row.trim_end(), "row {y}");
            shown.push_str(drawn.trim_end());
            shown.push(' ');
        }
        assert_eq!(shown, text);
    }

    /// Marks stacked on one letter were all kept: one cell held any number of them, sent
    /// to the terminal again on every redraw.
    #[test]
    fn a_character_keeps_at_most_sixteen_marks() {
        let acute = |n: usize| "\u{0301}".repeat(n);
        assert_eq!(
            sanitize(&format!("a{}b", acute(1000))),
            format!("a{}b", acute(MAX_JOINED))
        );
        // Removed in the same pass as the controls around it.
        assert_eq!(
            sanitize(&format!("\u{1b}[1mx{}\ty", acute(40))),
            format!("[1mx{}    y", acute(MAX_JOINED))
        );
        assert_eq!(
            sanitize_line(&format!("ü{}\nz", acute(17))),
            format!("ü{} z", acute(MAX_JOINED))
        );
        // Real text and emoji keep all of theirs.
        let flag = "\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}";
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}";
        for kept in [
            format!("e{}", acute(MAX_JOINED)),
            flag.to_owned(),
            family.to_owned(),
            "नमस्ते".to_owned(),
            "e\u{0301}\u{0323} ạ́".repeat(100),
        ] {
            assert_eq!(sanitize(&kept), kept);
        }
    }

    /// The cap came before the removing: a control or direction character between two
    /// marks made each of them a character of its own, so all of them were kept, and
    /// joined on one letter once the characters between them were gone (found in review).
    #[test]
    fn characters_removed_between_marks_do_not_lift_the_cap() {
        let acute = |n| "\u{0301}".repeat(n);
        let capped = format!("a{}", acute(MAX_JOINED));
        assert_eq!(sanitize(&format!("a{}", "\0\u{0301}".repeat(5000))), capped);
        let overridden = format!("\u{202e}{}", acute(MAX_JOINED)).repeat(500);
        assert_eq!(sanitize(&format!("a{overridden}")), capped);
        assert_eq!(
            sanitize(&format!("a{}", "\u{2066}\u{0301}\r".repeat(100))),
            capped
        );
        assert_eq!(
            sanitize_line(&format!("a{}\nb", "\u{1b}\u{0301}".repeat(40))),
            format!("{capped} b")
        );
    }

    /// Text made safe once stays as it is when made safe again, and no character in it
    /// holds more than its marks. Letters, each followed by a run of marks, joiners,
    /// emoji, Hangul parts, flag halves and characters that are removed, in random order.
    #[test]
    fn text_made_safe_is_left_alone_when_made_safe_again() {
        let starters = [
            'a',
            'क',
            '\u{1f600}',
            '\u{1100}',
            '\u{1f1e6}',
            '\u{0600}',
            '\n',
            ' ',
        ];
        let joining = [
            '\u{0301}',
            '\u{0323}',
            '\u{0301}',
            '\u{0301}',
            '\u{200d}',
            '\u{fe0f}',
            '\u{094d}',
            'क',
            '\u{1f600}',
            '\u{1161}',
            '\u{11a8}',
            '\u{1f1e6}',
            '\0',
            '\r',
            '\t',
            '\u{1b}',
            '\u{202e}',
            '\u{200e}',
        ];
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        for _ in 0..2000 {
            let mut text = String::new();
            for _ in 0..next(6) {
                text.push(starters[next(starters.len())]);
                for _ in 0..next(48) {
                    text.push(joining[next(joining.len())]);
                }
            }
            let once = sanitize(&text);
            assert_eq!(sanitize(&once), once, "{text:?}");
            assert!(
                once.graphemes(true)
                    .all(|grapheme| grapheme.chars().count() <= MAX_JOINED + 1),
                "{text:?}"
            );
            assert!(
                !once.contains(|c: char| unsafe_char(c) && c != '\n'),
                "{text:?}"
            );
        }
    }

    #[test]
    fn the_first_line_skips_quotes_and_blank_lines_and_is_made_safe() {
        assert_eq!(
            first_line("> what was said\n\n  the answer\nmore", 40),
            "the answer"
        );
        assert_eq!(first_line("a\u{1b}[31mred", 40), "a[31mred");
        assert_eq!(first_line("a long first line", 6), "a lon…");
        assert_eq!(first_line("> only a quote", 40), "");
        assert_eq!(first_line("", 40), "");
    }

    /// The line was cut first and made safe after: a tab, which takes no column until it
    /// is four spaces, let `"[\ta"` come out three columns wider than asked (found by the
    /// fuzz harness).
    #[test]
    fn the_first_line_is_never_wider_than_asked() {
        for text in [
            "[\ta",
            "\t\t\tx",
            "a\tb\tc",
            "x\u{1b}[31m\ty",
            "\u{4f60}\t\u{4f60}",
        ] {
            for max in 0..=12 {
                let line = first_line(text, max);
                assert!(width(&line) <= max, "{text:?} at {max}: {line:?}");
            }
        }
        assert_eq!(first_line("[\ta", 0), "");
        assert_eq!(first_line("[\ta", 1), "…");
        assert_eq!(first_line("[\ta", 3), "[ …");
        assert_eq!(first_line("[\ta", 6), "[    a");
    }

    #[test]
    fn truncates_with_ellipsis() {
        assert_eq!(truncate("hello", 10), "hello");
        assert_eq!(truncate("hello world", 6), "hello…");
        assert_eq!(truncate("hello", 0), "");
        assert!(width(&truncate("日本語のテキスト", 5)) <= 5);
    }

    #[test]
    fn split_at_width_keeps_everything() {
        assert_eq!(split_at_width("hello", 3), ("hel", "lo"));
        assert_eq!(split_at_width("hello", 5), ("hello", ""));
        assert_eq!(split_at_width("hello", 0), ("", "hello"));
        // A wide character that does not fit whole goes to the rest.
        assert_eq!(split_at_width("a🎤b", 2), ("a", "🎤b"));
        assert_eq!(split_at_width("a🎤b", 3), ("a🎤", "b"));
    }

    #[test]
    fn wrap_at_spaces_keeps_hyphenated_words_whole() {
        let text = "Shift-Enter cannot be told from Enter here; Alt-Enter makes a new line";
        for max in 12..60 {
            let lines = wrap_at_spaces(text, max);
            assert_eq!(lines.join(" "), text, "{max}");
            assert!(lines.iter().all(|line| width(line) <= max), "{max}");
        }
        // `wrap` would end a line after "Alt-".
        assert_eq!(
            wrap_at_spaces("here; Alt-Enter makes", 12),
            ["here;", "Alt-Enter", "makes"]
        );
        // What is wider than a line is split, and nothing is lost.
        assert_eq!(
            wrap_at_spaces("in /a/very/long/path here", 8).concat(),
            "in/a/very/long/pathhere"
        );
        assert!(
            wrap_at_spaces("in /a/very/long/path here", 8)
                .iter()
                .all(|line| width(line) <= 8)
        );
        assert_eq!(wrap_at_spaces("", 8), [""]);
        assert_eq!(wrap_at_spaces("a\nb", 8), ["a", "b"]);
    }

    #[test]
    fn wrap_never_orphans_closing_punctuation_at_line_start() {
        // Word ends at exact width 38; trailing comma / period must move with the word.
        assert_eq!(
            wrap(
                "Back-pagination also survives restarts, which is a big deal",
                38
            ),
            [
                "Back-pagination also survives",
                "restarts, which is a big deal",
            ]
        );
        assert_eq!(
            wrap("No, it is native in the homeserver now.", 38),
            ["No, it is native in the homeserver", "now."]
        );
        // Every closing punctuation form moves with its word when the word fills `max`.
        for p in [",", ".", ";", ":", "!", "?", ")", "]", "}", "…", "?!", ")."] {
            let text = format!("hello world{p} next");
            let lines = wrap(&text, 11); // "hello world" is exactly 11 columns
            assert_eq!(lines[0], "hello", "punct {p:?}: {lines:?}");
            assert!(
                lines[1].starts_with(&format!("world{p}")),
                "punct {p:?}: {lines:?}"
            );
        }
    }

    #[test]
    fn wrap_overlong_grouped_word_plus_punct_falls_back_to_parts() {
        // Word fits exact row width (11) but word + `.` is 12 > 11: after other text,
        // the word moves whole to a fresh row instead of grapheme-splitting mid-row.
        assert_eq!(
            wrap("see abcdefghijk. x", 11),
            ["see", "abcdefghijk", ". x"]
        );
        // Same at the start of a row.
        assert_eq!(wrap("abcdefghijk. x", 11), ["abcdefghijk", ". x"]);
        // Word fits (10) + multi-char punct `?!` (2) = 12 > 11, both start and after text.
        assert_eq!(wrap("abcdefghij?! x", 11), ["abcdefghij?", "! x"]);
        assert_eq!(
            wrap("see abcdefghij?! x", 11),
            ["see", "abcdefghij?", "! x"]
        );
        // Bare overlong word (12 > 11): unchanged grapheme-split behaviour filling current row.
        assert_eq!(wrap("see abcdefghijkl", 11), ["see abcdefg", "hijkl"]);
        assert_eq!(wrap("abcdefghijkl", 11), ["abcdefghijk", "l"]);
    }
}
