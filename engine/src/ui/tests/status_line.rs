//! The status line at the bottom: what it says of an update, of a sync that keeps failing and of a
//! session that is not saved, and which of these comes first. The toasts, which are shown there
//! too, and the window in which a long notice is read whole.

use super::*;

/// The sync keeps failing with what the server sends: the browser's status line offers
/// to load the page anew where it offers an update, its pill does so, and Settings >
/// Connection says what failed. An update's news comes first; the terminal is never
/// offered it; it goes once the sync holds again, and the last problem stays.
#[test]
fn status_line_offers_a_reload_when_the_sync_keeps_failing() {
    use crate::app::{OsRequest, UpdateBanner};
    use crate::input::{MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::{MatrixEvent, SyncStatus, SyncTrouble};
    use crate::platform::Platform;
    use crate::ui::hit::HitId;

    let stuck = SyncTrouble {
        why: "store: TransactionInactiveError".to_owned(),
        at: "07:20".to_owned(),
        in_a_row: 4,
        reload: true,
    };
    for (width, height, key_bar) in [(100u16, 30u16, false), (41, 23, true), (36, 23, true)] {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_key_bar(key_bar);
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
        app.on_matrix(MatrixEvent::SyncTrouble(stuck.clone()));
        assert_eq!(app.banner(), UpdateBanner::SyncReload);
        let screen = render(&mut app, width, height);
        let last_line = screen.lines().last().unwrap();
        assert!(
            (last_line.contains("Sync keeps failing") || last_line.contains("Sync stuck"))
                && last_line.contains("Reload"),
            "the offer must fit on the status row at {width}x{height}:\n{screen}"
        );
        let reload_rect = app
            .hits
            .rect_of(HitId::UpdateReload)
            .expect("the Reload pill is clickable");
        assert_eq!(reload_rect.y, height - 1);
        let _ = app.take_os_requests();
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: reload_rect.x + 1,
            row: reload_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(app.take_os_requests(), vec![OsRequest::Reload]);
    }

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
    app.on_matrix(MatrixEvent::SyncTrouble(stuck.clone()));
    assert_eq!(
        app.connection_text(),
        "offline · last problem 07:20: store: TransactionInactiveError (4 in a row)"
    );
    // Settings > Connection shows all of it, wrapped, on phones and on a desktop
    // (agy, Task 212, M1: it was cut after the time).
    for (width, height) in [(36u16, 40u16), (41, 40), (64, 40), (100, 40)] {
        use crate::modal::{Modal, Setting, SettingsMenu};
        app.modal = Some(Modal::Settings(SettingsMenu::select_on(
            Setting::Connection,
            false,
            Platform::Browser,
        )));
        let screen = render(&mut app, width, height);
        let shown: Vec<&str> = screen
            .lines()
            .skip_while(|line| !line.contains("○ offline"))
            .take(6)
            .collect();
        let end = shown
            .iter()
            .position(|line| line.contains("row)"))
            .unwrap_or_else(|| panic!("no end at {width}x{height}:\n{screen}"));
        let words = shown[..=end].join(" ");
        for word in ["07:20:", "store:", "TransactionInactiveError", "(4", "row)"] {
            assert!(
                words.split_whitespace().any(|shown| shown == word),
                "{word} at {width}x{height}:\n{screen}"
            );
        }
        assert!(!words.contains('…'), "cut at {width}x{height}:\n{screen}");
    }
    app.modal = None;
    // An update waits: its offer, and its pill takes the update.
    app.set_update_banner(UpdateBanner::Offer);
    assert_eq!(app.banner(), UpdateBanner::Offer);
    app.set_update_banner(UpdateBanner::None);
    // The sync holds again: no offer, and the last problem stays in Settings.
    app.on_matrix(MatrixEvent::SyncTrouble(SyncTrouble {
        reload: false,
        ..stuck.clone()
    }));
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    assert_eq!(app.banner(), UpdateBanner::None);
    let screen = render(&mut app, 100, 30);
    assert!(!screen.contains("Sync keeps failing"), "{screen}");
    assert_eq!(
        app.connection_text(),
        "synced · last problem 07:20: store: TransactionInactiveError (4 in a row)"
    );

    // The terminal: never offered (it has no page to load).
    let mut term = App::demo();
    term.on_matrix(MatrixEvent::SyncTrouble(stuck));
    assert_eq!(term.banner(), UpdateBanner::None);
    let screen = render(&mut term, 100, 30);
    assert!(!screen.contains("Sync keeps failing"), "{screen}");
}

/// A failed save of the session's refreshed tokens is said in a toast and then in
/// the status line, in the terminal and in the browser, until a save works (C3-10).
#[test]
fn an_unsaved_session_is_said_in_the_status_line_until_it_is_saved() {
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;
    for platform in [Platform::Terminal, Platform::Browser] {
        let mut app = App::demo();
        app.set_platform(platform);
        app.on_matrix(MatrixEvent::SessionSaved(false));
        let toast = app.toast.as_ref().map(|(text, _)| text.clone());
        assert!(
            toast
                .as_deref()
                .is_some_and(|text| text.contains("tries again")),
            "{toast:?}"
        );
        app.toast = None;
        let screen = render(&mut app, 100, 30);
        assert!(
            screen
                .lines()
                .last()
                .unwrap()
                .contains("session not saved: trying again"),
            "{platform:?}\n{screen}"
        );
        // Still failing: no new toast.
        app.on_matrix(MatrixEvent::SessionSaved(false));
        assert!(app.toast.is_none());
        // Saved after all: the note goes.
        app.on_matrix(MatrixEvent::SessionSaved(true));
        let screen = render(&mut app, 100, 30);
        assert!(!screen.contains("session not saved"), "{screen}");
    }
}

/// The unsaved-session note and the crash item of an earlier run share the status
/// line: both are shown where there is room, and in the browser's narrow row, which
/// wraps onto a second line, neither pushes the other out. On a narrow terminal the
/// note stays whole; the crash item is the terminal's lowest-priority item and may
/// give way there, as it does beside any other notice.
#[test]
fn an_unsaved_session_and_a_crash_item_are_both_in_the_status_line() {
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;
    let note = crate::crash::format_note(
        Platform::Terminal,
        crate::crash::CrashPart::Ui,
        Some("717c556 (release)"),
        Some("x86_64-unknown-linux-gnu"),
        Some("engine/src/ui/timeline.rs"),
        Some(412),
        Some(1_797_430_925),
    );
    // The status rows at the bottom, as one line of single spaces, so a word
    // wrapped onto the second row still reads on.
    let status_rows = |screen: &str| {
        let rows: Vec<&str> = screen.lines().collect();
        rows[rows.len().saturating_sub(2)..]
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    for (platform, width, crash_shown) in [
        (Platform::Terminal, 200, true),
        (Platform::Terminal, 40, false),
        (Platform::Browser, 200, true),
        (Platform::Browser, 50, true),
    ] {
        let mut app = App::demo();
        app.set_platform(platform);
        app.set_crash_note(Some(note.clone()));
        app.on_matrix(MatrixEvent::SessionSaved(false));
        app.toast = None;
        let screen = render(&mut app, width, 30);
        let rows = status_rows(&screen);
        assert!(
            rows.contains("session not saved: trying again"),
            "{platform:?} {width}\n{screen}"
        );
        if crash_shown {
            assert!(
                rows.contains("rashed View"),
                "{platform:?} {width}\n{screen}"
            );
        }
    }
}

#[test]
fn status_line_update_banner_page_note_and_palette_reload() {
    use crate::app::{OsRequest, UpdateBanner};
    use crate::input::{MouseButton, MouseEvent, MouseEventKind};
    use crate::modal::Modal;
    use crate::palette::Target;
    use crate::platform::Platform;
    use crate::ui::hit::HitId;

    // Browser offer on desktop (100x30) and phone (36x23, 41x23): single row + clickable Reload.
    for (width, height, key_bar) in [(100u16, 30u16, false), (41, 23, true), (36, 23, true)] {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_key_bar(key_bar);
        app.set_update_banner(UpdateBanner::Offer);
        let screen = render(&mut app, width, height);
        let last_line = screen.lines().last().unwrap();
        assert!(
            last_line.contains("Update available") && last_line.contains("Reload"),
            "Offer must fit on 1 status row at {width}x{height}:\n{screen}"
        );
        let reload_rect = app
            .hits
            .rect_of(HitId::UpdateReload)
            .expect("UpdateReload hit must be registered");
        assert_eq!(reload_rect.y, height - 1);
        assert!(reload_rect.right() <= width);

        // Clicking Reload emits OsRequest::ApplyUpdate.
        let _ = app.take_os_requests();
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: reload_rect.x + 1,
            row: reload_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(app.take_os_requests(), vec![OsRequest::ApplyUpdate]);
    }

    // Update Reload pill stays un-dimmed and clickable when modals with a backdrop
    // (Login, Recovery, Help) are open at both phone (41x25, keybar on) and desktop
    // (100x30, keybar off).
    use crate::modal::{LoginForm, RecoveryForm};
    use ratatui::style::Modifier;
    for (width, height, key_bar) in [(41u16, 25u16, true), (100u16, 30u16, false)] {
        for kind in ["login", "recovery", "help"] {
            let mut app = App::demo();
            app.set_platform(Platform::Browser);
            app.set_key_bar(key_bar);
            app.set_update_banner(UpdateBanner::Offer);
            match kind {
                "login" => {
                    app.modal = Some(Modal::Login(LoginForm::new(None)));
                }
                "recovery" => {
                    app.modal = Some(Modal::Recovery(RecoveryForm::default()));
                }
                "help" => {
                    app.help_open = true;
                }
                _ => unreachable!(),
            }
            let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
            term.draw(|frame| super::draw(frame, &mut app)).unwrap();
            let reload_rect = app
                .hits
                .rect_of(HitId::UpdateReload)
                .unwrap_or_else(|| panic!("missing UpdateReload over {kind} at {width}x{height}"));
            assert_eq!(reload_rect.y, height - 1);
            assert_eq!(
                app.hits.at(reload_rect.x, reload_rect.y),
                Some(HitId::UpdateReload),
                "{kind} at {width}x{height}"
            );
            let buf = term.backend().buffer();
            for col in reload_rect.x..reload_rect.right() {
                assert!(
                    !buf[(col, reload_rect.y)].modifier.contains(Modifier::DIM),
                    "Reload pill dimmed over {kind} at {width}x{height} col={col}"
                );
                assert!(
                    !app.backdrop_dim()
                        .iter()
                        .any(|r| r.contains(col, reload_rect.y)),
                    "Reload pill covered by browser backdrop over {kind} at {width}x{height} col={col}"
                );
            }
            let _ = app.take_os_requests();
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: reload_rect.x,
                row: reload_rect.y,
                modifiers: KeyModifiers::NONE,
            }));
            assert_eq!(
                app.take_os_requests(),
                vec![OsRequest::ApplyUpdate],
                "clicking Reload over {kind} at {width}x{height}"
            );
        }
    }

    // Terminal WorkerRestart pill stays un-dimmed and clickable above open popups
    // (Login, Recovery, Help) at both 80x24 and 100x30.
    for (width, height) in [(80u16, 24u16), (100u16, 30u16)] {
        for kind in ["login", "recovery", "help"] {
            let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
            let mut app = App::new_in_scheme(
                &crate::config::Config::default(),
                Box::new(crate::storage::MemStorage::default()),
                Box::new(crate::probes::TestProbes::default()),
                Some(handle),
                crate::theme::ColorScheme::Dark,
            );
            app.on_worker_crashed(false);
            assert!(app.worker_stopped());
            match kind {
                "login" => {
                    app.modal = Some(Modal::Login(LoginForm::new(None)));
                }
                "recovery" => {
                    app.modal = Some(Modal::Recovery(RecoveryForm::default()));
                }
                "help" => {
                    app.help_open = true;
                }
                _ => unreachable!(),
            }
            let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
            term.draw(|frame| super::draw(frame, &mut app)).unwrap();
            let restart_rect = app
                .hits
                .rect_of(HitId::WorkerRestart)
                .unwrap_or_else(|| panic!("missing WorkerRestart over {kind} at {width}x{height}"));
            assert_eq!(restart_rect.y, height - 1);
            assert_eq!(
                app.hits.at(restart_rect.x, restart_rect.y),
                Some(HitId::WorkerRestart),
                "{kind} at {width}x{height}"
            );
            let buf = term.backend().buffer();
            for col in restart_rect.x..restart_rect.right() {
                assert!(
                    !buf[(col, restart_rect.y)].modifier.contains(Modifier::DIM),
                    "Restart pill dimmed over {kind} at {width}x{height} col={col}"
                );
            }
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: restart_rect.x,
                row: restart_rect.y,
                modifiers: KeyModifiers::NONE,
            }));
            assert!(
                app.take_worker_restart_request(),
                "clicking Restart over {kind} at {width}x{height}"
            );
        }
    }

    // AfterSending and Updating on desktop and narrow phone.
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_update_banner(UpdateBanner::AfterSending);
    let after_desk = render(&mut app, 100, 30);
    assert!(
        after_desk
            .lines()
            .last()
            .unwrap()
            .contains("Updating when it is safe…"),
        "{after_desk}"
    );
    app.set_key_bar(true);
    let after_phone = render(&mut app, 36, 23);
    assert!(
        after_phone
            .lines()
            .last()
            .unwrap()
            .contains("Updating when it is safe…"),
        "{after_phone}"
    );
    let after_tiny = render(&mut app, 24, 23);
    assert!(
        after_tiny
            .lines()
            .last()
            .unwrap()
            .contains("Updating soon…"),
        "{after_tiny}"
    );

    app.set_update_banner(UpdateBanner::Updating);
    let updating_phone = render(&mut app, 36, 23);
    assert!(
        updating_phone.lines().last().unwrap().contains("Updating…"),
        "{updating_phone}"
    );

    // Active toast takes priority over UpdateBanner.
    app.set_update_banner(UpdateBanner::Offer);
    app.show_toast("Copied");
    let toast_over = render(&mut app, 100, 30);
    assert!(toast_over.lines().last().unwrap().contains("Copied"));
    assert!(!toast_over.lines().last().unwrap().contains("Reload"));
    assert!(app.hits.rect_of(HitId::UpdateReload).is_none());

    // page_note renders when no toast or update_banner is active.
    let mut note_app = App::demo();
    note_app.set_platform(Platform::Browser);
    note_app.set_page_note(Some("Open matrix-rat in one tab only"));
    let note_desk = render(&mut note_app, 100, 30);
    assert!(
        note_desk
            .lines()
            .last()
            .unwrap()
            .contains("Open matrix-rat in one tab only"),
        "{note_desk}"
    );
    note_app.set_key_bar(true);
    // At 41 cols on phone, @1 and the page note both fit cleanly.
    let note_phone_41 = render(&mut note_app, 41, 23);
    assert!(
        note_phone_41
            .lines()
            .last()
            .unwrap()
            .contains("Open matrix-rat in one tab only"),
        "{note_phone_41}"
    );
    // At 36 cols (inner_w = 32), @1 would leave 28 cols, so verify page_note renders
    // when no higher-priority item takes the row.
    for room in &mut note_app.rooms {
        room.mention = false;
        room.mentions = 0;
    }
    let note_phone = render(&mut note_app, 36, 23);
    assert!(
        note_phone
            .lines()
            .last()
            .unwrap()
            .contains("Open matrix-rat in one tab only"),
        "{note_phone}"
    );

    // Command palette entry: browser-only and only when Offer is active.
    assert!(!Action::ApplyUpdate.available_on(Platform::Terminal));
    assert!(Action::ApplyUpdate.available_on(Platform::Browser));

    let mut term = App::demo();
    term.set_platform(Platform::Terminal);
    term.set_update_banner(UpdateBanner::Offer);
    term.perform(Action::OpenPalette);
    let Some(Modal::Palette(term_pal)) = &term.modal else {
        panic!("palette should open");
    };
    assert!(
        !term_pal
            .entries
            .iter()
            .any(|e| matches!(e.target, Target::Action(Action::ApplyUpdate)))
    );

    let mut web_idle = App::demo();
    web_idle.set_platform(Platform::Browser);
    web_idle.perform(Action::OpenPalette);
    let Some(Modal::Palette(idle_pal)) = &web_idle.modal else {
        panic!("palette should open");
    };
    assert!(
        !idle_pal
            .entries
            .iter()
            .any(|e| matches!(e.target, Target::Action(Action::ApplyUpdate)))
    );

    let mut web_offer = App::demo();
    web_offer.set_platform(Platform::Browser);
    web_offer.set_update_banner(UpdateBanner::Offer);
    web_offer.perform(Action::OpenPalette);
    for c in "reload".chars() {
        web_offer.on_event(key(KeyCode::Char(c)));
    }
    let Some(Modal::Palette(pal)) = &web_offer.modal else {
        panic!("palette should be open");
    };
    assert_eq!(
        pal.selected_entry().map(|e| (&e.title, e.target.clone())),
        Some((
            &"Reload for new build".to_owned(),
            Target::Action(Action::ApplyUpdate)
        ))
    );
    let _ = web_offer.take_os_requests();
    web_offer.on_event(key(KeyCode::Enter));
    assert_eq!(web_offer.take_os_requests(), vec![OsRequest::ApplyUpdate]);
}

