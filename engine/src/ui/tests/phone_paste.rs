//! Pasting on a phone. The browser hands over the clipboard a moment after Paste was tapped, and by
//! then another field can have the keys: a password must not end up there.
//!
//! These tests are long and go on to other things that were made along with it: a menu that stays
//! at its message, the words in the empty message field, and which rows of a low window give way.

use super::*;

#[test]
fn phone_round3_clipboard_guard_anchored_menu_and_paste_nits() {
    use crate::input::{MouseButton, MouseEvent, MouseEventKind, ShellCommand};
    use crate::modal::{LoginForm, Modal, RecoveryForm};
    use crate::ui::hit::HitId;

    // Task 147 item 1: async ReadClipboard records target (modal + field) and drops
    // late clipboard paste with a toast when focus moved (password -> Tab, recovery -> Esc).
    let mut login = App::demo();
    login.set_platform(crate::platform::Platform::Browser);
    login.set_key_bar(true);
    let mut form = LoginForm::new(None);
    form.focus = 2; // Password
    login.modal = Some(Modal::Login(form));
    login.on_event(InputEvent::Shell(ShellCommand::Paste));
    let &[crate::app::OsRequest::ReadClipboard { id: pw_id1 }] =
        login.take_os_requests().as_slice()
    else {
        panic!("expected single ReadClipboard request");
    };
    // Move focus away from Password to Username (BackTab) before readText() resolves.
    login.on_event(key(KeyCode::BackTab));
    assert_eq!(
        login.text_focus().expect("username field").label(),
        "Username"
    );
    login.on_clipboard_paste(pw_id1, "super-secret-password".into());
    assert_eq!(
        login.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Paste cancelled: another field is active")
    );
    assert!(
        login
            .text_focus()
            .expect("username field")
            .text()
            .is_empty(),
        "password must never leak into Username"
    );
    // Also Tab from Password onto a non-text button -> dropped with toast.
    login.on_event(key(KeyCode::Tab));
    assert_eq!(
        login.text_focus().expect("password field").label(),
        "Password"
    );
    login.on_event(InputEvent::Shell(ShellCommand::Paste));
    let &[crate::app::OsRequest::ReadClipboard { id: pw_id2 }] =
        login.take_os_requests().as_slice()
    else {
        panic!("expected single ReadClipboard request");
    };
    login.on_event(key(KeyCode::Tab));
    login.on_clipboard_paste(pw_id2, "super-secret-password".into());
    assert_eq!(
        login.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Paste cancelled: another field is active")
    );

    // Recovery key -> Esc clears pending modal pastes -> late answer is wiped and
    // dropped silently, composer stays empty.
    let mut rec = App::demo();
    rec.set_platform(crate::platform::Platform::Browser);
    rec.set_key_bar(true);
    rec.modal = Some(Modal::Recovery(RecoveryForm::default()));
    rec.on_event(InputEvent::Shell(ShellCommand::Paste));
    let &[crate::app::OsRequest::ReadClipboard { id: rec_id }] = rec.take_os_requests().as_slice()
    else {
        panic!("expected single ReadClipboard request");
    };
    rec.on_event(key(KeyCode::Esc));
    assert!(rec.modal.is_none());
    rec.toast = None;
    rec.on_clipboard_paste(rec_id, "EsTx 1234 ABCD EFGH".into());
    assert!(
        rec.toast.is_none(),
        "closed modal clears pending pastes so late result drops silently"
    );
    assert!(
        rec.composer.is_empty(),
        "recovery key must never leak into the composer draft"
    );

    // Empty clipboard toast + multi-line paste nits (Recovery joins all non-blank
    // lines; one-line fields take the first non-blank line).
    let mut rec_ok = App::demo();
    rec_ok.set_platform(crate::platform::Platform::Browser);
    rec_ok.set_key_bar(true);
    rec_ok.modal = Some(Modal::Recovery(RecoveryForm::default()));
    rec_ok.on_event(InputEvent::Shell(ShellCommand::Paste));
    let &[crate::app::OsRequest::ReadClipboard { id: rec_empty_id }] =
        rec_ok.take_os_requests().as_slice()
    else {
        panic!("expected ReadClipboard");
    };
    rec_ok.on_clipboard_paste(rec_empty_id, "   \n  ".into());
    assert_eq!(
        rec_ok.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("No text in the clipboard")
    );
    rec_ok.on_event(InputEvent::Shell(ShellCommand::Paste));
    let &[crate::app::OsRequest::ReadClipboard { id: rec_multi_id }] =
        rec_ok.take_os_requests().as_slice()
    else {
        panic!("expected ReadClipboard");
    };
    rec_ok.on_clipboard_paste(rec_multi_id, "\n  EsTx 1234\n  ABCD EFGH \n".into());
    assert_eq!(rec_ok.text_focus().unwrap().text(), "EsTx 1234 ABCD EFGH");

    let mut pal_paste = App::demo();
    pal_paste.perform(Action::OpenPalette);
    pal_paste.on_event(InputEvent::Paste("\n   \n  theme  \nignored".into()));
    assert_eq!(pal_paste.text_focus().unwrap().text(), "theme");

    // Task 147 item 2: 6-line draft + long-press (right-click) near the bottom of the
    // timeline does NOT shrink the composer, so the timeline does not shift underneath
    // the menu's fixed anchor and the menu stays on its message.
    let mut app = App::demo();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    app.composer.set_text("l1\nl2\nl3\nl4\nl5\nl6");
    let _ = render(&mut app, 41, 23);
    let box_before = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
    assert_eq!(
        box_before.height, 8,
        "6-line draft composer should be 8 rows"
    );
    // Find the bottom-most visible message hit row in the timeline.
    let mut target_cell = None;
    for row in (0..box_before.y).rev() {
        for col in 2..38 {
            if let Some(HitId::Message(idx)) = app.hits.at(col, row) {
                target_cell = Some((col, row, idx));
                break;
            }
        }
        if target_cell.is_some() {
            break;
        }
    }
    let (col, row, msg_idx) = target_cell.expect("a visible message above composer");
    // Right-click (long-press) that message to open its anchored context menu.
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }));
    assert!(matches!(app.modal, Some(Modal::Menu(_))));
    let _ = render(&mut app, 41, 23);
    let box_after = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
    assert_eq!(
        box_after, box_before,
        "anchored context menu must not shrink or shift the composer"
    );
    // The anchored menu's anchor still sits at `row`, and the message at `(col, row)`
    // (or its row) did not shift under the menu.
    if let Some(Modal::Menu(menu)) = &app.modal {
        assert_eq!(menu.anchor.top, row);
        assert_eq!(menu.anchor.bottom, row);
    }
    // Close menu and verify the exact same message index is still at `(col, row)`.
    app.modal = None;
    let _ = render(&mut app, 41, 23);
    assert_eq!(app.hits.at(col, row), Some(HitId::Message(msg_idx)));

    // Task 147 item 6: at 43 cols (timeline body width 38, matching 390px phone),
    // "restarts," and "now." move with their word instead of starting a line with
    // orphaned punctuation.
    let mut wrap_app = App::demo();
    wrap_app.set_platform(crate::platform::Platform::Browser);
    wrap_app.set_key_bar(true);
    let wrap_view = render(&mut wrap_app, 43, 35);
    for line in wrap_view.lines() {
        let trimmed = line.trim_start_matches(['│', ' ']);
        assert!(
            !trimmed.starts_with(", ") && !trimmed.starts_with(".\""),
            "line starts with orphaned punctuation: {line:?}"
        );
        assert!(
            !trimmed.starts_with(". "),
            "line starts with orphaned period: {line:?}"
        );
    }
    assert!(wrap_view.contains("restarts, which"));
    assert!(wrap_view.contains("now."));
    insta::assert_snapshot!("phone_timeline_wrap_punct_43", wrap_view);
}

