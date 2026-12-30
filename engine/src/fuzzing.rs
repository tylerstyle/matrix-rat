//! The fuzzers' way into the engine: one function per target of the crate in `fuzz/`
//! (cargo-fuzz, outside the workspace), each given the fuzzer's bytes. Each runs a part
//! of the engine that reads what others wrote (a message, a server's answer, a picture,
//! a terminal's reply, a line of the config) and panics where what comes out breaks a
//! rule that part keeps: nothing that acts on the terminal reaches the screen, rows are
//! no wider than asked, the caps hold, ids that pass read again as ids. A panic, a hang
//! or a huge allocation in the engine itself is a finding as well.
//!
//! The tests run every file in `fuzz/corpus/<target>/` and `fuzz/regressions/<target>/`
//! through the same functions (`crate::fuzz_regressions`), so a case once found stays
//! covered without a fuzzer. Built with the `fuzzing` feature and in tests only; nothing
//! here changes what the engine does.

use std::collections::{HashMap, HashSet};

use matrix_sdk::ruma::events::room::message::{
    FormattedBody, MessageType, RoomMessageEventContent,
};
use matrix_sdk::ruma::events::sticker::StickerEventContent;
use matrix_sdk::ruma::html::{HtmlSanitizerMode, RemoveReplyFallback};
use matrix_sdk::ruma::{EventId, OwnedUserId, RoomAliasId, RoomId, ServerName, UserId};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_segmentation::UnicodeSegmentation;

use crate::complete::{MentionKind, MentionMark};
use crate::format::Outgoing;
use crate::images::{BlurHash, DecodeLimits, decode_with_limits};
use crate::matrix::fuzzing as worker;
use crate::model::{ImageInfo, Message};
use crate::rich::{Rich, WrappedRow};
use crate::text::{MAX_JOINED, sanitize, sanitize_line, unsafe_char, width};

/// A target's check: it is given the fuzzer's bytes, and panics on what it finds.
pub type Check = fn(&[u8]);

/// Every target: its name (the fuzz target's, and its folders' in `fuzz/`) and its check.
pub const TARGETS: &[(&str, Check)] = &[
    ("rich_html", rich_html),
    ("rich_plain", rich_plain),
    ("text", text),
    ("format", format),
    ("images", images),
    ("picture_metadata", picture_metadata),
    ("blurhash", blurhash),
    ("highlight", highlight),
    ("syntax_pack", syntax_pack),
    ("addresses", addresses),
    ("json", json),
    ("events", events),
    ("keys", keys),
    ("edit_marks", edit_marks),
    ("webm_opus", webm_opus),
    #[cfg(not(target_family = "wasm"))]
    ("animation", animation),
    #[cfg(not(target_family = "wasm"))]
    ("osc11", osc11),
    #[cfg(not(target_family = "wasm"))]
    ("app_events", app_events),
];

/// The widths every message is wrapped to: the narrowest rows there are, and usual ones.
const WIDTHS: [usize; 6] = [1, 2, 3, 7, 40, 120];

/// The text of the input: what comes from Matrix, a server or the config is UTF-8 (JSON
/// and TOML are), so other bytes are not looked at.
fn text_of(data: &[u8]) -> Option<&str> {
    std::str::from_utf8(data).ok()
}

/// Text that is drawn: nothing in it may move the cursor, start an escape sequence or
/// turn the row around.
///
/// The checks shared by many places panic at the place that called them
/// (`#[track_caller]`): `fuzz/run.sh` keeps one case per place a target fails at, and the
/// helper's own line would make every fault it finds look like the first.
#[track_caller]
fn assert_shown(text: &str, what: &str) {
    assert!(
        !text.chars().any(unsafe_char),
        "{what} holds a control or direction character"
    );
}

// ----- message text ---------------------------------------------------------------------

/// F1: a message's formatted body, as it comes (older clients' stores, the archive)
/// and as the SDK cleans it before the timeline holds it; its code coloured, then
/// wrapped.
pub fn rich_html(data: &[u8]) {
    let Some(html) = text_of(data) else {
        return;
    };
    check_rich(crate::rich::from_html(html));
    let mut cleaned = FormattedBody::html(html);
    cleaned.sanitize_html(HtmlSanitizerMode::Compat, RemoveReplyFallback::Yes);
    check_rich(crate::rich::from_html(&cleaned.body));
}

/// F2: a message's plain body, its addresses made links.
pub fn rich_plain(data: &[u8]) {
    let Some(body) = text_of(data) else {
        return;
    };
    check_rich(Rich::plain(body));
}

/// What every laid-out message keeps to: links the system opener may be given, custom
/// emoji only from checked addresses, tables within their caps, nothing unsafe in the
/// text, and rows no wider than asked, at every width, with and without emoji pictures.
fn check_rich(mut rich: Rich) {
    for link in &rich.links {
        assert_shown(link, "a link");
        let opener = ["https://", "http://", "mailto:", "matrix:"]
            .iter()
            .any(|scheme| link.starts_with(scheme))
            && !link.contains(char::is_whitespace);
        assert!(
            opener || crate::rich::safe_geo_uri(link),
            "a link the system opener must not be given"
        );
    }
    for emote in &rich.emotes {
        assert!(
            crate::matrix::is_valid_mxc(&emote.url),
            "a custom emoji's picture is not a checked mxc address"
        );
    }
    check_tables(&rich);
    for line in &rich.lines {
        assert_shown(&line.prefix, "a line's prefix");
        assert_shown(&line.hanging, "a line's hanging prefix");
    }
    for segment in rich.all_segments() {
        assert_shown(&segment.text, "a piece of a message");
        check_marks(&segment.text, "a piece of a message");
    }
    for block in &rich.code_blocks {
        // What is copied keeps its line breaks and tabs, and nothing else of the kind.
        assert!(
            !block
                .text
                .chars()
                .any(|c| unsafe_char(c) && !matches!(c, '\n' | '\t')),
            "a code block holds a control or direction character"
        );
    }
    #[cfg(all(feature = "fuzzing", not(test)))]
    crate::highlight::forget_overruns();
    crate::highlight::colour(&mut rich);
    for pictures in [false, true] {
        for emote in &mut rich.emotes {
            emote.picture = pictures;
        }
        for max in WIDTHS {
            for row in crate::rich::wrap(&rich, max) {
                check_row(&row, max);
            }
        }
    }
}

fn check_tables(rich: &Rich) {
    use crate::rich::{
        MAX_MESSAGE_TABLE_ROWS, MAX_TABLE_CELL_BYTES, MAX_TABLE_CELL_LINES, MAX_TABLE_COLS,
        MAX_TABLE_ROWS,
    };
    let mut rows = 0;
    for table in &rich.tables {
        assert!(table.rows.len() <= MAX_TABLE_ROWS, "a table over its rows");
        rows += table.rows.len();
        for row in &table.rows {
            assert!(
                row.cells.len() <= MAX_TABLE_COLS,
                "a table row over its cells"
            );
            for cell in &row.cells {
                assert!(
                    cell.lines.len() <= MAX_TABLE_CELL_LINES,
                    "a table cell over its lines"
                );
                let bytes: usize = cell.lines.iter().flatten().map(|s| s.text.len()).sum();
                // The cap, and the `…` that says the cell was cut there.
                assert!(
                    bytes <= MAX_TABLE_CELL_BYTES + '…'.len_utf8(),
                    "a table cell over its bytes"
                );
            }
        }
    }
    assert!(
        rows <= MAX_MESSAGE_TABLE_ROWS,
        "a message over its table rows"
    );
}

