//! The device verification popup, and the encryption hint in the status line.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::hit::{HitId, HitMap, InputTarget};
use super::modal::{button, centered, draw_paste_text, field, popup, row};
use crate::action::Action;
use crate::app::App;
use crate::matrix::{DeviceTrust, SasEmoji, VerifyStage, VerifyUpdate};
use crate::modal::Modal;
use crate::text::{sanitize_line, width, wrap_at_spaces};
use crate::theme::{Role, Theme};
use crate::time::Instant;
use crate::verify::{
    Approval, Button, Hint, PeopleRefusal, PopupKind, REPLACED_ASKED, VerifyPopup, VerifyState,
    describe, missing_keys_note, replaced, still_checking, stuck, unconfirmed, unsigned,
};

const WIDTH: u16 = 66;
/// Space between two emoji columns.
const GAP: usize = 2;

/// One row of the popup's body.
enum Row {
    Text(String, Role),
    Blank,
    /// One row of the emoji grid: emoji above, their names below.
    Emoji(Vec<SasEmoji>),
}

/// Lays the rows out for `room` columns. `false` if an emoji name had to be cut.
fn layout(rows: Vec<Row>, theme: &Theme, room: usize) -> (Vec<Line<'static>>, bool) {
    let mut lines = Vec::new();
    let mut complete = true;
    for row in rows {
        match row {
            Row::Blank => lines.push(Line::default()),
            Row::Text(text, role) => {
                for part in wrap_text(&text, room.max(1)) {
                    lines.push(Line::from(Span::styled(part, theme.style(role))));
                }
            }
            Row::Emoji(emoji) => complete &= emoji_grid(&mut lines, theme, &emoji, room),
        }
    }
    (lines, complete)
}

