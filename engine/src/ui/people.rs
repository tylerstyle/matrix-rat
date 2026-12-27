//! Drawing the User Info and Own Profile popups.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::hit::{HitId, InputTarget};
use super::image::{Avatar, avatar_tile, draw_avatar};
use super::modal::{button, centered, field, popup, row};
use super::roominfo::{
    BAN_PROMPT_ROWS, RoleQuestion, RoleRows, Words, ask, at_stake, draw_ban_prompt,
    draw_role_chooser, draw_words, more_after, title_naming, title_room,
};
use crate::app::App;
use crate::app::question::About;
use crate::manage::member_role_display;
use crate::matrix::UserVerifyStatus;
use crate::people::{OwnProfilePopup, UserInfoCtx, UserInfoPopup, UserInfoRow};
use crate::scroll::{Drawn, was_in_sight};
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
    let footer = if info.ban_prompt.is_some() || info.role_chooser.is_some() || question.is_some() {
        "Enter apply · Esc cancel"
    } else {
        "↑↓ select · Enter · c copy ID · Esc close"
    };
    let title = match at_stake(app, info.ban_prompt.as_ref()) {
        Some(user_id) => title_naming(
            "User info",
            &info.display_name(),
            &user_id,
            title_room(rect),
        ),
        None => "User info".to_owned(),
    };
    let inner = popup(frame, app, area, rect, &title, footer);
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
            let text = crate::manage::PERMISSIONS_NOT_YET;
            let lines = crate::text::wrap_at_spaces(text, width);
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
    let status = inner.height >= 4;
    let height = inner.height as usize;
    let most = height.saturating_sub(usize::from(status) + 1);
    let role_question = RoleQuestion::open(app, room);
    let rows = |it| RoleRows::new(it, room, most, role_question.as_ref());
    let role_rows = info.role_chooser.as_ref().map(rows).unwrap_or_default();
    let prompt_rows: usize = if info.role_chooser.is_some() {
        role_rows.all()
    } else if info.ban_prompt.is_some() {
        BAN_PROMPT_ROWS.min(most)
    } else {
        0
    };
    let page = height
        .saturating_sub(usize::from(status) + prompt_rows)
        .max(1);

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
    let (status_text, status_role) = user_status_text(info, question.as_deref(), current, &ctx);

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
            if info.selected == 0 && line < page {
                info.scroll = 0;
            } else if line < info.scroll + 1 {
                info.scroll = line.saturating_sub(usize::from(page > 1));
            } else if line >= info.scroll + page {
                info.scroll = line + 1 - page;
            }
        }
        info.scroll = info.scroll.min(entries.len().saturating_sub(page));
        let more = if status {
            more_after(info.scroll + page, entries.len())
        } else {
            ""
        };
        let line = truncate(&status_text, room.saturating_sub(width(more)));
        Words {
            lines: if status { vec![line] } else { Vec::new() },
            top: inner.height - u16::from(status),
            listed: page.min(height.saturating_sub(usize::from(status) + prompt_rows)),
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
        height: inner.height - u16::from(status),
        ..inner
    };
    if let Some(prompt) = &mut info.ban_prompt {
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
    } else if let Some(chooser) = &mut info.role_chooser {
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

    draw_words(frame, &theme, inner, &words, status_role);

    if let Some(at) = cursor {
        frame.set_cursor_position(at);
    }
}

