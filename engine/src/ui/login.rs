//! The login screen: the ways to log in, and logging in again to a session that is over.
//!
//! It lays itself out, and not as a [`super::form`]: with its ways in, its notes and the question
//! before a logout it has more to weigh up, and on a low screen it has a layout of its own
//! ([`login_short`]).

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::field::{Field, form_field};
use super::form::fit_lines;
use super::hit::{HitId, InputTarget};
use super::modal::{button, centered, draw_paste_text, popup, row};
use crate::action::Action;
use crate::app::App;
use crate::app::question::About;
use crate::keymap::Context;
use crate::matrix::ReauthKind;
use crate::modal::LoginForm;
use crate::scroll::{controls::Listed, to_show};
use crate::text::{sanitize, sanitize_line, truncate, width};
use crate::theme::{Role, Theme};

fn fixed_field(frame: &mut Frame, theme: &Theme, rect: Rect, label: &str, value: &str) {
    if rect.width == 0 {
        return;
    }
    const LABEL: usize = 13;
    let room = (rect.width as usize).saturating_sub(LABEL + 1);
    let shown = truncate(&sanitize_line(value), room);
    let line = Line::from(vec![
        Span::styled(format!("{label:<LABEL$}"), theme.style(Role::Muted)),
        Span::raw(shown),
    ]);
    crate::ui::draw_line(frame.buffer_mut(), rect, &line);
}

fn login_button(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    label: &str,
    slot: usize,
    action: Action,
    form: &LoginForm,
) -> u16 {
    let busy = form.busy.is_some();
    let w = (width(label) as u16).min(area.width);
    let rect = Rect::new(area.x, area.y, w, area.height);
    button(frame, &app.theme, rect, label, !busy && form.focus == slot);
    if !busy {
        app.hits.add(rect, HitId::Do(action));
    }
    area.x + w + 2
}

/// The label of "Try again" on the login screen of a start that could not open the
/// saved session.
const TRY_AGAIN: &str = " Try again ";

/// A button of the login screen: its label, its place in the focus order, what it does.
type LoginBtn = (&'static str, usize, Action);

const LOG_IN: LoginBtn = (" Log in ", LoginForm::PASSWORD_BUTTON, Action::LoginSubmit);
const WITH_BROWSER: LoginBtn = (
    " Log in with browser ",
    LoginForm::BROWSER_BUTTON,
    Action::LoginBrowser,
);
const WITH_CODE: LoginBtn = (
    " Log in with a QR code ",
    LoginForm::CODE_BUTTON,
    Action::LoginQr,
);

const LOG_OUT: LoginBtn = (" Log out ", LoginForm::LOGOUT_BUTTON, Action::LoginLogout);

/// The button that logs in to a session again.
fn login_again(kind: ReauthKind) -> LoginBtn {
    match kind {
        ReauthKind::Password => LOG_IN,
        ReauthKind::Browser => WITH_BROWSER,
    }
}

const LOGIN_WIDTH: u16 = 64;

/// The ways to log in that the form offers for a new device, after "Try again" where the
/// saved session may open now.
fn ways_in(app: &App, form: &LoginForm) -> Vec<LoginBtn> {
    let mut ways = Vec::with_capacity(4);
    if form.can_try_again() {
        ways.push((TRY_AGAIN, LoginForm::TRY_AGAIN_BUTTON, Action::LoginRetry));
    }
    if form.offers_login() {
        ways.push(LOG_IN);
    }
    if form.allows_browser() {
        ways.push(WITH_BROWSER);
    }
    if form.allows_code() && Action::LoginQr.available_on(app.platform) {
        ways.push(WITH_CODE);
    }
    ways
}

/// The line under a homeserver on plain http ([`LoginForm::plain_http`]), in `room`
/// columns.
fn plain_http_line(app: &App, form: &LoginForm, room: usize) -> Option<&'static str> {
    if !form.plain_http() {
        return None;
    }
    // The browser app's page lets no request to such a server out (its content security
    // policy); a page that came over plain http itself may have its own server there, and
    // only such a page can have a session to log in again there.
    let elsewhere = form.no_browser.is_none() && !form.is_reauth();
    let (long, short) = if app.platform.is_browser() && elsewhere {
        (
            "The browser app can only reach https:// servers.",
            "Needs an https:// server.",
        )
    } else {
        (
            "http:// lets others read your password and who you write to.",
            "Others can read your password.",
        )
    };
    Some(if width(long) <= room { long } else { short })
}