/// What does not fit is reached with the keys, and the window says with which; what fits
/// is as ever.
#[test]
fn a_note_too_long_for_a_low_window_scrolls_to_its_end() {
    use crate::modal::{Modal, ToastPopup};

    let text = "@erin:example.org · Rats: Invitation sent · past messages shared, but their \
                identity changed meanwhile: ask them whether they reset it";
    for (width, height, fits) in [
        (80, 24, true),
        (36, 24, true),
        (36, 11, true),
        (41, 8, true),
        (41, 7, false),
        (41, 6, false),
        (36, 7, false),
        (36, 6, false),
    ] {
        let mut app = App::demo();
        app.modal = Some(Modal::Toast(ToastPopup::new(text)));
        let first = render(&mut app, width, height);
        assert_eq!(
            first.contains("↑↓ scroll"),
            !fits,
            "{width}x{height}:\n{first}"
        );
        assert!(first.contains("Esc close"), "{width}x{height}:\n{first}");
        assert!(
            first.contains("@erin:example.org"),
            "{width}x{height}:\n{first}"
        );
        let press = |app: &mut App, code| {
            app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        };
        for _ in 0..20 {
            press(&mut app, KeyCode::Down);
            render(&mut app, width, height);
        }
        let last = render(&mut app, width, height);
        assert!(last.contains("reset it"), "{width}x{height}:\n{last}");
        assert_eq!(last == first, fits, "{width}x{height}:\n{last}");
        press(&mut app, KeyCode::PageUp);
        press(&mut app, KeyCode::Home);
        assert_eq!(render(&mut app, width, height), first);
        app.on_event(InputEvent::Mouse(crate::input::MouseEvent {
            kind: crate::input::MouseEventKind::ScrollDown,
            column: 5,
            row: 2,
            modifiers: KeyModifiers::NONE,
        }));
        let turned = render(&mut app, width, height);
        assert_eq!(turned == first, fits, "{width}x{height}:\n{turned}");
        press(&mut app, KeyCode::End);
        assert_eq!(render(&mut app, width, height), last);
        press(&mut app, KeyCode::Enter);
        assert!(app.modal.is_none());
    }
}