#[test]
fn phone_round4_dimmed_paste_placeholders_paste_queue_and_dynamic_popups() {
    use std::sync::Arc;

    use crate::files::{Picked, Source};
    use crate::input::{MouseButton, MouseEvent, MouseEventKind, ShellCommand};
    use crate::keybar::BarKey;
    use crate::manage::{NewPopup, Stage};
    use crate::modal::{LoginForm, Modal, RecoveryForm, ReportForm, Setting};
    use crate::ui::hit::HitId;

    let click = |app: &mut App, col: u16, row: u16| {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    };
    let make_phone = || {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app
    };

    // Item 3: dimmed Paste on Timeline focus is drawn at the exact same x as enabled
    // Paste, leaves the keys from ☰ to → unshifted, and tapping it is completely inert
    // (HitId::Overlay, no clipboard read, no toast).
    let mut comp = make_phone();
    let _ = render(&mut comp, 41, 23);
    let paste_rect_enabled = comp.hits.rect_of(HitId::KeyBar(BarKey::Paste)).unwrap();
    let esc_rect_enabled = comp.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();

    let mut tl = make_phone();
    tl.focus = Pane::Timeline;
    let tl_view = render(&mut tl, 41, 23);
    assert!(
        tl_view.contains("→  Pst"),
        "dimmed Pst must be drawn:\n{tl_view}"
    );
    assert_eq!(
        tl.hits.rect_of(HitId::KeyBar(BarKey::Esc)),
        Some(esc_rect_enabled),
        "Esc hit rect must stay identical when Paste dims"
    );
    assert!(tl.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_none());
    assert_eq!(
        tl.hits.at(paste_rect_enabled.x, paste_rect_enabled.y),
        Some(HitId::Overlay)
    );
    click(&mut tl, paste_rect_enabled.x, paste_rect_enabled.y);
    assert!(tl.take_os_requests().is_empty());
    assert!(tl.toast.is_none());

    // Item 5 & Item 9: empty "" clipboard paste consumes pending target and toasts
    // "No text in the clipboard"; double-tapping Paste on the same field allows both
    // reads to paste cleanly; tapping Paste on Password -> switching to Username ->
    // tapping Paste on Username cancels the first read and pastes the second.
    let mut p_app = make_phone();
    p_app.modal = Some(Modal::Recovery(RecoveryForm::default()));
    p_app.on_event(InputEvent::Shell(ShellCommand::Paste));
    let &[crate::app::OsRequest::ReadClipboard { id: empty_id }] =
        p_app.take_os_requests().as_slice()
    else {
        panic!("expected ReadClipboard");
    };
    p_app.on_clipboard_paste(empty_id, String::new());
    assert_eq!(
        p_app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("No text in the clipboard")
    );
    // Tap Paste twice on Recovery before either promise resolves.
    p_app.on_event(InputEvent::Shell(ShellCommand::Paste));
    p_app.on_event(InputEvent::Shell(ShellCommand::Paste));
    let &[
        crate::app::OsRequest::ReadClipboard { id: dbl_1 },
        crate::app::OsRequest::ReadClipboard { id: dbl_2 },
    ] = p_app.take_os_requests().as_slice()
    else {
        panic!("expected two ReadClipboard requests");
    };
    assert_ne!(dbl_1, dbl_2);
    p_app.toast = None;
    p_app.on_clipboard_paste(dbl_1, "EsTx 1111 ".into());
    assert!(p_app.toast.is_none());
    // (Each as it came: the space at the end of the first is still there.)
    p_app.on_clipboard_paste(dbl_2, "2222".into());
    assert!(p_app.toast.is_none());
    assert_eq!(p_app.text_focus().unwrap().text(), "EsTx 1111 2222");

    // Tap on Password -> move to Username -> tap on Username: read 1 cancels, read 2 pastes.
    let mut login = make_phone();
    let mut form = LoginForm::new(None);
    form.focus = 2; // Password
    login.modal = Some(Modal::Login(form));
    login.on_event(InputEvent::Shell(ShellCommand::Paste));
    login.on_event(key(KeyCode::BackTab)); // Username
    login.on_event(InputEvent::Shell(ShellCommand::Paste));
    let &[
        crate::app::OsRequest::ReadClipboard { id: lg_1 },
        crate::app::OsRequest::ReadClipboard { id: lg_2 },
    ] = login.take_os_requests().as_slice()
    else {
        panic!("expected two ReadClipboard requests");
    };
    login.on_clipboard_paste(lg_1, "pw-secret".into());
    assert_eq!(
        login.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Paste cancelled: another field is active")
    );
    assert!(login.text_focus().unwrap().text().is_empty());
    login.toast = None;
    login.on_clipboard_paste(lg_2, "alice".into());
    assert!(login.toast.is_none());
    assert_eq!(login.text_focus().unwrap().text(), "alice");

    // Item 6: phone placeholders at 36 & 41 cols (unfocused "Tap to write", with files
    // "Add a caption", in thread "Reply in thread…") plus terminal truncation with `…`.
    for width in [36u16, 41] {
        let mut unfocused = make_phone();
        unfocused.focus = Pane::Timeline;
        let v_unf = render(&mut unfocused, width, 23);
        assert!(v_unf.contains("Tap to write"), "{width}:\n{v_unf}");
        assert!(!v_unf.contains("Alt-3"), "{width}:\n{v_unf}");
        insta::assert_snapshot!(format!("phone_placeholder_unfocused_{width}"), v_unf);

        let mut with_file = make_phone();
        with_file.on_files(vec![Picked::Read(Source::Bytes {
            name: "photo.png".into(),
            mime: "image/png".into(),
            data: Arc::from(&b"png"[..]),
            video: None,
            small: None,
        })]);
        let v_file = render(&mut with_file, width, 23);
        assert!(v_file.contains("Add a caption"), "{width}:\n{v_file}");
        assert!(!v_file.contains("press Enter"), "{width}:\n{v_file}");
        insta::assert_snapshot!(format!("phone_placeholder_files_{width}"), v_file);

        let mut in_thread = make_phone();
        let _ = render(&mut in_thread, width, 23);
        in_thread.perform(Action::SelectOlder);
        in_thread.perform(Action::OpenThread);
        assert!(in_thread.thread_open(), "demo message should open a thread");
        in_thread.perform(Action::Focus(Pane::Composer));
        let v_thr = render(&mut in_thread, width, 23);
        assert!(v_thr.contains("Reply in thread…"), "{width}:\n{v_thr}");
        insta::assert_snapshot!(format!("phone_placeholder_thread_{width}"), v_thr);
    }
    // Terminal narrow unfocused composer truncates placeholder with `…` (never mid-word bare cut).
    let mut narrow_term = App::demo();
    narrow_term.focus = Pane::Timeline;
    let term_v = render(&mut narrow_term, 30, 15);
    assert!(
        term_v.contains("Click here or press…") || term_v.contains('…'),
        "narrow terminal placeholder must truncate with ellipsis:\n{term_v}"
    );

    // Item 10: Unlock encrypted history wraps its full explanation at 36 & 41 cols
    // and lets the explanation give way first on short screens; the same holds for
    // Report, Join/Invite/Direct, Settings hint, and Login.
    for width in [36u16, 41] {
        let mut rec = make_phone();
        rec.modal = Some(Modal::Recovery(RecoveryForm::default()));
        let rec_v = render(&mut rec, width, 23);
        assert!(
            rec_v.contains("your encrypted messages."),
            "full recovery explanation must be visible at {width} cols:\n{rec_v}"
        );
        assert!(rec_v.contains("Recovery key"));
        assert!(rec_v.contains("Unlock") && rec_v.contains("Later"));
        insta::assert_snapshot!(format!("phone_unlock_dialog_{width}"), rec_v);
    }

    // Short screen: explanation gives way first while Recovery key field & buttons remain.
    let mut short_rec = make_phone();
    let rform = RecoveryForm {
        error: Some("Wrong recovery key".into()),
        ..RecoveryForm::default()
    };
    short_rec.modal = Some(Modal::Recovery(rform));
    let short_rec_v = render(&mut short_rec, 36, 12);
    assert!(short_rec_v.contains("Recovery key"), "{short_rec_v}");
    assert!(short_rec_v.contains("Unlock"), "{short_rec_v}");
    assert!(short_rec_v.contains("Wrong recovery key"), "{short_rec_v}");

    // Report message with long sender name wraps fully on 36 cols and preserves controls on short screen.
    let mut rep = make_phone();
    rep.modal = Some(Modal::Report(ReportForm::new(
        "!r:example.org".into(),
        "$e".into(),
        Some("@a_very_long_matrix_username:example.org".into()),
        "@a_very_long_matrix_username:example.org".into(),
        false,
    )));
    let rep_v = render(&mut rep, 36, 23);
    assert!(
        rep_v.contains("administrators."),
        "full report prompt must wrap at 36 cols:\n{rep_v}"
    );
    assert!(rep_v.contains("Reason") && rep_v.contains("Send report"));
    let rep_short = render(&mut rep, 36, 12);
    assert!(
        rep_short.contains("Reason") && rep_short.contains("Send report"),
        "{rep_short}"
    );

    // Join / Direct chat (one_field) wraps full hint at 36 cols and keeps input + button on short screen.
    let mut direct = make_phone();
    direct.modal = Some(Modal::New(Box::new(NewPopup::new(Stage::Direct))));
    let direct_v = render(&mut direct, 36, 23);
    assert!(
        direct_v.contains("existing chat is opened."),
        "full Direct hint must wrap at 36 cols:\n{direct_v}"
    );
    assert!(direct_v.contains("User ID") && direct_v.contains("Start chat"));
    let direct_short = render(&mut direct, 36, 12);
    assert!(
        direct_short.contains("User ID") && direct_short.contains("Start chat"),
        "{direct_short}"
    );

    // Settings hint at 36 cols wraps to > 2 lines without clipping the end of the hint.
    let mut settings = make_phone();
    settings.notification_permission = crate::notify::NotificationPermission::Unavailable;
    settings.perform(Action::OpenSettings);
    if let Some(Modal::Settings(menu)) = &mut settings.modal {
        menu.selected = Setting::ALL
            .iter()
            .position(|&s| s == Setting::Notifications)
            .unwrap();
    }
    let settings_v = render(&mut settings, 36, 23);
    assert!(
        settings_v.contains("add the app to the Home") && settings_v.contains("Screen)."),
        "full wrapped settings hint must be visible at 36 cols:\n{settings_v}"
    );

    // Login with LOGOUT_OFFER grows to show the full warning on 36x25.
    let mut login_warn = make_phone();
    let target = crate::matrix::ReauthTarget {
        homeserver: "https://example.org".into(),
        user_id: "@me:example.org".into(),
        device_id: "DEVICE".into(),
        kind: crate::matrix::ReauthKind::Password,
        client_id: None,
    };
    login_warn.modal = Some(Modal::Login(LoginForm::reauth(target, String::new())));
    login_warn.set_window_asks(Some(About::LogoutAtLogin));
    let login_v = render(&mut login_warn, 36, 25);
    assert!(
        login_v.contains("listed on your account."),
        "full logout offer must wrap at 36 cols:\n{login_v}"
    );
}

