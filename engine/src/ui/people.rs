//! Drawing the User Info and Own Profile popups.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::field::{FIELD_LABEL, Field};
use super::form::{Form, News, Part, draw_form};
use super::hit::{HitId, InputTarget};
use super::image::{Avatar, avatar_tile, draw_avatar};
use super::modal::{button, centered, draw_last_row, popup, popup_told};
use super::moderation::{
    BAN_PROMPT_ROWS, RoleQuestion, RoleRows, at_stake, draw_ban_prompt, draw_role_chooser,
    title_naming, title_room,
};
use super::row_words::{
    MORE, MOST_HINT_ROWS, Words, ask, draw_words, more_after, wrap_hint_with_more,
};
use super::text_popup::room_for_text;
use crate::app::App;
use crate::app::question::About;
use crate::manage::member_role_display;
use crate::matrix::UserVerifyStatus;
use crate::people::{OwnProfilePopup, UserInfoCtx, UserInfoPopup, UserInfoRow};
use crate::scroll::{Drawn, was_in_sight, with_the_rest};
use crate::text::{sanitize_line, truncate, width};
use crate::theme::{Role, Theme};

const FACT_LABEL: usize = 12;

enum Entry {
    Header {
        name: String,
        avatar: Option<String>,
    },
    UserId {
        id: String,
    },
    Text(Line<'static>),
    Row(usize, UserInfoRow),
}

pub fn draw_user_info(frame: &mut Frame, app: &mut App, area: Rect, info: &mut UserInfoPopup) {
    let Some(rect) = centered(area, 68, area.height.saturating_sub(2).clamp(5, 36)) else {
        return;
    };
    let ctx = app.user_info_ctx(&info.user_id);
    let rows = info.rows(&ctx);
    info.selected = info.selected.min(rows.len().saturating_sub(1));
    let current = rows.get(info.selected).copied();
    let question = match app.question() {
        Some(About::Row(question)) => info.confirm_prompt(question, app.key_bar),
        _ => None,
    };
    let footer = if info.on_top.is_open() || question.is_some() {
        "Enter apply · Esc cancel"
    } else {
        "↑↓ select · Enter · c copy ID · Esc close"
    };
    // What became of it has the last row. In the lowest window it stands in the title, so that no
    // row moves below a finger. Only a title that names somebody stays, for they are at stake, and
    // while something is asked nothing older is told.
    let told = user_status_text(app, info, None, current, &ctx);
    let told = Some(told).filter(|(_, role)| info.busy.is_some() || *role != Role::Muted);
    let told = told.filter(|_| app.question().is_none());
    let news = told
        .clone()
        .filter(|(_, role)| *role != Role::Muted)
        .map(|(text, _)| text);
    let has_room = rect.height >= 6;
    let stake = at_stake(app, info.on_top.reason());
    let status = has_room || (told.is_some() && stake.is_some());
    let inner = match (stake, told) {
        (Some(user_id), _) => {
            let (name, room) = (info.display_name(), title_room(rect));
            let title = title_naming("User info", &name, &user_id, room);
            popup(frame, app, area, rect, &title, footer)
        }
        (None, Some((text, role))) if !has_room => {
            popup_told(frame, app, area, rect, (&text, role), footer)
        }
        (None, _) => popup(frame, app, area, rect, "User info", footer),
    };
    let theme = app.theme.clone();
    if inner.width < 10 || inner.height == 0 {
        return;
    }
    let room = inner.width as usize;

    let display_name = sanitize_line(&info.display_name());
    let user_id = sanitize_line(&info.user_id);
    let avatar = info.avatar_url().map(str::to_owned);

    let mut entries: Vec<Entry> = Vec::new();
    entries.push(Entry::Header {
        name: if display_name.is_empty() {
            user_id.clone()
        } else {
            display_name
        },
        avatar,
    });
    entries.push(Entry::UserId { id: user_id });
    entries.push(Entry::Text(Line::default()));

    let (verify_text, verify_role) = match info.verify_status() {
        UserVerifyStatus::Verified => ("verified", Role::StatusOk),
        UserVerifyStatus::Unverified => ("unverified", Role::Muted),
        UserVerifyStatus::Changed => ("identity changed — accept it or verify", Role::Error),
        UserVerifyStatus::Violation => ("verified identity changed — verify again", Role::Error),
        UserVerifyStatus::Lapsed => (
            "your verification no longer counts — verify again",
            Role::Muted,
        ),
        UserVerifyStatus::NoKeys => ("no encryption keys", Role::Muted),
        UserVerifyStatus::Unknown if info.loading => ("checking…", Role::Muted),
        UserVerifyStatus::Unknown => ("unknown", Role::Muted),
    };
    // Not cut on a narrow screen: what it says may be the reason to look.
    let lines = crate::text::wrap_at_spaces(verify_text, room.saturating_sub(FACT_LABEL).max(1));
    for (n, line) in lines.into_iter().enumerate() {
        let label = if n == 0 { "Security" } else { "" };
        entries.push(fact(&theme, label, line, verify_role, room));
    }

    if ctx.ignored {
        entries.push(fact(
            &theme,
            "Ignored",
            "yes · messages and invitations hidden".to_owned(),
            Role::Error,
            room,
        ));
    }

    if let Some(member) = info.effective_member() {
        let mut parts: Vec<String> = Vec::new();
        let role = member_role_display(member.role, member.power_level);
        if !role.is_empty() {
            parts.push(role.into_owned());
        }
        if member.invited {
            parts.push("invited".to_owned());
        }
        if member.banned {
            parts.push("banned".to_owned());
        }
        if parts.is_empty() {
            parts.push("member".to_owned());
        }
        let role_color = if member.banned {
            Role::Error
        } else if member.role > crate::matrix::MemberRole::User {
            Role::StatusKey
        } else {
            Role::Text
        };
        entries.push(fact(&theme, "In room", parts.join(" · "), role_color, room));
        // Why nothing is offered that could be done to them there.
        if info.permissions_pending() {
            let width = room.saturating_sub(FACT_LABEL).max(1);
            let text = app.or_unreached(crate::manage::PERMISSIONS_NOT_YET);
            let lines = crate::text::wrap_at_spaces(&text, width);
            for (n, line) in lines.into_iter().enumerate() {
                let label = if n == 0 { "Permissions" } else { "" };
                entries.push(fact(&theme, label, line, Role::Muted, room));
            }
        }
    }

    if info.loading && info.profile.is_none() {
        entries.push(Entry::Text(Line::from(Span::styled(
            "Loading profile…",
            theme.style(Role::Muted),
        ))));
    }

    entries.push(Entry::Text(Line::default()));
    entries.push(Entry::Text(Line::from(Span::styled(
        "Actions",
        theme.style(Role::SidebarSection),
    ))));

    let mut rooms_heading_done = false;
    let shared_heading = |count: usize, incomplete: bool| {
        if incomplete {
            format!("Shared rooms ({count}, maybe more)")
        } else {
            format!("Shared rooms ({count})")
        }
    };
    for (index, item) in rows.iter().enumerate() {
        if matches!(item, UserInfoRow::SharedRoom(_)) && !rooms_heading_done {
            rooms_heading_done = true;
            entries.push(Entry::Text(Line::default()));
            entries.push(Entry::Text(Line::from(Span::styled(
                shared_heading(info.shared_rooms().len(), info.shared_rooms_incomplete()),
                theme.style(Role::SidebarSection),
            ))));
        }
        entries.push(Entry::Row(index, *item));
    }
    if !rooms_heading_done && info.shared_rooms_incomplete() {
        entries.push(Entry::Text(Line::default()));
        entries.push(Entry::Text(Line::from(Span::styled(
            shared_heading(0, true),
            theme.style(Role::SidebarSection),
        ))));
    }

    // A prompt has what the keys act on: in a low window the list gives way to it, down to
    // one row.
    let height = inner.height as usize;
    let most = height.saturating_sub(usize::from(status) + 1);
    let role_question = RoleQuestion::open(app, room);
    let rows = |it| RoleRows::new(it, room, most, role_question.as_ref());
    let role_rows = info.on_top.roles().map(rows).unwrap_or_default();
    let prompt_rows: usize = if info.on_top.roles().is_some() {
        role_rows.all()
    } else if info.on_top.reason().is_some() {
        BAN_PROMPT_ROWS.min(most)
    } else {
        0
    };
    // What became of it has the rows it needs, also beside the sign that the list goes on, and the
    // list gives way to it. A hint keeps to one row.
    let status_rows = match &news {
        Some(news) if status => {
            let most = height
                .saturating_sub(prompt_rows + 2)
                .clamp(1, MOST_HINT_ROWS);
            let rows = |sign| wrap_hint_with_more(news, room, sign, most).len();
            let alone = rows("");
            let goes_on = entries.len() + prompt_rows + alone > height;
            if goes_on { rows(MORE) } else { alone }
        }
        _ => usize::from(status),
    };
    let page = height.saturating_sub(status_rows + prompt_rows).max(1);

    let selected_line = entries
        .iter()
        .position(|e| matches!(e, Entry::Row(index, _) if *index == info.selected));
    // The row that asks stays where it was. Where the question cannot be read, the second
    // press must not count.
    let asked = question.as_ref().and_then(|prompt| {
        let line = selected_line.unwrap_or(info.scroll);
        let stay = Drawn::stay(info.drawn, inner, Some(line));
        let list = (line, info.scroll, entries.len());
        ask(&sanitize_line(prompt), room, inner.height, stay, list)
    });
    let asks = asked.is_some();
    if asks {
        app.question_is_shown();
    }
    let question = question.filter(|_| asks);
    let (status_text, status_role) =
        user_status_text(app, info, question.as_deref(), current, &ctx);

    let turned = info.drawn.is_some_and(|drawn| drawn.inner != inner);
    // Another height brings the row back only where it was in sight.
    let seen = info
        .line
        .is_none_or(|line| was_in_sight(line, info.scroll, info.page, entries.len()));
    info.line = selected_line;
    let reveal = std::mem::take(&mut info.reveal) || ((info.page != page || turned) && seen);
    info.page = page;
    let blank = asked.as_ref().map_or(0, |(stay, _)| stay.blank);
    let words = if let Some((stay, words)) = asked {
        info.scroll = stay.first;
        words
    } else {
        if reveal && let Some(line) = selected_line {
            // (A question needs the room itself.)
            let mut below = entries[line + 1..].iter();
            let more_rows =
                app.question().is_some() || below.any(|entry| matches!(entry, Entry::Row(..)));
            let shown_to = with_the_rest(line, more_rows, entries.len());
            if info.selected == 0 && line < page {
                info.scroll = 0;
            } else if line < info.scroll + 1 {
                info.scroll = line.saturating_sub(usize::from(page > 1));
            } else if shown_to >= info.scroll + page {
                info.scroll = (shown_to + 1 - page).min(line);
            }
        }
        info.scroll = info.scroll.min(entries.len().saturating_sub(page));
        let more = if status {
            more_after(info.scroll + page, entries.len())
        } else {
            ""
        };
        let lines = wrap_hint_with_more(&status_text, room, more, status_rows);
        Words {
            top: inner.height - lines.len() as u16,
            lines,
            listed: page.min(height.saturating_sub(status_rows + prompt_rows)),
            more,
        }
    };
    let mut drawn = Drawn {
        inner,
        first: info.scroll,
        blank,
        rows: words.listed,
        asked: None,
    };
    if asks {
        drawn.asked = selected_line.and_then(|line| drawn.row_of(line));
    }
    info.drawn = Some(drawn);

    let busy = info.busy.is_some();
    let mut cursor = None;
    let listed = words.listed.saturating_sub(usize::from(blank));
    for (entry, y) in entries.iter().skip(info.scroll).take(listed).zip(blank..) {
        if words.rows().contains(&y) {
            continue;
        }
        let r = Rect::new(inner.x, inner.y + y, inner.width, 1);
        match entry {
            Entry::Header { name, avatar } => {
                let mut spans = Vec::new();
                let name_avail = if r.width > 4 {
                    spans.push(avatar_tile(&theme, &info.user_id, name));
                    spans.push(Span::raw(" "));
                    room.saturating_sub(3)
                } else {
                    room
                };
                spans.push(Span::styled(
                    truncate(name, name_avail),
                    theme.style(Role::TitleFocused).add_modifier(Modifier::BOLD),
                ));
                crate::ui::draw_line(frame.buffer_mut(), r, &Line::from(spans));
                if r.width > 4
                    && let Some(url) = avatar
                {
                    let cells = Rect::new(r.x, r.y, 2, 1);
                    let avatar = Avatar::user(cells);
                    draw_avatar(frame, &mut app.images, &theme, url, avatar, false);
                }
            }
            Entry::UserId { id } => {
                let copy_label = " [copy] ";
                let copy_w = width(copy_label) as u16;
                if r.width > copy_w + 4 {
                    let id_max = (r.width - copy_w - 1) as usize;
                    let id_shown = truncate(id, id_max);
                    let id_w = width(&id_shown) as u16;
                    frame.render_widget(
                        Line::from(Span::styled(id_shown, theme.style(Role::Muted))),
                        r,
                    );
                    let copy_rect = Rect::new(r.x + id_w + 1, r.y, copy_w, 1);
                    frame.render_widget(
                        Line::from(Span::styled(copy_label, theme.style(Role::Pill))),
                        copy_rect,
                    );
                    app.hits.add(copy_rect, HitId::UserInfoCopy);
                } else {
                    frame.render_widget(
                        Line::from(Span::styled(truncate(id, room), theme.style(Role::Muted))),
                        r,
                    );
                }
            }
            Entry::Text(line) => crate::ui::draw_line(frame.buffer_mut(), r, line),
            Entry::Row(index, item) => {
                let selected = *index == info.selected;
                let marker = Span::styled(
                    if selected { "› " } else { "  " },
                    theme.style(Role::TitleFocused),
                );
                let mut spans = vec![marker];
                let avail = room.saturating_sub(2);
                match item {
                    UserInfoRow::Action(action) => {
                        let disabled = info.action_disabled_reason(*action, &ctx).is_some();
                        let style = if disabled {
                            theme.style(Role::Muted)
                        } else if action.is_destructive() {
                            theme.style(Role::Error)
                        } else if selected {
                            theme.style(Role::TitleFocused)
                        } else {
                            theme.style(Role::Text)
                        };
                        spans.push(Span::styled(
                            truncate(action.label(ctx.ignored), avail),
                            style,
                        ));
                    }
                    UserInfoRow::SharedRoom(room_idx) => {
                        if let Some(shared) = info.shared_rooms().get(*room_idx) {
                            let tag = match (shared.direct, shared.invited) {
                                (true, true) => " · direct · invited",
                                (true, false) => " · direct",
                                (false, true) => " · invited",
                                (false, false) => "",
                            };
                            let tag_w = width(tag);
                            let name_max = if avail > tag_w + 8 {
                                avail - tag_w
                            } else {
                                avail
                            };
                            let name_style = if selected {
                                theme.style(Role::TitleFocused)
                            } else {
                                theme.style(Role::Text)
                            };
                            spans.push(Span::styled(
                                truncate(&sanitize_line(&shared.name), name_max),
                                name_style,
                            ));
                            if avail > tag_w + 8 && !tag.is_empty() {
                                spans.push(Span::styled(tag, theme.style(Role::Muted)));
                            }
                        }
                    }
                }
                crate::ui::draw_line(frame.buffer_mut(), r, &Line::from(spans));
                if !busy {
                    app.hits.add(r, HitId::UserInfoRow(*index));
                }
            }
        }
    }

    let prompt_area = Rect {
        height: inner.height - status_rows as u16,
        ..inner
    };
    if let Some(prompt) = info.on_top.reason_mut() {
        let at = draw_ban_prompt(
            frame,
            app,
            &theme,
            prompt_area,
            prompt_rows,
            prompt,
            InputTarget::BanReason,
            HitId::UserInfoBanSubmit,
        );
        cursor = at.or(cursor);
    } else if let Some(chooser) = info.on_top.roles_mut() {
        draw_role_chooser(
            frame,
            app,
            &theme,
            prompt_area,
            role_rows,
            chooser,
            HitId::UserInfoRoleOption,
        );
    }

    if status && !asks && words.more.is_empty() {
        draw_last_row(frame, app, inner, (&status_text, status_role));
    } else {
        draw_words(frame, &theme, inner, &words, status_role);
    }

    if let Some(at) = cursor {
        frame.set_cursor_position(at);
    }
}

fn user_status_text(
    app: &App,
    info: &UserInfoPopup,
    question: Option<&str>,
    current: Option<UserInfoRow>,
    ctx: &UserInfoCtx,
) -> (String, Role) {
    if let Some(question) = question {
        return (sanitize_line(question), Role::Error);
    }
    if let Some(busy) = info.busy {
        return (busy.to_owned(), Role::Muted);
    }
    if let Some(error) = &info.error {
        return (app.or_unreached(sanitize_line(error)), Role::Error);
    }
    if let Some(notice) = &info.notice {
        return (sanitize_line(notice), Role::StatusOk);
    }
    if info.on_top.reason().is_some() {
        return ("Enter to ban, Esc to cancel".to_owned(), Role::Muted);
    }
    if info.on_top.roles().is_some() {
        return (
            "↑↓ choose · Enter apply · Esc cancel".to_owned(),
            Role::Muted,
        );
    }
    match current {
        Some(UserInfoRow::Action(action)) => {
            if let Some(reason) = info.action_disabled_reason(action, ctx) {
                (reason.to_owned(), Role::Muted)
            } else {
                ("Enter to run · c to copy user ID.".to_owned(), Role::Muted)
            }
        }
        Some(UserInfoRow::SharedRoom(_)) => {
            ("Enter to open this shared room.".to_owned(), Role::Muted)
        }
        None => ("c to copy user ID.".to_owned(), Role::Muted),
    }
}

fn fact(theme: &Theme, label: &str, value: String, role: Role, room: usize) -> Entry {
    Entry::Text(Line::from(vec![
        Span::styled(format!("{label:<FACT_LABEL$}"), theme.style(Role::Muted)),
        Span::styled(
            truncate(&value, room.saturating_sub(FACT_LABEL)),
            theme.style(role),
        ),
    ]))
}

/// The own profile: who one is, the name and the picture with their buttons below them, a hint, and
/// what became of it. Laid out by [`super::form`], but for the buttons: they stand in the column of
/// what is typed, so they are drawn here, in the rows left free for them.
pub fn draw_own_profile(frame: &mut Frame, app: &mut App, area: Rect, form: &mut OwnProfilePopup) {
    const WIDTH: u16 = 66;
    // The rows of the window where the screen has them: it stands off the edges then, and some rows
    // are blank. What became of it is in the last one, so nothing moves when that comes.
    let rows = usize::from(area.height.saturating_sub(4).min(12));
    let (apart, hinted) = (rows >= 8, rows >= 10);
    let room = usize::from(room_for_text(area, WIDTH));
    let theme = app.theme.clone();
    let browser = app.platform.is_browser();
    let busy = form.busy.is_some();
    let focus = form.focus;

    let head = own_head(&theme, form, room);
    let status = own_status(form, browser);
    // (Also while it is being saved: the row of the button that was pressed stays where it is.)
    let own = |slots: &[usize]| Part::Own {
        focused: slots.contains(&focus),
    };
    let name = InputTarget::OwnProfileName;
    let path = InputTarget::OwnProfileAvatar;
    let mut parts = vec![Part::Line(head)];
    parts.extend(apart.then_some(Part::Gap));
    let name = Field::new("Display name", &mut form.display_name, name)
        .focused(focus == OwnProfilePopup::NAME_INPUT)
        .waiting(busy);
    parts.extend([Part::Field(name), own(&[OwnProfilePopup::SAVE_NAME])]);
    let save = parts.len() - 1;
    parts.extend(apart.then_some(Part::Gap));
    // In the browser the file picker's field, which a tap or Enter opens and nothing is typed into.
    let file = Field::new("Avatar file", &mut form.avatar_path, path)
        .focused(focus == OwnProfilePopup::AVATAR_PATH)
        .waiting(busy)
        .picker(browser);
    parts.extend([
        Part::Field(file),
        own(&[OwnProfilePopup::SET_AVATAR, OwnProfilePopup::REMOVE_AVATAR]),
    ]);
    let set = parts.len() - 1;
    if hinted {
        let hint = if browser {
            "Tap Avatar file to choose a picture, or drop one here."
        } else {
            "Tab completes image paths, or drop a picture here."
        };
        let hint = Span::styled(truncate(hint, room), theme.style(Role::Muted));
        parts.extend([Part::Gap, Part::Line(Line::from(hint))]);
    }
    let blank = rows.saturating_sub(parts.len() + status.lines(room));
    parts.extend((0..blank).map(|_| Part::Gap));
    parts.push(Part::News(status));

    let window = Form {
        width: WIDTH,
        title: "Your profile",
        footer: "Tab next · Enter · Esc close",
        parts,
    };
    let places = draw_form(frame, app, area, window);
    let place = |part: usize| places.get(part).copied().unwrap_or_default();
    let head = place(0);
    if head.width > 4
        && head.height > 0
        && let Some(url) = &form.current_avatar
    {
        let avatar = Avatar::user(Rect::new(head.x, head.y, 2, 1));
        draw_avatar(frame, &mut app.images, &theme, url, avatar, false);
    }
    let buttons = [(" [Save name] ", OwnProfilePopup::SAVE_NAME)];
    draw_own_buttons(frame, app, place(save), &buttons, form);
    let set = place(set);
    let has_two = form.current_avatar.is_some();
    let (first, second) = [
        (" [Set avatar] ", " [Remove avatar] "),
        (" [Set avatar] ", " [Remove] "),
        ("[Set avatar]", "[Remove]"),
    ]
    .into_iter()
    .find(|(first, second)| !has_two || width(first) + 1 + width(second) <= set.width.into())
    .unwrap_or(("[Set]", "[Remove]"));
    let buttons = [
        (first, OwnProfilePopup::SET_AVATAR),
        (second, OwnProfilePopup::REMOVE_AVATAR),
    ];
    draw_own_buttons(frame, app, set, &buttons[..1 + usize::from(has_two)], form);
}

/// Who one is: the picture's tile, the name, and the user ID where it has room beside that.
fn own_head(theme: &Theme, form: &OwnProfilePopup, room: usize) -> Line<'static> {
    let name = sanitize_line(&form.effective_name());
    let id = form.user_id.as_deref();
    let bold = theme.style(Role::TitleFocused).add_modifier(Modifier::BOLD);
    let mut spans = Vec::new();
    let mut avail = room;
    if room > 4 {
        spans.push(avatar_tile(theme, id.unwrap_or(&name), &name));
        spans.push(Span::raw(" "));
        avail -= 3;
    }
    match id.map(sanitize_line) {
        Some(id) if avail > width(&id) + 8 => {
            let name = truncate(&name, avail - width(&id) - 2);
            spans.push(Span::styled(name, bold));
            spans.push(Span::raw("  "));
            spans.push(Span::styled(id, theme.style(Role::Muted)));
        }
        _ => spans.push(Span::styled(truncate(&name, avail), bold)),
    }
    Line::from(spans)
}

