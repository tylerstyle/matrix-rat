//! Adding a device with a QR code: the code itself, and the steps around it.

use ratatui::Frame;
use ratatui::buffer::Cell;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Clear;

use super::devices::{Dialog, FieldSpec, draw_dialog};
use super::hit::HitId;
use super::modal::{button, popup, row};
use crate::action::Action;
use crate::app::App;
use crate::app::grant::APPROVE_BUTTONS;
use crate::devices::Click;
use crate::grant::{
    Digits, Grant, MAY_STILL_COME, Modules, QUIET, QUIET_MIN, Refusal, Step, end_outcome,
    end_words, may_try_again,
};
use crate::matrix::ServerBackup;
use crate::text::{sanitize_line, truncate, width, wrap};
use crate::theme::{ColorScheme, Role, Theme};

const TITLE: &str = "Add a device with a QR code";
/// Columns for the words beside the code. With a code of 41 modules (what current
/// servers give) and the least light border it is just the 80 columns of a small window.
const BESIDE: u16 = 34;
/// Columns of the approval address that are shown, some four rows: it begins with where
/// it goes, and a longer one would leave no room for the warning about it.
const ADDRESS_SHOWN: usize = 240;
/// Rows for the words below the code, in a window that is high and narrow.
const BELOW: u16 = 11;

/// Where the code goes, and its words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    /// The popup's frame; without, the whole screen is taken.
    frame: Option<Rect>,
    /// The code with its light border.
    code: Rect,
    /// That border, in modules.
    quiet: u16,
    words: Rect,
}

/// The columns and rows a code takes: a module is a column wide and half a row high.
fn size(side: u16, quiet: u16) -> (u16, u16) {
    let side = side + 2 * quiet;
    (side, side.div_ceil(2))
}

/// Where a code of `side` modules fits in `area`: as a popup where there is room, else
/// over the whole screen, with the words beside it or, in a narrow window, below.
fn place(area: Rect, side: u16) -> Option<Place> {
    let (w, h) = size(side, QUIET);
    // The frame takes a row above and below, and two columns on each side.
    let (outer_w, outer_h) = (w + 2 + BESIDE + 4, h + 2);
    if area.width >= outer_w && area.height >= outer_h {
        let frame = Rect::new(
            area.x + (area.width - outer_w) / 2,
            area.y + (area.height - outer_h) / 2,
            outer_w,
            outer_h,
        );
        return Some(Place {
            frame: Some(frame),
            code: Rect::new(frame.x + 2, frame.y + 1, w, h),
            quiet: QUIET,
            words: Rect::new(frame.x + 2 + w + 2, frame.y + 1, BESIDE, h),
        });
    }
    (QUIET_MIN..=QUIET)
        .rev()
        .find_map(|quiet| {
            let (w, h) = size(side, quiet);
            (area.width > w + BESIDE && area.height >= h).then(|| Place {
                frame: None,
                code: Rect::new(area.x, area.y, w, h),
                quiet,
                words: Rect::new(area.x + w + 1, area.y, area.width - w - 1, area.height),
            })
        })
        .or_else(|| {
            (QUIET_MIN..=QUIET).rev().find_map(|quiet| {
                let (w, h) = size(side, quiet);
                (area.width >= w && area.height >= h + BELOW).then(|| Place {
                    frame: None,
                    code: Rect::new(area.x + (area.width - w) / 2, area.y, w, h),
                    quiet,
                    words: Rect::new(area.x, area.y + h, area.width, area.height - h),
                })
            })
        })
}

/// Draws the code dark on light, whatever the theme: that is how it is read. Each cell
/// is two modules, one above the other.
fn draw_code(
    frame: &mut Frame,
    theme: &Theme,
    scheme: ColorScheme,
    at: Rect,
    code: &Modules,
    quiet: u16,
) {
    // Without colours the terminal's own two have to do: its text on its background,
    // turned round where the background is the dark one.
    let light_paper = !theme.has_colors() && scheme == ColorScheme::Light;
    let (paper, ink) = if theme.has_colors() {
        let (black, white) = (theme.color(0, 0, 0), theme.color(255, 255, 255));
        (
            Style::new().fg(black).bg(white),
            Style::new().fg(white).bg(black),
        )
    } else {
        let (plain, reversed) = (Style::new(), Style::new().add_modifier(Modifier::REVERSED));
        if light_paper {
            (plain, reversed)
        } else {
            (reversed, plain)
        }
    };
    let buffer = frame.buffer_mut();
    let quiet = i32::from(quiet);
    for row in 0..at.height {
        for column in 0..at.width {
            let x = i32::from(column) - quiet;
            let y = i32::from(row) * 2 - quiet;
            // A whole cell is a blank one, which no font draws with a gap.
            let (symbol, style) = match (code.is_dark(x, y), code.is_dark(x, y + 1)) {
                (false, false) => (" ", paper),
                (true, true) => (" ", ink),
                (true, false) => ("▀", paper),
                (false, true) => ("▄", paper),
            };
            if let Some(cell) = buffer.cell_mut((at.x + column, at.y + row)) {
                // Nothing of what was there may stay (the dimming of the backdrop).
                *cell = Cell::default();
                cell.set_symbol(symbol).set_style(style);
            }
        }
    }
}

