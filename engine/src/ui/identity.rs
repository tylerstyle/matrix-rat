//! The warnings about changed identities: the line above the open room's messages,
//! and the list of the people it is about.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::hit::{HitId, HitMap};
use super::modal::{centered, popup, row};
use crate::action::Action;
use crate::app::App;
use crate::identity::{Banner, ChangedPerson, Click, Identities, IdentitiesPopup, Warning};
use crate::text::{sanitize_line, truncate, width, wrap};
use crate::theme::{Role, Theme};

const MARK: &str = " ⚠ ";
const ACCEPT: &str = " Accept ";
const WITHDRAW: &str = " Withdraw ";
const WITHDRAW_LONG: &str = " Withdraw verification ";
const DETAILS: &str = " Details ";
const VERIFIED_CHANGED: &str = "'s verified identity changed";
/// The same in a row of its own, above the name.
const VERIFIED_CHANGED_ALONE: &str = "Verified identity changed";

const WIDTH: u16 = 72;
/// List rows the popup grows to; beyond, the list scrolls.
const MOST_ROWS: usize = 12;
const INTRO: &str = "These people have a new encryption identity. They may have reset it \
                     themselves, or someone may be listening in. Messages still reach them. \
                     Ask them another way; then accept the new identity, or verify them.";
/// Said instead where nobody's identity is known to have changed.
const INTRO_LAPSED: &str = "You had verified these people, and that no longer counts: most likely \
                            because your own encryption identity was replaced. Verify them \
                            again, once this device is verified itself.";
/// Added where only some of them are of that kind.
const SOME_LAPSED: &str = " Where it says “verify again”, only your verification does not count \
                           any more.";
const WAS_VERIFIED: &str = " (was verified)";
const VERIFY_AGAIN: &str = " (verify again)";

/// What the banner can say, and its button.
struct Wording {
    /// The words after the name; without a name (a count), all of them.
    after: String,
    button: &'static str,
    action: Action,
}

/// Whether `wording` with the whole name and its button fits into one row of `room` cells.
fn fits(wording: &Wording, name: &str, room: u16) -> bool {
    let text = width(MARK) + width(name) + width(&wording.after);
    text + width(wording.button) + 2 <= room as usize
}

/// How many rows the banner takes of a chat that is `room` wide and `height` high. Two where
/// one has no place for the news that it is someone's verified identity that changed: that is
/// more than an identity that did.
pub(super) fn banner_rows(banner: Banner<'_>, room: u16, height: u16) -> u16 {
    let verified =
        matches!(banner, Banner::One(person) if person.warning == Warning::VerifiedChanged);
    let (name, wordings) = wordings(banner);
    let one_row = wordings
        .iter()
        .any(|wording| wording.after == VERIFIED_CHANGED && fits(wording, name, room));
    if verified && !one_row && height >= 3 {
        2
    } else {
        1
    }
}

/// The banner in two rows: all the words, and below them the name with the button.
fn draw_in_two_rows(
    frame: &mut Frame,
    hits: &mut HitMap,
    theme: &Theme,
    rect: Rect,
    person: &ChangedPerson,
) {
    hits.add(rect, HitId::Do(Action::IdentityChanges));
    let mark = width(MARK) as u16;
    let words = Line::from(vec![
        Span::styled(MARK, theme.style(Role::Error)),
        Span::styled(
            truncate(
                VERIFIED_CHANGED_ALONE,
                rect.width.saturating_sub(mark).into(),
            ),
            theme.style(Role::Banner),
        ),
    ]);
    crate::ui::draw_line(frame.buffer_mut(), Rect { height: 1, ..rect }, &words);
    let below = Rect::new(rect.x, rect.y + 1, rect.width, 1);
    let button_w = (width(WITHDRAW) as u16).min(below.width);
    let right_pad = u16::from(below.width >= button_w + 4);
    let button = Rect::new(below.right() - right_pad - button_w, below.y, button_w, 1);
    // The name under the words, and a space before the button.
    let room = (button.x - below.x).saturating_sub(mark + 1);
    let name = Rect::new(below.x + mark.min(below.width), below.y, room, 1);
    if room > 0 {
        let name_line = Line::from(Span::styled(
            truncate(&person.name, room.into()),
            theme.style(Role::Banner),
        ));
        crate::ui::draw_line(frame.buffer_mut(), name, &name_line);
    }
    frame.render_widget(
        Line::from(Span::styled(
            truncate(WITHDRAW, button_w.into()),
            theme.style(Role::Pill),
        )),
        button,
    );
    hits.add(
        button,
        HitId::Do(Action::Identity(Click::Resolve(person.number))),
    );
}