/// What became of it, or what can be done where the keys are.
fn own_status(form: &OwnProfilePopup, browser: bool) -> News {
    let (text, role) = if let Some(busy) = form.busy {
        (busy, Role::Muted)
    } else if let Some(error) = &form.error {
        (error.as_str(), Role::Error)
    } else if let Some(notice) = &form.notice {
        (notice.as_str(), Role::StatusOk)
    } else if form.user_id.is_none() {
        ("Sign in to save profile changes.", Role::Muted)
    } else {
        let hint = match form.focus {
            OwnProfilePopup::NAME_INPUT | OwnProfilePopup::SAVE_NAME => {
                "Clear display name to reset to your localpart."
            }
            OwnProfilePopup::REMOVE_AVATAR => "Enter removes your current profile picture.",
            _ if browser => "Choose a PNG, JPEG, GIF, WebP or BMP picture.",
            _ => "Enter PNG, JPEG, GIF, WebP or BMP file path.",
        };
        (hint, Role::Muted)
    };
    News {
        text: sanitize_line(text),
        role,
        kept: 1,
    }
}

/// Buttons in the row `at`, below what is typed, or from the left where they have no room there.
fn draw_own_buttons(
    frame: &mut Frame,
    app: &mut App,
    at: Rect,
    buttons: &[(&str, usize)],
    form: &OwnProfilePopup,
) {
    if at.is_empty() {
        return;
    }
    let busy = form.busy.is_some();
    let wide: usize = buttons.iter().map(|(label, _)| width(label) + 1).sum();
    let indent = match FIELD_LABEL + wide - 1 <= at.width.into() {
        true => FIELD_LABEL as u16,
        false => 0,
    };
    let mut x = at.x + indent;
    for &(label, slot) in buttons {
        let place = Rect::new(x, at.y, width(label) as u16, 1).intersection(at);
        x += width(label) as u16 + 1;
        // Two letters of it tell nobody what it does.
        if place.width < 5 {
            continue;
        }
        let focused = !busy && form.focus == slot;
        if slot == OwnProfilePopup::REMOVE_AVATAR && !focused {
            let label = Span::styled(label, app.theme.style(Role::Error));
            frame.render_widget(Line::from(label), place);
        } else {
            button(frame, &app.theme, place, label, focused);
        }
        if !busy {
            app.hits.add(place, HitId::OwnProfileSlot(slot));
        }
    }
}