/// Wraps one row of text to `room` columns. A row that fits stays as it is (the status
/// rows line their values up with spaces). Otherwise lines end only at a space, and a
/// name or label in “quotes” stays on one line where it fits: no line ends with a bare
/// opening quote, and none starts with a lone full stop.
fn wrap_text(text: &str, room: usize) -> Vec<String> {
    if !text.contains('\n') && width(text) <= room {
        return vec![text.to_owned()];
    }
    // Inside quotes, spaces become no-break spaces while the row is wrapped.
    const GLUE: char = '\u{a0}';
    let mut glued = String::with_capacity(text.len());
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '“' => quoted = true,
            '”' => quoted = false,
            _ => {}
        }
        glued.push(if quoted && c == ' ' { GLUE } else { c });
    }
    wrap_at_spaces(&glued, room)
        .into_iter()
        .map(|line| line.replace(GLUE, " "))
        .collect()
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect, popup_state: &mut VerifyPopup) {
    let state = &app.verify;
    let (title, footer, rows) = match popup_state.kind {
        PopupKind::SetUp => set_up_body(state, popup_state),
        PopupKind::Status => status_body(state),
        PopupKind::KeysMissing => keys_missing_body(state, popup_state.buttons(state)),
        PopupKind::Replaced => replaced_body(popup_state.buttons(state)),
        // The titles of the windows they take the place of.
        PopupKind::SetUpElsewhere => in_place_body("Set up encryption", popup_state.kind),
        PopupKind::KeysHere => in_place_body("Unlock encrypted history", popup_state.kind),
        PopupKind::Flow => match &state.flow {
            Some(flow) => flow_body(flow, state, popup_state.buttons(state)),
            None => (
                "Verification".to_owned(),
                "Esc close",
                vec![Row::Text("Nothing to verify.".to_owned(), Role::Muted)],
            ),
        },
    };
    let comparing = popup_state.kind == PopupKind::Flow
        && matches!(
            state.flow.as_ref().map(|f| &f.stage),
            Some(VerifyStage::Compare { .. })
        );
    let has_field = popup_state.has_field(state);
    let show_paste = app.platform.is_browser() && has_field;

    // Lay the body out for the inner width first, to know how tall the popup must be:
    // border, top padding, body, (blank and password field), gap, wrapped buttons, padding (or Paste text).
    let inner_width = WIDTH.min(area.width.saturating_sub(2)).saturating_sub(4) as usize;
    let btn_rows = |btns: &[Button]| -> u16 {
        let labels: Vec<&str> = btns.iter().map(|b| b.label()).collect();
        super::devices::button_rows(&labels, inner_width)
            .last()
            .map_or(1, |(r, _)| *r + 1)
    };
    let compare_btn_rows = btn_rows(&[Button::Match, Button::Mismatch]);
    let initial_btn_rows = if comparing {
        compare_btn_rows
    } else {
        btn_rows(popup_state.buttons(state))
    };
    let theme = &app.theme;
    let (mut lines, complete) = layout(rows, theme, inner_width);
    let height = |lines: &[Line], btn_count: u16| {
        lines.len() as u16 + 5 + btn_count + if has_field { 2 } else { 0 } + u16::from(show_paste)
    };
    let mut rect = centered(area, WIDTH, height(&lines, initial_btn_rows));
    // Everything there is to compare (plus the answer buttons) must fit before "They match" is offered.
    let shown = comparing
        && complete
        && rect.is_some_and(|rect| rect.height == height(&lines, initial_btn_rows));
    if comparing && !shown {
        (lines, _) = layout(
            vec![Row::Text(
                "The window is too small to show all seven emoji. Make it larger to \
                 compare them, or cancel."
                    .to_owned(),
                Role::Error,
            )],
            theme,
            inner_width,
        );
        rect = centered(area, WIDTH, height(&lines, btn_rows(&[Button::Cancel])));
    }
    if shown && !popup_state.compare_shown {
        // The buttons change from Cancel to the answers: a moment before they count.
        popup_state.rearm();
    }
    popup_state.compare_shown = shown;
    let Some(rect) = rect else {
        return;
    };
    let buttons = popup_state.buttons(state);
    let focused = popup_state.focused(state);
    // Inside the border, as `popup` hands it back.
    let inner_height = rect.height.saturating_sub(2);
    let labels: Vec<&str> = buttons.iter().map(|b| b.label()).collect();
    let placed = super::devices::button_rows(&labels, inner_width);
    let btn_count = placed.last().map_or(1, |(r, _)| *r + 1).min(inner_height);
    let paste_rows = u16::from(show_paste && inner_height >= 5);
    let field_rows = |gap: u16| if has_field { 1 + gap } else { 0 };
    let room_for = |gap: u16| {
        inner_height.saturating_sub(2 * gap + btn_count + paste_rows + field_rows(gap)) as usize
    };
    // Where not all the words fit, no row is left blank: those around the words, the field and
    // the buttons go first, then those between the words. What still does not fit is scrolled
    // to.
    let gap = u16::from(lines.len() <= room_for(1));
    let page = room_for(gap);
    if lines.len() > page {
        lines.retain(|line| !line.spans.is_empty());
    }
    popup_state.page = page;
    popup_state.most = lines.len().saturating_sub(page);
    popup_state.scroll = popup_state.scroll.min(popup_state.most);
    let scrolling = (popup_state.most > 0).then(|| {
        let esc = footer.rsplit(" · ").next().unwrap_or(footer);
        // In the field, the arrows go on to the buttons.
        let keys = if has_field && popup_state.field_focused {
            "PgUp/PgDn"
        } else {
            "↑↓"
        };
        format!("{keys} scroll · {esc}")
    });
    let footer = scrolling.as_deref().unwrap_or(footer);
    let inner = popup(frame, app, area, rect, &title, footer);
    let theme = &app.theme;
    let buttons_row_idx = inner.height.saturating_sub(btn_count + gap + paste_rows);
    let body_stop = buttons_row_idx.saturating_sub(field_rows(gap));
    let mut body_drawn = 0u16;
    for (n, line) in lines.into_iter().skip(popup_state.scroll).enumerate() {
        let at = row(inner, gap + n as u16);
        // Keep the last rows for the password field, buttons, and Paste text when space is short.
        if at.y >= inner.y + body_stop {
            break;
        }
        crate::ui::draw_line(frame.buffer_mut(), at, &line);
        body_drawn = n as u16 + 1;
    }
    if has_field {
        let field_y = (2 * gap + body_drawn).min(buttons_row_idx.saturating_sub(1));
        let at = row(inner, field_y);
        let focused_field = popup_state.field_focused;
        if let Some(password) = popup_state.password.as_mut() {
            let (cursor, value_rect) =
                field(frame, theme, at, "Password", password, true, focused_field);
            app.hits.add(at, HitId::Field(0));
            app.hits
                .add(value_rect, HitId::Input(InputTarget::VerifyPassword));
            if let Some(cursor) = cursor {
                frame.set_cursor_position(cursor);
            }
        }
    }

    for (&choice, (row_off, col_off)) in buttons.iter().zip(placed) {
        let y = buttons_row_idx + row_off;
        if y >= inner.height {
            break;
        }
        let label = choice.label();
        let x = inner.x.saturating_add(col_off);
        let w = (width(label) as u16).min(inner.right().saturating_sub(x));
        if w == 0 {
            continue;
        }
        let rect = Rect::new(x, inner.y + y, w, 1);
        let action = Action::Verify(choice);
        let has_focus = focused == Some(choice);
        button(frame, theme, rect, label, has_focus);
        app.hits.add(rect, HitId::Do(action));
    }
    if paste_rows == 1 {
        draw_paste_text(frame, app, row(inner, inner.height - 1));
    }
}

