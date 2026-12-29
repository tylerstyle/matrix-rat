use matrix_sdk::Client;
use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::authentication::oauth::{ClientId, OAuthSession, UserSession};

use super::super::new_login::commit_fresh_session;
use super::{Saved, SavedAuth, read_saved, save_tokens};
use crate::matrix::WorkerOptions;
use crate::matrix::auth::{ActiveSession, ReauthKind, RestoreOutcome};
use crate::matrix::keyring::SecretStoreMode;
use crate::matrix::session::ending::clear_with;
use crate::matrix::session::tests::{
    DISK, OFFLINE, TestKeyring, end, logged_in, password_session_of, temp_paths,
};
use crate::matrix::session::{mark_soft_logout, restore_with};

/// A client that has just logged in by the browser, in memory.
async fn logged_in_by_the_browser(refresh_token: &str) -> Client {
    let MatrixSession { meta, mut tokens } =
        password_session_of("@alice:localhost", "DEVICE", "mat_access");
    tokens.refresh_token = Some(refresh_token.to_owned());
    let client = Client::builder()
        .homeserver_url(OFFLINE)
        .build()
        .await
        .unwrap();
    client
        .restore_session(OAuthSession {
            client_id: ClientId::new("the-client".to_owned()),
            user: UserSession { meta, tokens },
        })
        .await
        .unwrap();
    client
}