/// A row takes no more cells than asked for (or two, the width of one wide character),
/// unless it is a single grapheme, which cannot be split (some take four cells). Those
/// that take no cell do not count: they stand beside it without making the row wider.
fn check_row(row: &WrappedRow, max: usize) {
    assert_shown(&row.prefix, "a row's prefix");
    let mut cells = 0;
    let mut graphemes = 0;
    for segment in &row.segments {
        assert_shown(&segment.text, "a row");
        cells += width(&segment.text);
        graphemes += segment
            .text
            .graphemes(true)
            .filter(|g| width(g) > 0)
            .count();
    }
    assert!(
        cells <= max.max(2) || graphemes <= 1,
        "a row of {cells} cells wrapped to {max}"
    );
}

/// F3: the helpers every piece of text on screen goes through.
pub fn text(data: &[u8]) {
    let Some(raw) = text_of(data) else {
        return;
    };
    let clean = sanitize(raw);
    assert!(
        !clean.chars().any(|c| unsafe_char(c) && c != '\n'),
        "sanitize left a control or direction character"
    );
    check_marks(&clean, "sanitize's text");
    assert!(
        sanitize(&clean) == clean,
        "sanitize changed text it had made safe"
    );
    let line = sanitize_line(raw);
    assert_shown(&line, "sanitize_line's text");
    for max in [0, 1, 2, 3, 7, 40, 120] {
        for row in crate::text::wrap(&clean, max) {
            check_fits(&row, max, "wrap");
        }
        for row in crate::text::wrap_at_spaces(&clean, max) {
            check_fits(&row, max, "wrap_at_spaces");
        }
        let cut = crate::text::truncate(&line, max);
        assert!(width(&cut) <= max, "truncate gave more than {max} cells");
        if width(&line) <= max {
            assert!(cut == line, "truncate changed text that fits");
        } else if let Some(kept) = cut.strip_suffix('…') {
            assert!(line.starts_with(kept), "truncate kept other text");
        } else {
            assert!(cut.is_empty() && max == 0, "truncate cut without saying so");
        }
        let (head, tail) = crate::text::split_at_width(&line, max);
        assert!(
            head.len() + tail.len() == line.len() && line.starts_with(head),
            "split_at_width's halves are not the text"
        );
        let head_cells: usize = head.graphemes(true).map(width).sum();
        assert!(head_cells <= max, "split_at_width's head is too wide");
        let first = crate::text::first_line(raw, max);
        assert_shown(&first, "first_line's text");
        assert!(
            width(&first) <= max,
            "first_line gave more than {max} cells"
        );
    }
    check_drawn_width(&line);
    for row in crate::text::wrap(&line, 40) {
        check_drawn_width(&row);
    }
}

/// Text made safe keeps at most [`MAX_JOINED`] marks (and joiners) on a character: a
/// letter under thousands of them fills one cell, and all of them go to the terminal on
/// every redraw.
#[track_caller]
fn check_marks(text: &str, what: &str) {
    assert!(
        text.graphemes(true)
            .all(|grapheme| grapheme.chars().nth(MAX_JOINED + 1).is_none()),
        "{what} keeps more than {MAX_JOINED} marks on a character"
    );
}

/// A wrapped row fits, unless it is one grapheme wider than the row.
#[track_caller]
fn check_fits(row: &str, max: usize, by: &str) {
    assert!(
        width(row) <= max.max(1) || row.graphemes(true).count() <= 1,
        "{by} made a row of {} cells for {max}",
        width(row)
    );
}

/// What ratatui draws of `shown` takes exactly the cells our width says: all layout
/// (wrapping, cutting, tables, where a click lands) counts with ours.
#[track_caller]
fn check_drawn_width(shown: &str) {
    let cells = width(shown);
    if cells > 1000 {
        return;
    }
    let area = Rect::new(0, 0, u16::try_from(cells + 8).unwrap_or(u16::MAX), 1);
    let mut buffer = Buffer::empty(area);
    let (end, _) = buffer.set_stringn(0, 0, shown, usize::MAX, Style::default());
    assert!(
        usize::from(end) == cells,
        "ratatui draws {end} cells where we count {cells}"
    );
}

/// F4: what the user types, made into a message: its marks (accepted completions) given
/// after NUL bytes, each `kind \x01 at \x01 label \x01 target` with the kind `u` (a
/// person), `r` (a room link), `n` (`@room`) or `e` (a custom emoji).
pub fn format(data: &[u8]) {
    let Some(input) = text_of(data) else {
        return;
    };
    let mut parts = input.split('\0');
    let typed = parts.next().unwrap_or_default();
    let marks: Vec<MentionMark> = parts.take(16).filter_map(mark).collect();
    for unclosed in [false, true] {
        assert!(
            crate::complete::code_mask(typed, unclosed).len() == typed.len(),
            "code_mask's mask is not one per byte"
        );
    }
    let keep_empty = marks.len() % 2 == 1;
    match crate::format::parse_with_mentions(typed, &marks, keep_empty) {
        Outgoing::Text { html, .. }
        | Outgoing::Emote { html, .. }
        | Outgoing::Notice { html, .. } => {
            // What is sent is what the timeline shows of it.
            if let Some(html) = html {
                check_rich(crate::rich::from_html(&html));
            }
        }
        Outgoing::Rejected(_) => {}
    }
}

fn mark(spec: &str) -> Option<MentionMark> {
    let mut fields = spec.split('\u{1}');
    let kind = fields.next()?;
    let at = fields.next().and_then(|at| at.parse().ok());
    let label = fields.next().unwrap_or_default();
    let target = fields.next().unwrap_or_default();
    let mark = match kind {
        "u" => MentionMark::user(label, target),
        "r" => MentionMark::room_link(label, target),
        "n" => MentionMark::room_notification(),
        "e" => MentionMark::emoticon(label, target),
        _ => return None,
    };
    Some(mark.with_at(at))
}

/// F6: a code block in a language that has a grammar (the first byte picks it): its
/// text stays what it was, only marked.
pub fn highlight(data: &[u8]) {
    let Some((&choice, code)) = data.split_first() else {
        return;
    };
    let Some(code) = text_of(code) else {
        return;
    };
    let lang = LANGUAGES[usize::from(choice) % LANGUAGES.len()];
    let escaped = code
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let mut rich = crate::rich::from_html(&format!(
        "<pre><code class=\"language-{lang}\">{escaped}</code></pre>"
    ));
    let shown = |rich: &Rich| -> Vec<String> {
        rich.lines
            .iter()
            .map(|line| line.segments.iter().map(|s| s.text.as_str()).collect())
            .collect()
    };
    let before = shown(&rich);
    let blocks = rich.code_blocks.clone();
    #[cfg(all(feature = "fuzzing", not(test)))]
    crate::highlight::forget_overruns();
    crate::highlight::colour(&mut rich);
    assert!(shown(&rich) == before, "colouring changed the code");
    assert!(
        rich.code_blocks == blocks,
        "colouring changed what is copied"
    );
}

