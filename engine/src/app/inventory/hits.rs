//! Where the targets for the mouse lie in each window. On eight sizes of screen, in the terminal
//! and in the browser: all inside the window, none on its border but the footer's `Esc`, and no two
//! over each other, unless one belongs to the other ([`is_allowed_parent_child_hit`]: a button in a
//! row, say). And no window is empty inside.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::{Fixture, extra_sweep_fixtures, fixtures, render};
use crate::action::Action;
use crate::app::App;
use crate::manage::Click;
use crate::platform::Platform;
use crate::ui::hit::HitId;

pub(super) const SWEEP_SIZES: [(u16, u16); 8] = [
    (36, 23),
    (41, 23),
    (41, 12),
    (41, 8),
    (100, 8),
    (80, 24),
    (36, 14),
    (36, 11),
];

pub(in crate::app) fn is_bordered_popup(
    term: &Terminal<TestBackend>,
    rect: ratatui::layout::Rect,
) -> bool {
    if rect.width < 2 || rect.height < 2 {
        return false;
    }
    let buf = term.backend().buffer();
    buf[(rect.x, rect.y)].symbol() == "╭"
        && buf[(rect.right() - 1, rect.y)].symbol() == "╮"
        && buf[(rect.x, rect.bottom() - 1)].symbol() == "╰"
        && buf[(rect.right() - 1, rect.bottom() - 1)].symbol() == "╯"
}

fn is_allowed_parent_child_hit(
    parent_rect: ratatui::layout::Rect,
    parent: HitId,
    child_rect: ratatui::layout::Rect,
    child: HitId,
) -> bool {
    use crate::ui::hit::InputTarget;
    let contains = parent_rect.x <= child_rect.x
        && parent_rect.right() >= child_rect.right()
        && parent_rect.y <= child_rect.y
        && parent_rect.bottom() >= child_rect.bottom();
    if !contains {
        return false;
    }
    match (parent, child) {
        (HitId::InputLabel(t1), HitId::Input(t2)) => t1 == t2,
        (
            HitId::Do(Action::Manage(Click::Slot(n))),
            HitId::InputLabel(InputTarget::NewField(m)),
        )
        | (HitId::Do(Action::Manage(Click::Slot(n))), HitId::Input(InputTarget::NewField(m))) => {
            n == m
        }
        (
            HitId::PollFormSlot(0),
            HitId::InputLabel(InputTarget::PollQuestion) | HitId::Input(InputTarget::PollQuestion),
        ) => true,
        (HitId::PollFormSlot(s), HitId::InputLabel(InputTarget::PollAnswer(a)))
        | (HitId::PollFormSlot(s), HitId::Input(InputTarget::PollAnswer(a))) => s == a + 1,
        (HitId::PollFormSlot(_), HitId::PollFormMaxStep(-1 | 1)) => true,
        (
            HitId::ReminderChoice(5),
            HitId::InputLabel(InputTarget::Reminder) | HitId::Input(InputTarget::Reminder),
        ) => true,
        (HitId::Setting(i, 0), HitId::Setting(j, -1 | 1)) => i == j,
        (HitId::IgnoredRow(i), HitId::IgnoredUnignore(j)) => i == j,
        (HitId::KeywordRow(i), HitId::KeywordRemove(j)) => i == j,
        (HitId::PinnedRow(i), HitId::PinnedUnpin(j)) => i == j,
        (HitId::SavedRow(i), HitId::SavedRemind(j) | HitId::SavedRemove(j)) => i == j,
        (HitId::SavedRow(_), HitId::SavedGap) => true,
        (HitId::UserSearchRow(i), HitId::UserSearchInfo(j)) => i == j,
        (
            HitId::Do(Action::Manage(Click::AddressRow(i))),
            HitId::Do(Action::Manage(
                Click::AddressMakeMain(j)
                | Click::AddressPublishAlt(j)
                | Click::AddressUnpublish(j)
                | Click::AddressDeleteLocal(j),
            )),
        ) => i == j,
        (
            HitId::Do(Action::Manage(Click::Row(_) | Click::Select(_))),
            HitId::Do(Action::Manage(
                Click::MemberChat
                | Click::MemberRemove
                | Click::MemberBan
                | Click::MemberUnban
                | Click::MemberRole
                | Click::MemberIgnore
                | Click::KnockAccept
                | Click::KnockDecline
                | Click::KnockBan,
            )),
        ) => true,
        _ => false,
    }
}

pub(in crate::app) fn popup_hits_slice(
    entries: &[(ratatui::layout::Rect, HitId)],
    w: u16,
    h: u16,
) -> &[(ratatui::layout::Rect, HitId)] {
    let mut end = entries
        .iter()
        .position(|(_, id)| matches!(id, HitId::KeyBar(_)))
        .unwrap_or(entries.len());
    if end < entries.len() && end > 0 && entries[end - 1].1 == HitId::Overlay {
        end -= 1;
    }
    if end < entries.len()
        && end > 0
        && entries[end - 1].1 == HitId::Backdrop
        && entries[end - 1].0.x == 0
        && entries[end - 1].0.width == w
        && entries[end - 1].0.y > 0
        && entries[end - 1].0.bottom() == h
    {
        end -= 1;
    }
    &entries[..end]
}