/// What the login form asks before it logs out: as it is said where there is room, else in
/// few words. `None`: it asks nothing, or there is no room in `area` for either with the
/// control that has the focus and "Log out", which answers.
pub(super) fn logout_question(app: &App, form: &LoginForm, area: Rect) -> Option<String> {
    let reauth = form.reauth.as_ref()?;
    if app.question() != Some(&About::LogoutAtLogin) {
        return None;
    }
    let window = centered(area, LOGIN_WIDTH, u16::MAX)?;
    let columns = usize::from(window.width.saturating_sub(4));
    let rows = usize::from(window.height.saturating_sub(2));
    let (label, primary, _) = login_again(reauth.kind);
    let beside = width(label) + 2 + width(LOG_OUT.0) <= columns;
    let one_row = form.focus == LoginForm::LOGOUT_BUTTON || form.focus == primary && beside;
    let controls = if one_row { 1 } else { 2 };
    let fits =
        |words: &String| crate::text::wrap_at_spaces(words, columns).len() + controls <= rows;
    [app.logout_offer(), app.logout_offer_in_short()]
        .into_iter()
        .find(fits)
}

pub(super) fn login(frame: &mut Frame, app: &mut App, area: Rect, form: &mut LoginForm) {
    if let Some(code) = &mut form.code {
        return super::qr_login::draw(frame, app, area, code);
    }
    let question = logout_question(app, form, area);
    let asks = question.is_some();
    let mut urgent_lines = match (question, &form.browser_url, &form.busy) {
        (Some(question), ..) => vec![(question, Role::Error)],
        (None, Some(url), _) => vec![(
            format!("Approve the login in your browser. If it did not open, visit:\n{url}"),
            Role::Muted,
        )],
        (None, None, Some(busy)) => vec![(sanitize(busy), Role::Muted)],
        (None, None, None) => match &form.error {
            Some(error) => vec![(sanitize(error), Role::Error)],
            None => Vec::new(),
        },
    };
    let mut note_lines = Vec::new();
    // After a start that could not open the saved session, what a login would do stays
    // said under whatever else is.
    if (urgent_lines.is_empty() || form.can_try_again())
        && let Some(note) = &form.note
    {
        note_lines.push((sanitize(note), Role::Muted));
    }
    // Why there is no login by the browser here goes with whatever else is said.
    if form.busy.is_none()
        && form.browser_url.is_none()
        && !asks
        && form.offers_login()
        && let Some(why) = form.no_browser
    {
        note_lines.push((why.to_owned(), Role::Muted));
    }
    if urgent_lines.is_empty() && note_lines.is_empty() {
        note_lines.push((
            "Use the browser login for matrix.org and other servers with single sign-on."
                .to_owned(),
            Role::Muted,
        ));
    }
    let box_w = LOGIN_WIDTH.min(area.width.saturating_sub(2));
    let inner_w = box_w.saturating_sub(4).max(1) as usize;
    let ways = ways_in(app, form);
    let labels: Vec<&str> = ways.iter().map(|(label, ..)| *label).collect();
    // Those that do not fit beside the others go on the lines under them (a narrow
    // window, or "Try again" first).
    let placed = super::pills::button_rows(&labels, inner_w);
    let reauth_buttons: Option<[LoginBtn; 2]> = form
        .reauth
        .as_ref()
        .map(|reauth| [login_again(reauth.kind), LOG_OUT]);
    let reauth_placed = reauth_buttons
        .as_ref()
        .map(|btns| super::pills::button_rows(&btns.map(|(label, ..)| label), inner_w));
    let reauth_btn_rows = reauth_placed
        .as_ref()
        .and_then(|p| p.last().map(|(row, _)| *row + 1))
        .unwrap_or(1);
    let msg_start_est: u16 = match &form.reauth {
        Some(reauth) if matches!(reauth.kind, ReauthKind::Browser) => 6 + reauth_btn_rows,
        _ if !form.offers_login() => 3,
        Some(_) => 8 + reauth_btn_rows,
        // The first line under the buttons, with a gap above it where there is room.
        None => 9.max(8 + placed.last().map_or(0, |(row, _)| *row)),
    };
    let wrap_lines = |lines: Vec<(String, Role)>| -> Vec<(String, Role)> {
        lines
            .into_iter()
            .flat_map(|(text, role)| {
                crate::text::wrap_at_spaces(&text, inner_w)
                    .into_iter()
                    .map(move |line| (line, role))
            })
            .collect()
    };
    let wrapped_urgent = wrap_lines(std::mem::take(&mut urgent_lines));
    let wrapped_notes = wrap_lines(note_lines);
    let msg_rows =
        u16::try_from(wrapped_urgent.len().saturating_add(wrapped_notes.len())).unwrap_or(u16::MAX);
    let show_paste = app.platform.is_browser()
        && form.busy.is_none()
        && form.offers_login()
        && !matches!(&form.reauth, Some(r) if r.kind == ReauthKind::Browser);
    let paste_rows = u16::from(show_paste);
    let desired_h = msg_start_est
        .saturating_add(msg_rows)
        .saturating_add(paste_rows)
        .saturating_add(2)
        .max(15);
    let Some(rect) = centered(area, LOGIN_WIDTH, desired_h) else {
        return;
    };
    if asks {
        app.question_is_shown();
    }
    let quit = Action::Quit.available_on(app.platform).then(|| {
        app.keymap
            .label_in(Context::Global, Action::Quit)
            .or_else(|| app.keymap.label_for(Action::Quit))
            .unwrap_or("Ctrl-Q")
    });
    let footer = match (form.busy.is_some(), quit) {
        // Opening the saved session again cannot be stopped, nor a login being saved.
        (true, Some(quit)) if form.cannot_stop() => format!("{quit} quit"),
        (true, None) if form.cannot_stop() => "Wait a moment".to_owned(),
        (true, Some(quit)) => format!("Esc cancel · {quit} quit"),
        (true, None) => "Esc cancel".to_owned(),
        (false, quit) => {
            // On "Log out", with what it loses shown, Enter is that.
            let enter = if form.focus == LoginForm::LOGOUT_BUTTON && asks {
                "Enter log out"
            } else {
                "Enter continue"
            };
            let mut footer = format!("Tab next · {enter}");
            if form.is_reauth() {
                footer.push_str(if asks {
                    " · Esc back"
                } else {
                    " · Esc log out"
                });
            }
            if let Some(quit) = quit {
                footer.push_str(&format!(" · {quit} quit"));
            }
            footer
        }
    };
    let title = if form.is_reauth() {
        "Re-authenticate session"
    } else if form.can_try_again() {
        "Your session did not open"
    } else {
        "Log in to Matrix"
    };
    let inner = popup(frame, app, area, rect, title, &footer);

    if inner.height
        < msg_start_est
            .saturating_add(msg_rows)
            .saturating_add(paste_rows)
    {
        let plain = plain_http_line(app, form, usize::from(inner.width));
        let notes = plain
            .map(|line| (line.to_owned(), Role::Error))
            .into_iter()
            .chain(wrapped_notes)
            .collect();
        login_short(frame, app, inner, form, (asks, wrapped_urgent), notes);
        return;
    }

    let msg_start = if let Some(reauth) = &form.reauth {
        fixed_field(
            frame,
            &app.theme,
            row(inner, 1),
            "Homeserver",
            &form.homeserver,
        );
        // In the gap between the two, as on the login screen.
        if let Some(line) = plain_http_line(app, form, usize::from(inner.width)) {
            frame.render_widget(
                Line::from(Span::styled(line, app.theme.style(Role::Error))),
                row(inner, 2),
            );
        }
        fixed_field(frame, &app.theme, row(inner, 3), "Account", &reauth.user_id);
        let base_y = match reauth.kind {
            ReauthKind::Password => {
                login_field(frame, app, row(inner, 5), form, 2);
                7
            }
            ReauthKind::Browser => 5,
        };
        if let Some((btns, reauth_placed)) = reauth_buttons.zip(reauth_placed) {
            for ((label, slot, action), (at, x)) in btns.into_iter().zip(reauth_placed) {
                let line = row(inner, base_y + at);
                let x = line.x.saturating_add(x);
                let slice = Rect::new(x, line.y, line.right().saturating_sub(x), line.height);
                login_button(frame, app, slice, label, slot, action, form);
            }
        }
        base_y + reauth_btn_rows + 1
    } else if !form.offers_login() {
        // A newer matrix-rat's profile: trying again is all there is.
        login_button(
            frame,
            app,
            row(inner, 1),
            TRY_AGAIN,
            LoginForm::TRY_AGAIN_BUTTON,
            Action::LoginRetry,
            form,
        );
        3
    } else {
        for n in 0..3 {
            login_field(frame, app, row(inner, 1 + n as u16 * 2), form, n);
        }
        // In the gap under the homeserver, so that nothing moves while it is typed.
        if let Some(line) = plain_http_line(app, form, usize::from(inner.width)) {
            frame.render_widget(
                Line::from(Span::styled(line, app.theme.style(Role::Error))),
                row(inner, 2),
            );
        }

        for ((label, slot, action), (at, x)) in ways.into_iter().zip(placed) {
            let line = row(inner, 7 + at);
            let x = line.x.saturating_add(x);
            let slice = Rect::new(x, line.y, line.right().saturating_sub(x), line.height);
            login_button(frame, app, slice, label, slot, action, form);
        }
        msg_start_est
    };

    let theme = &app.theme;

    let avail_msg = usize::from(inner.height.saturating_sub(msg_start + paste_rows));
    for (i, (line, role)) in wrapped_urgent
        .into_iter()
        .chain(wrapped_notes)
        .take(avail_msg)
        .enumerate()
    {
        frame.render_widget(
            Line::from(Span::styled(line, theme.style(role))),
            row(inner, msg_start + i as u16),
        );
    }
    if show_paste && inner.height > msg_start {
        draw_paste_text(frame, app, row(inner, inner.height - 1));
    }
}