/// Language names with a grammar (syntect's defaults), and a few that are mapped to
/// one; `crate::highlight` knows them all.
const LANGUAGES: [&str; 64] = [
    "actionscript",
    "applescript",
    "asp",
    "bash",
    "bat",
    "bibtex",
    "c",
    "c#",
    "c++",
    "clojure",
    "css",
    "d",
    "diff",
    "dot",
    "erlang",
    "go",
    "groovy",
    "haml",
    "haskell",
    "html",
    "java",
    "javascript",
    "jsp",
    "json",
    "latex",
    "lisp",
    "lua",
    "makefile",
    "markdown",
    "matlab",
    "ocaml",
    "ocamllex",
    "ocamlyacc",
    "objective-c",
    "objective-c++",
    "pascal",
    "perl",
    "php",
    "python",
    "r",
    "rd",
    "re",
    "rst",
    "ruby",
    "rust",
    "sass",
    "scala",
    "sql",
    "tcl",
    "textile",
    "xml",
    "xslt",
    "yaml",
    "javadoc",
    "erb",
    "properties",
    "sh",
    "ts",
    "kotlin",
    "jsonc",
    "fish",
    "h",
    "lhs",
    "tex",
];

/// F7: a syntax pack as the browser fetches it (natively it is read and dropped).
pub fn syntax_pack(data: &[u8]) {
    let _ = crate::highlight::install_syntaxes(data);
}

// ----- pictures -------------------------------------------------------------------------

/// F5: a picture, its header read as for the browser's decoder, then decoded in the
/// browser's limits for a message, a custom emoji or the viewer, or (natively) as an
/// avatar: the first byte picks which.
pub fn images(data: &[u8]) {
    use crate::images::{
        AVATAR_PIXELS, BROWSER_FULL_PIXELS, BROWSER_THUMBNAIL_PIXELS, EMOTE_PIXELS,
    };
    let Some((&choice, bytes)) = data.split_first() else {
        return;
    };
    if let Ok(header) = crate::images::check_browser_bitmap_header(bytes) {
        let (w, h) = header.dimensions;
        assert!(
            w > 0 && h > 0 && !DecodeLimits::BROWSER_BITMAP.exceeds_dimensions(w, h),
            "a picture's header passed outside the browser's limits"
        );
        assert!(
            header.oriented_dimensions == (w, h) || header.oriented_dimensions == (h, w),
            "a picture turned into other dimensions"
        );
    }
    let _ = crate::images::is_animated_png(bytes);
    if let Ok(avatar_hdr) = crate::images::check_browser_avatar_header(bytes) {
        let (w, h) = avatar_hdr.dimensions;
        assert!(
            w > 0 && h > 0 && !DecodeLimits::BROWSER_AVATAR.exceeds_dimensions(w, h),
            "an avatar's header passed outside the browser's avatar limits"
        );
        assert!(
            avatar_hdr.mime != "image/heif",
            "HEIF must never pass check_browser_avatar_header"
        );
        assert!(
            avatar_hdr.oriented_dimensions == (w, h) || avatar_hdr.oriented_dimensions == (h, w),
            "an avatar turned into other dimensions"
        );
    }
    let _ = crate::images::jpeg_header(bytes);
    match choice % 4 {
        0 => decoded(bytes, BROWSER_THUMBNAIL_PIXELS),
        1 => decoded(bytes, EMOTE_PIXELS),
        2 => decoded(bytes, BROWSER_FULL_PIXELS),
        _ => {
            if let Ok(avatar) = crate::images::decode_avatar(bytes) {
                let (w, h) = (avatar.pixels.width(), avatar.pixels.height());
                assert!(
                    w == h && w >= 1 && w <= AVATAR_PIXELS.0,
                    "an avatar of {w}x{h} pixels"
                );
            }
        }
    }
}

#[track_caller]
fn decoded(bytes: &[u8], max: (u32, u32)) {
    if let Ok(decoded) = decode_with_limits(bytes, max, DecodeLimits::BROWSER) {
        let (w, h) = (decoded.pixels.width(), decoded.pixels.height());
        assert!(
            w >= 1 && h >= 1 && w <= max.0 && h <= max.1,
            "a picture of {w}x{h} pixels decoded for {}x{}",
            max.0,
            max.1
        );
    }
}

/// F16: a file made ready to be sent without its metadata (`crate::picture_metadata`).
/// What comes back of a picture is that picture still, no longer than it was but for a
/// small block that says how it is turned, ends where its image does, and has nothing
/// left to take out: neither for a second round nor for other readers of such blocks.
pub fn picture_metadata(data: &[u8]) {
    use crate::picture_metadata::{What, check, clean, what};
    use image::{ImageDecoder, ImageFormat, ImageReader};

    /// The new Exif block with what a PNG chunk has around it, the most of the formats.
    const TURNED: usize = 26 + 12;

    let checked = check("file", None, data);
    let cleaned = clean("file", None, data.to_vec());
    let format = match what("file", None, data) {
        What::Other => {
            assert!(
                checked.is_ok() && cleaned.as_deref() == Ok(data),
                "a file that is no picture was changed or refused"
            );
            return;
        }
        What::Uncleanable => {
            assert!(
                checked.is_err() && cleaned.is_err(),
                "a picture that cannot be cleaned was let through"
            );
            return;
        }
        What::Cleanable(format) => format,
    };
    let Ok(cleaned) = cleaned else {
        return;
    };
    assert!(checked.is_ok(), "the check refused what can be cleaned");
    assert!(
        cleaned.len() <= data.len() + TURNED,
        "a cleaned picture of {} bytes made of {}",
        cleaned.len(),
        data.len()
    );
    assert!(
        clean("file", None, cleaned.clone()).as_ref() == Ok(&cleaned),
        "a second round changed or refused a cleaned picture"
    );
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign image::ImageFormat")]
    let end: &[u8] = match format {
        ImageFormat::Jpeg => &[0xFF, 0xD9],
        ImageFormat::Png => b"\0\0\0\0IEND\xaeB`\x82",
        ImageFormat::Gif => b";",
        _ => b"",
    };
    assert!(
        cleaned.ends_with(end),
        "something follows the end of the image"
    );
    let reader = ImageReader::with_format(std::io::Cursor::new(&cleaned), format);
    let Ok(mut decoder) = reader.into_decoder() else {
        return;
    };
    if let Ok(Some(exif)) = decoder.exif_metadata() {
        // One directory of one entry, the orientation, and no place.
        assert!(
            exif.len() == 26 && exif.starts_with(b"II*\0\x08\0\0\0\x01\0\x12\x01"),
            "an Exif block other than ours is left"
        );
    }
    assert!(
        !matches!(decoder.xmp_metadata(), Ok(Some(_))),
        "XMP is left"
    );
    assert!(
        !matches!(decoder.iptc_metadata(), Ok(Some(_))),
        "IPTC is left"
    );
}

/// The limits of [`animation`]: small, so that many files are tried in a second. The time
/// is looked at between frames; `fuzz/run.sh` has a limit for the whole.
#[cfg(not(target_family = "wasm"))]
const FEW_FRAMES: crate::images::animation::Caps = crate::images::animation::Caps {
    frames: 12,
    bytes: 1024 * 1024,
    canvas: 256 * 256,
    time: std::time::Duration::from_secs(1),
};

