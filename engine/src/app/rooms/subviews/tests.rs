use crate::app::App;
use crate::app::rooms::NO_ACCOUNT;
use crate::app::rooms::tests::{
    CHAT, ROOM, all_commands, answer, changed, click, click_on, connected, details, find, info,
    key, later_enter, member, screen, select, sent, space, summary, tell, type_text, with_info,
};
use crate::files::Source;
use crate::input::{InputEvent, KeyCode, KeyModifiers, MouseEvent, MouseEventKind};
use crate::manage::{InfoRow, RoomSetting, SettingSubview};
use crate::matrix::{
    Change, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, MemberRole, PermissionsEdit,
    RoomCategory, RoomDetails, RoomGuestAccess, RoomHistory, RoomJoinRule, RoomSummary, SyncStatus,
};
use crate::modal::Modal;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

/// "Upgrade room…": asked first (on Cancel), sent once confirmed, and the new room
/// opens when it is there while the old one leaves the list; in a bridged room it
/// is greyed with the reason and refused.
#[test]
fn upgrading_a_room_asks_first_and_then_opens_the_new_room() {
    use crate::matrix::RoomSettingsPower;
    use crate::replaced::Lineage;
    const NEW: &str = "!rats2:example.org";

    let (mut app, mut terminal, mut commands) = connected();
    app.open_room(0);
    with_info(&mut app, &mut commands);
    let upgradable = || RoomDetails {
        version: Some("10".into()),
        settings_power: RoomSettingsPower {
            can_upgrade: true,
            ..RoomSettingsPower::default()
        },
        ..details()
    };
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(upgradable())),
        },
    );
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.settings_open = true;
        i.select(InfoRow::Setting(RoomSetting::Upgrade));
    }
    let text = screen(&mut app, &mut terminal);
    find(&text, "Upgrade room…");
    find(&text, "version 10 · upgrade…");

    // Asked first; Enter on the Cancel it starts on closes the question.
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "closes this one for good");
    find(&text, "Members have to follow");
    find(&text, "[Upgrade room]");
    insta::assert_snapshot!("room_settings_upgrade_confirm", text);
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());

    // Confirmed: sent, and the popup waits for the answer.
    later_enter(&mut app);
    app.on_event(key(KeyCode::Tab));
    later_enter(&mut app);
    let request = match sent(&mut commands).as_slice() {
        [ManageCmd::Upgrade { request, room_id }] if room_id == ROOM => *request,
        other => panic!("{other:?}"),
    };
    assert!(info(&app).busy.is_some());
    // The tombstone the upgrade made may come first: the question stays.
    let mut closed = upgradable();
    closed.tombstoned = true;
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(closed)),
        },
    );
    assert!(info(&app).on_top.page().is_some());
    answer(
        &mut app,
        ManageEvent::Opened {
            request,
            result: Ok(NEW.into()),
        },
    );
    assert!(app.modal.is_none());
    // The new room opens once it is listed, and the old room leaves the list.
    let old = RoomSummary {
        lineage: Lineage {
            tombstoned: true,
            successor: Some(NEW.into()),
            ..Lineage::default()
        },
        ..summary(ROOM, "Rats", RoomCategory::Room)
    };
    let new = RoomSummary {
        lineage: Lineage {
            predecessor: Some(ROOM.into()),
            ..Lineage::default()
        },
        ..summary(NEW, "Rats", RoomCategory::Room)
    };
    app.on_matrix(MatrixEvent::Rooms(vec![
        old,
        summary(CHAT, "bob", RoomCategory::Person),
        new,
    ]));
    assert_eq!(app.room().map(|room| room.id.as_str()), Some(NEW));
    assert!(!app.rooms.iter().any(|room| room.id == ROOM));
}

/// The rows inside the upgrade's popup on `text`, without its border.
fn upgrade_rows(text: &str) -> Vec<String> {
    popup_rows(text, " Upgrade room ")
}

/// The rows inside the popup with this title on `text`, without its border.
fn popup_rows(text: &str, name: &str) -> Vec<String> {
    let lines: Vec<Vec<char>> = text.lines().map(|line| line.chars().collect()).collect();
    let (top, left) = lines
        .iter()
        .enumerate()
        .find_map(|(y, line)| {
            let title = line
                .windows(name.chars().count())
                .position(|w| w.iter().collect::<String>() == name)?;
            let left = line[..title].iter().rposition(|c| *c == '╭')?;
            Some((y, left))
        })
        .unwrap_or_else(|| panic!("no {name:?} popup:\n{text}"));
    let right = (left + 1..lines[top].len())
        .find(|x| lines[top][*x] == '╮')
        .expect("its right corner");
    let bottom = (top + 1..lines.len())
        .find(|y| lines[*y].get(left) == Some(&'╰'))
        .expect("its bottom");
    (top + 1..bottom)
        .map(|y| lines[y][left + 1..right].iter().collect())
        .collect()
}