/// The line above the open room's messages (two where [`banner_rows`] says so): what changed,
/// and the button that does what the one person needs, for just that person and warning (or
/// lists them). The words give way before the button does; the name is cut before the words
/// around it are.
pub(super) fn draw_banner(
    frame: &mut Frame,
    hits: &mut HitMap,
    theme: &Theme,
    rect: Rect,
    banner: Banner<'_>,
) {
    if rect.height > 1
        && let Banner::One(person) = banner
    {
        return draw_in_two_rows(frame, hits, theme, rect, person);
    }
    let (name, wordings) = wordings(banner);
    let fallback = wordings.last().map(|w| w.button).unwrap_or(DETAILS);
    // The first wording whose words and whole name fit beside its button; else the
    // last one, the name cut to fit.
    let chosen = wordings
        .iter()
        .position(|wording| fits(wording, name, rect.width))
        .unwrap_or(wordings.len().saturating_sub(1));
    let Some(wording) = wordings.get(chosen) else {
        return;
    };
    let button_w = width(wording.button) as u16;
    if rect.width <= button_w + 1 {
        // Too narrow for words: the button alone still does it.
        let fit = button_w.min(rect.width);
        let at = Rect::new(rect.x, rect.y, fit, 1);
        let label = truncate(
            if fit < button_w {
                fallback
            } else {
                wording.button
            },
            fit.into(),
        );
        frame.render_widget(Line::from(Span::styled(label, theme.style(Role::Pill))), at);
        hits.add(at, HitId::Do(wording.action));
        return;
    }
    let right_pad = u16::from(rect.width >= button_w + 4);
    let button = Rect::new(rect.right() - right_pad - button_w, rect.y, button_w, 1);
    let text_area = Rect::new(rect.x, rect.y, button.x - rect.x, 1);
    let room = (text_area.width as usize).saturating_sub(1 + width(MARK));
    let around = width(&wording.after);
    let mut spans = vec![Span::styled(MARK, theme.style(Role::Error))];
    if name.is_empty() || room < around + 2 {
        // No name (a count), or no room for one: the words, cut where they must be.
        let whole = format!("{name}{}", wording.after);
        spans.push(Span::styled(
            truncate(&whole, room),
            theme.style(Role::Banner),
        ));
    } else {
        spans.push(Span::styled(
            truncate(name, room - around),
            theme.style(Role::Banner),
        ));
        spans.push(Span::styled(
            wording.after.as_str(),
            theme.style(Role::Banner),
        ));
    }
    crate::ui::draw_line(frame.buffer_mut(), text_area, &Line::from(spans));
    hits.add(text_area, HitId::Do(Action::IdentityChanges));
    frame.render_widget(
        Line::from(Span::styled(wording.button, theme.style(Role::Pill))),
        button,
    );
    hits.add(button, HitId::Do(wording.action));
}