/// The frames of the file after the first byte, which says how many cells of which size it
/// is shown in, and whether the terminal takes compressed data; and their size in pixels.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn frames_of(
    data: &[u8],
) -> Option<(
    Result<crate::images::Animation, crate::images::Refused>,
    (u32, u32),
)> {
    use crate::images::{Graphics, Job, Protocol};
    let (&choice, file) = data.split_first()?;
    let pick = |all: [(u16, u16); 4], choice: u8| all[usize::from(choice % 4)];
    let size = pick([(1, 1), (3, 2), (7, 3), (20, 10)], choice);
    let font = pick([(8, 16), (10, 20), (9, 19), (17, 34)], choice / 4);
    let protocol = Protocol::Kitty {
        compress: choice / 16 % 2 == 1,
        animate: true,
    };
    let job = Job {
        id: 7,
        size,
        graphics: Graphics {
            protocol: Some(protocol),
            font,
        },
    };
    let shown = |cells: u16, cell: u16| u32::from(cells) * u32::from(cell);
    let shown = (shown(size.0, font.0), shown(size.1, font.1));
    let made = crate::images::animation::prepare_within(file, job, FEW_FRAMES);
    Some((made, shown))
}

/// A picture that moves (GIF, WebP, APNG), made into what the terminal is sent: no more
/// frames and bytes than the limits allow and than are counted, all of one size, none
/// smaller than half of what is shown; and nothing but whole escape sequences, each within
/// what the protocol allows, whose data are the pixels they announce.
#[cfg(not(target_family = "wasm"))]
pub fn animation(data: &[u8]) {
    let Some((Ok(animation), shown)) = frames_of(data) else {
        return;
    };
    let count = animation.frame_count();
    assert!(
        (2..=FEW_FRAMES.frames).contains(&count),
        "an animation of {count} frames"
    );
    assert!(
        animation.bytes() <= FEW_FRAMES.bytes,
        "an animation of {} bytes",
        animation.bytes()
    );
    let first = animation.first_cell();
    let start = first.find("\x1b_G").expect("a first frame without data");
    let (width, height) = check_transmission(&first[start..], "T", true);
    assert!(
        width <= shown.0 && height <= shown.1 && width * 2 >= shown.0 && height * 2 >= shown.1,
        "frames of {width}x{height} pixels for {}x{}",
        shown.0,
        shown.1
    );
    let mut later = 0;
    for frame in animation.later_frames() {
        later += 1;
        let text = text_of(frame).expect("a frame that is no text");
        assert_eq!(
            check_transmission(text, "f", false),
            (width, height),
            "a frame of another size than the first"
        );
    }
    assert_eq!(later + 1, count, "another number of frames than is said");
    assert_eq!(
        (width * height * 4) as usize * count,
        animation.bytes(),
        "another amount of memory than is said"
    );
}

/// The escape sequences of one frame, with what is drawn after them (`text`) or nothing.
/// Returns the size its pixels have.
#[cfg(not(target_family = "wasm"))]
fn check_transmission(sequences: &str, action: &str, text: bool) -> (u32, u32) {
    use std::io::Read;

    use base64::Engine;

    let mut head: Option<HashMap<&str, &str>> = None;
    let mut data = String::new();
    let mut more = true;
    let mut rest = sequences;
    while let Some(sequence) = rest.strip_prefix("\x1b_G") {
        assert!(more, "a sequence after the last one of its frame");
        let (sequence, after) = sequence
            .split_once("\x1b\\")
            .expect("a sequence that does not end");
        let (keys, body) = sequence.split_once(';').expect("a sequence without data");
        assert!(body.len() <= 4096, "{} characters at once", body.len());
        let keys: HashMap<&str, &str> = keys
            .split(',')
            .map(|key| key.split_once('=').expect("a key without a value"))
            .collect();
        assert_eq!(keys.get("q"), Some(&"2"), "the terminal would answer");
        more = keys.get("m") == Some(&"1");
        head.get_or_insert(keys);
        data.push_str(body);
        rest = after;
    }
    assert!(!more, "a frame without an end");
    assert!(
        !rest.contains('\x1b') && (text || rest.is_empty()),
        "something else after a frame"
    );
    let head = head.expect("a frame without a sequence");
    let number = |key: &str| {
        let value = head.get(key).and_then(|value| value.parse::<i32>().ok());
        value.and_then(|value| u32::try_from(value).ok())
    };
    assert_eq!(head.get("a"), Some(&action), "another command");
    assert_eq!(number("i"), Some(7), "a frame of another picture");
    assert!(
        action == "T" || number("z") > Some(0),
        "a frame without a time"
    );
    let size = (number("s").unwrap_or(0), number("v").unwrap_or(0));
    let raw = base64::engine::general_purpose::STANDARD
        .decode(data)
        .expect("data that are not base64");
    let most = (size.0 * size.1 * 4) as usize;
    let pixels = if head.get("o") == Some(&"z") {
        let mut unpacked = Vec::new();
        flate2::read::ZlibDecoder::new(&raw[..])
            .take(most as u64 + 1)
            .read_to_end(&mut unpacked)
            .expect("data that cannot be unpacked");
        unpacked.len()
    } else {
        raw.len()
    };
    assert_eq!(pixels, most, "other pixels than are said");
    size
}

/// F15: the blurred preview a sender puts with a picture: what passes is as long as its
/// first character says, and decodes at every size to opaque pixels, no more of them
/// than asked. After a NUL byte, a picture (its width, then its RGBA pixels) of which one
/// is made, as for a picture we send.
pub fn blurhash(data: &[u8]) {
    let (text, picture) = match data.iter().position(|byte| *byte == 0) {
        Some(at) => (&data[..at], &data[at + 1..]),
        None => (data, &[][..]),
    };
    if let Some(hash) = text_of(text).and_then(BlurHash::parse) {
        assert_eq!(
            hash.as_str().as_bytes(),
            text,
            "another string than was given"
        );
        check_blurhash(&hash);
    }
    let Some((&width, pixels)) = picture.split_first() else {
        return;
    };
    let width = usize::from(width);
    let Some(height) = pixels.len().checked_div(width * 4) else {
        return;
    };
    let pixels = pixels[..width * height * 4].to_vec();
    match BlurHash::of_rgba(width as u32, height as u32, pixels) {
        Some(hash) => {
            assert_eq!(
                hash.as_str().len(),
                4 + 2 * 12,
                "a picture of ours with other than 12 waves"
            );
            check_blurhash(&hash);
        }
        None => assert!(height == 0, "a picture without a blurred preview"),
    }
}

#[track_caller]
fn check_blurhash(hash: &BlurHash) {
    assert!(
        hash.as_str().is_ascii() && (6..=166).contains(&hash.as_str().len()),
        "a blurred preview of no such length"
    );
    for (width, height) in [(0, 0), (1, 1), (3, 32), (32, 24), (u32::MAX, u32::MAX)] {
        let image = hash.decode(width, height);
        assert_eq!(
            image.dimensions(),
            (width.clamp(1, 32), height.clamp(1, 32)),
            "a preview of another size"
        );
        assert!(
            image.pixels().all(|pixel| pixel.0[3] == 255),
            "a preview one can see through"
        );
    }
}