/// All the upgrade's text is there to be read at any size, scrolled to where the
/// window is too low for it, and its buttons, status line and hint stay in view.
#[test]
fn the_upgrade_confirmation_can_be_read_whole_at_any_size() {
    use crate::matrix::RoomSettingsPower;

    const WHOLE: &str = "This makes a new room and closes this one for good. The new \
        room gets the server's current room version (this one is version 10) and this \
        room's name, topic, settings and permissions. The messages stay here. Members \
        have to follow by themselves: this room shows them the way. Bots and \
        integrations have to be added to the new room again.";
    // The marks that say there is more are not of the text.
    let words = |rows: &[String]| {
        rows.iter()
            .map(|row| row.replace(['▲', '▼', '↕'], " "))
            .collect::<Vec<_>>()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    for (width, height, scrolls) in [
        (80, 24, false),
        (41, 24, false),
        (41, 14, true),
        // One row for the text.
        (41, 7, true),
    ] {
        let (mut app, _, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        app.open_room(0);
        with_info(&mut app, &mut commands);
        answer(
            &mut app,
            ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(RoomDetails {
                    version: Some("10".into()),
                    settings_power: RoomSettingsPower {
                        can_upgrade: true,
                        ..RoomSettingsPower::default()
                    },
                    ..details()
                })),
            },
        );
        if let Some(Modal::RoomInfo(i)) = &mut app.modal {
            i.settings_open = true;
            i.select(InfoRow::Setting(RoomSetting::Upgrade));
        }
        app.on_event(key(KeyCode::Enter));
        let first = screen(&mut app, &mut terminal);
        let size = format!("{width}x{height}");
        match (width, height) {
            (80, 24) => insta::assert_snapshot!("room_settings_upgrade_confirm_80x24", first),
            (41, 24) => insta::assert_snapshot!("room_settings_upgrade_confirm_phone", first),
            _ => {}
        }
        // Walked down a row at a time: each step shows one more row of the text. Where it scrolls,
        // no row is blank below it.
        let mut rows = upgrade_rows(&first);
        let buttons = rows.iter().position(|row| row.contains("[Upgrade room]"));
        let buttons = buttons.expect("the buttons are drawn");
        let shown = if scrolls { buttons } else { buttons - 1 };
        let mut read = rows[..shown].to_vec();
        let mut steps = 0;
        loop {
            assert!(rows[buttons].contains("[Upgrade room]"), "{size}");
            assert!(rows[buttons].contains("[Cancel]"), "{size}");
            assert!(
                rows.last().unwrap().contains("The new room opens when"),
                "{size}"
            );
            if !rows[shown - 1].contains(['▼', '↕']) {
                break;
            }
            app.on_event(key(KeyCode::Down));
            rows = upgrade_rows(&screen(&mut app, &mut terminal));
            read.push(rows[shown - 1].clone());
            steps += 1;
            assert!(steps < 40, "{size}: the text does not end");
        }
        assert_eq!(words(&read), words(&[WHOLE.to_owned()]), "{size}");
        assert_eq!(steps > 0, scrolls, "{size}");
        let last = screen(&mut app, &mut terminal);
        // The hint keeps at least its way out.
        assert!(last.contains("Esc cancel"), "{size}");
        if width == 80 {
            assert!(
                last.contains("Tab switch · Enter confirm · Esc cancel"),
                "{size}"
            );
        }
        if scrolls {
            // Past the end it stays at the end; the wheel and Page Up go back.
            app.on_event(key(KeyCode::Down));
            assert_eq!(screen(&mut app, &mut terminal), last, "{size}");
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: width / 2,
                row: height / 2,
                modifiers: KeyModifiers::NONE,
            }));
            app.on_event(key(KeyCode::PageUp));
            app.on_event(key(KeyCode::PageUp));
            app.on_event(key(KeyCode::PageUp));
            let back = upgrade_rows(&screen(&mut app, &mut terminal));
            assert!(back[0].contains("This makes a new room"), "{size}");
            assert!(!back[0].contains(['▲', '↕']), "{size}");
        }
    }
}

const CHEESE: &str = "!cheese:example.org";

const MICE: &str = "!mice:example.org";

/// The details of a room of a current version whose settings are ours to change.
fn open_to_change() -> RoomDetails {
    RoomDetails {
        join_rule: Some(RoomJoinRule::Invite),
        known_rules: Some(crate::matrix::KnownRules {
            knock: true,
            restricted: true,
            knock_restricted: true,
        }),
        own_homeserver: Some("example.org".into()),
        settings_power: crate::matrix::RoomSettingsPower {
            can_join_rule: true,
            can_guests: true,
            can_history: true,
            can_aliases: true,
            ..Default::default()
        },
        ..details()
    }
}

/// Opens the room's info with `details` and its settings; the number of the request
/// for what only the server knows.
fn open_settings(
    app: &mut App,
    commands: &mut UnboundedReceiver<MatrixCmd>,
    details: RoomDetails,
) -> u64 {
    app.open_room(0);
    with_info(app, commands);
    tell(app, details);
    select(app, InfoRow::SettingsToggle);
    app.on_event(key(KeyCode::Enter));
    asked_access(commands)
}

fn asked_access(commands: &mut UnboundedReceiver<MatrixCmd>) -> u64 {
    match sent(commands).as_slice() {
        [ManageCmd::Access { request, room_id }] if room_id == ROOM => *request,
        other => panic!("not asked: {other:?}"),
    }
}

fn access(
    room_id: &str,
    request: u64,
    listed: Result<bool, String>,
    guests: Result<RoomGuestAccess, String>,
) -> ManageEvent {
    ManageEvent::Access {
        request,
        room_id: room_id.into(),
        listed,
        guests,
    }
}

#[test]
fn what_only_the_server_knows_is_asked_for_when_the_settings_open_and_old_answers_are_dropped() {
    let (mut app, mut terminal, mut commands) = connected();
    app.open_room(0);
    with_info(&mut app, &mut commands);
    tell(&mut app, open_to_change());
    select(&mut app, InfoRow::SettingsToggle);
    // Looking at the room's info alone asks nothing of the kind.
    screen(&mut app, &mut terminal);
    assert!(sent(&mut commands).is_empty());
    app.on_event(key(KeyCode::Right));
    let first = asked_access(&mut commands);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Guest access    checking…");
    find(&text, "Room directory  checking…");
    // Not known yet: nothing to change, and Enter says so.
    select(&mut app, InfoRow::Setting(RoomSetting::Directory));
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());
    find(&screen(&mut app, &mut terminal), "has not answered yet");
    // While nothing reaches it, that is why.
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
    app.on_event(key(KeyCode::Enter));
    let text = screen(&mut app, &mut terminal);
    find(&text, "The server could not be reached.");
    assert!(!text.contains("has not answered yet"), "{text}");
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    sent(&mut commands);

    // Closed and opened again before the answer: it is asked for anew.
    select(&mut app, InfoRow::SettingsToggle);
    app.on_event(key(KeyCode::Left));
    assert!(sent(&mut commands).is_empty());
    app.on_event(key(KeyCode::Right));
    let second = asked_access(&mut commands);
    assert!(second > first);
    // The older answer, and one about another room, are not for this view.
    let yes = || (Ok(true), Ok(RoomGuestAccess::CanJoin));
    let (listed, guests) = yes();
    answer(&mut app, access(ROOM, first, listed, guests));
    let (listed, guests) = yes();
    answer(&mut app, access(CHAT, second, listed, guests));
    find(
        &screen(&mut app, &mut terminal),
        "Room directory  checking…",
    );
    answer(
        &mut app,
        access(ROOM, second, Ok(false), Ok(RoomGuestAccess::Forbidden)),
    );
    let text = screen(&mut app, &mut terminal);
    find(&text, "Guest access    Forbidden");
    find(&text, "Room directory  ○ not listed");
    // Each answer counts once.
    let (listed, guests) = yes();
    answer(&mut app, access(ROOM, second, listed, guests));
    find(
        &screen(&mut app, &mut terminal),
        "Room directory  ○ not listed",
    );
}