/// The letters that scroll the other texts scroll a notice as well, and Space closes one
/// the user opened. In one that opened by itself they are the rest of a word.
#[test]
fn letters_scroll_or_close_a_notice_only_where_the_user_opened_it() {
    use crate::modal::{Modal, ToastPopup};

    let text: String = (0..60).map(|n| format!("line {n}\n")).collect();
    let press = |app: &mut App, c| {
        let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        app.on_event(InputEvent::Key(key));
    };
    let mut app = App::demo();
    app.modal = Some(Modal::Toast(ToastPopup::new(text.clone())));
    let first = render(&mut app, 80, 24);
    press(&mut app, 'j');
    assert!(render(&mut app, 80, 24).contains("Notice · 2–"));
    press(&mut app, 'k');
    assert_eq!(render(&mut app, 80, 24), first);
    press(&mut app, ' ');
    assert!(app.modal.is_none());

    app.modal = Some(Modal::Toast(ToastPopup::unasked(text)));
    for c in ['j', 'k', 'j', ' ', 'q'] {
        press(&mut app, c);
        assert_eq!(render(&mut app, 80, 24), first, "{c:?}");
    }
}

#[test]
fn invite_result_toast_keeps_outcome_visible_at_41_cols() {
    use crate::manage::{invited_text, invited_without_text};
    use crate::matrix::PastShared;

    // 30-column user ID: accepted status-line toasts must put the outcome before it.
    const LONG_USER: &str = "@longusername12345:example.org";
    assert_eq!(crate::text::width(LONG_USER), 30);

    let cases = [
        (
            invited_text(false, PastShared::Given).to_owned(),
            "past messages shared",
        ),
        (
            invited_text(false, PastShared::NoVerifiedDevice).to_owned(),
            "no past messages",
        ),
        (
            invited_text(false, PastShared::Unsure).to_owned(),
            "past shared if they have",
        ),
        (
            invited_without_text(false, true).to_owned(),
            "past messages not shared",
        ),
        (
            invited_without_text(false, false).to_owned(),
            "no past messages",
        ),
        (
            format!("{} · {LONG_USER}", invited_text(true, PastShared::Given)),
            "past messages shared",
        ),
        (
            format!(
                "{} · {LONG_USER}",
                invited_text(true, PastShared::NoVerifiedDevice)
            ),
            "no past messages",
        ),
        (
            format!("{} · {LONG_USER}", invited_text(true, PastShared::Unsure)),
            "past shared if they have",
        ),
        (
            format!("{} · {LONG_USER}", invited_without_text(true, true)),
            "past messages not shared",
        ),
        (
            format!("{} · {LONG_USER}", invited_without_text(true, false)),
            "no past messages",
        ),
    ];
    for (text, expected) in cases {
        let mut app = App::demo();
        app.set_key_bar(true);
        app.show_toast(text.as_str());
        let shown = render(&mut app, 41, 23);
        assert!(
            shown.contains(expected),
            "expected {expected:?} in 41-col toast for {text:?}:\n{shown}"
        );
    }
}
