use super::{
    MAX_MESSAGE_TABLE_ROWS, MAX_TABLE_CELL_BYTES, MAX_TABLE_CELL_LINES, MAX_TABLE_COLS,
    MAX_TABLE_ROWS,
};
use crate::rich::tests::{texts, wrapped_texts};
use crate::rich::{from_html, wrap};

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