#[test]
fn a_directory_that_cannot_be_read_says_so_and_is_asked_again() {
    let (mut app, mut terminal, mut commands) = connected();
    let request = open_settings(&mut app, &mut commands, open_to_change());
    answer(
        &mut app,
        access(
            ROOM,
            request,
            Err("Could not look: the server did not answer in time".into()),
            Ok(RoomGuestAccess::CanJoin),
        ),
    );
    select(&mut app, InfoRow::Setting(RoomSetting::Directory));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Guest access    Can join");
    find(&text, "Room directory  could not be read");
    find(&text, "the server did not answer in time · Enter to");
    app.on_event(key(KeyCode::Enter));
    let request = asked_access(&mut commands);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Room directory  checking…");
    // What is known stays meanwhile.
    find(&text, "Guest access    Can join");

    // The worker starts anew: its answer will not come, and it is asked once more.
    app.on_matrix(MatrixEvent::Error("temporary failure".into()));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        ROOM,
        "Rats",
        RoomCategory::Room,
    )]));
    let again: Vec<u64> = sent(&mut commands)
        .iter()
        .filter_map(|command| match command {
            ManageCmd::Access { request, .. } => Some(*request),
            _ => None,
        })
        .collect();
    assert_eq!(again.len(), 1);
    assert!(again[0] > request);
    assert_eq!(info(&app).guests.known(), Some(&RoomGuestAccess::CanJoin));
    answer(
        &mut app,
        access(ROOM, request, Ok(true), Ok(RoomGuestAccess::Forbidden)),
    );
    assert!(info(&app).listed.value().is_none());
    answer(
        &mut app,
        access(ROOM, again[0], Ok(false), Ok(RoomGuestAccess::CanJoin)),
    );
    assert_eq!(info(&app).listed.known(), Some(&false));
}

#[test]
fn listing_a_room_asks_first_and_taking_it_off_does_not() {
    let (mut app, mut terminal, mut commands) = connected();
    let request = open_settings(&mut app, &mut commands, open_to_change());
    let no = Ok(RoomGuestAccess::Forbidden);
    answer(&mut app, access(ROOM, request, Ok(false), no));
    select(&mut app, InfoRow::Setting(RoomSetting::Directory));

    // The question starts on Cancel, and says what listing means.
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "public in the directory of example.org");
    find(
        &text,
        "Anyone on the server can then find the room's name, topic and",
    );
    find(&text, "Who can join stays as it is.");
    // This one is encrypted.
    find(&text, "The messages stay encrypted");
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());
    // Esc leaves the question too, by the space bar it opens as well.
    app.on_event(key(KeyCode::Char(' ')));
    assert!(info(&app).on_top.page().is_some());
    app.on_event(key(KeyCode::Esc));
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());

    // Confirmed, and refused by the server: its words, and what holds is asked for.
    later_enter(&mut app);
    app.on_event(key(KeyCode::Tab));
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetListed { room_id, listed: true }] if room_id == ROOM
    ));
    find(&screen(&mut app, &mut terminal), "Asking the server…");
    changed(
        &mut app,
        Change::Listed(true),
        Err("Could not list this in the public directory: not allowed (No.)".into()),
    );
    assert!(info(&app).on_top.page().is_none());
    let text = screen(&mut app, &mut terminal);
    find(&text, "Could not list this in the public directory");
    find(&text, "not allowed (No.)");
    find(&text, "Room directory  ○ not listed");
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Info { .. }, ManageCmd::Access { .. }]
    ));

    // By mouse, and granted.
    click_on(&mut app, &mut terminal, "Room directory");
    click_on(&mut app, &mut terminal, "[List room]");
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetListed { listed: true, .. }]
    ));
    changed(&mut app, Change::Listed(true), Ok(()));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Room directory  ● listed");
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "Listed in the public directory"
    );
    // The answer from before the change comes late, and does not undo it here.
    let request = app.manage.requests;
    let no = Ok(RoomGuestAccess::Forbidden);
    answer(&mut app, access(ROOM, request, Ok(false), no));
    find(&screen(&mut app, &mut terminal), "Room directory  ● listed");

    // Taken off at once.
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetListed { listed: false, .. }]
    ));
    changed(&mut app, Change::Listed(false), Ok(()));
    find(
        &screen(&mut app, &mut terminal),
        "Room directory  ○ not listed",
    );
}

#[test]
fn a_room_listed_elsewhere_meanwhile_needs_no_confirmation_any_more() {
    let (mut app, _terminal, mut commands) = connected();
    let request = open_settings(&mut app, &mut commands, open_to_change());
    let no = || Ok(RoomGuestAccess::Forbidden);
    answer(&mut app, access(ROOM, request, Ok(false), no()));
    // Asked again while the old answer is still shown.
    app.ask_access();
    let request = asked_access(&mut commands);
    select(&mut app, InfoRow::Setting(RoomSetting::Directory));
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).on_top.page().is_some());
    answer(&mut app, access(ROOM, request, Ok(true), no()));
    assert!(info(&app).on_top.page().is_none());
    assert!(info(&app).notice.is_some());
    assert!(sent(&mut commands).is_empty());
}

#[test]
fn listing_is_left_to_the_server_which_may_refuse_someone_without_rights() {
    let (mut app, mut terminal, mut commands) = connected();
    let mut plain = open_to_change();
    plain.settings_power = Default::default();
    let request = open_settings(&mut app, &mut commands, plain);
    let no = Ok(RoomGuestAccess::Forbidden);
    answer(&mut app, access(ROOM, request, Ok(false), no));
    // The room's own settings are greyed; the server's admins may list any room.
    select(&mut app, InfoRow::Setting(RoomSetting::GuestAccess));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Guest access    Forbidden (read-only)");
    find(&text, "you do not have permission to change guest access");
    app.on_event(key(KeyCode::Down));
    let text = screen(&mut app, &mut terminal);
    find(&text, "›   Room directory  ○ not listed");
    find(&text, "The server may refuse");
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).on_top.page().is_none());
    assert!(info(&app).error.is_some());
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).error.is_none());
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::ListConfirm { focus: 2, .. })
    ));
}