/// The words in the window that is open on the drawn screen, one after the other however they are
/// broken into lines.
#[cfg(test)]
pub(crate) fn words_in_the_window(app: &App, terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    let hits = popup_hits_slice(app.hits.entries(), buffer.area.width, buffer.area.height);
    let window = hits.iter().rfind(|(_, hit)| *hit == HitId::Overlay);
    let frame = window.expect("a window is open").0;
    let mut text = String::new();
    for row in frame.rows() {
        text.extend(row.columns().map(|cell| buffer[(cell.x, cell.y)].symbol()));
        text.push(' ');
    }
    let words = text.split(|it: char| it.is_whitespace() || "│▲▼↕".contains(it));
    words
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
fn sweep_popup_geometry_issues(
    fixture: &Fixture,
    platform: Platform,
    w: u16,
    h: u16,
) -> Vec<String> {
    let mut app = App::demo();
    app.set_platform(platform);
    if platform.is_browser() {
        app.set_key_bar(w < 60 || h <= 12);
    } else {
        app.set_key_bar(false);
    }
    // Pre-draw once so popups anchored to composer/message geometry have valid rects.
    let _ = render(&mut app, w, h);
    (fixture.setup)(&mut app);
    let term = render(&mut app, w, h);
    let label = format!("{} ({platform:?} {w}x{h})", fixture.name);
    let mut issues = Vec::new();
    let entries = app.hits.entries();

    // 1. Screen bounds on every registered hit.
    for &(r, id) in entries {
        if r.width == 0 || r.height == 0 || r.right() > w || r.bottom() > h {
            issues.push(format!("{label}: out-of-bounds hit {id:?} {r:?}"));
        }
    }

    let before_kb = popup_hits_slice(entries, w, h);
    let no_popup_box = fixture.name == "picture viewer"
        || (matches!(fixture.name, "emoji picker" | "quick reactions") && platform.is_browser());
    if no_popup_box {
        return issues;
    }

    let Some(pop_idx) = before_kb.iter().rposition(|(_, id)| *id == HitId::Overlay) else {
        issues.push(format!("{label}: no popup HitId::Overlay found"));
        return issues;
    };
    let pop = before_kb[pop_idx].0;
    let bordered = is_bordered_popup(&term, pop);
    let is_grant_fullscreen =
        !bordered && matches!(fixture.name, "login code" | "sessions grant code");
    if !bordered && !is_grant_fullscreen {
        issues.push(format!(
            "{label}: expected bordered popup, got unbordered overlay {pop:?}"
        ));
    }

    let inside = &before_kb[pop_idx + 1..];

    // 2. Popup frame & interior bounds.
    for &(r, id) in inside {
        if matches!(id, HitId::Overlay | HitId::Backdrop) {
            issues.push(format!(
                "{label}: unexpected {id:?} {r:?} after popup Overlay {pop:?}"
            ));
            continue;
        }
        if id == HitId::PopupEscape {
            if bordered {
                if r.height != 1
                    || r.y != pop.bottom() - 1
                    || r.x < pop.x
                    || r.right() > pop.right()
                {
                    issues.push(format!(
                        "{label}: PopupEscape {r:?} off bottom border of {pop:?}"
                    ));
                }
            } else if r.x < pop.x
                || r.right() > pop.right()
                || r.y < pop.y
                || r.bottom() > pop.bottom()
            {
                issues.push(format!(
                    "{label}: unbordered PopupEscape {r:?} outside {pop:?}"
                ));
            }
            continue;
        }
        if bordered {
            if r.x <= pop.x
                || r.right() >= pop.right()
                || r.y <= pop.y
                || r.bottom() >= pop.bottom()
            {
                issues.push(format!(
                    "{label}: hit {id:?} {r:?} escapes interior of bordered popup {pop:?}"
                ));
            }
        } else if r.x < pop.x || r.right() > pop.right() || r.y < pop.y || r.bottom() > pop.bottom()
        {
            issues.push(format!(
                "{label}: hit {id:?} {r:?} outside unbordered popup {pop:?}"
            ));
        }
    }

    // 3. Non-overlapping distinct interactive hits inside the popup.
    let interactive: Vec<(ratatui::layout::Rect, HitId)> = inside
        .iter()
        .copied()
        .filter(|(_, id)| !matches!(id, HitId::Overlay | HitId::Backdrop))
        .collect();
    for i in 0..interactive.len() {
        let (ra, ida) = interactive[i];
        for &(rb, idb) in &interactive[i + 1..] {
            if ida != idb && ra.intersects(rb) && !is_allowed_parent_child_hit(ra, ida, rb, idb) {
                issues.push(format!(
                    "{label}: overlapping hits {ida:?} {ra:?} vs {idb:?} {rb:?} (pop {pop:?})"
                ));
            }
        }
    }

    // 4. Non-blank interior when inner.height >= 3.
    if bordered && pop.width >= 3 && pop.height >= 5 {
        let inner = ratatui::layout::Rect::new(pop.x + 1, pop.y + 1, pop.width - 2, pop.height - 2);
        let buf = term.backend().buffer();
        let has_ink = (inner.y..inner.bottom())
            .any(|y| (inner.x..inner.right()).any(|x| !buf[(x, y)].symbol().trim().is_empty()));
        if !has_ink {
            issues.push(format!(
                "{label}: bordered popup {pop:?} has blank interior {inner:?}"
            ));
        }
    }

    issues
}

#[test]
fn popup_geometry_hitmap_and_overlap_sweep() {
    let mut all_fixtures = fixtures();
    all_fixtures.extend(extra_sweep_fixtures());
    let mut unexpected = Vec::new();
    let mut checked = 0usize;
    for platform in [Platform::Browser, Platform::Terminal] {
        for (w, h) in SWEEP_SIZES {
            for fixture in &all_fixtures {
                checked += 1;
                unexpected.extend(sweep_popup_geometry_issues(fixture, platform, w, h));
            }
        }
    }
    assert!(
        unexpected.is_empty(),
        "popup geometry sweep checked {checked} combinations:\n{}",
        unexpected.join("\n")
    );
}
