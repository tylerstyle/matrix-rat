//! What the recovery key does for this device: it brings the account's keys, but verifies it only if
//! the main key is among them. And what is said of one that does not fit.

use matrix_sdk::ruma::events::secret::request::SecretName;
use matrix_sdk_base::crypto::secret_storage::SecretStorageKey;
use serde_json::json;

use super::{OTHER, Pair, makes_the_identity, me};
use crate::matrix::direct::Door;
use crate::matrix::verify::DeviceTrust;
use crate::matrix::verify::status::{IdentityChecks, security};
use crate::matrix::{Recovered, recovery};

/// Not every app keeps the account's main key in its recovery. Then the recovery key opens the
/// messages and brings the other keys, and this device still does not know the account's
/// identity for sure: that is told apart, for the user to be told.
#[tokio::test(flavor = "multi_thread")]
async fn a_recovery_key_without_the_main_key_does_not_verify_this_device() {
    for with_main_key in [false, true] {
        let pair = Pair::new(OTHER).await;
        let keys = pair.other.export_cross_signing_keys().await.unwrap();
        let mut keys = keys.expect("the other device has the keys");
        let kept = SecretStorageKey::new();
        {
            let mut home = pair.home.lock().unwrap();
            let secrets = [
                (
                    SecretName::CrossSigningMasterKey,
                    keys.master_key.take().filter(|_| with_main_key),
                ),
                (
                    SecretName::CrossSigningSelfSigningKey,
                    keys.self_signing_key.take(),
                ),
                (
                    SecretName::CrossSigningUserSigningKey,
                    keys.user_signing_key.take(),
                ),
            ];
            for (name, secret) in secrets {
                let Some(secret) = secret else {
                    continue;
                };
                let locked = kept.encrypt(secret.clone().into_bytes(), &name);
                let locked = json!({ "encrypted": { kept.key_id(): locked } });
                home.data.insert(name.to_string(), locked);
            }
            let default = json!({ "key": kept.key_id() });
            home.data
                .insert("m.secret_storage.default_key".to_owned(), default);
            let about = serde_json::to_value(kept.event_content()).unwrap();
            home.data.insert(kept.event_type().to_string(), about);
        }
        let keys = pair.client.encryption();
        keys.recovery().recover(&kept.to_base58()).await.unwrap();
        let status = keys.cross_signing_status().await.unwrap();
        assert!(status.has_self_signing && status.has_user_signing);
        let expected = if with_main_key {
            Recovered::All
        } else {
            Recovered::NotTheMainKey
        };
        assert_eq!(
            recovery::recovered(&pair.client, &Door::default()).await,
            expected
        );
        let now = security(
            &pair.client,
            &Door::default(),
            me(),
            &mut IdentityChecks::default(),
        )
        .await;
        assert_eq!(now.device == DeviceTrust::Verified, with_main_key);
        pair.verifier.abandon().await;
    }
}

/// A recovery key that does not do is answered with what is wrong with it, in the few words its
/// window has room for on a narrow screen.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_wrong_with_a_recovery_key_is_said_in_plain_words() {
    let pair = Pair::new(OTHER).await;
    let kept = SecretStorageKey::new();
    let keys = pair.other.export_cross_signing_keys().await.unwrap();
    let main = keys.unwrap().master_key.take().unwrap();
    let name = SecretName::CrossSigningMasterKey;
    let locked = kept.encrypt(main.into_bytes(), &name);
    let unlock = async |typed: &str| {
        let said = recovery::unlock(&pair.client, &recovery::RecoveryKey::typed(typed)).await;
        said.unwrap_err()
    };
    assert_eq!(
        unlock(&kept.to_base58()).await,
        "Your account has no recovery set up."
    );
    {
        let mut home = pair.home.lock().unwrap();
        let default = json!({ "key": kept.key_id() });
        home.data
            .insert("m.secret_storage.default_key".to_owned(), default);
        let about = serde_json::to_value(kept.event_content()).unwrap();
        home.data.insert(kept.event_type().to_string(), about);
        let locked = json!({ "encrypted": { kept.key_id(): locked } });
        home.data.insert(name.to_string(), locked);
    }
    let right = kept.to_base58();
    let mut mistyped = right.clone();
    let last = mistyped.pop().unwrap();
    mistyped.push(if last == 'a' { 'b' } else { 'a' });
    for no_key in ["EsTc 1234", "correct horse battery staple", "", &mistyped] {
        assert_eq!(unlock(no_key).await, recovery::NOT_A_KEY, "{no_key}");
    }
    let another = SecretStorageKey::new().to_base58();
    assert_eq!(unlock(&another).await, recovery::WRONG_KEY);
    // The account has another identity by now, and its recovery still keeps the old one.
    makes_the_identity(&pair.third, &pair.home).await;
    assert_eq!(unlock(&right).await, recovery::KEY_OF_OLD_IDENTITY);
    pair.home.lock().unwrap().down = true;
    assert_eq!(
        unlock(&right).await,
        "Could not unlock your history: the server has a problem; try again later"
    );
    for said in [
        recovery::NOT_A_KEY,
        recovery::WRONG_KEY,
        recovery::KEY_OF_OLD_IDENTITY,
    ] {
        assert!(crate::text::wrap_at_spaces(said, 30).len() <= 3, "{said}");
    }
    pair.verifier.abandon().await;
}