#[test]
fn guest_access_is_chosen_from_the_two_there_are() {
    let (mut app, mut terminal, mut commands) = connected();
    let request = open_settings(&mut app, &mut commands, open_to_change());
    let yes = Ok(RoomGuestAccess::CanJoin);
    answer(&mut app, access(ROOM, request, Ok(false), yes));
    select(&mut app, InfoRow::Setting(RoomSetting::GuestAccess));
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "▸ Can join (current)");
    find(&text, "people without an account");
    // What it is already changes nothing.
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());

    later_enter(&mut app);
    app.on_event(key(KeyCode::Up));
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetGuestAccess {
            room_id,
            access: RoomGuestAccess::Forbidden,
        }] if room_id == ROOM
    ));
    changed(
        &mut app,
        Change::GuestAccess(RoomGuestAccess::Forbidden),
        Ok(()),
    );
    assert!(info(&app).on_top.page().is_none());
    let text = screen(&mut app, &mut terminal);
    find(&text, "Guest access    Forbidden");
    find(&text, "Guest access updated");

    // The right goes while the choice is open: so does the choice.
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_some());
    let mut weak = open_to_change();
    weak.settings_power.can_guests = false;
    tell(&mut app, weak);
    assert!(info(&app).on_top.page().is_none());
    assert!(info(&app).error.is_some());
}

/// What became of one setting is not said on the page of the next, where something is asked.
#[test]
fn a_page_opened_after_another_setting_was_changed_says_how_it_is_used() {
    let (mut app, mut terminal, mut commands) = connected();
    let mut room = open_to_change();
    room.encrypted = Some(false);
    room.settings_power.can_encrypt = true;
    room.settings_power.can_upgrade = true;
    let request = open_settings(&mut app, &mut commands, room);
    let guests = Ok(RoomGuestAccess::Forbidden);
    answer(&mut app, access(ROOM, request, Ok(false), guests));
    for (setting, hint) in [
        (RoomSetting::Encryption, "Type ENCRYPT in capitals"),
        (RoomSetting::Upgrade, "The new room opens when ready."),
        (RoomSetting::Directory, "It can be taken off again later."),
    ] {
        let other = match info(&app).guests.known() {
            Some(RoomGuestAccess::Forbidden) => (KeyCode::Down, RoomGuestAccess::CanJoin),
            _ => (KeyCode::Up, RoomGuestAccess::Forbidden),
        };
        select(&mut app, InfoRow::Setting(RoomSetting::GuestAccess));
        later_enter(&mut app);
        app.on_event(key(other.0));
        later_enter(&mut app);
        changed(&mut app, Change::GuestAccess(other.1), Ok(()));
        let news = "Guest access updated";
        assert_eq!(info(&app).notice.as_deref(), Some(news));
        select(&mut app, InfoRow::Setting(setting));
        later_enter(&mut app);
        assert!(info(&app).on_top.page().is_some(), "{hint}");
        let text = screen(&mut app, &mut terminal);
        find(&text, hint);
        app.on_event(key(KeyCode::Esc));
    }
}

/// The ids of the spaces the command lets in and no longer lets in.
fn join_rule_sent(
    commands: &mut UnboundedReceiver<MatrixCmd>,
) -> (RoomJoinRule, Vec<String>, Vec<String>) {
    match sent(commands).pop() {
        Some(ManageCmd::SetJoinRule {
            room_id,
            rule,
            add,
            remove,
        }) if room_id == ROOM => (rule, add, remove),
        other => panic!("no join rule sent: {other:?}"),
    }
}

#[test]
fn the_members_of_the_ticked_spaces_may_join() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Spaces(vec![
        space(CHEESE, "Cheese", 0),
        space(MICE, "Mice", 1),
        // Under two spaces, listed twice, chosen once.
        space(MICE, "Mice", 1),
        // A room is not let in by itself.
        space(ROOM, "Itself", 0),
    ]));
    open_settings(&mut app, &mut commands, open_to_change());
    select(&mut app, InfoRow::Setting(RoomSetting::JoinRule));
    later_enter(&mut app);
    for _ in 0..3 {
        app.on_event(key(KeyCode::Down));
    }
    find(&screen(&mut app, &mut terminal), "▸ Members of a space");
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Spaces whose members may join");
    find(&text, "▸ ○ Cheese");
    find(&text, "  ○ Cheese › Mice");
    assert!(!text.contains("Itself"), "{text}");
    assert_eq!(text.matches("› Mice").count(), 1, "{text}");
    assert!(sent(&mut commands).is_empty());

    // None ticked: nothing is sent, and it says why.
    later_enter(&mut app);
    assert!(sent(&mut commands).is_empty());
    find(
        &screen(&mut app, &mut terminal),
        crate::manage::NO_SPACE_CHOSEN,
    );
    // Esc goes back to the rules, on the one it came from, then out.
    app.on_event(key(KeyCode::Esc));
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::JoinRule { selected: 3 })
    ));
    later_enter(&mut app);

    // Both, by key and by mouse; the button saves.
    app.on_event(key(KeyCode::Char(' ')));
    click_on(&mut app, &mut terminal, "Cheese › Mice");
    let text = screen(&mut app, &mut terminal);
    find(&text, "● Cheese");
    find(&text, "▸ ● Cheese › Mice");
    click_on(&mut app, &mut terminal, "[Save]");
    let (rule, add, remove) = join_rule_sent(&mut commands);
    assert_eq!(rule, RoomJoinRule::Restricted);
    assert_eq!(add, [CHEESE, MICE]);
    assert!(remove.is_empty());
    changed(&mut app, Change::JoinRule, Ok(()));
    assert!(info(&app).on_top.page().is_none());
}

fn allowed(id: &str, name: Option<&str>) -> crate::matrix::AllowedSpace {
    crate::matrix::AllowedSpace {
        id: id.into(),
        name: name.map(str::to_owned),
    }
}

