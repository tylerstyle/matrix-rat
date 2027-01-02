//! The sessions popup and the key backup popup.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::dialog::{DIALOG_WIDTH, Dialog, draw_dialog};
use super::field::{Field, form_field};
use super::form::fit_lines;
use super::hit::{HitId, InputTarget};
use super::modal::{button, centered, popup, popup_told, row};
use super::pills::{Pill, button_rows};
use crate::action::Action;
use crate::app::App;
use crate::catching::{CatchForm, CatchStep, catch_label, catch_lines};
use crate::devices::{
    BROWSER_KEYS_UNAVAILABLE, Click, ExportForm, ImportForm, KeysPopup, KeysStage, SessionStage,
    SessionsPopup, Tone, backup_lines, label, last_seen, session_lines, status_buttons, trust_here,
    trust_text, trust_tone, wants_recovery_key,
};
use crate::matrix::{Identity, Session};
use crate::recovery::{KEY_BUTTONS, Refusal, SaveForm, SetUpForm, SetUpStep, ShownKey, key_rows};
use crate::scroll::controls::Listed;
use crate::text::{is_blank, sanitize_line, split_at_width, truncate, width, wrap};
use crate::theme::Role;

const LIST_WIDTH: u16 = 90;
/// Columns for "no encryption keys", the longest of the trust words.
const TRUST_COLUMN: usize = 18;
const DATE_COLUMN: usize = 10;
/// Beside the name of the session matrix-rat itself is.
const THIS_DEVICE: &str = " · this device";
/// The least a session's name gets beside its state and date. On a narrower screen (a
/// phone) they stand in a row of their own below it: a name cut to a letter or two does
/// not tell which session to sign out.
const NAME_ROOM: usize = 20;

fn tone_role(tone: Tone) -> Role {
    match tone {
        Tone::Good => Role::StatusOk,
        Tone::Warn => Role::Error,
        Tone::Plain => Role::Text,
    }
}

pub fn draw_sessions(frame: &mut Frame, app: &mut App, area: Rect, state: &mut SessionsPopup) {
    match &mut state.stage {
        SessionStage::List => sessions_list(frame, app, area, state),
        SessionStage::Grant(grant) => super::grant::draw(frame, app, area, grant),
        SessionStage::Rename(rename) => {
            let busy = rename.request.is_some();
            let body = vec![(
                "The name is shown to you and to the people you talk to. It proves \
                 nothing: anyone with access to the account can change it."
                    .to_owned(),
                Role::Muted,
            )];
            let note = if busy {
                Some(("Renaming…".to_owned(), Role::Muted))
            } else {
                rename.error.clone().map(|error| (error, Role::Error))
            };
            let dialog = Dialog {
                title: "Rename session",
                footer: "Enter rename · Esc back",
                body,
                fields: if busy {
                    Vec::new()
                } else {
                    vec![
                        Field::new("Name", &mut rename.name, InputTarget::Devices(0)).focused(true),
                    ]
                },
                buttons: if busy {
                    Vec::new()
                } else {
                    pills([
                        (" Rename ", Click::Confirm, true),
                        (" Cancel ", Click::Cancel, false),
                    ])
                },
                note,
                ..Dialog::default()
            };
            draw_dialog(frame, app, area, dialog);
        }
        SessionStage::SignOut(sign_out) => {
            let name = sign_out.label.clone();
            let busy = sign_out.request.is_some();
            let mut body = Vec::new();
            let mut buttons = Vec::new();
            let mut footer = "Tab choose · Enter · Esc back";
            match &sign_out.web {
                _ if busy => body.push(("Asking the server…".to_owned(), Role::Muted)),
                Some(Some(url)) => {
                    body.push((
                        format!(
                            "This server takes no password for this: the sessions of your \
                             account are managed on its web pages. Sign out {name} there:"
                        ),
                        Role::Text,
                    ));
                    body.push((String::new(), Role::Text));
                    body.push((sanitize_line(url), Role::StatusKey));
                    buttons.push((" Open in browser ", Click::OpenWeb, sign_out.on_confirm));
                    buttons.push((" Back ", Click::Cancel, !sign_out.on_confirm));
                }
                Some(None) => {
                    body.push((
                        format!(
                            "This server takes no password for signing a session out \
                             (single sign-on, or an account service), and it names no web \
                             page for it. Nothing was changed. Sign out {name} from your \
                             account's page on the server's website, or from another \
                             client such as Element (Settings → Sessions)."
                        ),
                        Role::Text,
                    ));
                    buttons.push((" Back ", Click::Cancel, true));
                    footer = "Enter · Esc back";
                }
                None if sign_out.password.is_some() => {
                    body.push((
                        // The name first: a flat window has only the first line.
                        format!("Sign out {name}: the server asks for your account password."),
                        Role::Text,
                    ));
                    buttons.push((" Sign out ", Click::Confirm, true));
                    buttons.push((" Cancel ", Click::Cancel, false));
                    footer = "Enter sign out · Esc back";
                }
                None => {
                    body.push((format!("Sign out {name}?"), Role::Text));
                    body.push((String::new(), Role::Text));
                    body.push((
                        "That session is logged out at once and has to log in again. \
                         Encrypted messages whose keys only it had (not backed up, not \
                         on another session) can no longer be read by anyone. This \
                         cannot be undone."
                            .to_owned(),
                        Role::Muted,
                    ));
                    buttons.push((" Sign out ", Click::Confirm, sign_out.on_confirm));
                    buttons.push((" Cancel ", Click::Cancel, !sign_out.on_confirm));
                }
            }
            let typing = sign_out.typing();
            let paste_text = app.platform.is_browser() && typing && sign_out.password.is_some();
            let note = sign_out.error.clone().map(|error| (error, Role::Error));
            let fields = match &mut sign_out.password {
                Some(password) if typing => vec![
                    Field::new("Password", password, InputTarget::Devices(0))
                        .masked(true)
                        .focused(true),
                ],
                _ => Vec::new(),
            };
            let dialog = Dialog {
                title: "Sign out a session",
                footer,
                body,
                fields,
                buttons: pills(buttons),
                note,
                paste_text,
            };
            draw_dialog(frame, app, area, dialog);
        }
    }
}

