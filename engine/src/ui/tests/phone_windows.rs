//! Windows, toasts and notices on the screen of a phone, upright and on its side, mostly with its
//! keyboard open: what wraps, what is cut and can be tapped to be read whole, and what stays in
//! sight.

use super::*;

#[test]
fn phone_narrow_popups_failed_send_toast_and_room_info_snapshots() {
    use crate::manage::{InfoPopup, InfoRow};
    use crate::matrix::{RoomDetails, RoomMember};
    use crate::modal::Modal;
    use crate::model::{Message, MsgKind, SendState};

    // Shrunk phone height (41x23, soft keyboard up) with Command palette open
    // over chat — key bar stays directly above "3 Message", box keeps its bottom border.
    let mut pal_app = App::demo();
    pal_app.set_platform(crate::platform::Platform::Browser);
    pal_app.set_key_bar(true);
    pal_app.perform(Action::OpenPalette);
    insta::assert_snapshot!("phone_keybar_palette_41x23", render(&mut pal_app, 41, 23));

    // Failed send reason wraps onto further rows inside the message at 40 cols,
    // in both terminal and browser.
    let make_failed_app = |browser: bool| {
        let mut app = App::demo();
        if browser {
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
        }
        let room = &mut app.rooms[app.active];
        room.messages.push(Message {
            id: "local-fail-40".into(),
            sender: "you".into(),
            body: "Did this reach the server?".into(),
            time: "10:15".into(),
            day: "Today".into(),
            own: true,
            kind: MsgKind::Text,
            state: SendState::Failed,
            send_error: Some("the server could not be reached".into()),
            ..Message::default()
        });
        app
    };
    insta::assert_snapshot!(
        "failed_send_wraps_40_terminal",
        render(&mut make_failed_app(false), 40, 20)
    );
    insta::assert_snapshot!(
        "failed_send_wraps_40_browser",
        render(&mut make_failed_app(true), 40, 20)
    );

    // Toast at 41 columns gets the whole status line (theme label gives way)
    // and wraps to a second row when it still does not fit, in both terminal and browser.
    let make_toast_app = |browser: bool, text: &str| {
        let mut app = App::demo();
        if browser {
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
        }
        app.toast = Some((text.to_owned(), crate::time::Instant::now()));
        app
    };
    insta::assert_snapshot!(
        "toast_41_terminal",
        render(
            &mut make_toast_app(false, "Notifications: blocked in browser"),
            41,
            23
        )
    );
    insta::assert_snapshot!(
        "toast_41_browser",
        render(
            &mut make_toast_app(true, "Notifications: blocked in browser"),
            41,
            23
        )
    );
    insta::assert_snapshot!(
        "toast_wrapped_41_terminal",
        render(
            &mut make_toast_app(
                false,
                "Notifications: blocked by browser; allow them in site settings"
            ),
            41,
            23
        )
    );
    insta::assert_snapshot!(
        "toast_wrapped_41_browser",
        render(
            &mut make_toast_app(
                true,
                "Notifications: blocked by browser; allow them in site settings"
            ),
            41,
            23
        )
    );

    // Room info's Leave hint wraps at 41 columns with "↓ more" keeping its
    // own place at the bottom-right, in both terminal and browser.
    let make_room_info_app = |browser: bool| {
        let mut app = App::demo();
        if browser {
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
        }
        let room = app.rooms[app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(RoomDetails {
            members: [
                "alice", "bob", "carol", "dave", "erin", "frank", "grace", "heidi",
            ]
            .into_iter()
            .map(|name| RoomMember {
                user_id: format!("@{name}:example.org"),
                name: name.to_owned(),
                ..RoomMember::default()
            })
            .collect(),
            ..RoomDetails::default()
        });
        info.selected = info
            .rows()
            .iter()
            .position(|r| *r == InfoRow::Leave)
            .expect("Leave row");
        info.reveal = true;
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        app
    };
    insta::assert_snapshot!(
        "room_info_leave_hint_41_terminal",
        render(&mut make_room_info_app(false), 41, 23)
    );
    insta::assert_snapshot!(
        "room_info_leave_hint_41_browser",
        render(&mut make_room_info_app(true), 41, 23)
    );

    // Status-line notices ("⚠ set up encryption") get the whole line at 41
    // columns instead of being cut off by "F3 rat-dark", and wrap onto a second row
    // when even the full line is too narrow.
    let make_notice_app = |browser: bool| {
        use crate::matrix::{DeviceTrust, Identity, MatrixEvent, Security, SyncStatus};
        let mut app = App::demo();
        app.user_id = Some("@me:example.org".into());
        app.sync = Some(SyncStatus::Synced);
        app.on_matrix(MatrixEvent::Security(Security {
            device: DeviceTrust::Unverified,
            identity: Identity::Missing,
            ..Security::default()
        }));
        if browser {
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
        }
        app
    };
    let mut notice_term = make_notice_app(false);
    insta::assert_snapshot!(
        "status_notice_41_terminal",
        render(&mut notice_term, 41, 23)
    );
    assert!(
        notice_term
            .hits
            .rect_of(super::HitId::Do(Action::StartVerification))
            .is_some(),
        "uncut status notice must stay clickable"
    );
    let mut notice_web = make_notice_app(true);
    insta::assert_snapshot!("status_notice_41_browser", render(&mut notice_web, 41, 23));
    assert!(
        notice_web
            .hits
            .rect_of(super::HitId::Do(Action::StartVerification))
            .is_some(),
        "uncut browser status notice must stay clickable"
    );
    // Ultra-narrow width forces the notice to wrap onto two status rows, both clickable.
    let mut notice_wrapped = make_notice_app(false);
    let wrapped_view = render(&mut notice_wrapped, 18, 12);
    assert_eq!(super::status::height(&notice_wrapped, 18, 12), 2);
    assert!(wrapped_view.contains("⚠ set up"));
    assert!(wrapped_view.contains("encryption"));
    assert_eq!(
        notice_wrapped.hits.at(2, 10),
        Some(super::HitId::Do(Action::StartVerification))
    );
    assert_eq!(
        notice_wrapped.hits.at(2, 11),
        Some(super::HitId::Do(Action::StartVerification))
    );

    // One-line fields scroll horizontally with the caret and show `…` where
    // text is hidden — login form at 41 columns with a 40-char Homeserver address and
    // the caret at the end, in both terminal and browser.
    let make_login_scroll_app = |browser: bool| {
        let mut app = App::demo();
        if browser {
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
        }
        let mut form = crate::modal::LoginForm::new(None);
        let addr = "https://local-homeserver.example.org:443";
        assert_eq!(addr.len(), 40);
        form.homeserver.set(addr);
        app.modal = Some(Modal::Login(form));
        app
    };
    let mut login_term = make_login_scroll_app(false);
    let login_term_view = render(&mut login_term, 41, 23);
    assert!(login_term_view.contains("…rver.example.org:443"));
    insta::assert_snapshot!("login_homeserver_scroll_41_terminal", login_term_view);

    let mut login_web = make_login_scroll_app(true);
    let login_web_view = render(&mut login_web, 41, 23);
    assert!(login_web_view.contains("…rver.example.org:443"));
    insta::assert_snapshot!("login_homeserver_scroll_41_browser", login_web_view);
}

#[test]
fn phone_short_popups_keybar_paste_toast_popup_and_room_info_scroll() {
    use super::HitId;
    use crate::devices::{ImportForm, KeysPopup, KeysStage, SessionStage, SessionsPopup, SignOut};
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        ShellCommand,
    };
    use crate::keybar::BarKey;
    use crate::manage::InfoPopup;
    use crate::matrix::{RoomDetails, RoomMember};
    use crate::modal::{LoginForm, Modal, RecoveryForm};

    let click = |app: &mut App, x: u16, y: u16| {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }));
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }));
    };

    // 100x8 landscape + Gboard (palette draws in rows 0..6, key bar directly
    // above status line, message box hidden under popup) and 41x12 portrait + Gboard
    // with a 6-line draft (composer shrinks to 3 rows so palette fits above key bar).
    let mut pal_100x8 = App::demo();
    pal_100x8.set_platform(crate::platform::Platform::Browser);
    pal_100x8.set_key_bar(true);
    pal_100x8.perform(Action::OpenPalette);
    let view_100x8 = render(&mut pal_100x8, 100, 8);
    assert!(
        view_100x8.contains("Command palette"),
        "palette must draw visibly at 100x8:\n{view_100x8}"
    );
    insta::assert_snapshot!("phone_keybar_palette_100x8", view_100x8);

    let mut pal_41x12 = App::demo();
    pal_41x12.set_platform(crate::platform::Platform::Browser);
    pal_41x12.set_key_bar(true);
    pal_41x12
        .composer
        .insert("row 1\nrow 2\nrow 3\nrow 4\nrow 5\nrow 6");
    pal_41x12.perform(Action::OpenPalette);
    let view_41x12 = render(&mut pal_41x12, 41, 12);
    assert!(
        view_41x12.contains("Command palette"),
        "palette must draw visibly at 41x12 even with 6-line draft:\n{view_41x12}"
    );
    insta::assert_snapshot!("phone_keybar_palette_41x12", view_41x12);

    // Room info with members_loading while the last row is selected keeps the
    // selected last row visible above the wrapped hint across repeated frames.
    let mut ri_app = App::demo();
    ri_app.set_platform(crate::platform::Platform::Browser);
    ri_app.set_key_bar(true);
    let room = ri_app.rooms[ri_app.active].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.details = Some(RoomDetails {
        members_loading: true,
        members: ["alice", "bob", "carol", "dave", "erin", "frank"]
            .into_iter()
            .map(|name| RoomMember {
                user_id: format!("@{name}:example.org"),
                name: name.to_owned(),
                ..RoomMember::default()
            })
            .collect(),
        ..RoomDetails::default()
    });
    let last_idx = info.rows().len() - 1;
    info.selected = last_idx;
    info.reveal = true;
    ri_app.modal = Some(Modal::RoomInfo(Box::new(info)));
    for pass in 0..3 {
        let rendered = render(&mut ri_app, 41, 16);
        assert!(
            rendered.contains("› frank"),
            "pass {pass}: selected last row (frank) must not be covered by hint:\n{rendered}"
        );
        let Modal::RoomInfo(cur) = ri_app.modal.as_ref().unwrap() else {
            unreachable!()
        };
        assert!(
            cur.scroll > 0,
            "pass {pass}: info.scroll must be stored and non-zero for last row"
        );
    }

    // Completion popup open state is exposed for coarse-pointer Enter routing
    // and Enter accepts the completion.
    let mut comp_app = App::demo();
    comp_app.set_platform(crate::platform::Platform::Browser);
    assert!(!comp_app.completion_open());
    comp_app.on_event(InputEvent::Edit {
        text: "@al".into(),
        cursor: 3,
    });
    assert!(
        comp_app.completion_open(),
        "typing @al in composer opens mention completion"
    );
    comp_app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    assert!(!comp_app.completion_open());
    assert!(
        comp_app.composer.text().contains("alice"),
        "Enter must accept completion, got {:?}",
        comp_app.composer.text()
    );

    // Tapping empty space or dimmed Paste on the key bar band never closes Help.
    let mut help_app = App::demo();
    help_app.set_platform(crate::platform::Platform::Browser);
    help_app.set_key_bar(true);
    help_app.help_open = true;
    // At 41 cols, tapping the inert dimmed Pst on the right must be Overlay and not close Help.
    let _ = render(&mut help_app, 41, 23);
    let esc_r41 = help_app
        .hits
        .rect_of(HitId::KeyBar(BarKey::Esc))
        .expect("esc key rect");
    assert_eq!(help_app.hits.at(39, esc_r41.y + 1), Some(HitId::Overlay));
    click(&mut help_app, 39, esc_r41.y + 1);
    assert!(help_app.help_open);
    // At 66 cols (one-pane, wider than the 60-col full bar), tapping empty space between →
    // and flush-right Paste must also be Overlay and never close Help.
    help_app.sidebar.hidden = true;
    let _ = render(&mut help_app, 66, 23);
    let right_rect = help_app
        .hits
        .rect_of(HitId::KeyBar(BarKey::Right))
        .expect("right arrow key rect");
    let empty_x = right_rect.right() + 2;
    assert!(empty_x < 66 - 5, "left of Paste");
    assert_eq!(
        help_app.hits.at(empty_x, right_rect.y + 1),
        Some(HitId::Overlay),
        "empty space on key bar row must be Overlay, not Backdrop"
    );
    click(&mut help_app, empty_x, right_rect.y + 1);
    assert!(
        help_app.help_open,
        "tapping empty space on key bar row must not dismiss Help"
    );

    // On phone layout (`key_bar = true`), an overflowing toast stays 1 row with
    // trailing `…`, keeps the composer/keybar unshifted, and opens a full-text popup
    // when tapped.
    let long_toast = "Notifications: blocked by browser; allow them in site settings";
    let mut toast_app = App::demo();
    toast_app.set_platform(crate::platform::Platform::Browser);
    toast_app.set_key_bar(true);
    toast_app.toast = Some((long_toast.to_owned(), crate::time::Instant::now()));
    let toast_view = render(&mut toast_app, 41, 23);
    assert_eq!(super::status::height(&toast_app, 41, 23), 1);
    assert!(
        toast_view.contains('…'),
        "overflowing phone toast must end with ellipsis:\n{toast_view}"
    );
    let td = toast_app
        .hits
        .rect_of(HitId::ToastDetails)
        .expect("truncated phone toast must register ToastDetails hit");
    click(&mut toast_app, td.x + 2, td.y);
    assert!(
        matches!(toast_app.modal, Some(Modal::Toast(_))),
        "tapping truncated phone toast opens Modal::Toast"
    );
    let popup_view = render(&mut toast_app, 41, 23);
    assert!(popup_view.contains("allow them in site settings"));
    insta::assert_snapshot!("toast_popup_41_browser", popup_view);
    toast_app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
    assert!(toast_app.modal.is_none());

    // Paste key on phone key bar at 41 and 36 cols ("Pst" at both) for
    // Recovery key (secret), plus clipboard read -> paste routing into all secret and
    // text targets and error toast on failed read.
    let make_recovery_app = || {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.modal = Some(Modal::Recovery(RecoveryForm::default()));
        app
    };
    let mut rec_41 = make_recovery_app();
    let rec_41_view = render(&mut rec_41, 41, 23);
    assert!(rec_41_view.contains("≡ Esc Tab Ctl Alt  ↵   ←") && rec_41_view.contains("→  Pst"));
    assert!(rec_41.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());
    insta::assert_snapshot!("phone_keybar_paste_recovery_41", rec_41_view);

    let mut rec_36 = make_recovery_app();
    let rec_36_view = render(&mut rec_36, 36, 23);
    assert!(rec_36_view.contains("≡ Esc Tab Ctl Alt  ↵  ←") && rec_36_view.contains("→ Pst"));
    assert!(!rec_36_view.contains('⎘'));
    assert!(rec_36.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());
    insta::assert_snapshot!("phone_keybar_paste_recovery_36", rec_36_view);

    // At 54 cols (one-pane), full "Paste" fits with 4-col tiles.
    let mut rec_54 = make_recovery_app();
    rec_54.sidebar.hidden = true;
    let rec_54_view = render(&mut rec_54, 54, 23);
    assert!(rec_54_view.contains("☰   Esc") && rec_54_view.contains("→    Paste"));
    assert!(rec_54.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());

    // Tapping Paste emits OsRequest::ReadClipboard and InputEvent::Paste populates the
    // recovery key (secret) target.
    let paste_rect = rec_41
        .hits
        .rect_of(HitId::KeyBar(BarKey::Paste))
        .expect("Paste key hit");
    click(&mut rec_41, paste_rect.x, paste_rect.y);
    let reqs = rec_41.take_os_requests();
    assert_eq!(reqs.len(), 1);
    let crate::app::OsRequest::ReadClipboard { id: rec_paste_id } = reqs[0] else {
        panic!("expected ReadClipboard, got {reqs:?}");
    };
    rec_41.on_event(InputEvent::Paste("EsTx 1234 ABCD EFGH".into()));
    assert_eq!(
        rec_41.text_focus().expect("recovery focus").text(),
        "EsTx 1234 ABCD EFGH"
    );
    // Denied/failed clipboard read reports a toast when carrying the pending id.
    rec_41.on_paste_failed(rec_paste_id);
    assert_eq!(
        rec_41.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Could not read clipboard")
    );

    // Paste also routes cleanly into Login password, Keys import passphrase, and
    // Sessions sign-out password (secret fields), and disappears when no text target
    // is focused (Help or Timeline unfocused).
    let mut login_pw = App::demo();
    login_pw.set_key_bar(true);
    let mut form = LoginForm::new(None);
    form.focus = 2; // password
    login_pw.modal = Some(Modal::Login(form));
    login_pw.on_event(InputEvent::Shell(ShellCommand::Paste));
    assert!(matches!(
        login_pw.take_os_requests().as_slice(),
        [crate::app::OsRequest::ReadClipboard { .. }]
    ));
    login_pw.on_event(InputEvent::Paste("s3cret!".into()));
    assert_eq!(login_pw.text_focus().unwrap().text(), "s3cret!");

    let mut keys_imp = App::demo();
    keys_imp.set_key_bar(true);
    let mut imp = ImportForm::new();
    imp.focus = 1; // passphrase
    let kp = KeysPopup {
        stage: KeysStage::Import(imp),
        focus: None,
    };
    keys_imp.modal = Some(Modal::Keys(Box::new(kp)));
    keys_imp.on_event(InputEvent::Paste("backup-pass".into()));
    assert_eq!(keys_imp.text_focus().unwrap().text(), "backup-pass");

    let mut sess_so = App::demo();
    sess_so.set_key_bar(true);
    let sp = SessionsPopup {
        stage: SessionStage::SignOut(SignOut {
            device_id: "DEV1".into(),
            label: "Phone".into(),
            request: None,
            password: Some(crate::lineedit::LineEdit::secret()),
            web: None,
            error: None,
            on_confirm: false,
        }),
        ..SessionsPopup::default()
    };
    sess_so.modal = Some(Modal::Sessions(Box::new(sp)));
    sess_so.on_event(InputEvent::Paste("acct-pass".into()));
    assert_eq!(sess_so.text_focus().unwrap().text(), "acct-pass");

    // No Paste key when Timeline (unfocused composer) or Help is active.
    let mut tl_app = App::demo();
    tl_app.set_key_bar(true);
    tl_app.focus = Pane::Timeline;
    let _ = render(&mut tl_app, 41, 23);
    assert!(
        tl_app.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_none(),
        "Paste key must not appear while browsing Timeline"
    );
}