#[test]
fn a_space_the_user_is_not_in_stays_until_it_is_unticked() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Spaces(vec![
        space(CHEESE, "Cheese", 0),
        space(MICE, "Mice", 0),
    ]));
    let restricted = |spaces: Vec<crate::matrix::AllowedSpace>| {
        let mut details = open_to_change();
        details.join_rule = Some(RoomJoinRule::Restricted);
        details.allow.spaces = spaces;
        details.allow.others = 1;
        details
    };
    let theirs = || allowed("!theirs:example.org", None);
    let mice = || allowed(MICE, Some("Mice"));
    open_settings(&mut app, &mut commands, restricted(vec![theirs(), mice()]));
    let text = screen(&mut app, &mut terminal);
    // The second name has no room beside the count of the others, which stays.
    find(&text, "Members of a space · a space you are not in,… (+1)");
    select(&mut app, InfoRow::Setting(RoomSetting::JoinRule));
    later_enter(&mut app);
    find(
        &screen(&mut app, &mut terminal),
        "▸ Members of a space (current)",
    );
    later_enter(&mut app);
    // The room's own first, ticked.
    let text = screen(&mut app, &mut terminal);
    find(&text, "▸ ● a space you are not in");
    find(&text, "● Mice");
    find(&text, "○ Cheese");
    find(&text, "1 other condition stays as it is.");
    assert!(!text.contains("theirs"), "{text}");
    // As it is: nothing to save.
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());

    // Mice out, Cheese in; what the user is not in is not named, and stays.
    later_enter(&mut app);
    later_enter(&mut app);
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Char(' ')));
    // Someone else lets another space in and takes Mice out meanwhile: that is
    // followed, and what the user ticked stays so.
    let new = || allowed("!new:example.org", None);
    tell(&mut app, restricted(vec![theirs(), new()]));
    later_enter(&mut app);
    let (rule, add, remove) = join_rule_sent(&mut commands);
    assert_eq!(rule, RoomJoinRule::Restricted);
    assert_eq!(add, [CHEESE]);
    assert!(remove.is_empty(), "{remove:?}");
    changed(&mut app, Change::JoinRule, Err("Could not: no".into()));
    find(&screen(&mut app, &mut terminal), "Could not: no");
    sent(&mut commands);

    // Taken out by the user, then: that is what is sent.
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Tab));
    later_enter(&mut app);
    let (_, add, remove) = join_rule_sent(&mut commands);
    assert_eq!(add, [CHEESE]);
    assert_eq!(remove, ["!theirs:example.org"]);
    changed(&mut app, Change::JoinRule, Ok(()));

    // The right to change it goes while the spaces are open: so do they.
    later_enter(&mut app);
    later_enter(&mut app);
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::JoinSpaces { .. })
    ));
    let mut weak = restricted(vec![theirs()]);
    weak.settings_power.can_join_rule = false;
    tell(&mut app, weak);
    assert!(info(&app).on_top.page().is_none());
    find(
        &screen(&mut app, &mut terminal),
        "no longer allowed to change who can join",
    );
}

#[test]
fn a_room_version_too_old_for_a_rule_greys_it_and_says_which_one_it_needs() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Spaces(vec![space(CHEESE, "Cheese", 0)]));
    let version = |rules: Option<(bool, bool)>| {
        let mut details = open_to_change();
        details.known_rules =
            rules.map(|(restricted, knock_restricted)| crate::matrix::KnownRules {
                knock: restricted,
                restricted,
                knock_restricted,
            });
        details
    };
    open_settings(&mut app, &mut commands, version(Some((false, false))));
    select(&mut app, InfoRow::Setting(RoomSetting::JoinRule));
    app.on_event(key(KeyCode::Enter));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Knock to join · needs room version 7 or newer");
    find(&text, "Members of a space · needs room version 8 or newer");
    find(
        &text,
        "Space members or knock · needs room version 10 or newer",
    );
    // Neither by mouse nor by key, and it says why.
    click_on(&mut app, &mut terminal, "Members of a space ·");
    find(
        &screen(&mut app, &mut terminal),
        "Not possible in this room: needs room version 8 or newer.",
    );
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    find(
        &screen(&mut app, &mut terminal),
        "Not possible in this room: needs room version 10 or newer.",
    );
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::JoinRule { selected: 4 })
    ));
    assert!(sent(&mut commands).is_empty());

    // Version 8 and 9 know the one and not the other.
    tell(&mut app, version(Some((true, false))));
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("version 8 or newer"), "{text}");
    find(&text, "needs room version 10 or newer");
    // One that is not known here: neither, unless the room has it already.
    tell(&mut app, version(None));
    let text = screen(&mut app, &mut terminal);
    assert_eq!(text.matches("· unknown room version").count(), 2);
    let mut custom = version(None);
    custom.join_rule = Some(RoomJoinRule::KnockRestricted);
    custom.allow.spaces = vec![allowed(CHEESE, Some("Cheese"))];
    tell(&mut app, custom);
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::JoinSpaces {
            rule: RoomJoinRule::KnockRestricted,
            ..
        })
    ));
    find(
        &screen(&mut app, &mut terminal),
        "can join by themselves. Everyone",
    );
}

#[test]
fn a_list_of_spaces_that_is_too_long_is_shown_and_not_changed() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Spaces(vec![space(CHEESE, "Cheese", 0)]));
    let mut long = open_to_change();
    long.join_rule = Some(RoomJoinRule::Restricted);
    long.allow.locked = Some(crate::matrix::AllowLock::TooLong);
    open_settings(&mut app, &mut commands, long.clone());
    select(&mut app, InfoRow::Setting(RoomSetting::JoinRule));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Members of a space · too many to show (read-only)");
    find(&text, "is too long to be changed");
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).on_top.page().is_none());
    assert!(info(&app).error.is_some());

    // Left over under a plain rule, it only stands in the way of the rules that use it.
    long.join_rule = Some(RoomJoinRule::Invite);
    tell(&mut app, long);
    app.on_event(key(KeyCode::Enter));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Members of a space · its list of spaces is too long");
    click_on(&mut app, &mut terminal, "Members of a space ·");
    assert!(sent(&mut commands).is_empty());
    click_on(&mut app, &mut terminal, "Knock to join");
    assert_eq!(
        join_rule_sent(&mut commands),
        (RoomJoinRule::Knock, Vec::new(), Vec::new())
    );
    changed(&mut app, Change::JoinRule, Ok(()));

    // Grown too long while the spaces are being ticked: they go, and say why.
    tell(&mut app, open_to_change());
    select(&mut app, InfoRow::Setting(RoomSetting::JoinRule));
    app.on_event(key(KeyCode::Enter));
    click_on(&mut app, &mut terminal, "Members of a space");
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::JoinSpaces { .. })
    ));
    let mut grown = open_to_change();
    grown.allow.locked = Some(crate::matrix::AllowLock::TooLong);
    tell(&mut app, grown);
    assert!(info(&app).on_top.page().is_none());
    assert_eq!(
        info(&app).error.as_deref(),
        Some(crate::matrix::AllowLock::TooLong.reason())
    );
}