fn sessions_list(frame: &mut Frame, app: &mut App, area: Rect, state: &mut SessionsPopup) {
    let list = app.devices.list.clone();
    let own_keys = app.verify.security.unwrap_or_default().own_keys;
    let inner_width = LIST_WIDTH
        .min(area.width.saturating_sub(2))
        .saturating_sub(4) as usize;
    let theme = app.theme.clone();
    // What stands above the list.
    let mut head: Vec<(String, Role)> = Vec::new();
    let sessions: &[Session] = match &list {
        None => {
            head.push(("Loading…".to_owned(), Role::Muted));
            &[]
        }
        Some(Err(error)) => {
            head.push((sanitize_line(error), Role::Error));
            &[]
        }
        Some(Ok(list)) => {
            for (tone, text) in session_lines(list, own_keys) {
                head.push((text, tone_role(tone)));
            }
            &list.sessions
        }
    };
    let head: Vec<(String, Role)> = head
        .iter()
        .flat_map(|(text, role)| {
            wrap(text, inner_width.max(1))
                .into_iter()
                .map(|part| (part, *role))
        })
        .collect();
    let vouched = matches!(&list, Some(Ok(list)) if list.vouched);
    let right = 2 + TRUST_COLUMN + 2 + DATE_COLUMN;
    let stacked = inner_width < 2 + NAME_ROOM + width(THIS_DEVICE) + right;
    // Narrower still, the date has one too.
    let dated = stacked && inner_width < 4 + TRUST_COLUMN + 3 + DATE_COLUMN;
    let per = 1 + usize::from(stacked) + usize::from(dated) + usize::from(state.show_addresses);
    let wanted = sessions.len().clamp(2, 10) * per;
    // What stands below the list: the buttons for the selected session, in as many rows as
    // they need, then the one for a new session, and why it is greyed beside or below it.
    let buttons = [
        (" Rename ", Click::Rename),
        (" Verify ", Click::Verify),
        (" Sign out ", Click::SignOut),
        (
            if state.show_addresses {
                " Hide addresses "
            } else {
                " Show addresses "
            },
            Click::Addresses,
        ),
    ];
    let placed = button_rows(&buttons.map(|(text, _)| text), inner_width);
    let button_count = placed.last().map_or(0, |(row, _)| *row + 1);
    const ADD: &str = " Add a device with a QR code ";
    let (offered, why) = super::grant::entry(app);
    let why_below = if !why.is_empty() && width(ADD) + 1 + width(why) > inner_width {
        wrap(why, inner_width.saturating_sub(1).max(1))
    } else {
        Vec::new()
    };
    let below = button_count as usize + 1 + why_below.len();
    // Borders, and a blank row above and below the list.
    let height = (head.len() + wanted + below + 4) as u16;
    let Some(rect) = centered(area, LIST_WIDTH, height) else {
        return;
    };
    let inner = popup(
        frame,
        app,
        area,
        rect,
        "Sessions",
        "r rename · v verify · Del sign out · a addresses · n add · Esc close",
    );
    // Where the screen is short (a phone held sideways), two sessions and the buttons for
    // the selected one come first, or one line of the words if there is none. The rest gives
    // way: the words with the blank row below them, the blank row below the list, and last
    // the button for a new session, which the palette has too.
    let tall = inner.height as usize;
    let button_count = button_count.min(inner.height.saturating_sub(1));
    let first_words = usize::from(sessions.is_empty());
    let mut spare =
        tall.saturating_sub(button_count as usize + first_words + sessions.len().min(2) * per);
    let add_rows = 1 + why_below.len();
    let add_shown = spare >= add_rows;
    let below = button_count as usize + if add_shown { add_rows } else { 0 };
    spare = spare.saturating_sub(if add_shown { add_rows } else { 0 });
    let blank = spare.min(1);
    let head = fit_lines(
        head,
        first_words + spare.saturating_sub(blank + 1),
        inner_width,
    );
    let gap = u16::from(!head.is_empty() && !sessions.is_empty());
    let mut y = 0u16;
    for (text, role) in head {
        let line = Line::from(Span::styled(text, theme.style(role)));
        crate::ui::draw_line(frame.buffer_mut(), row(inner, y), &line);
        y += 1;
    }
    y += gap;
    // The list, with a blank row and the buttons below it.
    let list_rows = tall.saturating_sub(y as usize + blank + below);
    // Not even one whole session: the first lines of one, its name before all.
    let rows = (list_rows / per).max(list_rows.min(1));
    let per = per.min(list_rows.max(1));
    let selected = state.selected_index(sessions);
    let place = &mut state.place;
    place.selected = selected;
    place.show(rows, per, sessions.len());
    for (offset, session) in sessions.iter().skip(place.scroll).take(rows).enumerate() {
        let index = place.scroll + offset;
        let at = row(inner, y + (offset * per) as u16);
        if at.width == 0 {
            continue;
        }
        let is_selected = index == selected;
        let click = HitId::Do(Action::Devices(Click::Row(index)));
        let name_style = if is_selected {
            theme.style(Role::TitleFocused)
        } else {
            theme.style(Role::Text)
        };
        let this = if session.current { THIS_DEVICE } else { "" };
        let beside = if stacked { 0 } else { right };
        let name_room = (at.width as usize).saturating_sub(2 + beside + width(this));
        let name = truncate(&label(session), name_room);
        let pad = (at.width as usize).saturating_sub(2 + width(&name) + width(this) + right);
        let stands = trust_here(session, own_keys);
        let trust = trust_text(stands, vouched);
        let trust_style = theme.style(match trust_tone(stands, vouched) {
            Tone::Good => Role::StatusOk,
            Tone::Warn => Role::Error,
            Tone::Plain => Role::Muted,
        });
        let date = last_seen(session);
        let mut spans = vec![
            Span::styled(
                if is_selected { "› " } else { "  " },
                theme.style(Role::TitleFocused),
            ),
            Span::styled(name, name_style),
            Span::styled(this, theme.style(Role::StatusOk)),
        ];
        if !stacked {
            spans.extend([
                Span::raw(" ".repeat(pad + 2)),
                Span::styled(format!("{trust:<TRUST_COLUMN$}"), trust_style),
                Span::raw("  "),
                Span::styled(format!("{date:>DATE_COLUMN$}"), theme.style(Role::Muted)),
            ]);
        }
        crate::ui::draw_line(frame.buffer_mut(), at, &Line::from(spans));
        app.hits.add(at, click);
        let mut more = Vec::new();
        if stacked {
            let mut spans = vec![Span::raw("    "), Span::styled(trust, trust_style)];
            if !dated {
                spans.push(Span::styled(format!(" · {date}"), theme.style(Role::Muted)));
            }
            more.push(Line::from(spans));
        }
        if dated {
            let text = match session.last_seen {
                Some(_) => format!("    last seen {date}"),
                None => format!("    {date}"),
            };
            more.push(Line::from(Span::styled(text, theme.style(Role::Muted))));
        }
        if state.show_addresses {
            let text = match &session.last_ip {
                Some(ip) => format!("    last seen from {}", sanitize_line(ip)),
                None => "    the server gives no address".to_owned(),
            };
            more.push(Line::from(Span::styled(
                truncate(&text, at.width as usize),
                theme.style(Role::Muted),
            )));
        }
        for (line, below) in more.iter().take(per - 1).zip(1..) {
            let at = row(inner, y + (offset * per) as u16 + below);
            crate::ui::draw_line(frame.buffer_mut(), at, line);
            app.hits.add(at, click);
        }
    }
    // Buttons for the selected session.
    let first = inner.height.saturating_sub(below as u16);
    for ((text, click), (button_row, x)) in buttons.into_iter().zip(placed) {
        if button_row >= button_count {
            break;
        }
        let line = row(inner, first + button_row);
        let start = line.x + x;
        let w = (width(text) as u16).min(line.right().saturating_sub(start));
        let rect = Rect::new(start, line.y, w, line.height);
        button(frame, &theme, rect, text, false);
        app.hits.add(rect, HitId::Do(Action::Devices(click)));
    }
    // Below them: a new session, or why not.
    if !add_shown {
        return;
    }
    let at = row(inner, first + button_count);
    let rect = Rect::new(at.x, at.y, (width(ADD) as u16).min(at.width), at.height);
    if offered {
        button(frame, &theme, rect, ADD, false);
    } else {
        frame.render_widget(
            Line::from(Span::styled(ADD, theme.style(Role::Muted))),
            rect,
        );
    }
    app.hits
        .add(rect, HitId::Do(Action::Devices(Click::AddDevice)));
    let muted = |text: String| Line::from(Span::styled(text, theme.style(Role::Muted)));
    if why_below.is_empty() {
        let beside = Rect::new(
            rect.right() + 1,
            at.y,
            at.width.saturating_sub(rect.width + 1),
            at.height,
        );
        frame.render_widget(muted(why.to_owned()), beside);
    }
    for (part, below) in why_below.into_iter().zip(1..) {
        let at = row(inner, first + button_count + below);
        frame.render_widget(muted(format!(" {part}")), at);
    }
}