/// The name the banner holds, and what it can say around it.
fn wordings(banner: Banner<'_>) -> (&str, Vec<Wording>) {
    match banner {
        Banner::One(person) => {
            let wordings = match person.warning {
                Warning::Changed => vec![Wording {
                    after: "'s identity changed".into(),
                    button: ACCEPT,
                    action: Action::Identity(Click::Resolve(person.number)),
                }],
                Warning::VerifiedChanged => {
                    let withdraw = |after: &str, button| Wording {
                        after: after.into(),
                        button,
                        action: Action::Identity(Click::Resolve(person.number)),
                    };
                    vec![
                        withdraw(VERIFIED_CHANGED, WITHDRAW_LONG),
                        withdraw(VERIFIED_CHANGED, WITHDRAW),
                        // Only where the chat is too low for a second row.
                        withdraw(" (verified) changed", WITHDRAW),
                    ]
                }
                Warning::Lapsed => [": your verification no longer counts", ": verify again"]
                    .into_iter()
                    .map(|after| Wording {
                        after: after.into(),
                        button: DETAILS,
                        action: Action::IdentityChanges,
                    })
                    .collect(),
            };
            (person.name.as_str(), wordings)
        }
        Banner::Many(count) => {
            let details = |after: String| Wording {
                after,
                button: DETAILS,
                action: Action::IdentityChanges,
            };
            (
                "",
                vec![
                    details(format!("{count} people's identities changed")),
                    details(format!("{count} identities changed")),
                ],
            )
        }
        Banner::Lapsed(count) => {
            let details = |after: String| Wording {
                after,
                button: DETAILS,
                action: Action::IdentityChanges,
            };
            (
                "",
                vec![
                    details(format!(
                        "Your verification of {count} people no longer counts"
                    )),
                    details(format!("Verify {count} people again")),
                ],
            )
        }
    }
}

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect, state: &mut IdentitiesPopup) {
    let inner_width = WIDTH.min(area.width.saturating_sub(2)).saturating_sub(4) as usize;
    let listed = app.identities.people.len();
    let changed = app.identities.changed();
    let intro = if listed == 0 {
        Vec::new()
    } else {
        let intro = match changed {
            0 => INTRO_LAPSED.to_owned(),
            _ if changed < listed => format!("{INTRO}{SOME_LAPSED}"),
            _ => INTRO.to_owned(),
        };
        wrap(&intro, inner_width.max(1))
    };
    let more = app.identities.total.saturating_sub(listed);
    let rows = listed.clamp(1, MOST_ROWS);
    let intro_rows = if intro.is_empty() { 0 } else { intro.len() + 1 };
    // The explanation and a blank line (when non-empty), the list, what is not listed,
    // the status line. Keep at least 5 rows so `centered` draws the empty popup too.
    let height = (2 + intro_rows + rows + usize::from(more > 0) + 1).max(5);
    let Some(rect) = centered(area, WIDTH, height as u16) else {
        return;
    };
    let selected = state
        .current(listed)
        .map(|index| app.identities.people[index].warning);
    let footer = match selected {
        Some(Warning::Changed) => "Enter accept · i details · Esc close",
        Some(Warning::VerifiedChanged) => "Enter withdraw · i details · Esc close",
        Some(Warning::Lapsed) => "Enter details · Esc close",
        None => "Esc close",
    };
    let inner = popup(frame, app, area, rect, "Identity changes", footer);
    let theme = app.theme.clone();
    if inner.width < 10 || inner.height < 2 {
        return;
    }
    // Where the screen is low, the explanation makes way for the list. It stays when
    // there is room for it, a blank line, a row of the list and the status line.
    let mut y = 0u16;
    if !intro.is_empty() && inner.height as usize > intro.len() + 2 {
        for line in &intro {
            frame.render_widget(
                Line::from(Span::styled(line.as_str(), theme.style(Role::Muted))),
                row(inner, y),
            );
            y += 1;
        }
        y += 1;
    }
    let status_y = inner.height - 1;
    let more_rows = u16::from(more > 0 && status_y > y + 1);
    let list = Rect::new(
        inner.x,
        inner.y + y,
        inner.width,
        status_y.saturating_sub(y + more_rows),
    );
    draw_list(
        frame,
        &mut app.hits,
        &theme,
        list,
        state,
        &app.identities.people,
    );
    if more_rows > 0 {
        frame.render_widget(
            Line::from(Span::styled(
                truncate(&format!("… and {more} more"), inner.width as usize),
                theme.style(Role::Muted),
            )),
            row(inner, status_y - 1),
        );
    }
    let (text, role) = status_text(&app.identities, state);
    frame.render_widget(
        Line::from(Span::styled(
            truncate(&text, inner.width as usize),
            theme.style(role),
        )),
        row(inner, status_y),
    );
}

fn draw_list(
    frame: &mut Frame,
    hits: &mut HitMap,
    theme: &Theme,
    area: Rect,
    state: &mut IdentitiesPopup,
    people: &[ChangedPerson],
) {
    let rows = area.height as usize;
    state.page = rows;
    if rows == 0 {
        return;
    }
    if people.is_empty() {
        frame.render_widget(
            Line::from(Span::styled(
                truncate("Nobody's identity changed now.", area.width as usize),
                theme.style(Role::Muted),
            )),
            Rect::new(area.x, area.y, area.width, 1),
        );
        return;
    }
    state.selected = state.selected.min(people.len() - 1);
    if state.reveal {
        state.reveal = false;
        if state.selected < state.scroll {
            state.scroll = state.selected;
        } else if state.selected >= state.scroll + rows {
            state.scroll = state.selected + 1 - rows;
        }
    }
    state.scroll = state.scroll.min(people.len().saturating_sub(rows));
    for (offset, person) in people.iter().skip(state.scroll).take(rows).enumerate() {
        let index = state.scroll + offset;
        let at = Rect::new(area.x, area.y + offset as u16, area.width, 1);
        draw_row(frame, hits, theme, at, person, index == state.selected);
    }
}

