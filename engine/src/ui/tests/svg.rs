//! A screen as an SVG picture: every cell with its colours, and lines and blocks as shapes, so that
//! it looks as on a terminal wherever it is shown.

use super::*;

/// The screen as an SVG picture, for the README: every cell with its colours, so
/// it looks like the terminal without needing one.
pub(super) fn svg(app: &mut App, width: u16, height: u16) -> String {
    use ratatui::style::{Color, Modifier};
    use std::fmt::Write as _;
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| super::draw(frame, app)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    const CELL_W: f32 = 8.4;
    const CELL_H: f32 = 18.0;
    let hex = |color: Color, base: &str| match color {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        _ => base.to_owned(),
    };
    // The theme's own background and text colour stand in wherever a cell
    // leaves them unset.
    let text = app.theme.style(crate::theme::Role::Text);
    let base_bg = hex(text.bg.unwrap_or(Color::Reset), "#16161d");
    let base_fg = hex(text.fg.unwrap_or(Color::Reset), "#dcd7ba");
    let (base_bg, base_fg) = (base_bg.as_str(), base_fg.as_str());
    let (w, h) = (f32::from(width) * CELL_W, f32::from(height) * CELL_H);
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {w:.0} {h:.0}\" \
         font-family=\"ui-monospace, 'JetBrains Mono', 'DejaVu Sans Mono', Menlo, Consolas, monospace\" \
         font-size=\"14\">\n<clipPath id=\"screen\"><rect width=\"{w:.0}\" height=\"{h:.0}\" rx=\"8\"/></clipPath>\n\
         <g clip-path=\"url(#screen)\">\n<rect width=\"100%\" height=\"100%\" fill=\"{base_bg}\"/>\n"
    );
    for y in 0..height {
        // Backgrounds first, as runs of equal colour.
        let mut x = 0;
        while x < width {
            let cell = &buffer[(x, y)];
            let reversed = cell.modifier.contains(Modifier::REVERSED);
            let bg = if reversed {
                hex(cell.fg, base_fg)
            } else {
                hex(cell.bg, base_bg)
            };
            let start = x;
            while x < width && {
                let c = &buffer[(x, y)];
                let r = c.modifier.contains(Modifier::REVERSED);
                (if r {
                    hex(c.fg, base_fg)
                } else {
                    hex(c.bg, base_bg)
                }) == bg
            } {
                x += 1;
            }
            if bg != base_bg {
                let _ = writeln!(
                    out,
                    "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{CELL_H}\" fill=\"{bg}\"/>",
                    f32::from(start) * CELL_W,
                    f32::from(y) * CELL_H,
                    f32::from(x - start) * CELL_W + 0.2,
                );
            }
        }
        // Then the text, as runs of equal style; a run is stretched to exactly its
        // cells, so columns line up whatever font the viewer has.
        let mut x = 0;
        while x < width {
            let cell = &buffer[(x, y)];
            let style = (cell.fg, cell.bg, cell.modifier);
            let start = x;
            let mut text = String::new();
            let mut cells = 0u16;
            while x < width {
                let c = &buffer[(x, y)];
                if (c.fg, c.bg, c.modifier) != style {
                    break;
                }
                let symbol = c.symbol();
                // Lines and blocks are drawn, not typed: fonts differ too much.
                if let Some(drawn) = shape(symbol, f32::from(x) * CELL_W, f32::from(y) * CELL_H) {
                    if !text.is_empty() {
                        break;
                    }
                    let reversed = c.modifier.contains(Modifier::REVERSED);
                    let fg = if reversed {
                        hex(c.bg, base_bg)
                    } else {
                        hex(c.fg, base_fg)
                    };
                    let opacity = if c.modifier.contains(Modifier::DIM) {
                        " opacity=\"0.55\""
                    } else {
                        ""
                    };
                    let _ = writeln!(out, "<g fill=\"{fg}\" stroke=\"{fg}\"{opacity}>{drawn}</g>");
                    x += 1;
                    cells = 0;
                    break;
                }
                let wide = crate::text::width(symbol) > 1;
                // A wide character stands alone, so it cannot shift its neighbours.
                if wide && !text.is_empty() {
                    break;
                }
                text.push_str(symbol);
                let step = crate::text::width(symbol).max(1) as u16;
                cells += step;
                x += step;
                if wide {
                    break;
                }
            }
            if text.trim().is_empty() {
                continue;
            }
            let reversed = style.2.contains(Modifier::REVERSED);
            let fg = if reversed {
                hex(style.1, base_bg)
            } else {
                hex(style.0, base_fg)
            };
            let escaped = text
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            let weight = if style.2.contains(Modifier::BOLD) {
                " font-weight=\"bold\""
            } else {
                ""
            };
            let slant = if style.2.contains(Modifier::ITALIC) {
                " font-style=\"italic\""
            } else {
                ""
            };
            let opacity = if style.2.contains(Modifier::DIM) {
                " opacity=\"0.55\""
            } else {
                ""
            };
            let decoration = if style.2.contains(Modifier::CROSSED_OUT) {
                " text-decoration=\"line-through\""
            } else if style.2.contains(Modifier::UNDERLINED) {
                " text-decoration=\"underline\""
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "<text x=\"{:.1}\" y=\"{:.1}\" textLength=\"{:.1}\" lengthAdjust=\"spacingAndGlyphs\" \
                 xml:space=\"preserve\" fill=\"{fg}\"{weight}{slant}{opacity}{decoration}>{escaped}</text>",
                f32::from(start) * CELL_W,
                f32::from(y) * CELL_H + 13.5,
                f32::from(cells) * CELL_W,
            );
        }
    }
    out.push_str("</g>\n</svg>\n");
    out
}

