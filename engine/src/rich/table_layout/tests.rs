use crate::rich::tests::{rows, wrapped_texts};
use crate::rich::{MAX_TABLE_CELL_BYTES, from_html, wrap};
use crate::text::width;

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