fn status_body(state: &VerifyState) -> (String, &'static str, Vec<Row>) {
    let security = state.security.unwrap_or_default();
    let mut rows: Vec<Row> = describe(&security)
        .into_iter()
        .map(|(label, value)| Row::Text(format!("{label:<15}{value}"), Role::Text))
        .collect();
    if let Some(note) = missing_keys_note(&security) {
        rows.push(Row::Blank);
        rows.push(Row::Text(note.to_owned(), Role::Text));
        // What else there is to do can wait: this device may have to go.
        return ("Encryption".to_owned(), "Enter or Esc close", rows);
    }
    if still_checking(&security) {
        rows.push(Row::Blank);
        rows.push(Row::Text(
            "Your server has not said yet how your encryption stands. matrix-rat asks again by \
             itself."
                .to_owned(),
            Role::Muted,
        ));
    }
    if stuck(&security) {
        rows.push(Row::Blank);
        rows.push(Row::Text(
            "No other device of yours can vouch for this one, and there is no recovery \
             key to enter. Log in on a device that is still verified and verify from \
             there, or reset your encryption identity in another app such as Element \
             (matrix-rat cannot do that yet)."
                .to_owned(),
            Role::Muted,
        ));
    }
    ("Encryption".to_owned(), "Enter or Esc close", rows)
}

/// What the popup offers to get the signing keys, in words: `buttons` are the ones
/// shown (see `fix_buttons`).
fn ways_to_the_keys(buttons: &[Button]) -> &'static str {
    match (
        buttons.contains(&Button::VerifyAgain),
        buttons.contains(&Button::RecoveryKey),
    ) {
        (true, true) => {
            "Verify it again with one of your other devices: this time the keys come \
             along. Or enter your recovery key."
        }
        (true, false) => {
            "Verify it again with one of your other devices: this time the keys come along."
        }
        (false, true) => "Enter your recovery key: it brings the keys along.",
        (false, false) => {
            "Log in on a device that has your keys, and start a verification of this \
             session from there."
        }
    }
}

fn keys_missing_body(state: &VerifyState, buttons: &[Button]) -> (String, &'static str, Vec<Row>) {
    let security = state.security.unwrap_or_default();
    let mut rows = vec![
        Row::Text(
            "This device is verified, but it did not get your signing keys. It cannot \
             verify your other devices or other people, and older encrypted messages may \
             stay locked."
                .to_owned(),
            Role::Text,
        ),
        Row::Blank,
        Row::Text(ways_to_the_keys(buttons).to_owned(), Role::Text),
    ];
    if buttons.contains(&Button::VerifyAgain) {
        rows.push(Row::Text(
            "Or start a verification of this session on your other device.".to_owned(),
            Role::Muted,
        ));
    }
    rows.push(Row::Blank);
    rows.extend(
        describe(&security)
            .into_iter()
            .map(|(label, value)| Row::Text(format!("{label:<15}{value}"), Role::Text)),
    );
    (
        "Encryption".to_owned(),
        "Tab move · Enter choose · Esc close",
        rows,
    )
}

fn replaced_body(buttons: &[Button]) -> (String, &'static str, Vec<Row>) {
    let mut rows = Vec::new();
    for text in replaced(buttons) {
        if !rows.is_empty() {
            rows.push(Row::Blank);
        }
        rows.push(Row::Text(text.to_owned(), Role::Text));
    }
    let footer = if buttons.len() > 1 {
        "Tab move · Enter choose · Esc close"
    } else {
        "Enter or Esc close"
    };
    ("Your encryption identity".to_owned(), footer, rows)
}

fn set_up_body(state: &VerifyState, popup: &VerifyPopup) -> (String, &'static str, Vec<Row>) {
    let title = "Set up encryption".to_owned();
    match popup.approval.as_ref().filter(|_| !state.setting_up) {
        None => {}
        Some(Approval::Page(url)) => {
            let rows = vec![
                Row::Text(crate::recovery::APPROVE.to_owned(), Role::Text),
                Row::Blank,
                Row::Text(sanitize_line(url), Role::StatusKey),
            ];
            return (title, "Tab move · Enter choose · Esc close", rows);
        }
        Some(Approval::Nowhere) => {
            let rows = vec![
                Row::Text(
                    "Your server wants a confirmation that matrix-rat cannot give (single \
                     sign-on, or an account service), and names no web page for it. Nothing was \
                     changed."
                        .to_owned(),
                    Role::Text,
                ),
                Row::Blank,
                Row::Text(
                    "Set up encryption in another app such as Element (Settings → Encryption), \
                     then verify this device with it."
                        .to_owned(),
                    Role::Text,
                ),
            ];
            return (title, "Enter or Esc close", rows);
        }
    }
    let mut rows = vec![
        Row::Text(
            "Your account has no cross-signing keys yet. Create them now, on this device?"
                .to_owned(),
            Role::Text,
        ),
        Row::Blank,
        Row::Text(
            "They let your other devices, and the people you talk to, confirm that this \
             device is really yours. They are kept on this device, so set up recovery \
             (Settings → Key backup) before you rely on them."
                .to_owned(),
            Role::Muted,
        ),
    ];
    if state.setting_up {
        rows.push(Row::Blank);
        rows.push(Row::Text("Setting up…".to_owned(), Role::Muted));
    } else if popup.password.is_some() {
        rows.push(Row::Blank);
        rows.push(Row::Text(
            "Your server asks for your account password to do this.".to_owned(),
            Role::Text,
        ));
        if let Some(error) = popup.password_error {
            rows.push(Row::Text(error.to_owned(), Role::Error));
        }
    }
    (title, "Tab move · Enter choose · Esc close", rows)
}