/// The new views at the sizes that matter: whole at 80×24, and on a phone (upright,
/// and lying with little height) with their buttons, status line and hint in view.
#[test]
fn the_access_settings_fit_and_scroll_in_a_small_window() {
    for (width, height) in [(80, 24), (41, 24), (41, 14)] {
        let size = format!("{width}x{height}");
        let snap = |name: &str| format!("room_access_{name}_{size}");
        let (mut app, _, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let spaces: Vec<_> = (1..=30)
            .map(|n| {
                let name = format!("Space number {n} with quite a long name to it, 猫 and all");
                space(&format!("!s{n}:example.org"), &name, 0)
            })
            .collect();
        app.on_matrix(MatrixEvent::Spaces(spaces));
        let mut details = open_to_change();
        details.join_rule = Some(RoomJoinRule::KnockRestricted);
        details.allow.spaces = vec![allowed("!theirs:example.org", None)];
        details.allow.others = 2;
        details.known_rules = Some(crate::matrix::KnownRules {
            knock: true,
            restricted: false,
            knock_restricted: false,
        });
        let request = open_settings(&mut app, &mut commands, details);
        let no = Ok(RoomGuestAccess::Forbidden);
        answer(&mut app, access(ROOM, request, Ok(false), no));

        // The question before listing, read to its end.
        select(&mut app, InfoRow::Setting(RoomSetting::Directory));
        insta::assert_snapshot!(snap("rows"), screen(&mut app, &mut terminal));
        app.on_event(key(KeyCode::Enter));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!(snap("listing"), text);
        let mut seen = popup_rows(&text, " Public directory ");
        for _ in 0..20 {
            app.on_event(key(KeyCode::Down));
            let rows = popup_rows(&screen(&mut app, &mut terminal), " Public directory ");
            assert!(rows.iter().any(|row| row.contains("[Cancel]")), "{size}");
            seen.extend(rows);
        }
        for word in ["example.org", "picture", "everyone", "encrypted;"] {
            assert!(seen.iter().any(|row| row.contains(word)), "{size}: {word}");
        }
        assert!(screen(&mut app, &mut terminal).contains("Esc cancel"));
        app.on_event(key(KeyCode::Esc));

        // Every rule can be reached, also where they do not all fit.
        select(&mut app, InfoRow::Setting(RoomSetting::JoinRule));
        app.on_event(key(KeyCode::Enter));
        insta::assert_snapshot!(snap("rules"), screen(&mut app, &mut terminal));
        for rule in RoomJoinRule::EDITABLE {
            app.on_event(key(KeyCode::Down));
            let text = screen(&mut app, &mut terminal);
            assert!(text.contains("▸ "), "{size} {rule:?}: {text}");
        }
        assert!(matches!(
            info(&app).on_top.page(),
            Some(SettingSubview::JoinRule { selected: 4 })
        ));

        // The spaces: from the first to the last, with everything around them.
        app.on_event(key(KeyCode::Enter));
        insta::assert_snapshot!(snap("spaces"), screen(&mut app, &mut terminal));
        for n in 1..=30 {
            app.on_event(key(KeyCode::Down));
            let text = screen(&mut app, &mut terminal);
            find(&text, &format!("▸ ○ Space number {n} "));
            find(&text, "[Save]");
            find(&text, "[Back]");
            find(&text, "Esc back");
            find(&text, "At least one space is needed");
        }
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Char(' ')));
        let text = screen(&mut app, &mut terminal);
        find(&text, "▸ ● Space number 30 ");
        // The wheel moves along the list too.
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: width / 2,
            row: height / 2,
            modifiers: KeyModifiers::NONE,
        }));
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("▸ ● Space number 30 "), "{size}: {text}");
        assert!(sent(&mut commands).is_empty());
    }
}

#[test]
fn the_demo_shows_the_access_settings_and_changes_nothing() {
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    app.on_event(key(KeyCode::F(4)));
    select(&mut app, InfoRow::SettingsToggle);
    app.on_event(key(KeyCode::Enter));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Guest access    Forbidden (read-only)");
    find(&text, "Room directory  ○ not listed");
    select(&mut app, InfoRow::Setting(RoomSetting::Directory));
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    find(&screen(&mut app, &mut terminal), NO_ACCOUNT);
    assert_eq!(info(&app).listed.known(), Some(&false));
}

/// Just after joining, the room's permissions may not have arrived: the upgrade is
/// greyed with that reason (not the lack of rights) until they do.
#[test]
fn an_upgrade_waits_for_the_rooms_permissions_to_arrive() {
    use crate::matrix::RoomSettingsPower;

    let (mut app, mut terminal, mut commands) = connected();
    app.open_room(0);
    with_info(&mut app, &mut commands);
    let arrived = || RoomDetails {
        version: Some("10".into()),
        settings_power: RoomSettingsPower {
            can_upgrade: true,
            ..RoomSettingsPower::default()
        },
        ..details()
    };
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(RoomDetails {
                settings_power: RoomSettingsPower::default(),
                permissions_pending: true,
                ..arrived()
            })),
        },
    );
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.settings_open = true;
        i.select(InfoRow::Setting(RoomSetting::Upgrade));
    }
    let text = screen(&mut app, &mut terminal);
    find(&text, "version 10 (loading…)");
    find(&text, "have not arrived yet");
    assert!(!text.contains("permission to upgrade"), "{text}");
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).on_top.page().is_none());
    assert_eq!(
        info(&app).error.as_deref(),
        Some(crate::manage::PERMISSIONS_NOT_YET)
    );
    assert!(sent(&mut commands).is_empty());
    // Arrived: it can be done.
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(arrived())),
        },
    );
    let text = screen(&mut app, &mut terminal);
    find(&text, "version 10 · upgrade…");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::UpgradeConfirm { .. })
    ));
}