/// Saved as one with a password, its tokens are never renewed: on matrix.org such a
/// login ends after some minutes.
#[tokio::test]
async fn a_login_by_the_browser_stays_one_on_disk_and_after_a_restart() {
    use matrix_sdk::AuthApi;
    let paths = temp_paths("browser-login-saved");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let client = logged_in_by_the_browser("mar_refresh").await;
    let first = commit_fresh_session(&paths, client, &options, &keyring)
        .await
        .unwrap();
    let by_browser = |active: &ActiveSession| {
        assert!(matches!(active.client.auth_api(), Some(AuthApi::OAuth(_))));
        assert_eq!(active.target.kind, ReauthKind::Browser);
        assert_eq!(active.target.client_id.as_deref(), Some("the-client"));
    };
    by_browser(&first);
    end(&paths, first).await;
    let saved = read_saved(&DISK, &paths).unwrap();
    assert!(matches!(saved.auth, SavedAuth::Browser { .. }));
    let RestoreOutcome::Restored(again) = restore_with(&paths, &options, &keyring).await else {
        panic!("the login by the browser does not open");
    };
    by_browser(&again);
    end(&paths, again).await;
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// What 1.8 and before made of a login by the browser: it is told by its token, and
/// the browser renews it, with the device and store it has.
#[tokio::test]
async fn a_login_by_the_browser_saved_as_one_with_a_password_is_renewed_in_the_browser() {
    let paths = temp_paths("browser-login-disguised");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let client = logged_in_by_the_browser("mar_refresh").await;
    let first = commit_fresh_session(&paths, client, &options, &keyring)
        .await
        .unwrap();
    end(&paths, first).await;
    let as_with_a_password = |refresh: Option<&str>| {
        let mut session = password_session_of("@alice:localhost", "DEVICE", "token");
        session.tokens.refresh_token = refresh.map(str::to_owned);
        let mut saved = read_saved(&DISK, &paths).unwrap();
        saved.auth = SavedAuth::Password { session };
        std::fs::write(paths.session_file(), serde_json::to_vec(&saved).unwrap()).unwrap();
    };
    as_with_a_password(Some("mar_refresh"));
    let RestoreOutcome::NeedReauth { target, .. } = restore_with(&paths, &options, &keyring).await
    else {
        panic!("its tokens cannot be renewed");
    };
    assert_eq!(target.kind, ReauthKind::Browser);
    assert_eq!(target.device_id, "DEVICE");
    assert_eq!(target.client_id, None);
    assert!(paths.store_dir().exists());
    for refresh in [
        None,
        Some("mcr_refresh"),
        Some("syr_refresh"),
        Some("refresh"),
    ] {
        as_with_a_password(refresh);
        let RestoreOutcome::Restored(active) = restore_with(&paths, &options, &keyring).await
        else {
            panic!("a login with a password does not open: {refresh:?}");
        };
        assert_eq!(active.target.kind, ReauthKind::Password, "{refresh:?}");
        end(&paths, active).await;
    }
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[test]
fn legacy_and_reauth_session_json_roundtrip() {
    use matrix_sdk::SessionMeta;
    use matrix_sdk::authentication::SessionTokens;

    let legacy_auth = SavedAuth::Password {
        session: MatrixSession {
            meta: SessionMeta {
                user_id: "@alice:example.org".try_into().unwrap(),
                device_id: "DEV1".into(),
            },
            tokens: SessionTokens {
                access_token: "tok_secret".into(),
                refresh_token: None,
            },
        },
    };
    let legacy_full = Saved {
        homeserver: "https://example.org".into(),
        passphrase: Some("legacy-secret-passphrase".into()),
        soft_logout: false,
        auth: legacy_auth,
        keyring_profile: None,
        queue_taken: None,
        gives_drafts: false,
        set_aside_at: None,
    };
    // Legacy files on disk had no `soft_logout` key at all: verify deserialization without it.
    let mut legacy_val = serde_json::to_value(&legacy_full).unwrap();
    legacy_val.as_object_mut().unwrap().remove("soft_logout");
    let parsed: Saved = serde_json::from_value(legacy_val).unwrap();
    assert!(!parsed.soft_logout);
    assert_eq!(
        parsed.passphrase.as_deref(),
        Some("legacy-secret-passphrase")
    );
    let target = parsed.auth.target(&parsed.homeserver);
    assert_eq!(target.user_id, "@alice:example.org");
    assert_eq!(target.device_id, "DEV1");
    assert_eq!(target.kind, ReauthKind::Password);

    // Soft-logout state drops tokens and omits passphrase when in keyring.
    let soft = Saved {
        homeserver: "https://example.org".into(),
        passphrase: None,
        soft_logout: true,
        auth: SavedAuth::Reauth { target },
        keyring_profile: None,
        queue_taken: None,
        gives_drafts: false,
        set_aside_at: None,
    };
    let encoded = serde_json::to_string(&soft).unwrap();
    assert!(!encoded.contains("passphrase"));
    assert!(!encoded.contains("tok_secret"));
    let decoded: Saved = serde_json::from_str(&encoded).unwrap();
    assert!(decoded.soft_logout);
    assert_eq!(decoded.passphrase, None);
}

/// Saves of a running session name the entry it has, also when its session file
/// cannot be read just then.
#[tokio::test]
async fn saves_of_a_running_session_keep_the_name_of_its_entry() {
    let paths = temp_paths("aside-saves-keep-entry");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::Keyring);
    let session = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    let active = ActiveSession {
        keyring_profile: Some("test/store.previous.1-00".into()),
        ..session
    };
    std::fs::remove_file(paths.session_file()).unwrap();
    save_tokens(
        &paths,
        &active.client,
        &active.passphrase,
        active.in_keyring,
        active.keyring_profile.as_deref(),
        (),
    )
    .await
    .unwrap();
    assert_eq!(
        read_saved(&DISK, &paths)
            .unwrap()
            .keyring_profile
            .as_deref(),
        Some("test/store.previous.1-00")
    );
    std::fs::remove_file(paths.session_file()).unwrap();
    mark_soft_logout(&paths, &active).await.unwrap();
    assert_eq!(
        read_saved(&DISK, &paths)
            .unwrap()
            .keyring_profile
            .as_deref(),
        Some("test/store.previous.1-00")
    );
    end(&paths, active).await;
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn a_session_file_left_half_written_goes_with_the_next_write_and_at_a_logout() {
    let paths = temp_paths("half-a-session");
    paths.create_dirs().unwrap();
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let halves = ["session.json.4242-7.new", "session.json.tmp"];
    // Not the app's own.
    let mine = paths.data_dir.join("session.json.mine");
    std::fs::write(&mine, b"mine").unwrap();
    let leave = || {
        for half in halves {
            std::fs::write(paths.data_dir.join(half), b"half").unwrap();
        }
    };
    let left = || {
        let mut halves = halves.iter().map(|half| paths.data_dir.join(half));
        halves.any(|half| half.exists())
    };

    leave();
    let active = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    assert!(!left(), "a login leaves them");

    leave();
    save_tokens(&paths, &active.client, &active.passphrase, false, None, ())
        .await
        .unwrap();
    assert!(!left(), "saving renewed tokens leaves them");

    leave();
    end(&paths, active).await;
    clear_with(&paths, None, &keyring).await;
    assert!(!left(), "a logout leaves them");
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}