/// Why there is nothing to type any more in the window called `title`.
fn in_place_body(title: &str, kind: PopupKind) -> (String, &'static str, Vec<Row>) {
    let words = kind.in_place_of_a_field().unwrap_or_default();
    (
        title.to_owned(),
        "Enter or Esc close",
        vec![Row::Text(words.to_owned(), Role::Text)],
    )
}

fn flow_body(
    flow: &VerifyUpdate,
    state: &VerifyState,
    buttons: &[Button],
) -> (String, &'static str, Vec<Row>) {
    let peer = &flow.peer;
    // How to name the other side in a sentence.
    let other = if flow.own {
        format!("your device “{peer}”")
    } else {
        peer.clone()
    };
    let title = match (flow.own, flow.this_device) {
        (true, true) => "Verify this device".to_owned(),
        (true, false) => "Verify your other device".to_owned(),
        (false, _) => format!("Verify {peer}"),
    };
    let text = |text: String| Row::Text(text, Role::Text);
    let muted = |text: &str| Row::Text(text.to_owned(), Role::Muted);
    let refused = state.request_refused(Instant::now());
    let rows = match &flow.stage {
        VerifyStage::Requested
            if flow.own && state.security.is_some_and(|security| security.replaced) =>
        {
            vec![
                text(format!("Your device “{peer}” wants to verify this one.")),
                Row::Blank,
                text(REPLACED_ASKED.to_owned()),
            ]
        }
        VerifyStage::Requested if refused.is_some() => vec![
            text(format!("{peer} wants to verify you.")),
            Row::Blank,
            text(
                refused
                    .map(PeopleRefusal::long)
                    .unwrap_or_default()
                    .to_owned(),
            ),
            Row::Blank,
            muted("You can also answer on another device of yours that is verified."),
        ],
        VerifyStage::Requested => vec![
            text(match (flow.own, flow.this_device) {
                (true, true) => format!("Your other device “{peer}” wants to verify this one."),
                (true, false) => format!("Your device “{peer}” asks this one to verify it."),
                (false, _) => format!("{peer} wants to verify you."),
            }),
            Row::Blank,
            muted("You will both see the same emoji if nobody is listening in."),
        ],
        VerifyStage::Invited => vec![
            text(format!(
                "Waiting for {peer} to accept the invitation to your chat…"
            )),
            Row::Blank,
            muted("They are asked to verify you as soon as they are in it."),
        ],
        VerifyStage::Waiting if !flow.own => vec![
            text(format!("Waiting for {peer} to accept…")),
            Row::Blank,
            muted("They see the request in your chat. If nothing shows up there, ask again."),
        ],
        // One device in particular.
        VerifyStage::Waiting if flow.one_device => vec![
            text(format!("Waiting for {other} to accept…")),
            Row::Blank,
            muted(
                "Open matrix-rat or Element on that device and accept the request there. If \
                 one of the two has just logged in, it can take a minute until the other \
                 knows it: if nothing shows up there, ask again.",
            ),
        ],
        VerifyStage::Waiting => vec![
            text("Waiting for one of your other devices to accept…".to_owned()),
            Row::Blank,
            muted(
                "Open Element or matrix-rat on a device that is already verified and accept \
                 the request there. A device that has just logged in can take a minute to \
                 become known to the others: if nothing shows up there, ask again.",
            ),
        ],
        VerifyStage::Ready => vec![
            text(format!("Waiting for {other} to begin the comparison…")),
            Row::Blank,
            muted("Or begin it from here."),
        ],
        VerifyStage::Starting => vec![text(format!("Setting up the comparison with {other}…"))],
        VerifyStage::Compare { emoji, decimals } => {
            let mut rows = vec![
                text(format!("Compare with what {other} shows:")),
                Row::Blank,
            ];
            if emoji.is_empty() {
                let (a, b, c) = decimals;
                rows.push(text(format!("{a:04}   {b:04}   {c:04}")));
            } else {
                rows.push(Row::Emoji(emoji.clone()));
            }
            rows.push(Row::Blank);
            rows.push(muted("Do they match, in the same order?"));
            // Between two devices of the user, the one being verified should confirm
            // second: if it confirms first, its requests for the signing keys may
            // overtake its last step, and the other one refuses them for good (a narrow
            // race in the SDK). That matters only while the other one does not
            // trust it yet.
            let unverified_here = state
                .security
                .is_none_or(|security| security.device != DeviceTrust::Verified);
            if flow.own && flow.this_device && unverified_here {
                rows.push(text(format!(
                    "If so, press “They match” on your device “{peer}” first, then here."
                )));
            } else if flow.own && !flow.this_device && !flow.peer_verified {
                rows.push(text(format!(
                    "If so, press “They match” here first, then on your device “{peer}”."
                )));
            }
            rows
        }
        VerifyStage::Confirmed => vec![text(format!("Waiting for {other} to confirm…"))],
        VerifyStage::Saving if flow.own => vec![
            text(format!(
                "The emoji match. Waiting for {other} to confirm this one…"
            )),
            Row::Blank,
            muted("Keep the app open there until this is done."),
        ],
        VerifyStage::Saving => vec![
            text("You both confirmed. Storing it on your server…".to_owned()),
            muted("Keep matrix-rat open until this is done."),
        ],
        VerifyStage::Done => {
            let (headline, detail) = match (flow.own, flow.this_device) {
                (true, true) => (
                    "✓ This device is now verified.".to_owned(),
                    "Your other device sends it the keys it lacks, so encrypted history \
                     unlocks shortly.",
                ),
                (true, false) => (
                    format!("✓ Your device “{peer}” is now verified."),
                    "It can now read your encrypted messages.",
                ),
                (false, _) => (
                    format!("✓ {peer} is verified."),
                    "Their devices are trusted from now on.",
                ),
            };
            let detail = if state.keys_warning(Instant::now()) {
                // The keys did not come after all: what to do instead.
                let ways = match (
                    buttons.contains(&Button::VerifyAgain),
                    buttons.contains(&Button::RecoveryKey),
                ) {
                    (true, true) => "Verify again, or enter your recovery key.",
                    (true, false) => "Verify again.",
                    (false, true) => "Enter your recovery key.",
                    (false, false) => "Start a verification of this session on your other device.",
                };
                Row::Text(
                    format!("⚠ The signing keys did not come. {ways}"),
                    Role::Error,
                )
            } else {
                muted(detail)
            };
            vec![Row::Text(headline, Role::StatusOk), Row::Blank, detail]
        }
        VerifyStage::Unsigned => {
            let (headline, detail) = unsigned(flow, buttons);
            vec![text(headline), Row::Blank, muted(&detail)]
        }
        VerifyStage::Unconfirmed => {
            let (headline, detail) = unconfirmed(flow, buttons);
            vec![text(headline), Row::Blank, muted(&detail)]
        }
        VerifyStage::Cancelled { reason } => vec![Row::Text(format!("✕ {reason}"), Role::Error)],
    };
    let closes =
        flow.stage.is_final() || matches!(flow.stage, VerifyStage::Saving | VerifyStage::Requested);
    let footer = if closes && buttons.len() > 1 {
        "Tab move · Enter choose · Esc close"
    } else if closes {
        "Enter or Esc close"
    } else {
        "Tab move · Enter choose · Esc cancel"
    };
    (title, footer, rows)
}

