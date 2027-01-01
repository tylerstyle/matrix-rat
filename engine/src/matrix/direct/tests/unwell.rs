//! A server that is there and has a problem: its sync fails, and the bar says offline. What goes past
//! the send queue is tried all the same, and says what came of it.

use std::sync::atomic::Ordering;

use super::second_try::{
    open_room_for_poll, open_src_for_forward, trigger_end_poll, trigger_forward,
};
use super::stage::*;
use crate::app::App;
use crate::matrix::{MatrixEvent, MatrixEventRx, SyncStatus};

/// What the server says of it, with the answer that it has a problem ([`Turns::broken`]).
const REASON: &str = "Internal error";

async fn goes_offline(app: &mut App, events: &mut MatrixEventRx) {
    let offline = |app: &App| matches!(app.sync, Some(SyncStatus::Offline));
    pump_until(app, events, "offline", |_| false, offline).await;
}

fn toast(app: &App) -> String {
    let toast = app.toast.as_ref();
    toast.map(|(text, _)| text.clone()).unwrap_or_default()
}

async fn end(app: &mut App, mut events: MatrixEventRx) {
    app.shut_down_worker();
    while events.recv().await.is_some() {}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_is_forwarded_while_the_servers_sync_fails() {
    let stage = Stage::new("unwell-forward", false, false).await;
    let (mut app, mut events) = open_src_for_forward(&stage).await;
    stage.turns.broken.store(true, Ordering::SeqCst);
    goes_offline(&mut app, &mut events).await;

    // All of the server has a problem.
    trigger_forward(&mut app);
    let failed = |ev: &MatrixEvent| matches!(ev, MatrixEvent::ForwardResult { .. });
    pump_until(&mut app, &mut events, "a reason", failed, |_| false).await;
    let said = toast(&app);
    assert!(said.ends_with(REASON), "{said}");

    // Its sync alone has one.
    stage.turns.down.store(true, Ordering::SeqCst);
    stage.turns.broken.store(false, Ordering::SeqCst);
    assert!(matches!(app.sync, Some(SyncStatus::Offline)));
    trigger_forward(&mut app);
    let sent = |ev: &MatrixEvent| matches!(ev, MatrixEvent::ForwardResult { result: Ok(()), .. });
    pump_until(&mut app, &mut events, "it is forwarded", sent, |_| false).await;
    end(&mut app, events).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_poll_is_ended_while_the_servers_sync_fails() {
    let stage = Stage::new("unwell-poll", false, false).await;
    let (mut app, mut events) = open_room_for_poll(&stage).await;
    stage.turns.broken.store(true, Ordering::SeqCst);
    goes_offline(&mut app, &mut events).await;

    trigger_end_poll(&mut app);
    let answered = |app: &App| toast(app) != "Ending the poll…";
    pump_until(&mut app, &mut events, "a reason", |_| false, answered).await;
    let said = toast(&app);
    assert!(said.ends_with(REASON), "{said}");

    stage.turns.down.store(true, Ordering::SeqCst);
    stage.turns.broken.store(false, Ordering::SeqCst);
    trigger_end_poll(&mut app);
    let taken = || stage.turns.send_txns.lock().unwrap().len() == 1;
    stage
        .until("the server has the end of the poll", taken)
        .await;
    end(&mut app, events).await;
}

/// What the server answered in one session is no news of the next: before the bar says offline there,
/// that session has told of a failure of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_does_not_go_by_what_the_server_answered_in_the_one_before() {
    let stage = Stage::new("unwell-anew", false, false).await;
    let (mut app, mut events) = open_src_for_forward(&stage).await;
    stage.turns.broken.store(true, Ordering::SeqCst);
    goes_offline(&mut app, &mut events).await;
    let there = |app: &App| !app.connection_lost();
    pump_until(&mut app, &mut events, "an answer", |_| false, there).await;
    end(&mut app, events).await;

    stage.turns.gone.store(true, Ordering::SeqCst);
    app.on_worker_crashed(true);
    let (handle, mut events) = spawn_worker(&stage.root);
    app.attach_worker(handle);
    // (It stops right there, whatever comes next.)
    goes_offline(&mut app, &mut events).await;
    assert!(app.connection_lost());
    end(&mut app, events).await;
}