/// F14: differential check between the streaming WebM/Opus remuxer (`WebmOpusStream`)
/// and the whole-slice remuxer (`remux_bounded` / `remux_salvage_bounded`) across
/// fuzzer-chosen input bytes and split points (1-byte, 1–255 B, variable splits,
/// whole-payload single-chunk, and 512 B–8 KiB multi-slice modes).
///
/// Asserts:
/// - zero panics on hostile bytes in either strict or salvage mode;
/// - bounded `max_input < payload.len()` rejects with `RemuxError::TooLarge` and keeps
///   `peak_buf_bytes() <= max_input`;
/// - on every strict-mode `Ok` parse, `peak_buf_bytes() <= max_chunk + max_element_bytes.max(16)`
///   (non-tautological streaming memory bound: skipped/consumed elements are never retained);
/// - in strict mode, `remux_bounded` succeeding implies `WebmOpusStream::finish(false)`
///   succeeds with byte-identical Ogg, duration, channels, pre-skip, and packet count
///   (the converse `Err/Ok` is permitted because once `WebmOpusStream` has located the Opus
///   track it skips redundant subsequent `Tracks` entries rather than re-parsing them);
/// - in salvage mode, `remux_salvage_bounded` succeeding implies `WebmOpusStream::finish(true)`
///   succeeds with byte-identical Ogg, duration, channels, pre-skip, and packet count
///   (the converse `Err/Ok` is permitted for the same redundant-`Tracks` skipping and
///   because `WebmOpusStream::can_salvage_eof` salvages a truncated trailing top-level
///   element header after valid Opus packets have already been written, whereas the slice
///   parser reads trailing top-level elements after a known-size `Segment` strictly).
pub fn webm_opus(data: &[u8]) {
    use crate::audio::webm_opus::{
        DEFAULT_MAX_OUTPUT, RemuxError, WebmOpusStream, remux_bounded, remux_salvage_bounded,
    };

    let (splits, payload): (Vec<usize>, &[u8]) = if data.len() < 2 {
        (vec![1], data)
    } else {
        match data[0] % 5 {
            0 => (vec![1], &data[1..]),
            1 => (vec![usize::from(data[1]).max(1)], &data[2..]),
            2 => {
                let count = usize::from(data[1] & 7) + 1;
                let end = (2 + count).min(data.len());
                let sizes: Vec<usize> = data[2..end]
                    .iter()
                    .map(|&b| usize::from(b).max(1))
                    .collect();
                let sizes = if sizes.is_empty() { vec![1] } else { sizes };
                (sizes, &data[end..])
            }
            // One-chunk browser delivery (whole payload at once).
            3 => {
                let body = &data[1..];
                (vec![body.len().max(1)], body)
            }
            // Larger multi-chunk browser slices (512 B ..= 8 KiB) that genuinely split
            // inputs well below `fuzz/run.sh`'s 64 KiB `max_len`.
            _ => {
                let slice = (usize::from(data[1] & 15) + 1) * 512;
                (vec![slice], &data[2..])
            }
        }
    };

    let max_input = payload.len().clamp(1, DEFAULT_MAX_OUTPUT);
    let max_output = DEFAULT_MAX_OUTPUT;
    let max_chunk = splits.iter().copied().max().unwrap_or(1).min(payload.len());

    // Non-tautological `max_input` cap check when payload has room to be split below its
    // length: pushing past `small_cap` must fail with `TooLarge` and never buffer more than
    // `small_cap` bytes.
    if payload.len() > 16 {
        let small_cap = (payload.len() / 2).max(1);
        let mut capped = WebmOpusStream::new(small_cap, max_output, small_cap);
        let mut pos = 0usize;
        let mut step_idx = 0usize;
        let mut saw_too_large = false;
        while pos < payload.len() {
            let take = splits[step_idx % splits.len()];
            let end = pos.saturating_add(take).min(payload.len());
            match capped.push(&payload[pos..end]) {
                Ok(()) => {}
                Err(RemuxError::TooLarge) => {
                    saw_too_large = true;
                    break;
                }
                Err(_) => break,
            }
            pos = end;
            step_idx += 1;
        }
        assert!(
            capped.peak_buf_bytes() <= small_cap,
            "capped stream peak_buf {} exceeded small_cap {small_cap}",
            capped.peak_buf_bytes()
        );
        if pos >= payload.len() {
            assert!(
                saw_too_large,
                "capped stream accepted {} bytes past small_cap {small_cap}",
                payload.len()
            );
        }
    }

    let run_stream = |salvage: bool| -> (Result<_, RemuxError>, usize, usize) {
        let mut stream = WebmOpusStream::new(max_input, max_output, payload.len());
        let mut pos = 0usize;
        let mut step_idx = 0usize;
        while pos < payload.len() {
            let take = splits[step_idx % splits.len()];
            let end = pos.saturating_add(take).min(payload.len());
            if let Err(err) = stream.push(&payload[pos..end]) {
                return (
                    Err(err),
                    stream.peak_buf_bytes(),
                    stream.max_element_bytes(),
                );
            }
            pos = end;
            step_idx += 1;
        }
        let peak = stream.peak_buf_bytes();
        let max_elem = stream.max_element_bytes();
        (stream.finish(salvage), peak, max_elem)
    };

    let strict_slice = remux_bounded(payload, max_output);
    let (strict_stream, strict_peak, strict_max_elem) = run_stream(false);
    match (&strict_slice, &strict_stream) {
        (Ok(expected), Ok(got)) => {
            assert_eq!(
                got.ogg, expected.ogg,
                "strict streaming Ogg differed from slice remux"
            );
            assert_eq!(got.duration, expected.duration);
            assert_eq!(got.channels, expected.channels);
            assert_eq!(got.pre_skip, expected.pre_skip);
            assert_eq!(got.packets, expected.packets);
            assert!(
                strict_peak <= max_chunk.saturating_add(strict_max_elem.max(16)),
                "strict stream peak_buf {strict_peak} exceeded max_chunk ({max_chunk}) + max_elem ({strict_max_elem})"
            );
        }
        (Ok(_), Err(err)) => {
            panic!("strict stream rejected valid input that remux_bounded accepted: {err:?}");
        }
        (Err(_), Ok(_)) | (Err(_), Err(_)) => {}
    }

    let salvage_slice = remux_salvage_bounded(payload, max_output);
    let (salvage_stream, _, _) = run_stream(true);
    match (&salvage_slice, &salvage_stream) {
        (Ok(expected), Ok(got)) => {
            assert_eq!(
                got.ogg, expected.ogg,
                "salvage streaming Ogg differed from slice salvage remux"
            );
            assert_eq!(got.duration, expected.duration);
            assert_eq!(got.channels, expected.channels);
            assert_eq!(got.pre_skip, expected.pre_skip);
            assert_eq!(got.packets, expected.packets);
        }
        (Ok(_), Err(err)) => {
            panic!("salvage stream rejected input that remux_salvage_bounded accepted: {err:?}");
        }
        (Err(_), Ok(_)) | (Err(_), Err(_)) => {}
    }
}

// ----- addresses ------------------------------------------------------------------------