/// The emoji without its variation selector (U+FE0F). Terminals disagree on how wide
/// "☁️" and its kind are, which can shift or swallow what follows on the row; without
/// the selector every terminal agrees (one column, drawn as a symbol). The names below
/// say what each one is either way.
fn plain_symbol(symbol: &str) -> String {
    symbol.replace('\u{fe0f}', "")
}

/// Seven emoji with their names below, in as many rows as the width needs. Columns are
/// as wide as the longest name; emoji are wide characters, so widths are measured.
/// Returns `false` if even one column is wider than `room` (names would be cut).
fn emoji_grid(
    lines: &mut Vec<Line<'static>>,
    theme: &Theme,
    emoji: &[SasEmoji],
    room: usize,
) -> bool {
    let column = emoji
        .iter()
        .map(|e| width(&e.name).max(width(&plain_symbol(&e.symbol))))
        .max()
        .unwrap_or(2)
        + GAP;
    let fit = (room / column).max(1);
    // Balance the rows: 4 + 3 rather than 6 + 1.
    let rows = emoji.len().div_ceil(fit);
    let per_row = emoji.len().div_ceil(rows.max(1));
    for (n, chunk) in emoji.chunks(per_row.max(1)).enumerate() {
        if n > 0 {
            lines.push(Line::default());
        }
        let used = chunk.len() * column - GAP;
        let indent = room.saturating_sub(used) / 2;
        let centred = |text: &str| {
            let w = width(text);
            let left = (column - GAP).saturating_sub(w) / 2;
            let right = column.saturating_sub(left + w);
            format!("{}{text}{}", " ".repeat(left), " ".repeat(right))
        };
        let mut symbols = vec![Span::raw(" ".repeat(indent))];
        let mut names = vec![Span::raw(" ".repeat(indent))];
        for e in chunk {
            symbols.push(Span::raw(centred(&plain_symbol(&e.symbol))));
            names.push(Span::styled(centred(&e.name), theme.style(Role::Muted)));
        }
        lines.push(Line::from(symbols));
        lines.push(Line::from(names));
    }
    column - GAP <= room
}

/// A status-line verification/encryption notice to show while no toast covers the bar.
#[derive(Clone, Copy)]
pub(super) struct StatusNotice {
    pub mark: &'static str,
    pub mark_role: Role,
    pub text: &'static str,
    pub verb: &'static str,
    pub short: &'static str,
    pub action: Action,
}

impl StatusNotice {
    /// Display columns of the short form (`"{mark} {short}"`).
    pub fn short_width(self) -> usize {
        width(self.mark) + 1 + width(self.short)
    }
}