#[test]
fn a_bridged_room_is_not_upgraded_from_its_info() {
    use crate::matrix::RoomSettingsPower;

    let (mut app, mut terminal, mut commands) = connected();
    app.open_room(0);
    with_info(&mut app, &mut commands);
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(RoomDetails {
                version: Some("10".into()),
                settings_power: RoomSettingsPower {
                    can_upgrade: true,
                    ..RoomSettingsPower::default()
                },
                ..details()
            })),
        },
    );
    // Found to be bridged while the info is open.
    app.on_matrix(MatrixEvent::RoomBridges {
        room_id: ROOM.into(),
        networks: vec!["Signal".into()],
    });
    assert!(info(&app).bridged);
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.settings_open = true;
        i.select(InfoRow::Setting(RoomSetting::Upgrade));
    }
    let text = screen(&mut app, &mut terminal);
    find(&text, "version 10 (bridged)");
    find(&text, "A bridged room can't be upgraded here.");
    app.on_event(key(KeyCode::Enter));
    assert!(info(&app).on_top.page().is_none());
    assert_eq!(
        info(&app).error.as_deref(),
        Some(crate::manage::BRIDGED_NO_UPGRADE)
    );
    assert!(sent(&mut commands).is_empty());
    // Opened again later, the room's bridges are known at once.
    app.close_manage();
    app.on_event(key(KeyCode::F(4)));
    assert!(info(&app).bridged);
    // Found bridged while the upgrade is being confirmed: withdrawn, and said why.
    app.on_matrix(MatrixEvent::RoomBridges {
        room_id: ROOM.into(),
        networks: Vec::new(),
    });
    assert!(!info(&app).bridged);
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.set_details(RoomDetails {
            version: Some("10".into()),
            settings_power: RoomSettingsPower {
                can_upgrade: true,
                ..RoomSettingsPower::default()
            },
            ..details()
        });
        i.settings_open = true;
        i.select(InfoRow::Setting(RoomSetting::Upgrade));
    }
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::UpgradeConfirm { .. })
    ));
    app.on_matrix(MatrixEvent::RoomBridges {
        room_id: ROOM.into(),
        networks: vec!["Signal".into()],
    });
    assert!(info(&app).on_top.page().is_none());
    assert_eq!(
        info(&app).error.as_deref(),
        Some(crate::manage::BRIDGED_NO_UPGRADE)
    );
}