/// The homeserver (0), the user name (1) or the password (2) of the login window.
fn login_field(frame: &mut Frame, app: &mut App, row: Rect, form: &mut LoginForm, slot: usize) {
    let (label, value) = match slot {
        0 => ("Homeserver", &mut form.homeserver),
        1 => ("Username", &mut form.username),
        _ => ("Password", &mut form.password),
    };
    let field = Field::new(label, value, InputTarget::Login(slot))
        .masked(slot == 2)
        .focused(form.focus == slot)
        .waiting(form.busy.is_some());
    form_field(frame, &mut app.hits, &app.theme, row, field);
}

/// A row of the login window, where each of its parts has one of its own.
enum LoginRow {
    /// The server or the account of a login that is asked for again: to read, and not to change.
    Fixed(&'static str, String),
    Field(usize),
    /// The buttons beside each other in it, and where each of them begins.
    Buttons(Vec<(u16, LoginBtn)>),
}

/// What the user can read, fill in and press in `form`, on `columns` columns.
fn login_rows(app: &App, form: &LoginForm, columns: usize) -> Vec<LoginRow> {
    let (fields, buttons) = match &form.reauth {
        Some(reauth) => {
            let password = match reauth.kind {
                ReauthKind::Password => 2..3,
                ReauthKind::Browser => 0..0,
            };
            (password, vec![login_again(reauth.kind), LOG_OUT])
        }
        None if form.offers_login() => (0..3, ways_in(app, form)),
        None => (0..0, ways_in(app, form)),
    };
    let mut rows: Vec<LoginRow> = Vec::new();
    if let Some(reauth) = &form.reauth {
        let server = form.homeserver.as_str().to_owned();
        rows.push(LoginRow::Fixed("Homeserver", server));
        rows.push(LoginRow::Fixed("Account", reauth.user_id.clone()));
    }
    rows.extend(fields.map(LoginRow::Field));
    let labels: Vec<&str> = buttons.iter().map(|(label, ..)| *label).collect();
    let mut last = None;
    for (button, (row, x)) in buttons
        .into_iter()
        .zip(super::pills::button_rows(&labels, columns))
    {
        if let Some(LoginRow::Buttons(beside)) = rows.last_mut()
            && last == Some(row)
        {
            beside.push((x, button));
        } else {
            rows.push(LoginRow::Buttons(vec![(x, button)]));
        }
        last = Some(row);
    }
    rows
}

/// What is said below the fields and buttons of a low login window.
struct Said<'a> {
    /// What went wrong.
    urgent: &'a [(String, Role)],
    notes: &'a [(String, Role)],
    /// Whether there is a button that pastes.
    paste: bool,
}