fn user_status_text(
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
        return (sanitize_line(error), Role::Error);
    }
    if let Some(notice) = &info.notice {
        return (sanitize_line(notice), Role::StatusOk);
    }
    if info.ban_prompt.is_some() {
        return ("Enter to ban, Esc to cancel".to_owned(), Role::Muted);
    }
    if info.role_chooser.is_some() {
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

pub fn draw_own_profile(frame: &mut Frame, app: &mut App, area: Rect, form: &mut OwnProfilePopup) {
    let Some(rect) = centered(area, 66, area.height.saturating_sub(2).clamp(5, 14)) else {
        return;
    };
    let inner = popup(
        frame,
        app,
        area,
        rect,
        "Your profile",
        "Tab next · Enter · Esc close",
    );
    let theme = app.theme.clone();
    if inner.width < 12 || inner.height < 3 {
        return;
    }
    let room = inner.width as usize;
    let busy = form.busy.is_some();
    let eff_name = sanitize_line(&form.effective_name());
    let color_key = form.user_id.as_deref().unwrap_or(&eff_name);

    // The head, the two fields with their buttons below them, and a hint. In a low window the
    // gaps go first; then the one with the focus is in sight.
    let rows = inner.height as usize - usize::from(inner.height >= 4);
    let lines: [u16; 5] = if rows >= 7 {
        [0, 2, 3, 5, 6]
    } else {
        [0, 1, 2, 3, 4]
    };
    let focus = match form.focus {
        OwnProfilePopup::NAME_INPUT => 1,
        OwnProfilePopup::SAVE_NAME => 2,
        OwnProfilePopup::AVATAR_PATH => 3,
        _ => 4,
    };
    let first = if rows < lines.len() {
        crate::scroll::to_show(0, focus..focus + 1, rows, lines.len()) as u16
    } else {
        0
    };
    let [r0, r2, r3, r5, r6] = lines.map(|line| {
        line.checked_sub(first)
            .filter(|line| usize::from(*line) < rows)
            .map_or(Rect::default(), |line| row(inner, line))
    });

    // Row 0: Avatar tile/picture + effective display name (+ user ID if space).
    if r0.width > 0 {
        let mut spans = Vec::new();
        let avail = if r0.width > 4 {
            spans.push(avatar_tile(&theme, color_key, &eff_name));
            spans.push(Span::raw(" "));
            room.saturating_sub(3)
        } else {
            room
        };
        let clean_id = form.user_id.as_deref().map(sanitize_line);
        match clean_id {
            Some(uid) if avail > width(&uid) + 8 => {
                let name_max = avail - width(&uid) - 2;
                spans.push(Span::styled(
                    truncate(&eff_name, name_max),
                    theme.style(Role::TitleFocused).add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::raw("  "));
                spans.push(Span::styled(uid, theme.style(Role::Muted)));
            }
            _ => {
                spans.push(Span::styled(
                    truncate(&eff_name, avail),
                    theme.style(Role::TitleFocused).add_modifier(Modifier::BOLD),
                ));
            }
        }
        crate::ui::draw_line(frame.buffer_mut(), r0, &Line::from(spans));
        if r0.width > 4
            && let Some(url) = &form.current_avatar
        {
            let cells = Rect::new(r0.x, r0.y, 2, 1);
            let avatar = Avatar::user(cells);
            draw_avatar(frame, &mut app.images, &theme, url, avatar, false);
        }
    }

    let mut cursor = None;

    // Row 2: Display name input.
    let (at, name_rect) = field(
        frame,
        &theme,
        r2,
        "Display name",
        &mut form.display_name,
        false,
        !busy && form.focus == OwnProfilePopup::NAME_INPUT,
    );
    cursor = at.or(cursor);
    if !busy {
        app.hits
            .add(r2, HitId::InputLabel(InputTarget::OwnProfileName));
        app.hits
            .add(name_rect, HitId::Input(InputTarget::OwnProfileName));
    }

    // Row 3: Save name button.
    if r3.width > 14 {
        let label = " [Save name] ";
        let w = (width(label) as u16).min(r3.width.saturating_sub(13));
        let btn_rect = Rect::new(r3.x + 13, r3.y, w, 1);
        button(
            frame,
            &theme,
            btn_rect,
            label,
            !busy && form.focus == OwnProfilePopup::SAVE_NAME,
        );
        if !busy {
            app.hits
                .add(btn_rect, HitId::OwnProfileSlot(OwnProfilePopup::SAVE_NAME));
        }
    }

    // Row 5: Avatar file path input; in the browser the file picker's field, which a
    // tap or Enter opens and nothing is typed into.
    let browser = app.platform.is_browser();
    let (at, path_rect) = field(
        frame,
        &theme,
        r5,
        "Avatar file",
        &mut form.avatar_path,
        false,
        !busy && form.focus == OwnProfilePopup::AVATAR_PATH,
    );
    cursor = at.filter(|_| !browser).or(cursor);
    if !busy {
        // In the browser the whole row, its label too, as the hint below says; the
        // terminal's field is its value, where a click places the cursor.
        let target = if browser { r5 } else { path_rect };
        if !browser {
            app.hits
                .add(r5, HitId::InputLabel(InputTarget::OwnProfileAvatar));
        }
        app.hits
            .add(target, HitId::Input(InputTarget::OwnProfileAvatar));
    }

    // Row 6: Set avatar & optional Remove avatar buttons.
    if r6.width > 14 {
        let has_remove = form.current_avatar.is_some();
        let set_full = " [Set avatar] ";
        let rm_full = " [Remove avatar] ";
        let rm_short = " [Remove] ";
        let (indent, set_label, rm_label) = if !has_remove {
            let indent = if r6.width >= 13 + width(set_full) as u16 {
                13
            } else {
                0
            };
            (indent, set_full, "")
        } else if r6.width >= 13 + width(set_full) as u16 + 1 + width(rm_full) as u16 {
            (13, set_full, rm_full)
        } else if r6.width >= width(set_full) as u16 + 1 + width(rm_full) as u16 {
            (0, set_full, rm_full)
        } else if r6.width >= width(set_full) as u16 + 1 + width(rm_short) as u16 {
            (0, set_full, rm_short)
        } else {
            (0, "[Set avatar]", "[Remove]")
        };
        let mut x = r6.x + indent;
        let set_w = (width(set_label) as u16).min(r6.right().saturating_sub(x));
        if set_w > 0 {
            let set_rect = Rect::new(x, r6.y, set_w, 1);
            button(
                frame,
                &theme,
                set_rect,
                set_label,
                !busy && form.focus == OwnProfilePopup::SET_AVATAR,
            );
            if !busy {
                app.hits
                    .add(set_rect, HitId::OwnProfileSlot(OwnProfilePopup::SET_AVATAR));
            }
            x += set_w + 1;
        }
        if has_remove && x < r6.right() {
            let rm_w = (width(rm_label) as u16).min(r6.right().saturating_sub(x));
            if rm_w > 4 {
                let rm_rect = Rect::new(x, r6.y, rm_w, 1);
                let rm_style = if !busy && form.focus == OwnProfilePopup::REMOVE_AVATAR {
                    theme.style(Role::Pill)
                } else {
                    theme.style(Role::Error)
                };
                frame.render_widget(Line::from(Span::styled(rm_label, rm_style)), rm_rect);
                if !busy {
                    app.hits.add(
                        rm_rect,
                        HitId::OwnProfileSlot(OwnProfilePopup::REMOVE_AVATAR),
                    );
                }
            }
        }
    }

    // Row 8: Subtle hint when room permits.
    let r8 = row(inner, 8);
    if inner.height >= 10 && r8.width > 0 {
        frame.render_widget(
            Line::from(Span::styled(
                truncate(
                    if browser {
                        "Tap Avatar file to choose a picture, or drop one here."
                    } else {
                        "Tab completes image paths, or drop a picture here."
                    },
                    room,
                ),
                theme.style(Role::Muted),
            )),
            r8,
        );
    }

    // Bottom status row.
    if inner.height >= 4 {
        let status_rect = row(inner, inner.height - 1);
        let (msg, role) = if let Some(busy_msg) = form.busy {
            (busy_msg.to_owned(), Role::Muted)
        } else if let Some(err) = &form.error {
            (sanitize_line(err), Role::Error)
        } else if let Some(notice) = &form.notice {
            (sanitize_line(notice), Role::StatusOk)
        } else if form.user_id.is_none() {
            ("Sign in to save profile changes.".to_owned(), Role::Muted)
        } else {
            let hint = match form.focus {
                OwnProfilePopup::NAME_INPUT | OwnProfilePopup::SAVE_NAME => {
                    "Clear display name to reset to your localpart."
                }
                OwnProfilePopup::REMOVE_AVATAR => "Enter removes your current profile picture.",
                _ if browser => "Choose a PNG, JPEG, GIF, WebP or BMP picture.",
                _ => "Enter PNG, JPEG, GIF, WebP or BMP file path.",
            };
            (hint.to_owned(), Role::Muted)
        };
        frame.render_widget(
            Line::from(Span::styled(truncate(&msg, room), theme.style(role))),
            status_rect,
        );
    }

    if let Some(at) = cursor {
        frame.set_cursor_position(at);
    }
}
