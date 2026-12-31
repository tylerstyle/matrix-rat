//! What only a person can decide about an action: whether it belongs into a menu, and whether both
//! apps can do it. Nothing in the code shows that either was forgotten. So every action that a key
//! can be bound to stands on one side or the other here, and a new one stands on neither until
//! somebody has decided. (The others, below them in the table, have no name in the config. They
//! are what a button, a row of the settings or a line of the palette does, and come from there.)
//!
//! Steps are left out, as from the palette ([`InPalette::Never`]): a key takes one, no entry does.

use std::collections::BTreeSet;

use super::needs::{SELECTED, SITUATIONS, Seat};
use crate::action::table::{ACTIONS, ActionSpec, InPalette};
use crate::action::{Action, Pane};
use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crate::menu::Run;
use crate::modal::Modal;
use crate::platform::Platform;
use crate::ui::hit::HitId;

/// They stand in no menu, by their names in the config: neither the menu of a message nor that of
/// a room, of the space line or of the message box is about what they do.
const IN_NO_MENU: &str = "\
    quit suspend focus_sidebar focus_timeline focus_composer focus_room_filter help \
    cycle_theme toggle_sidebar search search_all space_next space_prev filter_unread \
    filter_people room_active last_room jump_to_date send_notice settings new_room \
    invite_user accept_invite decline_invite withdraw_knock start_verification close_thread \
    context_menu jump_to_unread go_to_not_sent toggle_unread mark_all_read close_chat doctor \
    decline_call \
    identity_changes accept_identity withdraw_verification sidebar_top sidebar_bottom \
    open_call go_to_new_room go_to_old_room saved_messages create_poll stickers open_pinned \
    jump_to_newest jump_to_oldest pause_audio cancel_compose compose_in_editor paste_picture \
    edit_last";

/// The terminal and the browser can both do them. What only one of them can do is named in
/// `platform.rs`.
const IN_BOTH_APPS: &str = "\
    focus_sidebar focus_timeline focus_composer focus_room_filter help cycle_theme \
    toggle_sidebar emoji attach search space_next space_prev space_info filter_unread \
    filter_people room_active last_room jump_to_date send_notice settings new_room room_info \
    leave_room invite_user accept_invite decline_invite withdraw_knock start_verification \
    close_thread context_menu jump_to_unread go_to_not_sent toggle_unread mark_all_read \
    close_chat doctor \
    archive_room decline_call identity_changes accept_identity withdraw_verification \
    sidebar_top sidebar_bottom reply edit react delete delete_with_reason copy copy_code \
    save open open_call go_to_new_room go_to_old_room open_thread jump_to_reply pin_message \
    forward_message user_info message_details save_for_later remind_me saved_messages \
    create_poll stickers open_pinned threads gallery retry_decryption jump_to_newest \
    jump_to_oldest play_audio pause_audio audio_speed newline cancel_compose edit_last";

/// The actions that are asked about.
fn asked() -> impl Iterator<Item = &'static ActionSpec> {
    let step = |spec: &&ActionSpec| spec.action.facts().palette == InPalette::Never;
    ACTIONS.iter().filter(move |spec| !step(spec))
}

/// The names of a list, of which each has to be an action's that is asked about, and stands there
/// once.
fn names(list: &'static str) -> BTreeSet<&'static str> {
    let mut names = BTreeSet::new();
    for name in list.split_whitespace() {
        let there = asked().any(|spec| spec.name == name);
        assert!(
            there,
            "engine/src/app/decided.rs: take {name} out of the list"
        );
        assert!(
            names.insert(name),
            "engine/src/app/decided.rs: {name} stands in the list twice"
        );
    }
    names
}

/// What the menus offer in all that can be the case ([`SITUATIONS`]).
fn in_a_menu() -> Vec<Action> {
    let mut offered = Vec::new();
    for (_, set_up) in SITUATIONS {
        let mut seat = Seat::new();
        set_up(&mut seat);
        // (There is something to catch up on everywhere, and a command that sums it up.)
        seat.app.set_summary_command("summary");
        for room in &mut seat.app.rooms {
            room.unread = 1;
        }
        seat.seen();
        let space = seat.app.hits.rect_of(HitId::Do(Action::SpaceNext));
        if let Some(at) = space {
            seat.app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Right),
                column: at.x,
                row: at.y,
                modifiers: KeyModifiers::NONE,
            }));
            take(&mut seat, &mut offered);
        }
        for pane in [Pane::Sidebar, Pane::Composer] {
            seat.app.set_focus(pane);
            seat.app.open_menu_by_key();
            take(&mut seat, &mut offered);
        }
        for at in 0..SELECTED {
            seat.app.set_focus(Pane::Timeline);
            seat.app.timeline.selected = Some(at);
            seat.app.open_menu_by_key();
            take(&mut seat, &mut offered);
        }
    }
    offered
}

/// Closes the menu that is open, and keeps what it offered.
fn take(seat: &mut Seat, offered: &mut Vec<Action>) {
    if let Some(Modal::Menu(menu)) = seat.app.modal.take() {
        for item in &menu.items {
            if let Some(Run::Do(action)) = item.run
                && !offered.contains(&action)
            {
                offered.push(action);
            }
        }
    }
}

#[test]
fn every_action_is_in_a_menu_or_left_out_on_purpose() {
    let (offered, left_out) = (in_a_menu(), names(IN_NO_MENU));
    let mut wrong = Vec::new();
    for spec in asked() {
        let name = spec.name;
        match (offered.contains(&spec.action), left_out.contains(name)) {
            (true, false) | (false, true) => {}
            (false, false) => wrong.push(format!(
                "`{name}` is in no menu. Does it belong into the menu of a message, a room, the \
                 space line or the message box? Then add it in engine/src/menu/entries.rs. If not, \
                 add its name to IN_NO_MENU in engine/src/app/decided.rs"
            )),
            (true, true) => wrong.push(format!(
                "`{name}` is in a menu now: take it out of IN_NO_MENU in engine/src/app/decided.rs"
            )),
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

#[test]
fn every_action_is_in_both_apps_or_named_as_of_only_one() {
    let both = names(IN_BOTH_APPS);
    let mut wrong = Vec::new();
    for spec in asked() {
        let name = spec.name;
        let of_one = [Platform::Terminal, Platform::Browser]
            .into_iter()
            .any(|platform| !spec.action.available_on(platform));
        match (of_one, both.contains(name)) {
            (true, false) | (false, true) => {}
            (false, false) => wrong.push(format!(
                "Can both the terminal and the browser do `{name}`? (The browser starts no \
                 programs, has no files and no search index.) Then add its name to IN_BOTH_APPS in \
                 engine/src/app/decided.rs. If not, add it to BROWSER_HIDDEN_ACTIONS or \
                 BROWSER_ONLY_ACTIONS in engine/src/platform.rs"
            )),
            (true, true) => wrong.push(format!(
                "engine/src/platform.rs says that only one app has `{name}`: take it out of \
                 IN_BOTH_APPS in engine/src/app/decided.rs"
            )),
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}