#[test]
fn room_settings_toggle_all_views_and_guards() {
    use crate::matrix::{RoomPermissions, RoomSettingsPower};

    let (mut app, mut terminal, mut commands) = connected();
    app.open_room(0);
    app.on_event(key(KeyCode::F(4)));
    all_commands(&mut commands);

    let full_power = RoomSettingsPower {
        can_join_rule: true,
        can_history: true,
        can_guests: true,
        can_encrypt: true,
        can_avatar: true,
        can_aliases: true,
        can_permissions: true,
        can_upgrade: true,
    };
    let base_details = || RoomDetails {
        name: "Rats".into(),
        joined: 2,
        encrypted: Some(false),
        direct: false,
        join_rule: Some(RoomJoinRule::Invite),
        history_visibility: Some(RoomHistory::Invited),
        canonical_alias: Some("#main:example.org".into()),
        alt_aliases: vec!["#alt:example.org".into()],
        local_aliases: vec!["#main:example.org".into(), "#local:example.org".into()],
        own_homeserver: Some("example.org".into()),
        own_power_level: 100,
        settings_power: full_power,
        permissions: RoomPermissions {
            send_messages: 0,
            invite: 0,
            kick: 50,
            ban: 50,
            redact: 50,
            change_settings: 50,
            power_levels_event_level: 50,
            explicit_power_levels_rule: false,
        },
        members: vec![member("me", MemberRole::Admin, false)],
        ..RoomDetails::default()
    };

    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(base_details())),
    }));

    // Collapsed by default right above Members.
    let text = screen(&mut app, &mut terminal);
    find(&text, "▸ Room settings");
    assert!(!info(&app).settings_open);

    // Expand with Enter / Space / Right, collapse with Left.
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::SettingsToggle);
    }
    app.on_event(key(KeyCode::Right));
    assert!(info(&app).settings_open);
    let text = screen(&mut app, &mut terminal);
    find(&text, "▾ Room settings");
    find(&text, "Who can join");
    find(&text, "Permissions");
    insta::assert_snapshot!("room_info_settings_expanded", text);

    app.on_event(key(KeyCode::Left));
    assert!(!info(&app).settings_open);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(info(&app).settings_open);
    // Each time they open, what only the server knows is asked for.
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Access { request: first, room_id }, ManageCmd::Access { request: second, .. }]
            if room_id == ROOM && first < second
    ));

    // 1. Join rule picker.
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::JoinRule));
    }
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Who can join");
    find(&text, "Invite only (current)");
    app.on_event(key(KeyCode::Down));
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetJoinRule {
            room_id,
            rule: RoomJoinRule::Knock,
            add,
            remove,
        }] if room_id == ROOM && add.is_empty() && remove.is_empty()
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::JoinRule,
        result: Ok(()),
    }));
    assert!(info(&app).on_top.page().is_none());

    // A private (or unknown) join rule is clearly read-only and refuses editing.
    let mut private = base_details();
    private.join_rule = Some(RoomJoinRule::Private);
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(private)),
    }));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Private (read-only)");
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::JoinRule));
    }
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(info(&app).error.is_some());

    // Restore editable details.
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(base_details())),
    }));

    // 2. History visibility shows prominent warning about future messages.
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::History));
    }
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "WARNING:");
    find(&text, "only affects future");
    find(&text, "messages.");
    insta::assert_snapshot!("room_settings_history_warning", text);
    app.on_event(key(KeyCode::Down));
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetHistoryVisibility {
            room_id,
            visibility: RoomHistory::Joined
        }] if room_id == ROOM
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::HistoryVisibility,
        result: Ok(()),
    }));

    // 3. Encryption requires exact ENCRYPT confirmation and cannot be turned off once on.
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Encryption));
    }
    later_enter(&mut app);
    type_text(&mut app, "encrypt");
    later_enter(&mut app);
    assert!(sent(&mut commands).is_empty());
    let text = screen(&mut app, &mut terminal);
    find(&text, "Type ENCRYPT in capitals");
    for _ in 0..7 {
        app.on_event(key(KeyCode::Backspace));
    }
    type_text(&mut app, "ENCRYPT");
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::EnableEncryption { room_id }] if room_id == ROOM
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::EnableEncryption,
        result: Ok(()),
    }));
    let mut enc_on = base_details();
    enc_on.encrypted = Some(true);
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(enc_on)),
    }));
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Encryption));
    }
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    let text = screen(&mut app, &mut terminal);
    find(&text, "on · cannot be turned off");

    // 4. Room picture: shared Tab completion + dropped file paste + upload + remove.
    let pic_dir =
        std::env::temp_dir().join(format!("matrix-rat-room-pic-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&pic_dir);
    std::fs::create_dir_all(&pic_dir).unwrap();
    let pic_file = pic_dir.join("room-crest.png");
    let mut png_bytes = Vec::new();
    crate::images::demo_picture(32, 20)
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    std::fs::write(&pic_file, &png_bytes).unwrap();

    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Picture));
    }
    later_enter(&mut app);
    let prefix = pic_dir.join("room-cr").display().to_string();
    type_text(&mut app, &prefix);
    app.on_event(key(KeyCode::Tab));
    if let Some(SettingSubview::Picture { path, .. }) = info(&app).on_top.page() {
        assert_eq!(path.as_str(), pic_file.display().to_string());
    } else {
        panic!("expected Picture subview");
    }
    app.on_event(key(KeyCode::Esc));

    // Drag-and-drop paste fills path and sets ready notice even if non-empty.
    later_enter(&mut app);
    let pasted = format!("'{}'\n", pic_file.display());
    app.on_event(InputEvent::Paste(pasted));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Image file ready");
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetRoomAvatar { room_id, source: Source::Path(path), .. }]
            if room_id == ROOM && path == &pic_file
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::RoomAvatar,
        result: Ok(()),
    }));

    // Mid-edit permission withdrawal closes Picture subview.
    later_enter(&mut app);
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::Picture { .. })
    ));
    let mut no_pic = base_details();
    no_pic.settings_power.can_avatar = false;
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(no_pic)),
    }));
    assert!(info(&app).on_top.page().is_none());
    assert!(info(&app).error.is_some());

    // Remove existing picture.
    let mut has_pic = base_details();
    has_pic.avatar_url = Some("mxc://example.org/pic".into());
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(has_pic)),
    }));
    app.after_a_pause();
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Picture));
    }
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    let rem_btn = find(&text, "[Remove picture]");
    app.on_event(click(rem_btn.0 + 1, rem_btn.1));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::RemoveRoomAvatar { room_id }] if room_id == ROOM
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::RemoveRoomAvatar,
        result: Ok(()),
    }));
    let _ = std::fs::remove_dir_all(&pic_dir);

    // 5. Addresses subview: create local, publish alt, make main, unpublish, delete confirm.
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(base_details())),
    }));
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Addresses));
    }
    later_enter(&mut app);
    type_text(&mut app, "extra");
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::CreateLocalAlias { room_id, alias }]
            if room_id == ROOM && alias == "#extra:example.org"
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::CreateLocalAlias,
        result: Ok(()),
    }));
    // Stays open on Addresses and clears input.
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::Addresses { .. })
    ));

    // Publish input as alt.
    type_text(&mut app, "fresh-alt");
    let text = screen(&mut app, &mut terminal);
    let pub_btn = find(&text, "[Publish alt]");
    app.on_event(click(pub_btn.0 + 1, pub_btn.1));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetAddresses {
            room_id,
            canonical: Some(main),
            alt_aliases
        }] if room_id == ROOM
            && main == "#main:example.org"
            && *alt_aliases == ["#alt:example.org", "#fresh-alt:example.org"]
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::Addresses,
        result: Ok(()),
    }));

    // Select row 2 (`#local:example.org`) and promote via Make main; then Unpublish row 1.
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    let text = screen(&mut app, &mut terminal);
    let mk = find(&text, "[Make main]");
    app.on_event(click(mk.0 + 1, mk.1));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetAddresses {
            room_id,
            canonical: Some(main),
            alt_aliases
        }] if room_id == ROOM
            && main == "#local:example.org"
            && *alt_aliases == ["#alt:example.org", "#main:example.org"]
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::Addresses,
        result: Ok(()),
    }));

    // Two-step delete confirmation for local alias, Esc cancels only confirm first.
    let text = screen(&mut app, &mut terminal);
    let del = find(&text, "[Delete local]");
    app.on_event(click(del.0 + 1, del.1));
    assert!(sent(&mut commands).is_empty());
    let text = screen(&mut app, &mut terminal);
    find(&text, "Delete local #local:example.org?");
    app.on_event(key(KeyCode::Esc));
    assert!(matches!(
        info(&app).on_top.page(),
        Some(SettingSubview::Addresses { .. })
    ));
    assert_eq!(app.window_asks(), None);
    let text = screen(&mut app, &mut terminal);
    let del = find(&text, "[Delete local]");
    app.on_event(click(del.0 + 1, del.1));
    let text = screen(&mut app, &mut terminal);
    let del2 = find(&text, "[Delete local]");
    app.clicks_apart();
    app.on_event(click(del2.0 + 1, del2.1));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::DeleteLocalAlias { room_id, alias }]
            if room_id == ROOM && alias == "#local:example.org"
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::DeleteLocalAlias,
        result: Ok(()),
    }));
    app.on_event(key(KeyCode::Esc));
    assert!(info(&app).on_top.page().is_none());

    // 6. Direct chat toggle via Space.
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Direct));
    }
    app.on_event(key(KeyCode::Char(' ')));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetDirect {
            room_id,
            direct: true
        }] if room_id == ROOM
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::Direct(true),
        result: Ok(()),
    }));

    // 7. Permissions subview: level cap guard for moderator (50) and save for admin (100).
    let mut mod_details = base_details();
    mod_details.own_power_level = 50;
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(mod_details)),
    }));
    if let Some(Modal::RoomInfo(i)) = &mut app.modal {
        i.select(InfoRow::Setting(RoomSetting::Permissions));
    }
    later_enter(&mut app);
    // Move to Invite -> Moderator (50), then Ban (row 3) -> Right tries 100 -> live error & blocked save.
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Right));
    let text = screen(&mut app, &mut terminal);
    find(&text, "above your own level (50)");
    later_enter(&mut app);
    assert!(sent(&mut commands).is_empty());
    app.on_event(key(KeyCode::Esc));

    // Admin (100) changes Invite to Moderator (50), snapshots, and saves.
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(base_details())),
    }));
    later_enter(&mut app);
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Right));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("room_settings_permissions", text);
    // Another admin changes one meanwhile: it was not changed in this window.
    let mut meanwhile = base_details();
    meanwhile.permissions.ban = 75;
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(meanwhile)),
    }));
    let opened = base_details().permissions;
    let edit = PermissionsEdit {
        shown: opened,
        next: RoomPermissions {
            invite: 50,
            ..opened
        },
    };
    later_enter(&mut app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetPermissions {
            room_id,
            edit: sent
        }] if room_id == ROOM && *sent == edit
    ));
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Done {
        room_id: ROOM.into(),
        change: Change::Permissions,
        result: Ok(()),
    }));
    assert!(info(&app).on_top.page().is_none());

    // Read-only permissions view when can_permissions is false.
    let mut plain_member = base_details();
    plain_member.settings_power = RoomSettingsPower::default();
    plain_member.own_power_level = 0;
    app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
        room_id: ROOM.into(),
        result: Ok(Box::new(plain_member)),
    }));
    later_enter(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Read-only: you do not have permission");
    later_enter(&mut app);
    assert!(info(&app).on_top.page().is_none());
    assert!(sent(&mut commands).is_empty());
}