/// Returns the active status-line verification/encryption notice, if any.
pub(super) fn status_notice(state: &VerifyState, modal: &Option<Modal>) -> Option<StatusNotice> {
    let popup_open = matches!(
        modal,
        Some(Modal::Verify(VerifyPopup {
            kind: PopupKind::Flow,
            ..
        }))
    );
    let (mark, mark_role, text, verb, short, action) =
        match state.hint(popup_open, Instant::now())? {
            Hint::Pending { requested: true } => (
                "◆",
                Role::StatusKey,
                "verification request",
                "answer",
                "answer request",
                Action::Verify(Button::Show),
            ),
            Hint::Pending { requested: false } => (
                "◆",
                Role::StatusKey,
                "verification running",
                "show",
                "verification",
                Action::Verify(Button::Show),
            ),
            Hint::OwnKeysGone => (
                "⚠",
                Role::Error,
                "this device's keys are gone",
                "details",
                "device keys gone",
                Action::StartVerification,
            ),
            Hint::Unverified => (
                "⚠",
                Role::Error,
                "unverified device",
                "verify",
                "verify device",
                Action::StartVerification,
            ),
            Hint::Replaced => (
                "⚠",
                Role::Error,
                "your identity was replaced",
                "details",
                "identity replaced",
                Action::StartVerification,
            ),
            Hint::KeysMissing => (
                "⚠",
                Role::Error,
                "keys missing",
                "fix",
                "fix keys",
                Action::StartVerification,
            ),
            Hint::NotSetUp => (
                "⚠",
                Role::Muted,
                "encryption not set up",
                "set up",
                "set up encryption",
                Action::StartVerification,
            ),
        };
    Some(StatusNotice {
        mark,
        mark_role,
        text,
        verb,
        short,
        action,
    })
}

