use crate::app::drafts::tests::{connected, type_text};
use crate::matrix::MatrixCmd;

#[test]
fn quitting_saves_the_open_draft_before_the_worker_is_stopped() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.shut_down_worker();
    let mut last = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if !matches!(command, MatrixCmd::Typing { .. }) {
            last.push(command.describe());
        }
    }
    assert_eq!(last, ["SaveDraft(!a, 3 bytes)", "Shutdown"]);
}

#[test]
fn abandon_worker_arms_fence_and_sends_abandon_without_saving_draft() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "unsent draft text");
    let handle = app.matrix.clone().expect("matrix handle");
    assert!(!handle.is_write_fenced());

    app.abandon_worker();
    assert!(app.matrix.is_none());
    assert!(handle.is_write_fenced());

    let mut sent = Vec::new();
    while let Ok(cmd) = commands.try_recv() {
        sent.push(cmd);
    }
    assert!(
        !sent
            .iter()
            .any(|c| matches!(c, MatrixCmd::SaveDraft { .. })),
        "abandon_worker must NOT queue SaveDraft: {sent:?}"
    );
    assert!(
        matches!(sent.last(), Some(MatrixCmd::Abandon)),
        "abandon_worker must send MatrixCmd::Abandon: {sent:?}"
    );
}