/// Box-drawing and block characters as SVG shapes within their cell.
fn shape(symbol: &str, x: f32, y: f32) -> Option<String> {
    const W: f32 = 8.4;
    const H: f32 = 18.0;
    let (cx, cy) = (x + W / 2.0, y + H / 2.0);
    let (l, r, t, b) = (x - 0.1, x + W + 0.1, y - 0.1, y + H + 0.1);
    let line = |x1: f32, y1: f32, x2: f32, y2: f32, width: f32| {
        format!(
            "<path d=\"M{x1:.1} {y1:.1} L{x2:.1} {y2:.1}\" stroke-width=\"{width}\" fill=\"none\"/>"
        )
    };
    let rect = |x: f32, y: f32, w: f32, h: f32| {
        format!(
            "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" stroke=\"none\"/>"
        )
    };
    // A rounded corner: from one edge's middle to the centre region and on.
    let corner = |from: (f32, f32), to: (f32, f32)| {
        format!(
            "<path d=\"M{:.1} {:.1} Q{cx:.1} {cy:.1} {:.1} {:.1}\" stroke-width=\"1\" fill=\"none\"/>",
            from.0, from.1, to.0, to.1
        )
    };
    Some(match symbol {
        "─" => line(l, cy, r, cy, 1.0),
        "│" => line(cx, t, cx, b, 1.0),
        "┃" => line(cx, t, cx, b, 2.2),
        "╭" | "┌" => corner((cx, b), (r, cy)),
        "╮" | "┐" => corner((l, cy), (cx, b)),
        "╰" | "└" => corner((cx, t), (r, cy)),
        "╯" | "┘" => corner((l, cy), (cx, t)),
        "├" => format!("{}{}", line(cx, t, cx, b, 1.0), line(cx, cy, r, cy, 1.0)),
        "┤" => format!("{}{}", line(cx, t, cx, b, 1.0), line(l, cy, cx, cy, 1.0)),
        "▌" => rect(x, y, W / 2.0, H),
        "▐" => rect(x + W / 2.0, y, W / 2.0, H),
        "▀" => rect(x, y, W + 0.2, H / 2.0),
        "▄" => rect(x, y + H / 2.0, W + 0.2, H / 2.0),
        "█" => rect(x, y, W + 0.2, H),
        _ => return None,
    })
}