/// The rows of a low login window one below the other, and below them what is said: where the user has
/// scrolled, from the one they scrolled to, until the one with the focus is to be in sight again. Then,
/// and as soon as all have a row, [`login_short`] draws it. So they are as well where all have a row and
/// there are more buttons than that can show. Whether it is drawn so.
fn login_in_rows(
    frame: &mut Frame,
    app: &mut App,
    inner: Rect,
    form: &mut LoginForm,
    said: &Said,
) -> bool {
    let columns = usize::from(inner.width);
    let controls = login_rows(app, form, columns);
    let has_focus = |control: &LoginRow| match control {
        LoginRow::Fixed(..) => false,
        LoginRow::Field(slot) => *slot == form.focus,
        LoginRow::Buttons(beside) => beside.iter().any(|(_, (_, slot, _))| *slot == form.focus),
    };
    let focus = controls.iter().position(has_focus);
    let at = focus.unwrap_or(0);
    let rows = usize::from(inner.height).saturating_sub(said.urgent.len());
    let rows = rows.max(1);
    let scrolled = app.controls.drawn(&Listed {
        window: "login",
        focus,
        first: to_show(0, at..at + 1, rows, controls.len()),
        rows,
        total: controls.len(),
    });
    let many = form.reauth.is_none() && ways_in(app, form).len() > 2;
    let first = if controls.len() > rows {
        scrolled.filter(|_| app.controls.is_away())
    } else {
        many.then_some(0)
    };
    let Some(first) = first else {
        return false;
    };
    let mut y = 0;
    for control in controls.into_iter().skip(first).take(rows) {
        let at = row(inner, y);
        y += 1;
        match control {
            LoginRow::Fixed(label, value) => fixed_field(frame, &app.theme, at, label, &value),
            LoginRow::Field(slot) => login_field(frame, app, at, form, slot),
            LoginRow::Buttons(beside) => {
                for (x, (label, slot, action)) in beside {
                    let x = at.x.saturating_add(x);
                    let place = Rect::new(x, at.y, at.right().saturating_sub(x), at.height);
                    login_button(frame, app, place, label, slot, action, form);
                }
            }
        }
    }
    let free = |y: u16| usize::from(inner.height.saturating_sub(y));
    let mut lines = fit_lines(said.urgent.to_vec(), free(y), columns);
    let paste = said.paste && lines.len() < free(y);
    let notes = free(y) - lines.len() - usize::from(paste);
    lines.extend(said.notes.iter().take(notes).cloned());
    for (line, role) in lines {
        let line = Line::from(Span::styled(line, app.theme.style(role)));
        frame.render_widget(line, row(inner, y));
        y += 1;
    }
    if paste {
        draw_paste_text(frame, app, row(inner, inner.height - 1));
    }
    true
}