pub fn draw_keys(frame: &mut Frame, app: &mut App, area: Rect, state: &mut KeysPopup) {
    let focused = state.focused(app.verify.security);
    match &mut state.stage {
        KeysStage::Status => {
            let security = app.verify.security;
            let key_files = app.platform.has_key_files();
            let toned = |(tone, text): (Tone, String)| match tone {
                Tone::Good => (format!("✓ {text}"), Role::StatusOk),
                Tone::Warn => (format!("! {text}"), Role::Error),
                Tone::Plain => (format!("  {text}"), Role::Text),
            };
            let mut backup = backup_lines(security, &app.devices.backup, app.devices.upload);
            if app.devices.key_unsaved {
                crate::devices::unsaved_key(&mut backup);
            }
            let mut body: Vec<(String, Role)> = backup.into_iter().map(toned).collect();
            let caught = catch_lines(security, app.devices.catching, app.connection_lost(), false);
            // What is wrong with it comes first: on a phone the end of the words is cut.
            let wrong = caught.iter().any(|(tone, _)| *tone == Tone::Warn);
            let gap = (!caught.is_empty()).then(|| (String::new(), Role::Muted));
            let caught = caught.into_iter().map(toned);
            if wrong {
                body.splice(0..0, caught.chain(gap));
            } else {
                body.extend(gap.into_iter().chain(caught));
            }
            if let Some(fetched) = app.devices.fetching {
                body.push((format!("  {}", fetched.line()), Role::Muted));
            }
            if app.devices.recovery_request.is_some() {
                body.push((
                    "  Under way: the recovery key is shown here when it is ready.".to_owned(),
                    Role::Muted,
                ));
            }
            if !key_files {
                body.push((String::new(), Role::Muted));
                body.push((
                    format!("Export / import keys — {BROWSER_KEYS_UNAVAILABLE}."),
                    Role::Muted,
                ));
            }
            let order = status_buttons(security);
            // What recovery needs next, and why it cannot be done from here if not.
            let (first, refusal, first_key) = if order[0] == Click::SetUpRecovery {
                (
                    " Set up recovery… ",
                    app.recovery_set_up_refusal(),
                    "s set up recovery",
                )
            } else if order[0] == Click::ResetRecoveryKey {
                (
                    " Reset recovery key… ",
                    app.recovery_reset_refusal(),
                    "r reset key",
                )
            } else {
                (" Enter recovery key ", None, "k recovery key")
            };
            let labels = [
                first,
                catch_label(app.devices.catching),
                " Export keys… ",
                " Import keys… ",
                " Close ",
            ];
            let checking_export = app.keys_fs_checking_default_export();
            let note = if checking_export {
                Some(("Looking for download folder…".to_owned(), Role::Muted))
            } else if order[0] == Click::RecoveryKey && !wants_recovery_key(security) {
                Some((app.no_recovery_key_reason().to_owned(), Role::Muted))
            } else {
                refusal.map(|r| (r.long().to_owned(), Role::Muted))
            };
            let mut disabled = Vec::new();
            if refusal.is_some() {
                disabled.push(order[0]);
            }
            if app.catch_refusal_from_afar().is_some() {
                disabled.push(Click::Catch);
            }
            if !key_files {
                disabled.extend([Click::Export, Click::Import]);
            } else if checking_export {
                disabled.push(Click::Export);
            }
            let buttons = order.iter().zip(labels).map(|(click, text)| {
                let pill = pill(text, *click, *click == focused);
                pill.greyed(disabled.contains(click))
            });
            let footer = if key_files {
                format!("{first_key} · c catch · e export · i import · Esc close")
            } else {
                format!("{first_key} · c catch · Esc close")
            };
            let dialog = Dialog {
                title: "Key backup and recovery",
                footer: &footer,
                body,
                buttons: buttons.collect(),
                note,
                ..Dialog::default()
            };
            draw_dialog(frame, app, area, dialog);
        }
        KeysStage::SetUp(form) => draw_set_up(frame, app, area, form),
        KeysStage::Key(shown) => draw_key(frame, app, area, shown),
        KeysStage::Catch(form) => draw_catch(frame, app, area, form),
        KeysStage::Export(form) => {
            let checking = app.keys_fs_checking_export();
            let busy = form.request.is_some() || checking;
            let focus = form.focus;
            let note = if form.request.is_some() {
                Some((
                    "Exporting… (protecting the file takes a moment)".to_owned(),
                    Role::Muted,
                ))
            } else if checking {
                Some(("Checking path…".to_owned(), Role::Muted))
            } else {
                form.error.clone().map(|error| (error, Role::Error))
            };
            let ExportForm {
                path,
                passphrase,
                again,
                ..
            } = form;
            let fields = if busy {
                Vec::new()
            } else {
                vec![
                    Field::new("File", path, InputTarget::Devices(0)).focused(focus == 0),
                    Field::new("Passphrase", passphrase, InputTarget::Devices(1))
                        .masked(true)
                        .focused(focus == 1),
                    Field::new("Once more", again, InputTarget::Devices(2))
                        .masked(true)
                        .focused(focus == 2),
                ]
            };
            let dialog = Dialog {
                title: "Export message keys",
                footer: "Tab next · Enter · Esc back",
                body: vec![(
                    "Writes every message key this device has into a new file, protected \
                     by a passphrase you choose. Another session (matrix-rat, Element) can \
                     import it to read your encrypted history. So can anyone else who \
                     gets hold of the file and the passphrase."
                        .to_owned(),
                    Role::Muted,
                )],
                fields,
                buttons: if busy {
                    Vec::new()
                } else {
                    pills([
                        (" Export ", Click::Confirm, focus == ExportForm::CONFIRM),
                        (" Cancel ", Click::Cancel, focus == ExportForm::CANCEL),
                    ])
                },
                note,
                ..Dialog::default()
            };
            draw_dialog(frame, app, area, dialog);
        }
        KeysStage::Import(form) => {
            let checking = app.keys_fs_checking_import();
            let dropping = app.keys_fs_checking_import_drop();
            let busy = form.request.is_some() || checking;
            let focus = form.focus;
            let note = if form.request.is_some() {
                Some(("Importing…".to_owned(), Role::Muted))
            } else if checking {
                Some(("Checking file…".to_owned(), Role::Muted))
            } else if dropping {
                Some(("Looking…".to_owned(), Role::Muted))
            } else {
                form.error.clone().map(|error| (error, Role::Error))
            };
            let ImportForm {
                path, passphrase, ..
            } = form;
            let fields = if busy {
                Vec::new()
            } else {
                vec![
                    Field::new("File", path, InputTarget::Devices(0)).focused(focus == 0),
                    Field::new("Passphrase", passphrase, InputTarget::Devices(1))
                        .masked(true)
                        .focused(focus == 1),
                ]
            };
            let dialog = Dialog {
                title: "Import message keys",
                footer: "Tab next · Enter · Esc back",
                body: vec![(
                    "Reads message keys from a file that matrix-rat or Element exported, \
                     so this device can read the messages they belong to. Type where the \
                     file is, or drop it on this window."
                        .to_owned(),
                    Role::Muted,
                )],
                fields,
                buttons: if busy {
                    Vec::new()
                } else {
                    pills([
                        (" Import ", Click::Confirm, focus == ImportForm::CONFIRM),
                        (" Cancel ", Click::Cancel, focus == ImportForm::CANCEL),
                    ])
                },
                note,
                ..Dialog::default()
            };
            draw_dialog(frame, app, area, dialog);
        }
    }
}

