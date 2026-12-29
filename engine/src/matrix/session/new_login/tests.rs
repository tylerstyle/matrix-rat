use super::{Login, commit_fresh_session_tracked};
use crate::matrix::WorkerOptions;
use crate::matrix::keyring::SecretStoreMode;
use crate::matrix::saving::Saving;
use crate::matrix::session::ending::clear_with;
use crate::matrix::session::tests::{
    TestKeyring, closed_while_held, logged_in, logged_in_target, still_held, temp_paths,
};

/// A login whose session cannot be saved (a folder where its file goes) stops with
/// its stores closed ([`super::super::closing::let_go`]): the SDK's own tasks still hold the
/// client then (its encryption setup asks the server), and the logout the login screen offers
/// deletes the stores at once.
#[tokio::test]
async fn a_login_that_cannot_save_its_session_leaves_its_stores_closed() {
    let paths = temp_paths("unsaved-login");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    std::fs::create_dir_all(paths.session_file().join("in-the-way")).unwrap();
    let (slot, held) = crate::matrix::ActiveClientSlot::holding();
    let login = Login::of(&logged_in("DEV1").await).unwrap();
    let saving = Saving::default();
    let err = commit_fresh_session_tracked(&paths, login, &options, &keyring, Some(&slot), &saving)
        .await
        .err()
        .expect("the login stops");
    // At the last step, with the stores open.
    assert!(format!("{err:#}").starts_with("could not write"), "{err:#}");
    assert!(paths.store_dir().is_dir());
    let held = still_held(&held);
    assert!(closed_while_held(&paths, &held).await);
    std::fs::remove_dir_all(paths.session_file()).unwrap();
    clear_with(&paths, Some(&logged_in_target("DEV1")), &keyring).await;
    assert!(!paths.store_dir().exists());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}