/// Priority-based short-screen layout for [`login`]: keeps the focused field (never
/// hidden), then errors/status, then the primary button, then the other fields, then the
/// secondary button and notes. Where it `asks` whether to log out, all of that and "Log out"
/// come right after the focus: there is room for them ([`logout_question`]).
fn login_short(
    frame: &mut Frame,
    app: &mut App,
    inner: Rect,
    form: &mut LoginForm,
    (asks, wrapped_urgent): (bool, Vec<(String, Role)>),
    wrapped_notes: Vec<(String, Role)>,
) {
    #[derive(Clone, Copy)]
    enum FieldSlot {
        HomeserverEdit,
        UsernameEdit,
        PasswordEdit,
        HomeserverFixed,
        AccountFixed,
    }
    impl FieldSlot {
        fn focus_slot(self) -> Option<usize> {
            match self {
                Self::HomeserverEdit => Some(0),
                Self::UsernameEdit => Some(1),
                Self::PasswordEdit => Some(2),
                Self::HomeserverFixed | Self::AccountFixed => None,
            }
        }
    }

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let busy = form.busy.is_some();
    let show_paste = app.platform.is_browser()
        && !busy
        && form.offers_login()
        && !matches!(&form.reauth, Some(r) if r.kind == ReauthKind::Browser);
    let said = Said {
        urgent: &wrapped_urgent,
        notes: &wrapped_notes,
        paste: show_paste,
    };
    if !busy && !asks && login_in_rows(frame, app, inner, form, &said) {
        return;
    }
    let try_again: LoginBtn = (TRY_AGAIN, LoginForm::TRY_AGAIN_BUTTON, Action::LoginRetry);
    let (fields, primary, secondary): (Vec<FieldSlot>, LoginBtn, Option<LoginBtn>) =
        if !form.offers_login() {
            (Vec::new(), try_again, None)
        } else if form.can_try_again() {
            // Trying again first; a login after it: by password, or the way that has the
            // focus (there is room for one of them only).
            let login = match form.focus {
                LoginForm::BROWSER_BUTTON => WITH_BROWSER,
                LoginForm::CODE_BUTTON => WITH_CODE,
                _ => LOG_IN,
            };
            (
                vec![
                    FieldSlot::HomeserverEdit,
                    FieldSlot::UsernameEdit,
                    FieldSlot::PasswordEdit,
                ],
                try_again,
                Some(login),
            )
        } else if let Some(reauth) = &form.reauth {
            match reauth.kind {
                ReauthKind::Password => (
                    vec![
                        FieldSlot::HomeserverFixed,
                        FieldSlot::AccountFixed,
                        FieldSlot::PasswordEdit,
                    ],
                    LOG_IN,
                    Some(LOG_OUT),
                ),
                ReauthKind::Browser => (
                    vec![FieldSlot::HomeserverFixed, FieldSlot::AccountFixed],
                    WITH_BROWSER,
                    Some(LOG_OUT),
                ),
            }
        } else {
            (
                vec![
                    FieldSlot::HomeserverEdit,
                    FieldSlot::UsernameEdit,
                    FieldSlot::PasswordEdit,
                ],
                LOG_IN,
                // The second one is the browser, or the code while that has the focus.
                ways_in(app, form)
                    .into_iter()
                    .filter(|(_, slot, _)| *slot != LoginForm::PASSWORD_BUTTON)
                    .find(|(_, slot, _)| {
                        form.focus != LoginForm::CODE_BUTTON || *slot == LoginForm::CODE_BUTTON
                    }),
            )
        };

    let buttons_same_row = secondary
        .is_some_and(|(sec, _, _)| width(primary.0) + 2 + width(sec) <= usize::from(inner.width));

    let mut rem = usize::from(inner.height);
    let mut show_field = vec![false; fields.len()];
    let mut show_primary = false;
    let mut show_secondary = false;
    let mut show_urgent = 0usize;

    // 1. Focused control (the focused field is never hidden).
    let focused_field_idx = if busy {
        None
    } else {
        fields
            .iter()
            .position(|f| f.focus_slot() == Some(form.focus))
    };
    if let Some(idx) = focused_field_idx {
        show_field[idx] = true;
        rem -= 1;
    } else if !busy && form.focus == primary.1 {
        show_primary = true;
        rem -= 1;
    } else if !busy && secondary.is_some_and(|(_, slot, _)| form.focus == slot) {
        show_secondary = true;
        rem -= 1;
    } else if !busy && let Some(idx) = fields.iter().position(|f| f.focus_slot().is_some()) {
        show_field[idx] = true;
        rem -= 1;
    }

    // 2. The question with its answer, or the first line of any error / active status ahead of
    //    the primary button.
    if asks {
        if !show_secondary && !(show_primary && buttons_same_row) {
            rem = rem.saturating_sub(1);
        }
        show_secondary = true;
        show_urgent = wrapped_urgent.len().min(rem);
        rem -= show_urgent;
    } else if !wrapped_urgent.is_empty() && rem > 0 {
        show_urgent = 1;
        rem -= 1;
    }

    // 3. Primary button (skipped while busy: buttons are inert and status/URL lines take
    //    priority on short terminals).
    if !busy && !show_primary {
        if show_secondary && buttons_same_row {
            show_primary = true;
        } else if rem > 0 {
            show_primary = true;
            rem -= 1;
        }
    }

    // 3b. In reauth, keep the secondary button ("Log out") visible ahead of extra urgent
    //     lines and read-only fixed fields so the user is never stranded without a way
    //     out on narrow, low screens where the two buttons wrap onto separate rows.
    if !busy && form.is_reauth() && secondary.is_some() && !show_secondary {
        if show_primary && buttons_same_row {
            show_secondary = true;
        } else if rem > 0 {
            show_secondary = true;
            rem -= 1;
        }
    }

    // 4. Remaining lines of error / active status.
    let extra_urgent = wrapped_urgent.len().saturating_sub(show_urgent).min(rem);
    show_urgent += extra_urgent;
    rem -= extra_urgent;

    // 5. Other editable fields first (ordered by proximity to the focused field so e.g.
    //    Username stays above Password when only one extra field fits, while rendering
    //    in natural order). Read-only fixed fields wait until after the secondary button.
    let anchor = focused_field_idx.unwrap_or(fields.len().saturating_sub(1));
    let mut other_editable: Vec<usize> = (0..fields.len())
        .filter(|&i| !show_field[i] && fields[i].focus_slot().is_some())
        .collect();
    other_editable.sort_by_key(|&i| (i.abs_diff(anchor), i));
    for idx in other_editable {
        if rem == 0 {
            break;
        }
        show_field[idx] = true;
        rem -= 1;
    }

    // 6. Secondary button (free if it fits beside primary on the same row; skipped while busy).
    if !busy && secondary.is_some() && !show_secondary {
        if show_primary && buttons_same_row {
            show_secondary = true;
        } else if rem > 0 {
            show_secondary = true;
            rem -= 1;
        }
    }

    // 6b. Read-only fixed fields (Homeserver / Account) if room remains.
    for (idx, slot) in fields.iter().enumerate() {
        if !show_field[idx] && slot.focus_slot().is_none() {
            if rem == 0 {
                break;
            }
            show_field[idx] = true;
            rem -= 1;
        }
    }

    // 7. Browser-only "Paste text" row if room remains after fields, errors, and buttons.
    let show_paste_row = show_paste && rem > 0;
    if show_paste_row {
        rem -= 1;
    }

    // 8. Muted notes if room remains.
    let show_notes = wrapped_notes.len().min(rem);
    rem -= show_notes;

    // 9. Optional blank breathing rows from any remaining slack.
    let has_fields = show_field.iter().any(|&b| b);
    let has_buttons = show_primary || show_secondary;
    let has_msg = show_urgent + show_notes > 0;
    let gap_fb = usize::from(has_fields && has_buttons && rem > 0);
    rem -= gap_fb;
    let gap_bm = usize::from((has_fields || has_buttons) && has_msg && rem > 0);
    let shown_urgent = fit_lines(wrapped_urgent, show_urgent, usize::from(inner.width));

    let mut y = 0u16;
    for (idx, slot) in fields.into_iter().enumerate() {
        if !show_field[idx] {
            continue;
        }
        let rect = row(inner, y);
        y += 1;
        match slot {
            FieldSlot::HomeserverEdit => {
                login_field(frame, app, rect, form, 0);
            }
            FieldSlot::UsernameEdit => {
                login_field(frame, app, rect, form, 1);
            }
            FieldSlot::PasswordEdit => {
                login_field(frame, app, rect, form, 2);
            }
            FieldSlot::HomeserverFixed => {
                fixed_field(frame, &app.theme, rect, "Homeserver", &form.homeserver);
            }
            FieldSlot::AccountFixed => {
                if let Some(reauth) = &form.reauth {
                    fixed_field(frame, &app.theme, rect, "Account", &reauth.user_id);
                }
            }
        }
    }

    y += gap_fb as u16;
    if show_primary && show_secondary && buttons_same_row {
        let buttons = row(inner, y);
        y += 1;
        let x = login_button(frame, app, buttons, primary.0, primary.1, primary.2, form);
        if let Some((sec_label, sec_slot, sec_action)) = secondary {
            let slice = Rect::new(
                x,
                buttons.y,
                buttons.right().saturating_sub(x),
                buttons.height,
            );
            login_button(frame, app, slice, sec_label, sec_slot, sec_action, form);
        }
    } else {
        if show_primary {
            let buttons = row(inner, y);
            y += 1;
            login_button(frame, app, buttons, primary.0, primary.1, primary.2, form);
        }
        if show_secondary && let Some((sec_label, sec_slot, sec_action)) = secondary {
            let buttons = row(inner, y);
            y += 1;
            login_button(frame, app, buttons, sec_label, sec_slot, sec_action, form);
        }
    }

    y += gap_bm as u16;
    let theme = &app.theme;
    let msg_limit = if show_paste_row {
        inner.height.saturating_sub(1)
    } else {
        inner.height
    };
    for (line, role) in shown_urgent
        .into_iter()
        .chain(wrapped_notes.into_iter().take(show_notes))
    {
        if y >= msg_limit {
            break;
        }
        frame.render_widget(
            Line::from(Span::styled(line, theme.style(role))),
            row(inner, y),
        );
        y += 1;
    }
    if show_paste_row {
        draw_paste_text(frame, app, row(inner, inner.height - 1));
    }
}

#[cfg(test)]
mod tests;