/// Adds `notice` to the status line, if there is one: something to read that waits, or what
/// [`status_notice`] says, a request waiting behind another popup, an identity of the account that this device had not verified, an
/// unverified device, a verified one without the signing keys, or an account without
/// cross-signing.
/// `area` is the free part of the status line.
pub(super) fn status_hint(
    notice: Option<StatusNotice>,
    theme: &Theme,
    hits: &mut HitMap,
    area: Rect,
    spans: &mut Vec<Span<'static>>,
) {
    let Some(notice) = notice else {
        return;
    };
    let start = area.x + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>();
    let mut hint = vec![
        Span::styled(format!("{} ", notice.mark), theme.style(notice.mark_role)),
        Span::styled(format!("{} — ", notice.text), theme.style(Role::Status)),
        Span::styled(notice.verb.to_owned(), theme.style(Role::StatusKey)),
    ];
    let measure = |hint: &[Span]| hint.iter().map(|s| width(&s.content) as u16).sum::<u16>();
    // Leave room for at least one key hint after it; otherwise say it shorter.
    if start + measure(&hint) + 20 > area.right() {
        hint.truncate(1);
        hint.push(Span::styled(
            notice.short.to_owned(),
            theme.style(Role::StatusKey),
        ));
    }
    let end = (start + measure(&hint)).min(area.right());
    spans.extend(hint);
    spans.push(Span::styled("  ", theme.style(Role::Status)));
    if end > start {
        hits.add(
            Rect::new(start, area.y, end - start, 1),
            HitId::Do(notice.action),
        );
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use crate::app::App;
    use crate::matrix::{
        DeviceTrust, Identity, MatrixEvent, RecoveryStatus, SasEmoji, Security, VerifyStage,
        VerifyUpdate,
    };

    fn render(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        format!("{}", terminal.backend())
    }

    fn update(stage: VerifyStage) -> MatrixEvent {
        MatrixEvent::Verification(VerifyUpdate {
            flow: 1,
            peer: "Element Desktop (QWERTYUIOP)".into(),
            own: true,
            one_device: false,
            this_device: true,
            peer_verified: true,
            stage,
        })
    }

    /// While another device is waited for, the window says which one is asked, which of the two
    /// gets verified, and what to do there.
    #[test]
    fn a_device_that_is_asked_is_named_with_what_to_do_there() {
        // A device may be called what stands for all of them where they are asked together.
        for (this_device, name) in [
            (false, "Phone (QWERTYUIOP)"),
            (true, "Phone (QWERTYUIOP)"),
            (true, "your other devices"),
        ] {
            let mut app = App::demo();
            app.user_id = Some("@me:example.org".into());
            app.on_matrix(MatrixEvent::Verification(VerifyUpdate {
                flow: 1,
                peer: name.into(),
                own: true,
                one_device: true,
                this_device,
                peer_verified: false,
                stage: VerifyStage::Waiting,
            }));
            let screen = render(&mut app, 100, 24);
            let title = if this_device {
                "Verify this device"
            } else {
                "Verify your other device"
            };
            for words in [
                title,
                &format!("Waiting for your device “{name}” to accept"),
                "on that device and accept",
            ] {
                assert!(screen.contains(words), "{words}: {screen}");
            }
            assert!(!screen.contains("already verified"), "{screen}");
        }
    }

    /// A narrow window shows the beginning of a notice, in one row on a phone and in two
    /// elsewhere: there it says what matters.
    #[test]
    fn notices_say_what_matters_first_on_a_narrow_screen() {
        let who = "@elizabeth:matrix.example.org";
        for (text, first) in [
            (
                crate::verify::asked_unverified(who),
                "This device is not verified",
            ),
            (
                crate::verify::asked_without_keys(who),
                "This device lacks your",
            ),
            (
                crate::matrix::SET_UP_ELSEWHERE.to_owned(),
                "Verify this device",
            ),
            (
                crate::matrix::THIS_DEVICE_FIRST.to_owned(),
                "This device is not verified",
            ),
        ] {
            for width in [36, 41] {
                for phone in [false, true] {
                    let mut app = App::demo();
                    if phone {
                        app.set_platform(crate::platform::Platform::Browser);
                        app.set_key_bar(true);
                    }
                    app.on_matrix(MatrixEvent::ActionFailed(text.clone()));
                    let screen = render(&mut app, width, 24);
                    assert!(screen.contains(first), "{width} {phone}: {screen}");
                }
            }
        }
    }

    #[test]
    fn verification_popups() {
        let mut app = App::demo();
        app.user_id = Some("@me:example.org".into());
        app.on_matrix(MatrixEvent::Security(Security {
            device: DeviceTrust::Unverified,
            identity: Identity::Present,
            other_devices: true,
            recovery: RecoveryStatus::NeedsKey,
            ..Security::default()
        }));
        insta::assert_snapshot!("verify_status_hint", render(&mut app, 100, 8));
        app.on_matrix(update(VerifyStage::Requested));
        insta::assert_snapshot!("verify_requested", render(&mut app, 100, 24));
        app.on_matrix(update(compare_stage()));
        insta::assert_snapshot!("verify_compare", render(&mut app, 100, 24));
        insta::assert_snapshot!("verify_compare_narrow", render(&mut app, 44, 24));
        // Too short to show all seven: no answers offered, only Cancel.
        insta::assert_snapshot!("verify_compare_too_small", render(&mut app, 100, 14));
        // The device that vouches: it is to confirm first.
        app.on_matrix(MatrixEvent::Verification(VerifyUpdate {
            flow: 1,
            peer: "Element Desktop (QWERTYUIOP)".into(),
            own: true,
            one_device: false,
            this_device: false,
            peer_verified: false,
            stage: compare_stage(),
        }));
        insta::assert_snapshot!("verify_compare_other_device", render(&mut app, 100, 24));
        app.on_matrix(update(VerifyStage::Done));
        insta::assert_snapshot!("verify_done", render(&mut app, 100, 24));
        // The comparison went well, and the other device has yet to sign this one.
        app.on_matrix(update(VerifyStage::Saving));
        insta::assert_snapshot!("verify_awaits_the_signature", render(&mut app, 100, 24));
        app.on_matrix(update(VerifyStage::Unsigned));
        insta::assert_snapshot!("verify_unsigned", render(&mut app, 100, 24));
        // It went well, but verified nothing.
        app.on_matrix(update(VerifyStage::Unconfirmed));
        insta::assert_snapshot!("verify_unconfirmed", render(&mut app, 100, 24));
        app.on_matrix(MatrixEvent::Verification(VerifyUpdate {
            flow: 1,
            peer: "Element Desktop (QWERTYUIOP)".into(),
            own: true,
            one_device: false,
            this_device: false,
            peer_verified: false,
            stage: VerifyStage::Unconfirmed,
        }));
        insta::assert_snapshot!("verify_unconfirmed_other_device", render(&mut app, 100, 24));
    }

    fn compare_stage() -> VerifyStage {
        // From the real table: the widest names, and emoji with a variation selector.
        let emoji = [
            ("🐶", "Dog"),
            ("☂️", "Umbrella"),
            ("🎧", "Headphones"),
            ("🦋", "Butterfly"),
            ("☎️", "Telephone"),
            ("🔒", "Lock"),
            ("📌", "Pin"),
        ];
        VerifyStage::Compare {
            emoji: emoji
                .iter()
                .map(|(symbol, name)| SasEmoji {
                    symbol: (*symbol).into(),
                    name: (*name).into(),
                })
                .collect(),
            decimals: (1, 2, 3),
        }
    }

    /// Verified, but without the signing keys.
    fn without_keys() -> Security {
        Security {
            device: DeviceTrust::Verified,
            identity: Identity::Present,
            signing_keys: false,
            master_key: false,
            other_devices: true,
            recovery: RecoveryStatus::NeedsKey,
            ..Security::default()
        }
    }

    #[test]
    fn missing_keys() {
        use crate::modal::Modal;
        use crate::verify::VerifyPopup;
        let mut app = App::demo();
        app.user_id = Some("@me:example.org".into());
        app.on_matrix(MatrixEvent::Security(without_keys()));
        insta::assert_snapshot!("verify_keys_missing_hint", render(&mut app, 100, 8));
        app.modal = Some(Modal::Verify(VerifyPopup::keys_missing()));
        insta::assert_snapshot!("verify_keys_missing", render(&mut app, 100, 24));
        // The Done screen of this device's verification, once the keys are overdue.
        app.modal = None;
        app.on_matrix(update(VerifyStage::Requested));
        app.on_matrix(update(VerifyStage::Done));
        app.verify.keys_warned = true;
        app.verify.done_at = crate::time::Instant::now().checked_sub(crate::verify::KEYS_GRACE);
        insta::assert_snapshot!("verify_done_keys_missing", render(&mut app, 100, 24));
    }

    #[test]
    fn a_replaced_identity() {
        use crate::modal::Modal;
        use crate::verify::VerifyPopup;
        let mut app = App::demo();
        app.user_id = Some("@me:example.org".into());
        app.on_matrix(MatrixEvent::Security(Security {
            device: DeviceTrust::Unverified,
            identity: Identity::Present,
            replaced: true,
            other_devices: true,
            recovery: RecoveryStatus::NeedsKey,
            ..Security::default()
        }));
        insta::assert_snapshot!("verify_replaced_hint", render(&mut app, 100, 8));
        app.modal = Some(Modal::Verify(VerifyPopup::replaced()));
        insta::assert_snapshot!("verify_replaced", render(&mut app, 100, 24));
        app.on_matrix(update(VerifyStage::Requested));
        insta::assert_snapshot!("verify_replaced_requested", render(&mut app, 100, 24));
    }

    #[test]
    fn rows_wrap_at_spaces_and_keep_quoted_names_together() {
        use super::wrap_text;
        // The order line of the Compare screen, as it wrapped before: “ alone at the end.
        assert_eq!(
            wrap_text(
                "If so, press “They match” here first, then on your device “Element Desktop \
                 (QWERTYUIOP)”.",
                62
            ),
            [
                "If so, press “They match” here first, then on your device",
                "“Element Desktop (QWERTYUIOP)”.",
            ]
        );
        // A full stop stays with its word.
        assert_eq!(
            wrap_text(
                "Or start a verification of this session from your device.",
                56
            ),
            [
                "Or start a verification of this session from your",
                "device."
            ]
        );
        // A row that fits keeps its spaces; one that does not loses them at the break.
        assert_eq!(
            wrap_text("This device    verified", 40),
            ["This device    verified"]
        );
        assert_eq!(
            wrap_text("Recovery       set up", 10),
            ["Recovery", "set up"]
        );
        // A quoted name wider than the line is split all the same.
        assert_eq!(
            wrap_text("on “a very long name”", 8)
                .concat()
                .replace(' ', ""),
            "on“averylongname”"
        );
    }

    #[test]
    fn set_up_password_field() {
        use crate::matrix::SetUpOutcome;
        use crate::modal::Modal;
        use crate::verify::VerifyPopup;
        let mut app = App::demo();
        app.user_id = Some("@me:example.org".into());
        app.modal = Some(Modal::Verify(VerifyPopup::set_up()));
        app.verify.setting_up = true;
        app.on_matrix(MatrixEvent::CrossSigningSetUp(
            SetUpOutcome::NeedsPassword { rejected: true },
        ));
        if let Some(Modal::Verify(popup)) = &mut app.modal {
            popup.password = Some("secret".into());
        }
        let screen = render(&mut app, 100, 24);
        assert!(!screen.contains("secret"));
        insta::assert_snapshot!("verify_set_up_password", screen);
    }

    #[test]
    fn narrow_and_short_verify_buttons_wrap_without_truncation() {
        use crate::action::Action;
        use crate::modal::Modal;
        use crate::ui::hit::HitId;
        use crate::verify::{Button, VerifyPopup};

        for (w, h) in [(36u16, 23u16), (41, 23), (41, 12), (41, 8)] {
            let mut app = App::demo();
            app.user_id = Some("@me:example.org".into());
            app.on_matrix(MatrixEvent::Security(without_keys()));
            app.modal = Some(Modal::Verify(VerifyPopup::keys_missing()));
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let buf = terminal.backend().buffer();
            for btn in [Button::VerifyAgain, Button::RecoveryKey, Button::Close] {
                let r = app
                    .hits
                    .last_rect_of(HitId::Do(Action::Verify(btn)))
                    .unwrap_or_else(|| panic!("{w}x{h}: missing {btn:?}"));
                let drawn: String = (r.x..r.right()).map(|x| buf[(x, r.y)].symbol()).collect();
                assert_eq!(drawn, btn.label(), "{w}x{h}: {btn:?}");
            }
        }

        let mut app = App::demo();
        app.user_id = Some("@me:example.org".into());
        app.on_matrix(update(VerifyStage::Compare {
            emoji: Vec::new(),
            decimals: (123, 456, 789),
        }));
        let mut terminal = Terminal::new(TestBackend::new(36, 23)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        for btn in [Button::Match, Button::Mismatch] {
            let r = app
                .hits
                .last_rect_of(HitId::Do(Action::Verify(btn)))
                .unwrap_or_else(|| panic!("compare 36x23: missing {btn:?}"));
            let drawn: String = (r.x..r.right()).map(|x| buf[(x, r.y)].symbol()).collect();
            assert_eq!(drawn, btn.label(), "compare 36x23: {btn:?}");
        }
    }
}