/// A button of one of these windows: what it says, what it does, and whether it has the focus.
fn pill(label: &'static str, click: Click, focused: bool) -> Pill<'static> {
    Pill::with_focus(label, HitId::Do(Action::Devices(click)), focused)
}

/// The buttons of a window, and of the logins by QR code, which have the same clicks.
pub(super) fn pills(
    buttons: impl IntoIterator<Item = (&'static str, Click, bool)>,
) -> Vec<Pill<'static>> {
    let buttons = buttons.into_iter();
    buttons
        .map(|(label, click, focused)| pill(label, click, focused))
        .collect()
}

/// The steps of setting up recovery, or of making a new key, before the key is shown.
fn draw_set_up(frame: &mut Frame, app: &mut App, area: Rect, form: &mut SetUpForm) {
    let busy = form.request.is_some();
    let typing = form.typing();
    let identity_missing = app
        .verify
        .security
        .is_some_and(|security| security.identity == Identity::Missing);
    let mut body: Vec<(String, Role)> = Vec::new();
    let mut note = None;
    let mut text = |line: &str, role: Role| body.push((line.to_owned(), role));
    match &form.step {
        _ if busy && form.reset => text("Making a new recovery key…", Role::Muted),
        _ if busy => text("Setting up key backup and recovery…", Role::Muted),
        SetUpStep::Ask if form.unconfirmed => {
            text(
                "matrix-rat closed before you said your recovery key was saved, so recovery \
                 may be set up with a key nobody has. If you do not have it, make a new one \
                 now: the old key then stops working.",
                Role::Text,
            );
            text("", Role::Text);
            text(
                "The new key is shown once. Save it before you close it.",
                Role::Muted,
            );
        }
        SetUpStep::Ask if form.reset => {
            text(
                "A new recovery key takes the place of the one you have: the old key stops \
                 working, on every device. Your backup and your signing keys stay as they \
                 are.",
                Role::Text,
            );
            text("", Role::Text);
            text(
                "The new key is shown once. Save it before you close it.",
                Role::Muted,
            );
        }
        SetUpStep::Sure => {
            text(
                "The recovery key you have now stops working as soon as the new one is made, \
                 also where you wrote it down or saved it.",
                Role::Text,
            );
            text("", Role::Text);
            text("Make a new one only if you can save it now.", Role::Muted);
        }
        SetUpStep::Ask => {
            if form.from_hint {
                text(
                    "Your account has no key backup. Your encrypted history exists only on \
                     your devices: if you lose them, it cannot be read again.",
                    Role::Text,
                );
                text("", Role::Text);
            }
            text(
                "Setting up recovery backs up your message keys on your server, encrypted, \
                 and gives you a recovery key. With it, a new device can read your \
                 encrypted history and is trusted at once.",
                Role::Text,
            );
            if identity_missing {
                text("", Role::Text);
                text(
                    "Your account has no encryption identity yet: it is created on the way. \
                     Your server may ask for your password.",
                    Role::Muted,
                );
            }
            text("", Role::Text);
            text(
                "The key is shown once: save it somewhere safe, away from this device.",
                Role::Muted,
            );
        }
        SetUpStep::Password { rejected, .. } => {
            text(
                "Your server asks for your account password to create your encryption \
                 identity.",
                Role::Text,
            );
            if *rejected {
                note = Some((crate::recovery::NOT_ACCEPTED.to_owned(), Role::Error));
            }
        }
        SetUpStep::Web { url: Some(url) } => {
            text(crate::recovery::APPROVE, Role::Text);
            text("", Role::Text);
            text(&sanitize_line(url), Role::StatusKey);
        }
        SetUpStep::Web { url: None } => text(
            "Your server wants a confirmation that matrix-rat cannot give (single sign-on, \
             or an account service), and names no web page for it. Nothing was changed. Set \
             up recovery in another app such as Element (Settings → Encryption).",
            Role::Text,
        ),
        SetUpStep::BackupExists => {
            text(Refusal::OlderBackup.long(), Role::Text);
            text("", Role::Text);
            text("Nothing was changed.", Role::Muted);
        }
        SetUpStep::LosesCaught => {
            text(
                "Messages caught while you were logged out, and not fetched yet, will be \
                 lost: this device has no key for them.",
                Role::Text,
            );
            text("", Role::Text);
            text(
                "To keep them, cancel, and enter the recovery key you have now under “Catch \
                 messages”. Make a new one only if you no longer have it.",
                Role::Muted,
            );
        }
        SetUpStep::Failed(error) => {
            text(
                "That did not work. What was done so far is kept: trying again goes on \
                 from there.",
                Role::Text,
            );
            note = Some((error.clone(), Role::Error));
        }
    }
    let focus = form.focus;
    let buttons = form
        .buttons()
        .into_iter()
        .enumerate()
        .map(|(at, (label, click))| (label, click, at == focus));
    let footer = match () {
        _ if busy => "Esc back",
        _ if typing => "Enter continue · Esc cancel",
        _ if form.from_hint => "Tab choose · Enter · Esc not now",
        _ if form.unconfirmed => "Tab choose · Enter · Esc later",
        _ => "Tab choose · Enter · Esc back",
    };
    let paste_text = app.platform.is_browser() && typing;
    let title = if form.reset {
        "New recovery key"
    } else {
        "Set up recovery"
    };
    let fields = match form.password_mut() {
        Some(password) => vec![
            Field::new("Password", password, InputTarget::Devices(0))
                .masked(true)
                .focused(true),
        ],
        None => Vec::new(),
    };
    let dialog = Dialog {
        title,
        footer,
        body,
        fields,
        buttons: pills(buttons),
        note,
        paste_text,
    };
    draw_dialog(frame, app, area, dialog);
}

/// The pages behind the switch for catching messages while logged out.
fn draw_catch(frame: &mut Frame, app: &mut App, area: Rect, form: &mut CatchForm) {
    // Each page fits a phone (41x23 with the key bar) whole: a dialog has no more to scroll
    // to, its words give way.
    const WHAT: &str = "Messages sent while you are logged out everywhere cannot be read later. \
                        This keeps their keys on your homeserver, locked with your recovery key.";
    let busy = form.request.is_some();
    let typing = form.typing();
    let mut body: Vec<(String, Role)> = Vec::new();
    let mut note = None;
    let mut text = |line: &str, role: Role| body.push((line.to_owned(), role));
    match &form.step {
        _ if busy => match app.devices.fetching {
            Some(fetched) => {
                text(&fetched.line(), Role::Muted);
                text("", Role::Text);
                text("You can close this: it goes on by itself.", Role::Muted);
            }
            None => text("Asking your homeserver…", Role::Muted),
        },
        CatchStep::Asking => text("Asking your homeserver…", Role::Muted),
        CatchStep::Key {
            rejected, go_on, ..
        } => {
            if *rejected {
                // Read already: the room is the note's.
            } else if *go_on {
                text(
                    "Messages are being caught for your account. Enter your recovery key: this \
                     device then fetches what waits there, and keeps it going.",
                    Role::Text,
                );
            } else {
                text(WHAT, Role::Text);
            }
            text("", Role::Text);
            text("The key is used once, and not kept.", Role::Muted);
            if *rejected {
                note = Some((crate::catching::NOT_THE_KEY.to_owned(), Role::Error));
            }
        }
        CatchStep::Offer { .. } => {
            text(WHAT, Role::Text);
            text("", Role::Text);
            text("It can be turned on and off here at any time.", Role::Muted);
        }
        CatchStep::On(state) => {
            let lines = catch_lines(
                app.verify.security,
                Some(*state),
                app.connection_lost(),
                true,
            );
            let well = lines.iter().all(|(tone, _)| *tone == Tone::Good);
            for (tone, line) in lines {
                text(&line, tone_role(tone));
            }
            if well {
                text("", Role::Text);
                text(
                    "It holds for your account, on all your devices.",
                    Role::Muted,
                );
            }
        }
        CatchStep::TurnOff { loses } => {
            text(
                "Turn it off for your account? Messages sent while no device of yours is \
                 logged in then cannot be read later.",
                Role::Text,
            );
            if *loses {
                text("", Role::Text);
                text(
                    "What waits there now is lost: this device has no key for it. To fetch it \
                     first, go back and enter your recovery key.",
                    Role::Error,
                );
            }
        }
        CatchStep::Loses { .. } => {
            text(
                "Messages are waiting on your homeserver that were caught earlier, locked \
                 with a key that neither your recovery key nor this device opens. Another app \
                 may have put them there.",
                Role::Text,
            );
            text("", Role::Text);
            text(
                "Starting anew deletes them. Cancel changes nothing.",
                Role::Text,
            );
        }
        CatchStep::Failed(error) => note = Some((error.clone(), Role::Error)),
    }
    let focus = form.focus;
    let buttons = form
        .buttons()
        .into_iter()
        .enumerate()
        .map(|(at, (label, click))| (label, click, at == focus));
    let footer = match &form.step {
        _ if busy => "Esc back",
        _ if typing => "Enter go on · Esc cancel",
        CatchStep::Offer { .. } => "Tab choose · Enter · Esc not now",
        CatchStep::Asking
        | CatchStep::Key { .. }
        | CatchStep::On(_)
        | CatchStep::TurnOff { .. }
        | CatchStep::Loses { .. }
        | CatchStep::Failed(_) => "Tab choose · Enter · Esc back",
    };
    let paste_text = app.platform.is_browser() && typing;
    let fields = match form.field_mut() {
        Some(field) => {
            vec![Field::new("Recovery key", field, InputTarget::Devices(0)).focused(true)]
        }
        None => Vec::new(),
    };
    let dialog = Dialog {
        title: "Catch messages while logged out",
        footer,
        body,
        fields,
        buttons: pills(buttons),
        note,
        paste_text,
    };
    draw_dialog(frame, app, area, dialog);
}

/// Of the buttons `labels` those that show where not all have their rows, and where: the one
/// with the focus and the last, which is the way out, and what fits beside them.
fn fewer_buttons(
    labels: &[&str],
    focus: Option<usize>,
    width: usize,
) -> (Vec<usize>, Vec<(u16, u16)>) {
    let place = |chosen: &[usize]| {
        let labels: Vec<&str> = chosen.iter().map(|at| labels[*at]).collect();
        button_rows(&labels, width)
    };
    let last = labels.len().saturating_sub(1);
    let mut chosen: Vec<usize> = (0..labels.len())
        .filter(|at| *at == last || Some(*at) == focus)
        .collect();
    let mut placed = place(&chosen);
    for more in 0..labels.len() {
        if chosen.contains(&more) {
            continue;
        }
        let mut with = chosen.clone();
        with.push(more);
        with.sort_unstable();
        let at = place(&with);
        if at.last().map(|(row, _)| row) == placed.last().map(|(row, _)| row) {
            (chosen, placed) = (with, at);
        }
    }
    (chosen, placed)
}

/// The recovery key, until the user says it is saved. Where the screen is short, the
/// words above it go first, then the tip about the file, the gaps, the end of what the
/// buttons did, and buttons that have a key of their own: the whole key and " I've saved
/// it ", the only way out, stay. While the key is being saved, what has the focus stays with
/// it, the file's name or the buttons, before the other of the two: Enter and Esc work from
/// either. Once the file is being written, its name is there without them. Only where the key has
/// no room even so, it is cut, and says so.
///
/// So it is no window for [`super::form`], where the words one reads are the first to give way.
fn draw_key(frame: &mut Frame, app: &mut App, area: Rect, shown: &mut ShownKey) {
    let inner_width = DIALOG_WIDTH
        .min(area.width.saturating_sub(2))
        .saturating_sub(4) as usize;
    let theme = app.theme.clone();
    let intro_text = if shown.reset {
        "This is your new recovery key: it takes the old one's place. With it, a new \
         device can read your encrypted history and is trusted at once. It is shown only \
         this once: copy it or save it, and keep it somewhere safe, away from this \
         device."
    } else {
        "This is your recovery key. With it, a new device can read your encrypted history \
         and is trusted at once. It is shown only this once: copy it or save it, and keep \
         it somewhere safe, away from this device."
    };
    let mut intro: Vec<Line> = wrap(intro_text, inner_width.max(1))
        .into_iter()
        .map(|part| Line::from(Span::styled(part, theme.style(Role::Text))))
        .collect();
    let rows = key_rows(shown.key().as_str(), inner_width.saturating_sub(2).max(4));
    let saving = shown.save.is_some();
    // Nothing can be pressed while the file is being written.
    let busy = shown
        .save
        .as_ref()
        .is_some_and(|save| save.request.is_some());
    let (labels, clicks, focus): (Vec<&str>, Vec<Click>, Option<usize>) = match &shown.save {
        Some(save) => (
            vec![" Save ", " Cancel "],
            vec![Click::Confirm, Click::Cancel],
            save.focus.checked_sub(SaveForm::CONFIRM),
        ),
        None => (
            vec![" Copy ", " Save as .txt… ", " I've saved it "],
            KEY_BUTTONS.to_vec(),
            Some(shown.focus),
        ),
    };
    let placed = button_rows(&labels, inner_width);
    let button_count = placed.last().map_or(0, |(row, _)| *row as usize + 1);
    let mut notes: Vec<(String, Role)> = Vec::new();
    // What became of saving the file, if anything did yet.
    let mut news = false;
    if let Some(save) = &shown.save {
        if save.request.is_some() {
            notes.push(("Saving…".to_owned(), Role::Muted));
        } else if let Some(error) = save.error.as_ref().filter(|error| !is_blank(error)) {
            notes.push((error.clone(), Role::Error));
        }
        news = !notes.is_empty();
    } else if let Some(note) = &shown.note {
        notes.push((note.clone(), Role::Muted));
    }
    if shown.old_key_left {
        notes.push((crate::recovery::OLD_KEY_LEFT.to_owned(), Role::Error));
    }
    let told = !notes.is_empty();
    if saving && !news {
        notes.push((
            "Only you can read the file. Nothing is overwritten: a file of that name \
             that exists already stays, and this one gets a number."
                .to_owned(),
            Role::Muted,
        ));
    }
    let note_lines: Vec<(String, Role)> = notes
        .iter()
        .flat_map(|(text, role)| {
            let lines = wrap(&sanitize_line(text), inner_width.max(1));
            lines.into_iter().map(move |line| (line, *role))
        })
        .collect();
    // The rows below the words: the key, a gap, the field, the buttons, the notes.
    let mut field_rows = usize::from(saving);
    let fixed = rows.len()
        + 1
        + field_rows
        + button_count
        + if note_lines.is_empty() {
            0
        } else {
            note_lines.len() + 1
        };
    // Borders, the blank first row, the words, a gap.
    let height = (2 + 1 + intro.len() + 1 + fixed) as u16;
    let Some(rect) = centered(area, DIALOG_WIDTH, height.max(6)) else {
        return;
    };
    // (Without the border.)
    let inner_height = usize::from(rect.height).saturating_sub(2);
    // The buttons that show, in their order.
    let first_note = usize::from(news);
    let fits = |others: usize| inner_height >= rows.len() + others + first_note;
    let (mut buttons, mut placed) = if fits(field_rows + button_count) {
        ((0..labels.len()).collect(), placed)
    } else if busy {
        (Vec::new(), Vec::new())
    } else {
        fewer_buttons(&labels, focus, inner_width)
    };
    let rows_of = |placed: &[(u16, u16)]| placed.last().map_or(0, |(row, _)| *row as usize + 1);
    if !busy && (buttons.len() < labels.len() || saving && !fits(field_rows + rows_of(&placed))) {
        // What shows with this button, or with the field, which comes before them (`None`): whether
        // the field does, and the buttons.
        let with = |kept: Option<usize>| {
            let (buttons, placed) = fewer_buttons(&labels, kept, inner_width);
            if !saving || fits(1 + rows_of(&placed)) {
                (saving, buttons, placed)
            } else if kept.is_some() {
                (false, buttons, placed)
            } else {
                (true, Vec::new(), Vec::new())
            }
        };
        // One after the other, as a swipe goes through them: what shows nothing new is no step.
        let kept = saving.then_some(None).into_iter();
        let kept = kept.chain((0..labels.len()).map(Some));
        let mut steps = Vec::new();
        for step in kept.map(with) {
            if !steps.contains(&step) {
                steps.push(step);
            }
        }
        let begin = steps.iter().position(|step| *step == with(focus));
        let begin = begin.unwrap_or_default();
        let scrolled = app.controls.drawn(&Listed {
            window: "recovery key",
            focus: Some(begin),
            first: begin,
            rows: 1,
            total: steps.len(),
        });
        let field;
        (field, buttons, placed) = steps.swap_remove(scrolled.unwrap_or(begin));
        field_rows = usize::from(field);
    }
    let button_count = rows_of(&placed);
    let mut left = inner_height.saturating_sub(button_count + field_rows);
    // A key that is cut anyway leaves a row to the news.
    let key_rows = if rows.len() <= left {
        rows.len()
    } else {
        left.saturating_sub(first_note).max(1).min(left)
    };
    left -= key_rows;
    let note_rows = note_lines.len().min(left);
    left -= note_rows;
    let gap = u16::from(left > 0);
    left = left.saturating_sub(1);
    let note_gap = u16::from(left > 0 && note_rows > 0);
    left -= note_gap as usize;
    // What is left is for the words, after the blank first row and the gap below them.
    intro.truncate(left.saturating_sub(2));

    // The key is never cut for something that can be asked for again, nor is the way out. Where
    // those two leave no row, what came of the last button stands in place of the title: what this
    // window is about can be seen by the key.
    let in_title = notes.first().filter(|_| told && note_rows == 0);
    let title = if shown.reset {
        "Your new recovery key"
    } else {
        "Your recovery key"
    };
    let footer = if saving {
        "Tab next · Enter save · Esc back"
    } else {
        "c copy · s save · Tab choose · Enter"
    };
    let inner = match in_title {
        Some((text, role)) => popup_told(frame, app, area, rect, (text, *role), footer),
        None => popup(frame, app, area, rect, title, footer),
    };
    let mut y = u16::from(left > 1);
    let words = !intro.is_empty();
    for line in intro {
        crate::ui::draw_line(frame.buffer_mut(), row(inner, y), &line);
        y += 1;
    }
    y += u16::from(words);
    let cut = key_rows < rows.len();
    for (n, part) in rows.into_iter().take(key_rows).enumerate() {
        // The sign that it goes on has a column of its own.
        let (part, more) = if cut && n + 1 == key_rows {
            (split_at_width(part, inner_width.saturating_sub(3)).0, "…")
        } else {
            (part, "")
        };
        crate::ui::draw_line(
            frame.buffer_mut(),
            row(inner, y),
            &Line::from(vec![
                Span::raw("  "),
                Span::styled(part, theme.style(Role::StatusKey)),
                Span::styled(more, theme.style(Role::Muted)),
            ]),
        );
        y += 1;
    }
    y += gap;
    if let Some(save) = &mut shown.save
        && field_rows > 0
    {
        let file = Field::new("File", &mut save.path, InputTarget::Devices(0))
            .focused(save.focus == 0)
            .waiting(save.request.is_some());
        form_field(frame, &mut app.hits, &theme, row(inner, y), file);
        y += 1;
    }
    if !busy {
        for (at, (button_row, x)) in buttons.into_iter().zip(placed) {
            let line = row(inner, y + button_row);
            let start = line.x + x;
            let w = (width(labels[at]) as u16).min(line.right().saturating_sub(start));
            let rect = Rect::new(start, line.y, w, line.height);
            button(frame, &theme, rect, labels[at], focus == Some(at));
            app.hits.add(rect, HitId::Do(Action::Devices(clicks[at])));
        }
    }
    y += button_count as u16 + note_gap;
    for (line, role) in fit_lines(note_lines, note_rows, inner_width) {
        let line = Line::from(Span::styled(line, theme.style(role)));
        crate::ui::draw_line(frame.buffer_mut(), row(inner, y), &line);
        y += 1;
    }
}