/// One person: the mark of the selected row, the name (and that it had been verified,
/// and the ID where there is room), and the button for what they need.
fn draw_row(
    frame: &mut Frame,
    hits: &mut HitMap,
    theme: &Theme,
    at: Rect,
    person: &ChangedPerson,
    selected: bool,
) {
    let label = match person.warning {
        Warning::Changed => ACCEPT,
        Warning::VerifiedChanged => WITHDRAW,
        Warning::Lapsed => DETAILS,
    };
    let button_w = width(label) as u16;
    let shows_button = at.width >= button_w + 12;
    let text_w = if shows_button {
        at.width - button_w - 1
    } else {
        at.width
    };
    let room = (text_w as usize).saturating_sub(2);
    let (tag, tag_role) = match person.warning {
        Warning::Changed => ("", Role::Error),
        Warning::VerifiedChanged => (WAS_VERIFIED, Role::Error),
        Warning::Lapsed => (VERIFY_AGAIN, Role::Muted),
    };
    let style = theme.style(if selected {
        Role::TitleFocused
    } else {
        Role::Text
    });
    let mut spans = vec![Span::styled(
        if selected { "› " } else { "  " },
        theme.style(Role::TitleFocused),
    )];
    let (name, tag) = if width(&person.name) + width(tag) <= room {
        (person.name.clone(), tag)
    } else if room > width(tag) + 4 {
        (truncate(&person.name, room - width(tag)), tag)
    } else {
        (truncate(&person.name, room), "")
    };
    let left = room.saturating_sub(width(&name) + width(tag));
    spans.push(Span::styled(name, style));
    if !tag.is_empty() {
        spans.push(Span::styled(tag, theme.style(tag_role)));
    }
    // The ID tells apart two people of one name, where there is room for it (and the
    // name does not carry it already).
    let id = format!(" · {}", sanitize_line(&person.user_id));
    if !person.shows_id() && left >= width(" · ") + 6 {
        spans.push(Span::styled(truncate(&id, left), theme.style(Role::Muted)));
    }
    let text = Rect::new(at.x, at.y, text_w, 1);
    crate::ui::draw_line(frame.buffer_mut(), text, &Line::from(spans));
    hits.add(
        text,
        HitId::Do(Action::Identity(Click::Details(person.number))),
    );
    if shows_button {
        let button = Rect::new(at.right() - button_w, at.y, button_w, 1);
        frame.render_widget(
            Line::from(Span::styled(label, theme.style(Role::Pill))),
            button,
        );
        hits.add(
            button,
            HitId::Do(Action::Identity(Click::Resolve(person.number))),
        );
    }
}