#[test]
fn phone_choice_wrapping_and_toast_lifetimes() {
    use std::path::PathBuf;
    use std::time::Duration;

    use crate::app::collect::{ArchivePopup, ArchiveStage, Popup as CollectPopup};
    use crate::manage::{NewPopup, RoleChooser, SettingSubview, Stage};
    use crate::modal::{Modal, PollVotePopup};
    use crate::model::{PollAnswer, RoomKind};
    use crate::saved::{RemindForm, SavedPopup};
    use crate::ui::hit::HitId;

    let make_phone = || {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_coarse_pointer(true);
        app.set_key_bar(true);
        app
    };

    // Archive dialog wraps every choice onto an indented continuation line at
    // 41 and 36 columns (never cuts "As far back as it goes, at most 5,000 messages")
    // and registers HitId::Collect on every wrapped line of that choice.
    for width in [41u16, 36] {
        let mut app = make_phone();
        app.modal = Some(Modal::Collect(CollectPopup::Archive(ArchivePopup {
            room_id: "!test:example.org".into(),
            room_name: "Test Lounge".into(),
            held: Some(42),
            selected: 3,
            dir: PathBuf::from("/tmp"),
            file_name: "Test-Lounge-2026-11-29-1405.md".into(),
            stage: ArchiveStage::Asking,
        })));
        let v = render(&mut app, width, 24);
        assert!(
            v.contains("As far back as it goes,") && v.contains("5,000 messages"),
            "archive choice must wrap cleanly without cutting at {width} cols:\n{v}"
        );
        assert!(
            !v.contains("at most 5…"),
            "archive choice must not truncate at {width} cols:\n{v}"
        );
        // Both wrapped lines of choice index 3 ("As far back...") are clickable.
        let mut hit_rows = std::collections::BTreeSet::new();
        for y in 0..24 {
            for x in 0..width {
                if app.hits.at(x, y) == Some(HitId::Collect(3)) {
                    hit_rows.insert(y);
                }
            }
        }
        assert!(
            hit_rows.len() >= 2,
            "wrapped archive choice must register hits on every line at {width} cols: {hit_rows:?}\n{v}"
        );
        insta::assert_snapshot!(format!("phone_archive_dialog_{width}"), v);
    }

    // PollVotePopup, RemindForm, NewPopup chooser, RoomHistory setting picker,
    // and RoleChooser also wrap choices cleanly at 36 columns without cutting.
    {
        let mut app = make_phone();
        app.modal = Some(Modal::PollVote(PollVotePopup {
            room_id: "!r:example.org".into(),
            poll_event_id: "$p".into(),
            question: "Where should we meet?".into(),
            max_selections: 1,
            disclosed: true,
            total_voters: 2,
            answers: vec![
                PollAnswer {
                    id: "a".into(),
                    text: "At the central station coffee shop upstairs".into(),
                    votes: 2,
                    own: true,
                },
                PollAnswer {
                    id: "b".into(),
                    text: "In the park by the fountain".into(),
                    votes: 0,
                    own: false,
                },
            ],
            selected_ids: vec!["a".into()],
            cursor: 0,
            ended: false,
            scroll: 0,
            error: None,
        }));
        let v = render(&mut app, 36, 24);
        assert!(
            v.contains("At the central station") && v.contains("shop upstairs"),
            "poll vote choice must wrap cleanly:\n{v}"
        );
        assert!(
            v.contains("2 (100%)"),
            "poll vote count suffix must stay visible:\n{v}"
        );
    }
    {
        let mut app = make_phone();
        let form = RemindForm::new("!r:example.org".into(), "$e".into(), false);
        app.modal = Some(Modal::Saved(SavedPopup::form(form)));
        let v = render(&mut app, 36, 24);
        assert!(
            v.contains("tomorrow at 9:00") && v.contains("tomorrow 09:00"),
            "reminder choice label must wrap cleanly without cutting at 36 cols:\n{v}"
        );
    }
    {
        let mut app = make_phone();
        app.modal = Some(Modal::New(Box::new(NewPopup::new(Stage::Choose))));
        let v = render(&mut app, 36, 28);
        let modal_body: String = v.lines().take(18).collect::<Vec<_>>().join("\n");
        assert!(
            !modal_body.contains('…')
                && modal_body.contains("an address or a link")
                && modal_body.contains("to tidy ")
                && modal_body.contains("     up "),
            "NewPopup chooser summaries must wrap rather than cut at 36 cols:\n{v}"
        );
    }
    {
        let mut app = make_phone();
        let mut info = crate::manage::InfoPopup::new("!r:example.org", "Test", RoomKind::Room);
        info.on_top = crate::manage::OnTop::Page(SettingSubview::History { selected: 2 });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let v = render(&mut app, 36, 24);
        let modal_body: String = v.lines().skip(1).take(13).collect::<Vec<_>>().join("\n");
        assert!(
            !modal_body.contains('…') && modal_body.contains("From join"),
            "room history setting picker must wrap rather than cut at 36 cols:\n{v}"
        );
    }
    {
        let mut app = make_phone();
        let mut info = crate::manage::InfoPopup::new("!r:example.org", "Test", RoomKind::Room);
        info.on_top = crate::manage::OnTop::Roles(RoleChooser {
            user_id: "@alice:example.org".into(),
            name: "Alice".into(),
            current_level: 100,
            is_self: false,
            own: crate::person::Own::default(),
            options: vec![
                (100, "Administrator with full rights"),
                (50, "Moderator"),
                (0, "Default member"),
            ],
            selected: 0,
            scroll: 0,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let v = render(&mut app, 36, 24);
        assert!(
            v.contains("Administrator with") && v.contains("(100) (current)"),
            "role chooser must wrap cleanly at 36 cols:\n{v}"
        );
    }

    // Uncut toasts expire after 3 s; truncated toasts (with `…`, tappable for
    // full text) stay 8 s.
    {
        let mut app = make_phone();
        app.show_toast("Copied");
        let v = render(&mut app, 36, 20);
        let status_line = v.lines().last().unwrap_or("");
        assert!(
            status_line.contains("Copied") && !status_line.contains('…'),
            "short toast should not truncate:\n{v}"
        );
        assert!(!app.toast_truncated);
        if let Some((_, since)) = &mut app.toast {
            *since = crate::time::Instant::now() - Duration::from_secs(4);
        }
        app.on_tick();
        assert!(app.toast.is_none(), "uncut toast must expire after 3 s");

        app.show_toast(
            "Could not reach the homeserver: connection timed out after waiting for a response",
        );
        let v_long = render(&mut app, 36, 20);
        let long_status = v_long.lines().last().unwrap_or("");
        assert!(
            long_status.contains('…'),
            "long phone toast should render truncated with ellipsis:\n{v_long}"
        );
        assert!(
            app.toast_truncated,
            "truncated toast must set toast_truncated"
        );
        if let Some((_, since)) = &mut app.toast {
            *since = crate::time::Instant::now() - Duration::from_secs(7);
        }
        app.on_tick();
        assert!(
            app.toast.is_some(),
            "truncated toast must still be visible at 7 s"
        );
        if let Some((_, since)) = &mut app.toast {
            *since = crate::time::Instant::now() - Duration::from_secs(9);
        }
        app.on_tick();
        assert!(app.toast.is_none(), "truncated toast must expire after 8 s");
    }
}

/// "Could not report message: the serve…" says nothing that the user does not see already.
#[test]
fn a_phone_says_why_something_failed_however_narrow_it_is() {
    use crate::ui::hit::HitId;

    for (columns, text, expected) in [
        // All of it fits.
        (
            41,
            "Could not play it: it took too long",
            "Could not play it: it took too long",
        ),
        // Of what failed there is room for the beginning.
        (
            41,
            "Could not archive the room: the server refused",
            "Could not arch…: the server refused",
        ),
        (
            41,
            "Could not ignore user: it took too long",
            "Could not ignore…: it took too long",
        ),
        // And here there is none.
        (
            41,
            "Could not report message: the server could not be reached",
            "The server could not be reached",
        ),
        (
            41,
            "Could not try again: the server does not allow it",
            "The server does not allow it",
        ),
        (
            41,
            "Could not archive the room: the server has a problem; try again later",
            "The server has a problem; try agai…",
        ),
        (
            41,
            "Could not send: the server refused: 2 of 3 files were not sent. Attach them again",
            "The server refused: 2 of 3 files w…",
        ),
        (
            30,
            "Could not ignore user: it took too long",
            "It took too long",
        ),
        // Wide letters take two columns each, and some are read from the right.
        (
            41,
            "Could not ban 漢字漢字漢字漢字: it took too long",
            "Could not ban 漢…: it took too long",
        ),
        (
            41,
            "Could not join: 招待された人だけが入れる部屋なので入れません",
            "招待された人だけが入れる部屋なので…",
        ),
        (
            41,
            "Could not join: ההזמנה כבר לא תקפה, בקשו הזמנה חדשה מהמארח",
            "ההזמנה כבר לא תקפה, בקשו הזמנה חדש…",
        ),
        // What is no failure, or has no reason, is cut at its end as ever.
        (
            41,
            "Notifications: blocked by browser; allow them in site settings",
            "Notifications: blocked by browser;…",
        ),
        (
            41,
            "Could not find the message that this one answers to",
            "Could not find the message that th…",
        ),
        // (A reason that shows nothing is none.)
        (20, "Could not send that: ", "Could not sen…"),
        (20, "Could not send that: \u{200b} ", "Could not sen…"),
        (
            41,
            "Could not archive the room for everybody: ",
            "Could not archive the room for eve…",
        ),
    ] {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.show_toast(text);
        let shown = render(&mut app, columns, 23);
        assert!(shown.contains(expected), "{columns}, {text:?}:\n{shown}");
        // The whole of it is a tap away.
        let whole = app.hits.rect_of(HitId::ToastDetails);
        assert_eq!(whole.is_some(), text != expected, "{columns}, {text:?}");
        assert_eq!(app.toast_truncated, text != expected);
    }
}

/// This comes by itself, without a tap on anything: what was not done has to be there.
#[test]
fn a_phone_says_that_a_draft_was_not_stored() {
    let mut app = App::demo();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    let save = app.hand_over_for_test("!a", None);
    app.on_matrix(crate::matrix::MatrixEvent::DraftNotSaved {
        room_id: "!a".to_owned(),
        thread: None,
        save,
    });
    let shown = render(&mut app, 41, 23);
    let expected = "Could not store a draft; it is kep…";
    assert!(shown.contains(expected), "{shown}");
}