/// What stands beside the code: for the device that shows it to add another one, and for
/// the one that logs in with it.
pub(super) struct CodeWords {
    pub title: &'static str,
    /// What to do on the other device.
    pub how: &'static str,
    /// Whose device that has to be.
    pub warning: &'static str,
}

const WORDS: CodeWords = CodeWords {
    title: TITLE,
    how: "On the new device, choose to log in with a QR code and scan this one.",
    warning: "Only with a device of your own: whoever scans it and gets your approval is in \
              your account.",
};

pub(super) fn draw_code_step(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    code: &Modules,
    said: &CodeWords,
) {
    let Some(place) = place(area, code.side()) else {
        return too_small(frame, app, area, said.title, code.side());
    };
    let theme = app.theme.clone();
    let words = match place.frame {
        Some(rect) => {
            popup(frame, app, area, rect, said.title, "Esc cancel");
            place.words
        }
        None => {
            super::dim_backdrop(frame, app, area, Some(area));
            app.hits.add(area, HitId::Overlay);
            frame.render_widget(Clear, area);
            frame.buffer_mut().set_style(area, theme.style(Role::Text));
            place.words
        }
    };
    draw_code(
        frame,
        &theme,
        app.color_scheme,
        place.code,
        code,
        place.quiet,
    );

    let mut lines: Vec<(String, Role)> = Vec::new();
    let mut say = |text: &str, role: Role| {
        if !lines.is_empty() {
            lines.push((String::new(), role));
        }
        lines.extend(
            wrap(text, usize::from(words.width.max(1)))
                .into_iter()
                .map(|part| (part, role)),
        );
    };
    if place.frame.is_none() {
        say(said.title, Role::TitleFocused);
    }
    say(said.how, Role::Text);
    say(said.warning, Role::Error);
    say("It works for a few minutes only.", Role::Muted);
    // The way out is always there: the button, and in the whole screen the hint that
    // else stands in the popup's border.
    let hint = u16::from(place.frame.is_none());
    let foot = 1 + hint;
    let room = usize::from(words.height.saturating_sub(foot));
    if lines.len() > room {
        lines.retain(|(text, _)| !text.is_empty());
        lines.truncate(room);
    }
    let gap = u16::from(lines.len() < room);
    let mut y = 0;
    for (text, role) in lines {
        frame.render_widget(
            Line::from(Span::styled(text, theme.style(role))),
            row(words, y),
        );
        y += 1;
    }
    y += gap;
    const CANCEL: &str = " Cancel ";
    let at = Rect {
        width: (width(CANCEL) as u16).min(words.width),
        ..row(words, y)
    };
    button(frame, &theme, at, CANCEL, false);
    app.hits.add(at, HitId::Do(Action::Devices(Click::Cancel)));
    if hint == 1 {
        const HINT: &str = "Esc cancel";
        let at = Rect {
            width: (width(HINT) as u16).min(words.width),
            ..row(words, words.height.saturating_sub(1))
        };
        frame.render_widget(Line::from(Span::styled(HINT, theme.style(Role::Muted))), at);
        app.hits.add(at, HitId::PopupEscape);
    }
}

