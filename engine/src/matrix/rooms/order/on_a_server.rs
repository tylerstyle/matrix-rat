//! The same with the real worker, at a real server.

use crate::matrix::verify::tests::{another_login, homeserver, new_account, worker_paths};
use crate::matrix::{SecretStoreMode, WorkerOptions, spawn_with};
use crate::worker_scenarios::{App, sends_in_order};

/// At a real server: [`sends_in_order`], which a real browser plays, too
/// (`web/check/scenarios.sh`).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn what_is_sent_in_one_go_comes_in_its_order_on_a_server() {
    let (ann, password) = new_account("orderann").await;
    let (bob, bobs) = new_account("orderbob").await;
    let bob = another_login(&bob, &bobs).await;
    let me = another_login(&ann, &password).await;
    let me = me.user_id().unwrap().to_owned();
    let root = std::env::temp_dir().join(format!("mr-order-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (worker, events) = spawn_with(
        worker_paths(&root, "order"),
        WorkerOptions::app(SecretStoreMode::File, false),
    );
    let mut app = App { worker, events };
    let logged_in = app.log_in(&homeserver(), &ann, &password).await;
    logged_in.expect("the app has caught up");
    let went = sends_in_order(&mut app, &me, &bob).await;
    app.end().await;
    let _ = std::fs::remove_dir_all(&root);
    println!("{}", went.expect("each once, and in its order"));
}