/// F8: an address typed, pasted or found in a message: what passes reads again as what
/// it says it is.
pub fn addresses(data: &[u8]) {
    use crate::manage::{Address, VIA_MAX};
    let Some(input) = text_of(data) else {
        return;
    };
    let room_or_alias =
        |target: &str| RoomId::parse(target).is_ok() || RoomAliasId::parse(target).is_ok();
    let servers = |via: &[String]| {
        via.len() <= VIA_MAX && via.iter().all(|server| ServerName::parse(server).is_ok())
    };
    match crate::manage::parse_address(input) {
        Ok(Address::User(user)) => {
            assert!(UserId::parse(&user).is_ok(), "an address passed as a user");
        }
        Ok(Address::Room { target, via }) => {
            assert!(room_or_alias(&target), "an address passed as a room");
            assert!(servers(&via), "an address's servers");
        }
        Ok(Address::Event { room, event, via }) => {
            assert!(room_or_alias(&room), "an address passed as a room");
            assert!(
                EventId::parse(&event).is_ok(),
                "an address passed as an event"
            );
            assert!(servers(&via), "an address's servers");
        }
        Err(_) => {}
    }
    let _ = crate::manage::is_matrix_link(input);
    if crate::rich::safe_geo_uri(input) {
        assert!(
            input.starts_with("geo:") && !input.contains(|c: char| c.is_whitespace()),
            "a geo: link passed"
        );
        assert_shown(input, "a geo: link");
    }
    if crate::previews::eligible(input) {
        assert!(
            url::Url::parse(input).is_ok_and(|url| matches!(url.scheme(), "http" | "https")),
            "an address passed for a preview"
        );
    }
    if crate::matrix::is_valid_mxc(input) {
        assert!(
            input.starts_with("mxc://") && !input.contains(char::is_whitespace),
            "an mxc address passed"
        );
    }
    // Ids from other people's state events: a room's predecessor, a tombstone.
    if let Some(id) = crate::manage::checked_room_id(input) {
        assert!(RoomId::parse(&id).is_ok(), "a room id passed");
    }
    for server in [
        crate::manage::server_of_room(input),
        crate::manage::server_of_user(input),
    ]
    .into_iter()
    .flatten()
    {
        assert!(ServerName::parse(&server).is_ok(), "a server name passed");
    }
}

// ----- what servers and programs answer -------------------------------------------------

/// F9: JSON from a server or another program, read by every reader of it: a link
/// preview, a homeserver's push notification, the agent socket's lines, an event's
/// source shown, custom emoji packs.
pub fn json(data: &[u8]) {
    #[cfg(not(target_family = "wasm"))]
    push_notification(data);
    let Some(text) = text_of(data) else {
        return;
    };
    link_preview(text);
    event_source(text);
    emote_packs(text);
    #[cfg(not(target_family = "wasm"))]
    agent_lines(text);
}

fn link_preview(text: &str) {
    use crate::previews::{DESCRIPTION_CHARS, PreviewStore, TITLE_CHARS};
    let raw = worker::parse_preview(text);
    if let Some(raw) = &raw {
        for field in [&raw.title, &raw.site, &raw.description]
            .into_iter()
            .flatten()
        {
            // matrix/previews.rs's FIELD_CAP.
            assert!(
                field.chars().count() <= 2000,
                "a preview's field over its cap"
            );
        }
    }
    let mut store = PreviewStore::default();
    let address = "https://example.org/page";
    assert!(store.request(address), "a fresh store asks");
    store.on_loaded(address, raw);
    if let Some(preview) = store.get(address) {
        assert_shown(&preview.title, "a preview's title");
        assert_shown(&preview.description, "a preview's description");
        // The site's name (40 characters in previews.rs), ` · `, the title; or the
        // description moved up when that is all there is.
        assert!(
            preview.title.chars().count() <= (40 + 3 + TITLE_CHARS).max(DESCRIPTION_CHARS),
            "a preview's title over its cap"
        );
        assert!(
            preview.description.chars().count() <= DESCRIPTION_CHARS,
            "a preview's description over its cap"
        );
    }
}

fn event_source(text: &str) {
    for max in [0, 1, 6, 64, worker::SOURCE_MAX] {
        let (shown, _) = worker::pretty(text, max);
        assert!(shown.len() <= max, "an event's source over {max} bytes");
        assert!(
            !shown.chars().any(|c| unsafe_char(c) && c != '\n'),
            "an event's source holds a control or direction character"
        );
    }
}

fn emote_packs(text: &str) {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(text) {
        if let Some(pack) = worker::parse_pack_json(&value, "Pack", "pack") {
            check_pack(&pack);
        }
        let rooms = worker::parse_emote_rooms_json(&value);
        // matrix/emotes.rs's MAX_PACK_ROOMS and MAX_PACKS_PER_ROOM.
        assert!(rooms.len() <= 8, "packs switched on in too many rooms");
        for (room, keys) in &rooms {
            assert!(RoomId::parse(room).is_ok(), "a pack's room is no room id");
            assert!(
                keys.len() <= 8 && keys.iter().all(|key| key.len() <= 255),
                "a room's packs over their caps"
            );
        }
    }
    let Ok(room) = RoomId::parse("!room:example.org") else {
        return;
    };
    if let Some(pack) = worker::parse_raw_room_image_pack(text, &room, "Room pack", false) {
        check_pack(&pack);
        assert!(
            pack.state_key.as_ref().is_some_and(|key| key.len() <= 255),
            "a pack's state key over its cap"
        );
    }
}