/// Half a code helps nobody: says how large the window has to be.
fn too_small(frame: &mut Frame, app: &mut App, area: Rect, title: &str, side: u16) {
    let (w, h) = size(side, QUIET_MIN);
    let body = vec![
        (
            format!(
                "This window is too small for the QR code: it needs {} columns and {h} rows, \
                 or {w} columns and {} rows, and has {} and {}.",
                w + 1 + BESIDE,
                h + BELOW,
                area.width,
                area.height,
            ),
            Role::Text,
        ),
        (String::new(), Role::Text),
        (
            "Make the window larger or its letters smaller: the code then shows by itself."
                .to_owned(),
            Role::Muted,
        ),
    ];
    let dialog = Dialog {
        title,
        footer: "Esc cancel",
        body,
        fields: Vec::new(),
        buttons: vec![(" Cancel ", Click::Cancel, false)],
        disabled: &[],
        note: None,
        paste_text: false,
    };
    draw_dialog(frame, app, area, dialog);
}

/// The step in which the digits of the other device are typed, and the wait for it once
/// they are sent.
pub(super) fn digits_dialog<'a>(title: &'a str, digits: &'a mut Digits) -> Dialog<'a> {
    let mut dialog = Dialog {
        title,
        footer: "Esc cancel",
        body: Vec::new(),
        fields: Vec::new(),
        buttons: Vec::new(),
        disabled: &[],
        note: None,
        paste_text: false,
    };
    if digits.sent {
        dialog
            .body
            .push(("Waiting for the other device…".to_owned(), Role::Muted));
        dialog.buttons.push((" Cancel ", Click::Cancel, false));
        return dialog;
    }
    dialog.body.extend([
        (
            "A device has scanned the code. It shows two digits: type them here.".to_owned(),
            Role::Text,
        ),
        (String::new(), Role::Text),
        (
            "They prove that it is your device that scanned the code. If yours shows none, \
             somebody else's did: cancel."
                .to_owned(),
            Role::Muted,
        ),
    ]);
    dialog.footer = "Enter send · Esc cancel";
    dialog.note = digits.error.map(|error| (error.to_owned(), Role::Error));
    dialog.fields.push(FieldSpec {
        label: "Digits",
        value: &mut digits.field,
        masked: false,
        focused: true,
        slot: 0,
    });
    dialog.buttons.push((" Send ", Click::Confirm, true));
    dialog.buttons.push((" Cancel ", Click::Cancel, false));
    dialog
}

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect, grant: &mut Grant) {
    let approvable = grant.approvable;
    let mut body: Vec<(String, Role)> = Vec::new();
    let mut buttons = Vec::new();
    let mut footer = "Esc cancel";
    let mut note = None;
    let text = |text: &str| (text.to_owned(), Role::Text);
    let muted = |text: &str| (text.to_owned(), Role::Muted);
    let gap = || (String::new(), Role::Text);
    match &mut grant.step {
        Step::Code(code) => return draw_code_step(frame, app, area, code, &WORDS),
        Step::Digits(digits) => {
            return draw_dialog(frame, app, area, digits_dialog(TITLE, digits));
        }
        Step::Asking => {
            body.push(muted("Asking what the server offers…"));
            buttons.push((" Cancel ", Click::Cancel, false));
        }
        Step::Making => {
            body.push(muted("Asking the server for a code…"));
            buttons.push((" Cancel ", Click::Cancel, false));
        }
        Step::Refused(refusal) => {
            body.push(text(refusal.words()));
            if refusal.may_change() {
                footer = "Enter try again · Esc back";
                buttons.push((" Try again ", Click::NewCode, true));
                buttons.push((" Back ", Click::Cancel, false));
            } else {
                footer = "Enter · Esc back";
                buttons.push((" Back ", Click::Cancel, true));
            }
        }
        Step::Approve {
            address,
            at_login_server,
            focus,
            opened,
        } => {
            body.push(text(
                "Now approve the login in a browser, here or on another device. The page \
                 shows the code that the new device shows, too.",
            ));
            body.push(gap());
            body.push((
                truncate(&sanitize_line(address), ADDRESS_SHOWN),
                Role::StatusKey,
            ));
            if !*at_login_server {
                body.push(gap());
                body.push((
                    "This address came from the new device and is not at the server you log \
                     in at. Go on only if you know the page."
                        .to_owned(),
                    Role::Error,
                ));
            }
            footer = "o open · c copy · Tab choose · Esc cancel";
            if *opened {
                note = Some((
                    "Waiting for your approval in the browser…".to_owned(),
                    Role::Muted,
                ));
            }
            buttons.extend(
                APPROVE_BUTTONS
                    .iter()
                    .enumerate()
                    .map(|(at, (label, click))| (*label, *click, at == *focus)),
            );
        }
        Step::Keys => {
            body.push(muted("Approved. Giving the new device your keys…"));
            buttons.push((" Cancel ", Click::Cancel, false));
        }
        Step::Done => {
            body.push((
                "The new device is logged in and verified.".to_owned(),
                Role::StatusOk,
            ));
            body.push(gap());
            body.push(muted(if app.devices.backup == ServerBackup::Missing {
                "This account has no key backup, so the new device cannot read older \
                 encrypted messages yet. Set the backup up in Settings → Key backup and \
                 recovery, and it can."
            } else {
                "It has your keys: older encrypted messages come from the key backup, \
                 which can take a moment."
            }));
            footer = "Enter · Esc back";
            buttons.push((" Back to the list ", Click::Cancel, true));
        }
        Step::Ended(end) => {
            body.push((end_words(*end).to_owned(), Role::Error));
            if let Some(outcome) = end_outcome(*end, approvable) {
                body.push(gap());
                body.push(muted(outcome));
            }
            if may_try_again(*end) {
                footer = "Enter new code · Esc back";
                buttons.push((" New code ", Click::NewCode, true));
                buttons.push((" Back ", Click::Cancel, false));
            } else {
                footer = "Enter · Esc back";
                buttons.push((" Back ", Click::Cancel, true));
            }
        }
        Step::Left => {
            body.push(text("Stopped."));
            body.push(gap());
            body.push(text(MAY_STILL_COME));
            footer = "Enter · Esc back";
            buttons.push((" Back to the list ", Click::Cancel, true));
        }
    }
    let dialog = Dialog {
        title: TITLE,
        footer,
        body,
        fields: Vec::new(),
        buttons,
        disabled: &[],
        note,
        paste_text: false,
    };
    draw_dialog(frame, app, area, dialog);
}

