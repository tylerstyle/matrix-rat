//! A second try after an answer that was lost has the number (the transaction id) of the first, so
//! that the server takes both for one. What the user does once more on purpose, or after the server
//! refused it, has a new one.

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::stage::*;
use crate::action::Action;
use crate::app::App;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::matrix::testing::wait_for;
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixEventRx};
use crate::menu::Run;
use crate::modal::Modal;

fn key_release(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent {
        code,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Release,
    })
}

fn draw_frame(app: &mut App) {
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
}

pub(super) fn trigger_forward(app: &mut App) {
    app.perform(Action::SelectOlder);
    app.perform(Action::ForwardMessage);
    assert!(
        matches!(app.modal, Some(Modal::Palette(_))),
        "forward picker did not open; selected={:?} toast={:?}",
        app.timeline.selected,
        app.toast,
    );
    type_text(app, "Target");
    app.on_event(key_press(KeyCode::Enter));
    assert!(
        app.modal.is_none(),
        "forward picker did not accept Target; rooms={:?}",
        app.rooms
            .iter()
            .map(|r| (&r.id, &r.name))
            .collect::<Vec<_>>(),
    );
}

pub(super) fn trigger_end_poll(app: &mut App) {
    app.perform(Action::SelectOlder);
    app.perform(Action::ContextMenu);
    for _ in 0..20 {
        let on_end = matches!(
            &app.modal,
            Some(Modal::Menu(menu))
                if menu.items.get(menu.selected).is_some_and(|item| item.run == Some(Run::EndPoll))
        );
        if on_end {
            break;
        }
        app.on_event(key_press(KeyCode::Down));
    }
    draw_frame(app);
    app.on_event(key_press(KeyCode::Enter));
    app.on_event(key_release(KeyCode::Enter));
    draw_frame(app);
    app.on_event(key_press(KeyCode::Enter));
    app.on_event(key_release(KeyCode::Enter));
}

pub(super) async fn open_src_for_forward(stage: &Stage) -> (App, MatrixEventRx) {
    let (mut app, mut events) = stage.log_in_app().await;
    open_room_in_app(&mut app, SRC);
    pump_until(
        &mut app,
        &mut events,
        "source message loaded",
        |_| false,
        |app| {
            app.rooms
                .iter()
                .find(|r| r.id == SRC)
                .is_some_and(|r| r.messages.iter().any(|m| m.event_id() == Some(SRC_TEXT)))
        },
    )
    .await;
    stage.take_txns();
    (app, events)
}

pub(super) async fn open_room_for_poll(stage: &Stage) -> (App, MatrixEventRx) {
    let (mut app, mut events) = stage.log_in_app().await;
    open_room_in_app(&mut app, ROOM);
    pump_until(
        &mut app,
        &mut events,
        "poll loaded",
        |_| false,
        |app| {
            app.rooms
                .iter()
                .find(|r| r.id == ROOM)
                .is_some_and(|r| r.messages.iter().any(|m| m.poll.is_some()))
        },
    )
    .await;
    stage.take_txns();
    (app, events)
}

/// Retrying a forward through `App` after a lost server answer must reuse the transaction id.
#[tokio::test(flavor = "multi_thread")]
async fn forward_retried_after_lost_answer_reuses_transaction_id() {
    let stage = Stage::new("forward-retry-txn", false, false).await;
    let (mut app, mut events) = open_src_for_forward(&stage).await;

    stage.turns.cut_send.store(true, Ordering::SeqCst);
    trigger_forward(&mut app);
    pump_until(
        &mut app,
        &mut events,
        "forward failure",
        |ev| matches!(ev, MatrixEvent::ForwardResult { result: Err(_), .. }),
        |_| false,
    )
    .await;

    stage.turns.cut_send.store(false, Ordering::SeqCst);
    trigger_forward(&mut app);
    pump_until(
        &mut app,
        &mut events,
        "forward success",
        |ev| matches!(ev, MatrixEvent::ForwardResult { result: Ok(()), .. }),
        |_| false,
    )
    .await;

    let txns = stage.take_txns();
    let unique: HashSet<_> = txns.iter().collect();
    app.shut_down_worker();
    while events.recv().await.is_some() {}
    assert!(txns.len() >= 2, "expected at least 2 sends, got {txns:?}");
    assert_eq!(
        unique.len(),
        1,
        "forward retry used a new transaction id: {txns:?}"
    );
}

/// Forwarding the same message a second time on purpose after the first succeeded must use a
/// fresh transaction id so the server delivers both copies.
#[tokio::test(flavor = "multi_thread")]
async fn forward_sent_twice_on_purpose_uses_two_transaction_ids() {
    let stage = Stage::new("forward-twice-txn", false, false).await;
    let (mut app, mut events) = open_src_for_forward(&stage).await;

    for step in ["first forward", "second forward"] {
        trigger_forward(&mut app);
        pump_until(
            &mut app,
            &mut events,
            step,
            |ev| matches!(ev, MatrixEvent::ForwardResult { result: Ok(()), .. }),
            |_| false,
        )
        .await;
    }

    let txns = stage.take_txns();
    let unique: HashSet<_> = txns.iter().collect();
    app.shut_down_worker();
    while events.recv().await.is_some() {}
    assert_eq!(txns.len(), 2, "expected 2 sends, got {txns:?}");
    assert_eq!(
        unique.len(),
        2,
        "deliberate second forward reused transaction id: {txns:?}"
    );
}