fn check_pack(pack: &worker::EmotePack) {
    // matrix/emotes/events.rs's MAX_IMAGES_PER_PACK and MAX_NAME_WIDTH.
    assert!(
        pack.emojis.len() <= 300 && pack.stickers.len() <= 300,
        "a pack over its images"
    );
    assert_shown(&pack.name, "a pack's name");
    assert!(width(&pack.name) <= 64, "a pack's name over its width");
    let shortcode = |code: &str| {
        assert!(
            !code.is_empty()
                && code.len() <= crate::matrix::MAX_SHORTCODE_LEN
                && !code.contains(|c: char| c.is_whitespace() || c == ':'),
            "a pack's shortcode"
        );
        assert_shown(code, "a pack's shortcode");
    };
    for emoji in &pack.emojis {
        shortcode(&emoji.shortcode);
        assert!(
            crate::matrix::is_valid_mxc(&emoji.url),
            "an emoji's address"
        );
        if let Some(body) = &emoji.body {
            assert_shown(body, "an emoji's name");
        }
    }
    for sticker in &pack.stickers {
        shortcode(&sticker.shortcode);
        assert!(
            crate::matrix::is_valid_mxc(&sticker.url),
            "a sticker's address"
        );
        assert_shown(&sticker.name, "a sticker's name");
        if let Some(mime) = &sticker.mime {
            assert_shown(mime, "a sticker's type");
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn push_notification(body: &[u8]) {
    use crate::push::gateway::{MAX_NOTIFY_DEVICES, Notify, parse_notify};
    if let Ok(Notify::Event(notification)) = parse_notify(body) {
        assert!(
            notification.devices.len() <= MAX_NOTIFY_DEVICES,
            "a notification for too many devices"
        );
        assert!(
            notification.json.len() <= crate::push::MAX_PAYLOAD,
            "a push payload over its bytes"
        );
        let payload = &notification.payload;
        for name in [&payload.room_name, &payload.sender_display_name]
            .into_iter()
            .flatten()
        {
            assert_shown(name, "a name in a push");
            // push/gateway/notify.rs's NAME_BYTES.
            assert!(name.len() <= 256, "a name in a push over its bytes");
        }
        for id in [&payload.room_id, &payload.event_id].into_iter().flatten() {
            assert!(id.len() <= 255, "an id in a push over its bytes");
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn agent_lines(line: &str) {
    use crate::agent::proto::{self, Item, Request};
    use crate::agent::retry::{MAX_RETRY_KEY, RetryKey};
    let room = |room: &str| !room.trim().is_empty() && room.len() <= proto::MAX_ROOM;
    let event = |id: &str| id.starts_with('$') && id.len() <= proto::MAX_ID;
    let retry = |key: &Option<RetryKey>| {
        key.as_ref().is_none_or(|key| {
            (1..=MAX_RETRY_KEY).contains(&key.as_str().len())
                && key
                    .as_str()
                    .chars()
                    .all(|c| matches!(c, 'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '_' | '~' | '-'))
        })
    };
    match Request::parse(line) {
        Ok(Request::Send {
            room: name,
            text,
            key,
        }) => {
            assert!(room(&name) && retry(&key), "a request's room and key");
            assert!(
                text.len() <= proto::MAX_TEXT,
                "a request's text over its bytes"
            );
        }
        Ok(Request::Read { room: name, limit }) => {
            assert!(room(&name), "a request's room");
            assert!((1..=proto::READ_MAX).contains(&limit), "a request's limit");
        }
        Ok(Request::Listen { room: name }) => assert!(room(&name), "a request's room"),
        Ok(Request::Reply {
            room: name,
            event_id,
            text,
            key,
        }) => {
            assert!(room(&name) && event(&event_id), "a reply's room and event");
            assert!(retry(&key), "a reply's key");
            assert!(text.len() <= proto::MAX_TEXT, "a reply over its bytes");
        }
        Ok(Request::Page {
            room: name,
            before,
            limit,
        }) => {
            assert!(room(&name) && event(&before), "a page's room and event");
            assert!((1..=proto::READ_MAX).contains(&limit), "a page's limit");
        }
        Ok(Request::Edit {
            room: name,
            event_id,
            signature,
            text,
            key,
        }) => {
            assert!(room(&name) && event(&event_id), "an edit's room and event");
            assert!(retry(&key), "an edit's key");
            assert!(
                proto::check_signed(&signature, &text).is_ok(),
                "an edit that is not signed"
            );
        }
        Ok(Request::React {
            room: name,
            event_id,
            key,
        }) => {
            assert!(
                room(&name) && event(&event_id),
                "a reaction's room and event"
            );
            assert_shown(&key, "a reaction");
        }
        Ok(Request::Download {
            room: name,
            event_id,
        }) => assert!(
            room(&name) && event(&event_id),
            "a download's room and event"
        ),
        Ok(Request::Upload(upload)) => {
            assert!(
                room(&upload.room) && retry(&upload.key),
                "an upload's room and key"
            );
            assert_shown(&upload.name, "an upload's name");
            assert!(
                !upload.name.is_empty() && !upload.name.contains('/'),
                "an upload's name with a path"
            );
            assert!(
                (1..=proto::MAX_FILE).contains(&upload.bytes),
                "an upload's size"
            );
            let (signature, caption) = (upload.signature.as_deref(), upload.caption.as_deref());
            assert!(
                proto::check_caption(signature, caption).is_ok(),
                "a caption that is not signed"
            );
            assert!(
                upload.reply_to.as_deref().is_none_or(event),
                "an upload's event"
            );
        }
        Ok(Request::Rooms) | Err(_) => {}
    }
    // What a message says, without what nobody sees of it.
    let words = proto::Words::of("text", &crate::text::sanitize(line), line);
    assert_shown(&words.body.replace('\n', " "), "a message's text");
    assert_shown(&words.sender_name, "a sender's name");
    assert!(
        words.body.len() <= proto::MAX_BODY,
        "a message's text over its bytes"
    );
    // What a sender calls a file and says it is, and what a reaction shows.
    if let Some(name) = proto::clean_file_name(line) {
        assert_shown(&name, "a file's name");
        assert!(!name.contains('/'), "a file's name with a path");
    }
    if let Some(mime) = proto::clean_mime(line) {
        assert_shown(&mime, "a file's type");
        assert!(
            mime.len() <= proto::MAX_MIME,
            "a file's type over its bytes"
        );
    }
    for reaction in proto::reactions([(line, 1)]) {
        assert_shown(&reaction.key, "a reaction");
    }
    let kind = crate::agent::filetype::of(line.as_bytes());
    assert!(!kind.ending.is_empty(), "a file without an ending");
    let refusal = |refusal: &proto::Refusal| {
        assert_shown(&refusal.message, "a refusal");
        assert!(
            refusal.message.chars().count() <= proto::MAX_REASON + 1,
            "a refusal over its length"
        );
    };
    if let Some(Err(refused)) = proto::parse_header(line) {
        refusal(&refused);
    }
    match proto::parse_item(line) {
        Some(Item::End(refused)) => refusal(&refused),
        Some(Item::Message(_) | Item::Changed(_) | Item::Room(_) | Item::Gap) | None => {}
    }
}

/// F10: the content of a message, a sticker or a poll as another client sent it, made
/// into what the timeline shows. A poll is given as `{"question", "answers": [[id,
/// text], …], "max_selections", "disclosed", "ended", "votes": {id: [user, …]},
/// "ignored": [user, …]}`, what the SDK's poll state hands over.
pub fn events(data: &[u8]) {
    if let Ok(content) = serde_json::from_slice::<RoomMessageEventContent>(data) {
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "foreign #[non_exhaustive] ruma MessageType"
        )]
        match &content.msgtype {
            MessageType::Audio(audio) => {
                let meta = worker::audio_meta(audio);
                assert!(
                    meta.duration
                        .is_none_or(|length| length <= crate::audio::MAX_DURATION),
                    "a sound's length over its cap"
                );
                assert!(
                    meta.waveform.len() <= crate::audio::MAX_WAVEFORM
                        && meta
                            .waveform
                            .iter()
                            .all(|value| *value <= crate::audio::MAX_AMPLITUDE),
                    "a waveform over its caps"
                );
                if let Some(mime) = &meta.mime {
                    assert_shown(mime, "a sound's type");
                    assert!(mime.chars().count() <= 100, "a sound's type over its cap");
                }
            }
            MessageType::Location(location) => {
                assert_shown(&worker::location_label(location), "a place's name");
                assert!(
                    !worker::format_location(location)
                        .chars()
                        .any(|c| unsafe_char(c) && c != '\n'),
                    "a place holds a control or direction character"
                );
            }
            MessageType::Image(image) => check_image(&worker::image_info(
                image.source.clone(),
                image.filename(),
                image.caption(),
                image.info.as_deref(),
            )),
            _ => {}
        }
    }
    if let Ok(sticker) = serde_json::from_slice::<StickerEventContent>(data) {
        let (image, body) = worker::sticker_parts(&sticker);
        check_image(&image);
        assert_shown(&body, "a sticker's line");
    }
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(data) {
        poll(&value);
    }
}

fn check_image(image: &ImageInfo) {
    assert_shown(&image.key, "a picture's key");
    assert_shown(&image.name, "a picture's name");
    if let Some(caption) = &image.caption {
        assert!(
            !caption.chars().any(|c| unsafe_char(c) && c != '\n'),
            "a caption holds a control or direction character"
        );
    }
    if let Some((w, h)) = image.dimensions {
        assert!(w > 0 && h > 0, "a picture without pixels");
    }
    if let Some(hash) = &image.blurhash {
        assert!(
            BlurHash::parse(hash.as_str()).as_ref() == Some(hash),
            "a blurred preview that is none"
        );
    }
}

fn poll(value: &serde_json::Value) {
    let text = |name: &str| value.get(name).and_then(serde_json::Value::as_str);
    let Some(question) = text("question") else {
        return;
    };
    let answers: Vec<(String, String)> = value
        .get("answers")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|answer| {
            let id = answer.get(0)?.as_str()?;
            let text = answer.get(1)?.as_str()?;
            Some((id.to_owned(), text.to_owned()))
        })
        .collect();
    let users = |list: Option<&serde_json::Value>| -> Vec<OwnedUserId> {
        list.and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|user| UserId::parse(user.as_str()?).ok())
            .collect()
    };
    let votes: HashMap<String, Vec<OwnedUserId>> = value
        .get("votes")
        .and_then(serde_json::Value::as_object)
        .into_iter()
        .flatten()
        .map(|(answer, voters)| (answer.clone(), users(Some(voters))))
        .collect();
    let ignored: HashSet<OwnedUserId> = users(value.get("ignored")).into_iter().collect();
    let Ok(own) = UserId::parse("@me:example.org") else {
        return;
    };
    let flag = |name: &str| value.get(name).and_then(serde_json::Value::as_bool) == Some(true);
    let mut message = Message::default();
    worker::convert_poll_parts(
        &mut message,
        question,
        flag("disclosed"),
        value
            .get("max_selections")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1),
        answers,
        &votes,
        flag("ended"),
        flag("edited"),
        flag("editable"),
        &own,
        &ignored,
    );
    assert_shown(&message.body, "a poll's line");
    let Some(poll) = &message.poll else {
        panic!("a poll made no poll");
    };
    // matrix/convert/polls.rs's TEXT_CHARS and ID_BYTES.
    assert_shown(&poll.question, "a poll's question");
    assert!(
        poll.question.chars().count() <= 600,
        "a poll's question over its cap"
    );
    assert!(
        poll.answers.len() <= crate::modal::MAX_POLL_ANSWERS,
        "a poll over its answers"
    );
    for answer in &poll.answers {
        assert!(
            !answer.id.is_empty() && answer.id.len() <= 255,
            "a poll answer's id"
        );
        assert_shown(&answer.text, "a poll's answer");
        assert!(
            answer.text.chars().count() <= 600,
            "a poll answer over its cap"
        );
    }
}

// ----- the user's own config and terminal -----------------------------------------------

/// A key as written in the `[keys]` table of the config, read for every context.
pub fn keys(data: &[u8]) {
    let Some(spec) = text_of(data) else {
        return;
    };
    for context in crate::keymap::Context::ALL {
        let _ = crate::keymap::parse_key(context, spec);
    }
}

/// The marks an edit starts with, read from the formatted body of the message edited
/// (which another client or a bridge may have written).
pub fn edit_marks(data: &[u8]) {
    let Some(html) = text_of(data) else {
        return;
    };
    for mark in crate::complete::marks_from_message(Some(html), None) {
        assert!(!mark.needle().is_empty(), "a mark with nothing to find");
        match &mark.kind {
            MentionKind::User { user_id, .. } => {
                assert!(
                    UserId::parse(user_id).is_ok(),
                    "a mark's user is no user id"
                );
            }
            MentionKind::RoomNotification
            | MentionKind::RoomLink { .. }
            | MentionKind::Emoticon { .. } => {}
        }
    }
}

/// What the terminal answers at start (or what is typed while it is asked): its
/// background colour (`OSC 11`) and the rest of its reply.
#[cfg(not(target_family = "wasm"))]
pub fn osc11(data: &[u8]) {
    use crate::shell::terminal::termquery;
    let _ = termquery::parse_osc11_payload(data);
    let _ = termquery::parse(data);
}

// ----- the app ----------------------------------------------------------------------------

/// Keys, clicks, window sizes, waits and news from the worker for the demo app, and what
/// its windows keep to after each of them (`crate::app::random` has the rules).
#[cfg(not(target_family = "wasm"))]
pub fn app_events(data: &[u8]) {
    crate::app::random::check(data);
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::panic::{self, AssertUnwindSafe};
    use std::sync::Once;

    use super::{MAX_JOINED, assert_shown, check_fits, check_marks};

    thread_local! {
        /// Whether a test on this thread asks where its next panic is, and the answer.
        static ASKED: Cell<bool> = const { Cell::new(false) };
        static PLACE: RefCell<Option<(String, u32)>> = const { RefCell::new(None) };
    }

    /// Where `check` panics (file and line), the place `fuzz/run.sh` tells faults apart
    /// by. The hook stays: the panics of other threads go to the hook before it.
    fn panics_at(check: impl FnOnce()) -> (String, u32) {
        static HOOK: Once = Once::new();
        HOOK.call_once(|| {
            let previous = panic::take_hook();
            panic::set_hook(Box::new(move |info| {
                if ASKED.get() {
                    let place = info.location().map(|at| (at.file().to_owned(), at.line()));
                    PLACE.set(place);
                } else {
                    previous(info);
                }
            }));
        });
        ASKED.set(true);
        PLACE.set(None);
        let outcome = panic::catch_unwind(AssertUnwindSafe(check));
        ASKED.set(false);
        assert!(outcome.is_err(), "the check passed");
        PLACE.take().expect("a panic with a place")
    }

    /// Two faults that one shared check finds in two places are two findings: the check
    /// panics where it was called, not on its own line, which would make `run.sh` keep
    /// only the first (agy's review of the harness).
    #[test]
    fn a_shared_check_panics_where_it_was_called() {
        let shown = [
            panics_at(|| assert_shown("\u{1b}[2J", "a first place")),
            panics_at(|| assert_shown("\u{202e}", "a second place")),
        ];
        let fits = [
            panics_at(|| check_fits("abcdef", 2, "a first place")),
            panics_at(|| check_fits("abcdef", 3, "a second place")),
        ];
        let stacked = format!("a{}", "\u{0301}".repeat(MAX_JOINED + 1));
        let marks = [
            panics_at(|| check_marks(&stacked, "a first place")),
            panics_at(|| check_marks(&stacked, "a second place")),
        ];
        for [first, second] in [shown, fits, marks] {
            assert_ne!(first, second, "two places, one panic place");
        }
    }

    /// The fuzzers hold sanitized text to text.rs's own cap: a character with all the
    /// marks it may keep passes, one more is a finding.
    #[test]
    fn the_mark_check_holds_text_to_the_cap_sanitize_keeps() {
        let capped = format!("a{}", "\u{0301}".repeat(MAX_JOINED));
        check_marks(&capped, "capped");
        check_marks(
            &crate::text::sanitize(&format!("{capped}{capped}")),
            "sanitized",
        );
        check_marks(
            &crate::text::sanitize(&format!("a{}", "\u{0301}".repeat(1000))),
            "sanitized",
        );
        let over = format!("{capped}\u{0301}");
        panics_at(|| check_marks(&over, "over"));
    }
}