/// The button in the list of sessions and what stands beside it: why it is greyed, or
/// that the server is being asked.
pub(super) fn entry(app: &App) -> (bool, &'static str) {
    if app.devices.grant_support.is_none() && app.devices.grant_asked.is_some() {
        return (true, "asking the server…");
    }
    match app.grant_refusal() {
        Some(refusal) => (refusal.may_change(), Refusal::hint(refusal)),
        None => (true, ""),
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::style::Color;

    use super::*;
    use crate::devices::{SessionStage, SessionsPopup};
    use crate::modal::Modal;

    /// Bytes as a server's code may have them: not only letters, and with runs of digits
    /// and capitals that an encoder is tempted to pack on their own.
    fn data(len: usize) -> Vec<u8> {
        let mut data = b"IO_ELEMENT_MSC4388\x03\x01".to_vec();
        data.extend((0..32).map(|at| (at * 83 % 256) as u8));
        data.extend_from_slice(b"01JFQZ8R7V0000000000000000");
        data.extend_from_slice(b"https://matrix.example.org/");
        data.extend((data.len()..len).map(|at| (at % 251) as u8));
        data.truncate(len);
        data
    }

    fn app_with(code: &[u8]) -> App {
        let mut app = App::demo();
        let code = Modules::new(code).expect("a code");
        app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
            stage: SessionStage::Grant(Box::new(Grant::new(Some(1), Step::Code(code)))),
            ..SessionsPopup::default()
        })));
        app
    }

    fn draw_at(app: &mut App, width: u16, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn text_of(buffer: &Buffer) -> String {
        let area = buffer.area;
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect()
    }

    /// Whether each half of a cell looks dark, on a terminal of that scheme.
    fn looks(cell: &Cell, scheme: ColorScheme) -> (bool, bool) {
        assert!(
            !cell.modifier.contains(Modifier::DIM),
            "the backdrop's dimming is on the code"
        );
        let dark = |color: Color, own: bool| match color {
            Color::Reset => own,
            Color::Rgb(0, 0, 0) | Color::Indexed(16) => true,
            Color::Rgb(255, 255, 255) | Color::Indexed(231) => false,
            other => panic!("neither black nor white: {other:?}"),
        };
        let night = scheme == ColorScheme::Dark;
        let (mut fg, mut bg) = (dark(cell.fg, !night), dark(cell.bg, night));
        if cell.modifier.contains(Modifier::REVERSED) {
            std::mem::swap(&mut fg, &mut bg);
        }
        match cell.symbol() {
            " " => (bg, bg),
            "▀" => (fg, bg),
            "▄" => (bg, fg),
            other => panic!("{other:?} in the code"),
        }
    }

    /// The modules on the screen at `at`, row by row, with the light border.
    fn modules_on(buffer: &Buffer, at: Rect, scheme: ColorScheme) -> Vec<Vec<bool>> {
        (at.y..at.bottom())
            .flat_map(|y| {
                let (upper, lower) = (at.x..at.right())
                    .map(|x| looks(&buffer[(x, y)], scheme))
                    .unzip::<_, _, Vec<bool>, Vec<bool>>();
                [upper, lower]
            })
            .collect()
    }

    /// Reads a code of version 5 to 9 with the least error correction, as ISO 18004 has
    /// it: finds the mask, takes the bits in their order, sorts the blocks and reads one
    /// segment of bytes. Nothing of the crate that drew it is used.
    fn read(dark: &dyn Fn(usize, usize) -> bool, side: usize) -> Vec<u8> {
        // Data codewords a block, blocks, and where the small squares are.
        let (block, blocks, middles): (usize, usize, &[usize]) = match side {
            37 => (108, 1, &[6, 30]),
            41 => (68, 2, &[6, 34]),
            45 => (78, 2, &[6, 22, 38]),
            49 => (97, 2, &[6, 24, 42]),
            53 => (116, 2, &[6, 26, 46]),
            other => panic!("not a side this reads: {other}"),
        };
        let corner = |x: usize, y: usize| {
            (x < 9 && y < 9) || (x + 8 >= side && y < 9) || (x < 9 && y + 8 >= side)
        };
        let fixed = |x: usize, y: usize| {
            let square = middles.iter().any(|&cx| {
                middles.iter().any(|&cy| {
                    // (The three that would lie on a corner's square are left out.)
                    let on_corner = (cx == 6 && cy == 6)
                        || (cx == 6 && cy + 7 == side)
                        || (cx + 7 == side && cy == 6);
                    !on_corner && x.abs_diff(cx) <= 2 && y.abs_diff(cy) <= 2
                })
            });
            let version = side >= 45
                && ((x < 6 && (side - 11..side - 8).contains(&y))
                    || (y < 6 && (side - 11..side - 8).contains(&x)));
            corner(x, y) || x == 6 || y == 6 || square || version
        };
        // The first five format bits, under their own mask 10101: the level, the mask.
        let format: Vec<bool> = (0..5).map(|x| dark(x, 8) ^ (x % 2 == 0)).collect();
        assert_eq!(
            format[..2],
            [false, true],
            "not the lowest error correction"
        );
        let mask = format[2..]
            .iter()
            .fold(0, |mask, &bit| mask * 2 + usize::from(bit));
        let flipped = |x: usize, y: usize| match mask {
            0 => (x + y).is_multiple_of(2),
            1 => y.is_multiple_of(2),
            2 => x.is_multiple_of(3),
            3 => (x + y).is_multiple_of(3),
            4 => (y / 2 + x / 3).is_multiple_of(2),
            5 => (x * y) % 2 + (x * y) % 3 == 0,
            6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
            _ => ((x + y) % 2 + (x * y) % 3).is_multiple_of(2),
        };
        // Up and down in columns of two, from the right, around the line at 6.
        let mut bits = Vec::new();
        let mut up = true;
        let mut right = side - 1;
        loop {
            for step in 0..side {
                let y = if up { side - 1 - step } else { step };
                for x in [right, right - 1] {
                    if !fixed(x, y) {
                        bits.push(dark(x, y) ^ flipped(x, y));
                    }
                }
            }
            up = !up;
            right = match right {
                1 => break,
                8 => 5,
                right => right - 2,
            };
        }
        let codewords: Vec<u8> = bits
            .as_chunks::<8>()
            .0
            .iter()
            .map(|byte| byte.iter().fold(0, |sum, &bit| sum * 2 + u8::from(bit)))
            .collect();
        let sorted: Vec<u8> = (0..blocks)
            .flat_map(|of| (0..block).map(move |at| (of, at)))
            .map(|(of, at)| codewords[at * blocks + of])
            .collect();
        // Four bits say "bytes", eight how many: everything is half a byte off.
        let nibbles: Vec<u8> = sorted
            .iter()
            .flat_map(|byte| [byte >> 4, byte & 15])
            .collect();
        let byte = |at: usize| nibbles[at] * 16 + nibbles[at + 1];
        assert_eq!(nibbles[0], 4, "the first segment is not one of bytes");
        let count = usize::from(byte(1));
        let read: Vec<u8> = (0..count).map(|at| byte(3 + 2 * at)).collect();
        assert_eq!(nibbles[3 + 2 * count], 0, "more than one segment");
        read
    }

    /// Draws `data` in a window and reads it back off the cells.
    fn read_back(app: &mut App, data: &[u8], width: u16, height: u16) -> Place {
        let buffer = draw_at(app, width, height);
        let side = Modules::new(data).unwrap().side();
        let place = place(Rect::new(0, 0, width, height), side).expect("no room");
        let shown = modules_on(&buffer, place.code, app.color_scheme);
        let (side, quiet) = (usize::from(side), usize::from(place.quiet));
        for (y, row) in shown.iter().enumerate() {
            for (x, dark) in row.iter().enumerate() {
                let inside =
                    (quiet..quiet + side).contains(&x) && (quiet..quiet + side).contains(&y);
                assert!(inside || !dark, "dark in the border at {x}, {y}");
            }
        }
        let bytes = read(&|x, y| shown[y + quiet][x + quiet], side);
        assert!(bytes == data, "not what was drawn");
        place
    }

    #[test]
    fn a_code_is_read_back_off_a_small_window_in_every_kind_of_colour() {
        let data = data(118);
        for light in [false, true] {
            for colours in ["all", "256", "none"] {
                let mut app = app_with(&data);
                if light {
                    app.theme = Theme::builtin("rat-light").expect("the light theme");
                    app.color_scheme = ColorScheme::Light;
                }
                match colours {
                    "256" => app.theme.downgrade_to_256(),
                    "none" => app.theme.strip_colors(),
                    _ => {}
                }
                let place = read_back(&mut app, &data, 80, 24);
                // The whole screen: 41 modules with the least border, words beside it.
                assert_eq!(place.frame, None);
                assert_eq!((place.code.width, place.code.height), (45, 23));
                assert_eq!(place.quiet, QUIET_MIN);
            }
        }
    }

    #[test]
    fn a_code_is_read_back_off_a_large_a_wide_and_a_narrow_window() {
        for len in [100, 118, 150, 183, 200] {
            let data = data(len);
            let mut app = app_with(&data);
            let place = read_back(&mut app, &data, 140, 50);
            assert!(place.frame.is_some());
            assert_eq!(place.quiet, QUIET);
            read_back(&mut app, &data, 100, 29);
            let place = read_back(&mut app, &data, 60, 50);
            assert!(place.words.y >= place.code.bottom(), "{place:?}");
        }
    }

    /// The code an older server gives (MSC4108) is larger than 80x24: nothing of it is
    /// drawn, but how large the window has to be. At just that size it is there.
    #[test]
    fn a_window_too_small_for_the_code_says_which_size_it_needs() {
        let data = data(183);
        let mut app = app_with(&data);
        let text = text_of(&draw_at(&mut app, 80, 24));
        assert!(!text.contains('▀') && !text.contains('▄'), "{text}");
        // What the popup says, without its frame and what is beside it.
        let words = text
            .lines()
            .flat_map(|line| line.chars().skip(6).take(68).chain([' ']))
            .collect::<String>();
        let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            words.contains(
                "needs 88 columns and 27 rows, or 53 columns and 38 rows, and has 80 and 24"
            ),
            "{text}"
        );
        read_back(&mut app, &data, 88, 27);
        read_back(&mut app, &data, 53, 38);
        for (width, height) in [(87, 27), (88, 26), (53, 37), (52, 60)] {
            assert_eq!(
                place(Rect::new(0, 0, width, height), 49),
                None,
                "{width}x{height}"
            );
        }
    }

    /// Whatever stood on the screen before is gone where the code takes all of it, and
    /// the words beside it are whole.
    #[test]
    fn the_whole_screen_is_the_codes_alone_with_its_words() {
        let mut app = app_with(&data(118));
        let text = text_of(&draw_at(&mut app, 80, 24));
        insta::assert_snapshot!(
            text.lines()
                .map(|line| line
                    .chars()
                    .skip(45)
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
                    + "\n")
                .collect::<String>()
        );
    }

    #[test]
    fn a_code_is_one_segment_of_bytes_even_where_digits_could_be_packed() {
        // Readers of such codes take the first segment's bytes only. As digits these
        // would fit a much smaller code.
        let digits = [b'7'; 118];
        assert_eq!(Modules::new(&digits).unwrap().side(), 41);
        assert_eq!(Modules::new(&[0; 5000]), None);
    }
}