#[test]
fn phone_round5_paste_request_ids_short_login_and_popup_nits() {
    use crate::input::ShellCommand;
    use crate::manage::{NewPopup, Stage};
    use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget, UserMatch};
    use crate::modal::{LoginForm, Modal, RecoveryForm, ReportForm};
    use crate::ui::HitId;

    let make_phone = || {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.set_coarse_pointer(true);
        app
    };

    let paste_id = |app: &mut App| -> u64 {
        let reqs = app.take_os_requests();
        assert_eq!(reqs.len(), 1, "expected 1 ReadClipboard, got {reqs:?}");
        match reqs[0] {
            crate::app::OsRequest::ReadClipboard { id } => id,
            ref other => panic!("expected ReadClipboard, got {other:?}"),
        }
    };

    // Item 1a: Out-of-order completion (read 2 resolves before read 1).
    let mut ooo = make_phone();
    let mut form = LoginForm::new(None);
    form.focus = 2; // Password
    ooo.modal = Some(Modal::Login(form));
    ooo.on_event(InputEvent::Shell(ShellCommand::Paste));
    let id1 = paste_id(&mut ooo);
    ooo.on_event(key(KeyCode::BackTab)); // Username
    assert_eq!(ooo.text_focus().unwrap().label(), "Username");
    ooo.on_event(InputEvent::Shell(ShellCommand::Paste));
    let id2 = paste_id(&mut ooo);
    assert_ne!(id1, id2);
    // Read 2 resolves first -> pastes into Username cleanly.
    ooo.on_clipboard_paste(id2, "alice".into());
    assert!(ooo.toast.is_none());
    assert_eq!(ooo.text_focus().unwrap().text(), "alice");
    // Read 1 (Password) resolves second -> cancelled with toast, does NOT append to Username.
    ooo.on_clipboard_paste(id1, "pw-secret".into());
    assert_eq!(
        ooo.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Paste cancelled: another field is active")
    );
    assert_eq!(ooo.text_focus().unwrap().text(), "alice");

    // Item 1b: A never-resolving read (Username) followed by two more (Password -> Tab
    // back to Username -> Username): the password read must NOT match the stale Username
    // entry and leak into Username!
    let mut hung = make_phone();
    let mut form = LoginForm::new(None);
    form.focus = 1; // Username
    hung.modal = Some(Modal::Login(form));
    hung.on_event(InputEvent::Shell(ShellCommand::Paste));
    let _hung_user_id = paste_id(&mut hung); // never resolves
    hung.on_event(key(KeyCode::Tab)); // Password
    assert_eq!(hung.text_focus().unwrap().label(), "Password");
    hung.on_event(InputEvent::Shell(ShellCommand::Paste));
    let pw_id = paste_id(&mut hung);
    hung.on_event(key(KeyCode::BackTab)); // back to Username
    assert_eq!(hung.text_focus().unwrap().label(), "Username");
    hung.on_event(InputEvent::Shell(ShellCommand::Paste));
    let user_id2 = paste_id(&mut hung);
    // Password read resolves while Username is focused -> cancelled, never leaks!
    hung.on_clipboard_paste(pw_id, "s3cret-pw".into());
    assert_eq!(
        hung.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Paste cancelled: another field is active")
    );
    assert!(
        hung.text_focus().unwrap().text().is_empty(),
        "password must never paste into Username after a hung read"
    );
    // Read 3 (Username) resolves -> pastes into Username.
    hung.toast = None;
    hung.on_clipboard_paste(user_id2, "bob".into());
    assert!(hung.toast.is_none());
    assert_eq!(hung.text_focus().unwrap().text(), "bob");

    // Item 1c: Bounded at 4 pending (oldest evicted silently).
    let mut evict = make_phone();
    evict.modal = Some(Modal::Recovery(RecoveryForm::default()));
    let mut ids = Vec::new();
    for _ in 0..5 {
        evict.on_event(InputEvent::Shell(ShellCommand::Paste));
        ids.push(paste_id(&mut evict));
    }
    // Oldest (ids[0]) was evicted -> wiped and dropped silently with NO toast.
    evict.on_clipboard_paste(ids[0], "evicted-secret".into());
    assert!(evict.toast.is_none());
    assert!(evict.text_focus().unwrap().text().is_empty());
    // Newest (ids[4]) is still pending -> pastes cleanly.
    evict.on_clipboard_paste(ids[4], "EsTx 9999".into());
    assert!(evict.toast.is_none());
    assert_eq!(evict.text_focus().unwrap().text(), "EsTx 9999");

    // Item 1d: Failure carries request id (removes only that id; unknown id is silent).
    let mut fail_app = make_phone();
    fail_app.modal = Some(Modal::Recovery(RecoveryForm::default()));
    fail_app.on_event(InputEvent::Shell(ShellCommand::Paste));
    let f_id1 = paste_id(&mut fail_app);
    fail_app.on_event(InputEvent::Shell(ShellCommand::Paste));
    let f_id2 = paste_id(&mut fail_app);
    fail_app.on_paste_failed(f_id1);
    assert_eq!(
        fail_app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Could not read clipboard")
    );
    fail_app.toast = None;
    // Second failure for already-removed id is ignored silently.
    fail_app.on_paste_failed(f_id1);
    assert!(fail_app.toast.is_none());
    // Pending f_id2 still resolves and pastes cleanly.
    fail_app.on_clipboard_paste(f_id2, "EsTx 4242".into());
    assert!(fail_app.toast.is_none());
    assert_eq!(fail_app.text_focus().unwrap().text(), "EsTx 4242");

    // Item 1e: Closing the asking modal (even if reopened) and logging out clear all
    // pending pastes so late results drop silently.
    let mut close_app = make_phone();
    close_app.modal = Some(Modal::Recovery(RecoveryForm::default()));
    close_app.on_event(InputEvent::Shell(ShellCommand::Paste));
    let stale_rec_id = paste_id(&mut close_app);
    close_app.on_event(key(KeyCode::Esc));
    assert!(close_app.modal.is_none());
    close_app.modal = Some(Modal::Recovery(RecoveryForm::default()));
    close_app.toast = None;
    close_app.on_clipboard_paste(stale_rec_id, "stale-key".into());
    assert!(close_app.toast.is_none());
    assert!(close_app.text_focus().unwrap().text().is_empty());

    let mut logout_app = make_phone();
    logout_app.focus = Pane::Composer;
    logout_app.on_event(InputEvent::Shell(ShellCommand::Paste));
    let pre_logout_id = paste_id(&mut logout_app);
    logout_app.on_matrix(MatrixEvent::LoggedOut);
    logout_app.toast = None;
    logout_app.on_clipboard_paste(pre_logout_id, "post-logout-text".into());
    assert!(logout_app.toast.is_none());
    assert!(logout_app.composer.is_empty());

    // Item 2: Short-screen Login snapshots at 41x12 and 36x12 (no chat / sidebar focus,
    // 3-row keybar + 1-row top margin -> inner height 4: focused Password, error, Log in,
    // and Username) and at 41x15 / 36x15 (inner height 7: all three fields visible).
    for width in [41u16, 36] {
        let mut app = make_phone();
        app.rooms.clear();
        app.focus = Pane::Sidebar;
        let mut form = LoginForm::new(None);
        form.focus = 2; // Password
        form.error = Some("Wrong username or password".into());
        app.modal = Some(Modal::Login(form));
        let view = render(&mut app, width, 12);
        assert!(
            view.contains("Username") && view.contains("Password"),
            "Username and Password must be visible at {width}x12:\n{view}"
        );
        assert!(
            app.hits.rect_of(HitId::Do(Action::LoginSubmit)).is_some(),
            "primary Log in button hit must be registered at {width}x12:\n{view}"
        );
        assert!(
            view.lines()
                .any(|line| line.contains("Wrong username or password")),
            "error row must be visible at {width}x12:\n{view}"
        );
        insta::assert_snapshot!(format!("phone_login_error_{width}x12"), view);

        let view15 = render(&mut app, width, 15);
        assert!(
            view15.contains("Homeserver")
                && view15.contains("Username")
                && view15.contains("Password"),
            "all fields must be visible at {width}x15 (inner height 7):\n{view15}"
        );
    }

    // Item 2: Login at inner height 4 (41x12 & 36x12 with chat + message box visible
    // behind Login) keeps focused Password field, error row, and primary Log in button
    // (verified via HitId, not the title substring) visible.
    for width in [41u16, 36] {
        let mut app = make_phone();
        let mut form = LoginForm::new(None);
        form.focus = 2; // Password
        form.error = Some("Wrong username or password".into());
        app.modal = Some(Modal::Login(form));
        let view = render(&mut app, width, 12);
        assert!(
            view.contains("Password"),
            "Password must stay visible at inner height 4 ({width}x12):\n{view}"
        );
        assert!(
            app.hits.rect_of(HitId::Do(Action::LoginSubmit)).is_some(),
            "primary Log in button hit must be registered at inner height 4 ({width}x12):\n{view}"
        );
        assert!(
            view.lines()
                .any(|line| line.contains("Wrong username or password")),
            "error row must stay visible at inner height 4 ({width}x12):\n{view}"
        );
        insta::assert_snapshot!(format!("phone_login_error_short_{width}x12"), view);
    }
    // Also verify Reauth Password at inner height 4 keeps Password, error row, and
    // Log in submit button.
    let mut reauth_app = make_phone();
    let mut rform = LoginForm::reauth(
        ReauthTarget {
            homeserver: "https://matrix.example.org".into(),
            user_id: "@alice:example.org".into(),
            device_id: "DEV1".into(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        String::new(),
    );
    rform.focus = 2;
    rform.error = Some("Invalid password".into());
    reauth_app.modal = Some(Modal::Login(rform));
    let reauth_v = render(&mut reauth_app, 41, 12);
    assert!(reauth_v.contains("Password"), "{reauth_v}");
    assert!(
        reauth_app
            .hits
            .rect_of(HitId::Do(Action::LoginSubmit))
            .is_some(),
        "{reauth_v}"
    );
    assert!(
        reauth_v
            .lines()
            .any(|line| line.contains("Invalid password")),
        "{reauth_v}"
    );

    // Round 6 Item 2: While busy on a short terminal (browser login), login_short skips
    // the inert primary button so the browser login URL is not cut even at inner height 3
    // (and no inert button row appears at 100x8 either).
    for height in [8u16, 6] {
        let mut busy_app = App::demo();
        let mut bform = LoginForm::new(None);
        bform.busy = Some("Waiting for browser login…".into());
        bform.browser_url = Some("https://sso.example.org/oidc/auth?req=42".into());
        busy_app.modal = Some(Modal::Login(bform));
        let busy_v = render(&mut busy_app, 100, height);
        assert!(
            busy_v.contains("https://sso.example.org/oidc/auth?req=42"),
            "browser login URL must not be cut at 100x{height} while busy:\n{busy_v}"
        );
        assert!(
            !busy_v.lines().skip(1).any(|line| line.contains(" Log in ")),
            "inert primary button must be skipped at 100x{height} while busy:\n{busy_v}"
        );
        assert!(
            busy_app
                .hits
                .rect_of(HitId::Do(Action::LoginSubmit))
                .is_none(),
            "{busy_v}"
        );
    }

    // A report that went wrong, in a window of three rows: whether the user is ignored, too, and
    // why it did not work are in sight all the time, and with them what has the focus.
    let mut rep = App::demo();
    let mut rform = ReportForm::new(
        "!r:example.org".into(),
        "$e".into(),
        Some("@bob:example.org".into()),
        "Bob".into(),
        false,
    );
    assert!(rform.can_ignore);
    rform.error = Some("Server refused report".into());
    rep.modal = Some(Modal::Report(rform));
    let rows = ["Reason", "Also ignore this user", "Send report"];
    for (press, shown, mark) in [
        (None, [0, 1], "[ ]"),
        (Some(KeyCode::Tab), [0, 1], "[ ]"),
        (Some(KeyCode::Char(' ')), [0, 1], "[x]"),
        (Some(KeyCode::Tab), [1, 2], "[x]"),
    ] {
        if let Some(press) = press {
            rep.on_event(key(press));
        }
        let rep_v = render(&mut rep, 100, 6);
        for (n, row) in rows.iter().enumerate() {
            assert_eq!(rep_v.contains(row), shown.contains(&n), "{row}:\n{rep_v}");
        }
        assert!(rep_v.contains(&format!("{mark} Also ignore")), "{rep_v}");
        assert!(rep_v.contains("Server refused report"), "{rep_v}");
        assert!(
            rep.hits.rect_of(HitId::ReportIgnoreToggle).is_some(),
            "{rep_v}"
        );
    }

    // Item 4 + Round 6 Item 3: roominfo one_field short branch at inner height 4 with
    // >= 2 search results caps result rows so Start chat / Invite button and any error
    // stay visible, and scrolls the shown rows so the selected entry stays visible.
    for (stage, btn) in [(Stage::Direct, "Start chat"), (Stage::Invite, "Invite")] {
        let mut app = make_phone();
        let mut np = NewPopup::new(stage);
        np.user = crate::lineedit::LineEdit::from("bob");
        np.user_results = (0..4)
            .map(|i| UserMatch {
                user_id: format!("@bob{i}:example.org"),
                display_name: Some(format!("Bob {i}")),
                avatar: None,
            })
            .collect();
        np.error = Some("User not found".into());
        app.modal = Some(Modal::New(Box::new(np)));
        let v = render(&mut app, 41, 12);
        assert!(v.contains("User ID"), "{stage:?}:\n{v}");
        assert!(
            v.contains(btn),
            "{btn} must stay visible at inner height 4 with 4 search hits:\n{v}"
        );
        assert!(
            v.contains("User not found"),
            "error must stay visible at inner height 4 with 4 search hits:\n{v}"
        );

        // Select the last entry (index 3) while capped to 1 visible row: Bob 3 must
        // scroll into view with its real HitId::UserSearchRow(3), hiding Bob 0.
        if let Some(Modal::New(np)) = &mut app.modal {
            np.user_selected = Some(3);
        }
        let scrolled_v = render(&mut app, 41, 12);
        assert!(
            scrolled_v.contains("@bob3:example.org"),
            "selected hidden row must scroll into view ({stage:?}):\n{scrolled_v}"
        );
        assert!(
            !scrolled_v.contains("@bob0:example.org"),
            "scrolled capped list must not stay pinned at row 0 ({stage:?}):\n{scrolled_v}"
        );
        assert!(
            app.hits.rect_of(HitId::UserSearchRow(3)).is_some(),
            "hit target must match scrolled result index 3 ({stage:?}):\n{scrolled_v}"
        );
        assert!(
            scrolled_v.contains(btn) && scrolled_v.contains("User not found"),
            "button and error must remain visible while scrolled ({stage:?}):\n{scrolled_v}"
        );
    }
}
