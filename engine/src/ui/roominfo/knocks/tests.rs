//! Requests to join on a phone: how much of a long reason is shown, the buttons, and that a second
//! tap is needed to decline one.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::manage::{InfoPopup, InfoRow};
use crate::modal::Modal;
use crate::ui::roominfo::hit;
use crate::ui::roominfo::tests::full_settings_details;

#[test]
fn join_request_reasons_are_bounded_and_unselected_capped_at_41_cols() {
    use crate::config::Config;
    use crate::matrix::{MatrixHandle, RoomKnockRequest};
    use crate::platform::Platform;

    let huge_reason = format!(
        "{}END500 {}BEYOND500 {}",
        "word ".repeat(88),
        "x ".repeat(40),
        "extra ".repeat(11_000)
    );
    assert!(huge_reason.len() > 60 * 1024);

    let (handle, _rx) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
    app.set_platform(Platform::Browser);
    app.set_key_bar(true);
    app.rooms.push(crate::model::Room::new(
        "!room:example.org",
        "Room",
        crate::model::RoomKind::Room,
    ));
    app.active = 0;

    let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
    let mut details = full_settings_details();
    details.knock_requests = (0..200)
        .map(|i| RoomKnockRequest {
            user_id: format!("@k{i:03}:example.org"),
            name: format!("K{i:03}"),
            reason: Some(huge_reason.clone()),
            acceptable: true,
            declinable: true,
            bannable: true,
        })
        .collect();
    let rows = {
        info.details = Some(details);
        info.rows()
    };
    let leave_idx = rows
        .iter()
        .position(|r| matches!(r, InfoRow::Leave))
        .expect("leave row");
    let knock0_idx = rows
        .iter()
        .position(|r| matches!(r, InfoRow::KnockRequest(0)))
        .expect("knock 0 row");
    let knock199_idx = rows
        .iter()
        .position(|r| matches!(r, InfoRow::KnockRequest(199)))
        .expect("knock 199 row");

    info.selected = leave_idx;
    info.reveal = true;
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
    let read_rows = |terminal: &Terminal<TestBackend>| {
        let buf = terminal.backend().buffer();
        (0..23)
            .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
    };

    // Bring `Leave` into view, then scroll down past it so unselected K000 and K001 are shown.
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    app.on_event(crate::input::InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: 8,
    });
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let screen_rows = read_rows(&terminal);
    let y0 = screen_rows
        .iter()
        .position(|line| line.contains("K000"))
        .unwrap_or_else(|| panic!("K000 row missing:\n{}", screen_rows.join("\n")));
    let y1 = screen_rows
        .iter()
        .position(|line| line.contains("K001"))
        .unwrap_or_else(|| panic!("K001 row missing:\n{}", screen_rows.join("\n")));
    assert_eq!(
        y1 - y0,
        3,
        "unselected K000 should emit 1 row + 2 reason lines:\n{}",
        screen_rows.join("\n")
    );
    assert!(
        screen_rows[y0 + 2].contains('…'),
        "truncated unselected reason missing ellipsis: {:?}",
        screen_rows[y0 + 2]
    );

    // Selected knock request displays the full bounded 500-col reason, never 60 KB.
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.selected = knock0_idx;
        info.reveal = true;
    }
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let mut selected_text = read_rows(&terminal).join("\n");
    // Scroll through the bounded 500-col reason (~17 wrapped lines + buttons at 41×23)
    // so both its tail and K001 immediately after it are verified.
    for _ in 0..2 {
        app.on_event(crate::input::InputEvent::Scroll {
            column: 20,
            row: 10,
            lines: 8,
        });
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        selected_text.push('\n');
        selected_text.push_str(&read_rows(&terminal).join("\n"));
    }
    assert!(
        selected_text.contains("END500"),
        "selected reason did not show bounded tail:\n{selected_text}"
    );
    assert!(
        selected_text.contains("K001"),
        "K001 did not follow K000's bounded reason:\n{selected_text}"
    );
    assert!(
        !selected_text.contains("BEYOND500"),
        "selected reason exceeded 500-col bound:\n{selected_text}"
    );
    assert!(
        !selected_text.contains("extra"),
        "selected reason leaked text beyond 500-col bound:\n{selected_text}"
    );

    // Selecting the last of 200 requests keeps scroll small (proving all 199 unselected
    // 60 KB requests stayed capped instead of expanding to thousands of lines each).
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.selected = knock199_idx;
        info.reveal = true;
    }
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    match &app.modal {
        Some(Modal::RoomInfo(info)) => {
            assert!(
                info.scroll <= 200 * 3 + 50,
                "unbounded unselected knock reasons inflated scroll to {}",
                info.scroll
            );
        }
        other => panic!("expected room info modal: {other:?}"),
    }
}

#[test]
fn join_request_shows_buttons_full_reason_and_touch_hints_at_41_cols() {
    use crate::config::Config;
    use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::{ManageCmd, MatrixCmd, MatrixHandle, RoomKnockRequest};
    use crate::platform::Platform;

    let reason = "Please let me join to help review the weekend notes together.";
    let (handle, mut rx) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
    app.set_platform(Platform::Browser);
    app.set_key_bar(true);
    app.rooms.push(crate::model::Room::new(
        "!room:example.org",
        "Room",
        crate::model::RoomKind::Room,
    ));
    app.active = 0;
    let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
    let mut details = full_settings_details();
    details.knock_requests = vec![RoomKnockRequest {
        user_id: "@carol:example.org".to_owned(),
        name: "Carol".to_owned(),
        reason: Some(reason.to_owned()),
        acceptable: true,
        declinable: true,
        bannable: true,
    }];
    info.details = Some(details);
    info.selected = info
        .rows()
        .iter()
        .position(|r| matches!(r, InfoRow::KnockRequest(0)))
        .expect("knock row");
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let buf = terminal.backend().buffer();
    let words = (0..23)
        .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
        .split([' ', '│'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(words.contains(reason), "reason clipped at 41 cols: {words}");
    assert!(!words.contains("Del"), "phone hint mentioned Del: {words}");
    assert!(
        !words.contains("Alt-B"),
        "phone hint mentioned Alt-B: {words}"
    );
    assert!(
        words.contains("Tap accept / decline / ban"),
        "missing touch hint: {words}"
    );
    assert!(app.hits.rect_of(hit(Click::KnockAccept)).is_some());
    let decline = app
        .hits
        .rect_of(hit(Click::KnockDecline))
        .expect("decline button");
    assert!(app.hits.rect_of(hit(Click::KnockBan)).is_some());

    let click = |column: u16, row: u16| {
        InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    app.on_event(click(decline.x, decline.y));
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let buf = terminal.backend().buffer();
    let confirm_words = (0..23)
        .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
        .split([' ', '│'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        confirm_words.contains("Tap again to decline, Esc to keep"),
        "missing touch decline prompt: {confirm_words}"
    );
    assert!(
        !confirm_words.contains("Del"),
        "touch decline prompt mentioned Del: {confirm_words}"
    );
    let decline_again = app
        .hits
        .rect_of(hit(Click::KnockDecline))
        .expect("decline button after confirm");
    assert_eq!(decline_again, decline);
    app.clicks_apart();
    app.on_event(click(decline_again.x, decline_again.y));
    let mut declined = false;
    while let Ok(cmd) = rx.try_recv() {
        if matches!(
            cmd,
            MatrixCmd::Manage(ManageCmd::DeclineKnock { room_id, user_id, .. })
                if room_id == "!room:example.org" && user_id == "@carol:example.org"
        ) {
            declined = true;
        }
    }
    assert!(declined, "tapping decline twice did not decline knock");
}