/// Retrying a forward after a clear server refusal (`403 M_FORBIDDEN`) must use a fresh
/// transaction id.
#[tokio::test(flavor = "multi_thread")]
async fn forward_retried_after_refusal_uses_new_transaction_id() {
    let stage = Stage::new("forward-refused-txn", false, false).await;
    let (mut app, mut events) = open_src_for_forward(&stage).await;

    stage.turns.forbid_send.store(true, Ordering::SeqCst);
    trigger_forward(&mut app);
    pump_until(
        &mut app,
        &mut events,
        "forward refusal",
        |ev| matches!(ev, MatrixEvent::ForwardResult { result: Err(_), .. }),
        |_| false,
    )
    .await;

    stage.turns.forbid_send.store(false, Ordering::SeqCst);
    trigger_forward(&mut app);
    pump_until(
        &mut app,
        &mut events,
        "forward success after refusal",
        |ev| matches!(ev, MatrixEvent::ForwardResult { result: Ok(()), .. }),
        |_| false,
    )
    .await;

    let txns = stage.take_txns();
    let unique: HashSet<_> = txns.iter().collect();
    app.shut_down_worker();
    while events.recv().await.is_some() {}
    assert_eq!(txns.len(), 2, "expected 2 sends, got {txns:?}");
    assert_eq!(
        unique.len(),
        2,
        "forward retry after 403 refusal reused transaction id: {txns:?}"
    );
}

/// The number is that of the message, also of a file that is uploaded anew for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_forwarded_with_the_number_of_the_try_before() {
    let stage = Stage::new("forward-file-txn", true, false).await;
    let (handle, mut events) = stage.log_in(false).await;
    stage.take_txns();
    handle.send(MatrixCmd::Forward {
        from_room_id: SRC.to_owned(),
        event_id: SRC_MEDIA.to_owned(),
        to_room_id: ROOM.to_owned(),
        number: Some("the-number".to_owned()),
    });
    wait_for(&mut events, "the file is forwarded", |ev| {
        matches!(ev, MatrixEvent::ForwardResult { result: Ok(()), .. })
    })
    .await;
    assert_eq!(stage.take_txns(), ["the-number"]);
    stop(handle, events).await;
}

/// Retrying a poll end through `App` after a lost server answer must reuse the transaction id.
#[tokio::test(flavor = "multi_thread")]
async fn end_of_poll_retried_after_lost_answer_reuses_transaction_id() {
    let stage = Stage::new("poll-retry-txn", false, false).await;
    let (mut app, mut events) = open_room_for_poll(&stage).await;

    stage.turns.cut_send.store(true, Ordering::SeqCst);
    trigger_end_poll(&mut app);
    pump_until(
        &mut app,
        &mut events,
        "poll end failure",
        |_| false,
        |app| {
            app.toast
                .as_ref()
                .is_some_and(|(text, _)| text != "Ending the poll…")
        },
    )
    .await;
    let after_first = stage.turns.send_txns.lock().unwrap().len();
    assert!(after_first >= 1, "first poll end never reached server");

    stage.turns.cut_send.store(false, Ordering::SeqCst);
    trigger_end_poll(&mut app);
    stage
        .until("poll end retry sent", || {
            stage.turns.send_txns.lock().unwrap().len() > after_first
        })
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let txns = stage.take_txns();
    let unique: HashSet<_> = txns.iter().collect();
    app.shut_down_worker();
    while events.recv().await.is_some() {}
    assert!(txns.len() >= 2, "expected at least 2 sends, got {txns:?}");
    assert_eq!(
        unique.len(),
        1,
        "end of poll retry used a new transaction id: {txns:?}"
    );
}

/// Retrying a poll end after a clear server refusal (`403 M_FORBIDDEN`) must use a fresh
/// transaction id.
#[tokio::test(flavor = "multi_thread")]
async fn end_of_poll_retried_after_refusal_uses_new_transaction_id() {
    let stage = Stage::new("poll-refused-txn", false, false).await;
    let (mut app, mut events) = open_room_for_poll(&stage).await;

    stage.turns.forbid_send.store(true, Ordering::SeqCst);
    trigger_end_poll(&mut app);
    pump_until(
        &mut app,
        &mut events,
        "poll end refusal",
        |_| false,
        |app| {
            app.toast
                .as_ref()
                .is_some_and(|(text, _)| text != "Ending the poll…")
        },
    )
    .await;
    let after_first = stage.turns.send_txns.lock().unwrap().len();
    assert_eq!(after_first, 1, "expected 1 refused poll end");

    stage.turns.forbid_send.store(false, Ordering::SeqCst);
    trigger_end_poll(&mut app);
    stage
        .until("poll end retry sent after refusal", || {
            stage.turns.send_txns.lock().unwrap().len() > after_first
        })
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let txns = stage.take_txns();
    let unique: HashSet<_> = txns.iter().collect();
    app.shut_down_worker();
    while events.recv().await.is_some() {}
    assert_eq!(txns.len(), 2, "expected 2 sends, got {txns:?}");
    assert_eq!(
        unique.len(),
        2,
        "end of poll retry after 403 refusal reused transaction id: {txns:?}"
    );
}