/// The bottom line: what is under way for the selected person, or how many there are.
fn status_text(identities: &Identities, state: &IdentitiesPopup) -> (String, Role) {
    let people = &identities.people;
    if let Some(person) = state.current(people.len()).map(|index| &people[index])
        && identities.asked(&person.user_id)
    {
        let text = match person.warning {
            Warning::Changed => "Accepting…",
            Warning::VerifiedChanged | Warning::Lapsed => "Withdrawing…",
        };
        return (text.to_owned(), Role::Muted);
    }
    let text = match identities.total.max(people.len()) {
        0 => String::new(),
        1 => "1 person".to_owned(),
        total => format!("{total} people"),
    };
    (text, Role::Muted)
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;

    fn line(banner: Banner<'_>, width: u16) -> (String, HitMap) {
        let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
        let mut hits = HitMap::default();
        let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
        terminal
            .draw(|frame| draw_banner(frame, &mut hits, &theme, frame.area(), banner))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let text = (0..width)
            .map(|x| buffer.cell((x, 0)).unwrap().symbol().to_owned())
            .collect::<String>();
        (text, hits)
    }

    #[test]
    fn the_banner_names_the_person_and_keeps_its_words_and_button_when_narrow() {
        let carol = ChangedPerson::new(
            "@carol:example.org".into(),
            Some("Carol"),
            false,
            Warning::VerifiedChanged,
        );
        let (wide, _) = line(Banner::One(&carol), 80);
        assert!(
            wide.contains("⚠ Carol's verified identity changed"),
            "{wide}"
        );
        assert!(wide.contains(" Withdraw verification "), "{wide}");
        let (narrower, _) = line(Banner::One(&carol), 50);
        assert!(
            narrower.contains("Carol's verified identity changed"),
            "{narrower}"
        );
        assert!(narrower.contains(" Withdraw "), "{narrower}");
        let (phone, _) = line(Banner::One(&carol), 39);
        // In a chat too low for a second row it says whose, and that it is a verified one.
        assert!(phone.contains("⚠ Carol (verified) changed"), "{phone}");
        assert!(phone.contains(" Withdraw "), "{phone}");
        let elizabeth = ChangedPerson::new(
            "@e:example.org".into(),
            Some("Elizabeth Montgomery-Smith"),
            false,
            Warning::VerifiedChanged,
        );
        let (phone, _) = line(Banner::One(&elizabeth), 39);
        assert!(phone.contains("⚠ Eliz… (verified) changed"), "{phone}");
        // A long name is cut; the words about it stay.
        let long = ChangedPerson::new(
            "@l:example.org".into(),
            Some(&"L".repeat(60)),
            false,
            Warning::Changed,
        );
        let (cut, hits) = line(Banner::One(&long), 41);
        assert!(cut.contains("…'s identity changed"), "{cut}");
        assert!(cut.contains(" Accept "), "{cut}");
        assert!(
            hits.rect_of(HitId::Do(Action::Identity(Click::Resolve(0))))
                .is_some()
        );
        // So narrow there is only the button: it still does it.
        let (tiny, hits) = line(Banner::One(&long), 8);
        assert!(tiny.contains("Accept"), "{tiny}");
        assert!(
            hits.rect_of(HitId::Do(Action::Identity(Click::Resolve(0))))
                .is_some()
        );
    }

    /// On a phone the banner still says that it is a verified identity that changed, in a row
    /// of its own; the name and the button are below it.
    #[test]
    fn a_verified_identity_that_changed_is_called_that_on_a_narrow_screen() {
        let person = |name: &str, warning| {
            ChangedPerson::new("@e:example.org".into(), Some(name), false, warning)
        };
        for warning in [Warning::VerifiedChanged, Warning::Changed] {
            for name in ["Bob", "Elizabeth Montgomery-Smith"] {
                // The chat of a screen of 36 columns, and of one of 41.
                for room in [34, 39] {
                    let person = person(name, warning);
                    let banner = || Banner::One(&person);
                    let rows = banner_rows(banner(), room, 12);
                    assert_eq!(rows == 2, warning == Warning::VerifiedChanged, "{name}");
                    if rows == 1 {
                        continue;
                    }
                    let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
                    let mut hits = HitMap::default();
                    let mut terminal = Terminal::new(TestBackend::new(room, rows)).unwrap();
                    terminal
                        .draw(|frame| {
                            draw_banner(frame, &mut hits, &theme, frame.area(), banner());
                        })
                        .unwrap();
                    let buffer = terminal.backend().buffer();
                    let text = |y| {
                        (0..room)
                            .map(|x| buffer.cell((x, y)).unwrap().symbol().to_owned())
                            .collect::<String>()
                    };
                    assert!(
                        text(0).contains("⚠ Verified identity changed"),
                        "{}",
                        text(0)
                    );
                    assert!(text(1).contains(&name[..3]), "{}", text(1));
                    assert!(text(1).contains(" Withdraw "), "{}", text(1));
                    let resolve = HitId::Do(Action::Identity(Click::Resolve(0)));
                    let button = hits.rect_of(resolve).unwrap();
                    assert_eq!(button.y, 1);
                    assert_eq!(hits.at(button.x, 1), Some(resolve));
                    let list = Some(HitId::Do(Action::IdentityChanges));
                    assert_eq!(hits.at(1, 0), list);
                    assert_eq!(hits.at(4, 1), list);
                }
            }
        }
        // Where there is room for it, or none for a second row, it is one.
        let bob = person("Bob", Warning::VerifiedChanged);
        assert_eq!(banner_rows(Banner::One(&bob), 60, 12), 1);
        assert_eq!(banner_rows(Banner::One(&bob), 39, 2), 1);
    }

    /// One row of the list, `width` wide, as drawn.
    fn list_row(person: &ChangedPerson, width: u16) -> String {
        let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
        let mut hits = HitMap::default();
        let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
        terminal
            .draw(|frame| draw_row(frame, &mut hits, &theme, frame.area(), person, true))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..width)
            .map(|x| buffer.cell((x, 0)).unwrap().symbol().to_owned())
            .collect()
    }

    #[test]
    fn a_row_shows_the_id_once_whether_or_not_the_name_carries_it() {
        let bob = "@bob:example.org";
        let plain = ChangedPerson::new(bob.into(), Some("Bob"), false, Warning::Changed);
        let row = list_row(&plain, 70);
        assert!(row.contains("Bob · @bob:example.org"), "{row}");
        assert_eq!(row.matches(bob).count(), 1, "{row}");
        // Another member goes by "Bob": the name has the ID, and the row has it once.
        let namesake = ChangedPerson::new(bob.into(), Some("Bob"), true, Warning::Changed);
        let row = list_row(&namesake, 70);
        assert!(row.contains("Bob (@bob:example.org)"), "{row}");
        assert_eq!(row.matches(bob).count(), 1, "{row}");
        // So with an ID too long for the name: cut there, and not added again.
        let long_id = format!("@{}:example.org", "b".repeat(80));
        let namesake = ChangedPerson::new(long_id, Some("Bob"), true, Warning::Changed);
        let row = list_row(&namesake, 120);
        assert_eq!(row.matches("@bbb").count(), 1, "{row}");
    }

    #[test]
    fn several_people_are_counted_and_their_button_lists_them() {
        let (wide, hits) = line(Banner::Many(3), 80);
        assert!(wide.contains("⚠ 3 people's identities changed"), "{wide}");
        assert!(wide.contains(" Details "), "{wide}");
        assert!(hits.rect_of(HitId::Do(Action::IdentityChanges)).is_some());
        let (narrow, _) = line(Banner::Many(3), 34);
        assert!(narrow.contains("3 identities changed"), "{narrow}");
    }

    /// No change of theirs is known: the banner and the list say what lapsed, and lead to where
    /// they are verified again.
    #[test]
    fn a_lapsed_verification_is_not_worded_as_a_changed_identity() {
        let bob = "@bob:example.org";
        let bob = ChangedPerson::new(bob.into(), Some("Bob"), false, Warning::Lapsed);
        let (wide, hits) = line(Banner::One(&bob), 80);
        assert!(
            wide.contains("⚠ Bob: your verification no longer counts"),
            "{wide}"
        );
        assert!(wide.contains(" Details "), "{wide}");
        assert!(hits.rect_of(HitId::Do(Action::IdentityChanges)).is_some());
        assert!(
            hits.rect_of(HitId::Do(Action::Identity(Click::Resolve(0))))
                .is_none()
        );
        let (narrow, _) = line(Banner::One(&bob), 36);
        assert!(narrow.contains("⚠ Bob: verify again"), "{narrow}");
        let (wide, _) = line(Banner::Lapsed(3), 80);
        assert!(
            wide.contains("⚠ Your verification of 3 people no longer counts"),
            "{wide}"
        );
        let (narrow, _) = line(Banner::Lapsed(3), 36);
        assert!(narrow.contains("⚠ Verify 3 people again"), "{narrow}");
        let row = list_row(&bob, 70);
        assert!(
            row.contains("Bob (verify again) · @bob:example.org"),
            "{row}"
        );
        assert!(row.contains(" Details "), "{row}");
    }

    #[test]
    fn empty_identity_changes_popup_omits_intro_header() {
        use crate::modal::Modal;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        for (w, h) in [(80u16, 24u16), (41, 23)] {
            let mut app = App::demo();
            app.identities.people.clear();
            app.identities.total = 0;
            app.modal = Some(Modal::Identities(IdentitiesPopup::default()));
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let buf = terminal.backend().buffer();
            let text: String = (0..h)
                .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                text.contains("Nobody's identity changed now."),
                "{w}x{h}:\n{text}"
            );
            assert!(
                !text.contains("These people have a new encryption identity"),
                "{w}x{h}:\n{text}"
            );
            assert!(
                !text.contains("You had verified these people"),
                "{w}x{h}:\n{text}"
            );
        }
    }
}
