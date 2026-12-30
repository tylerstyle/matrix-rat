use super::{Relogin, relogin};
use crate::matrix::auth::kv::{Kv, MemoryKv};
use crate::matrix::auth::record::tests::{OTHER, oauth_record};
use crate::matrix::auth::record::{PASSPHRASE, RECORD, Saved, parse, read, remove, write_new};

#[test]
fn a_login_again_keeps_a_store_only_for_its_own_device() {
    let saved = Saved::Record(oauth_record());
    let me = ("@alice:example.org", "DEVICEA");
    let other_device = ("@alice:example.org", "DEVICEB");
    let other_account = ("@bob:example.org", "DEVICEA");
    // The same device with its stores and passphrase: kept.
    assert_eq!(relogin(&saved, me, me, true), Relogin::Keep);
    // The same device without them (stores gone, or the passphrase missing, which
    // the caller says as `stores` false): never new stores for it.
    assert_eq!(relogin(&saved, me, me, false), Relogin::StoresGone);
    // Another device: new stores, with or without the old ones. Another account: not
    // kept, whatever its device is called.
    for stores in [true, false] {
        assert_eq!(relogin(&saved, me, other_device, stores), Relogin::Fresh);
        for other in [
            other_account,
            ("@bob:example.org", "DEVICEB"),
            ("@alice:example.com", "DEVICEA"),
        ] {
            assert_eq!(relogin(&saved, me, other, stores), Relogin::OtherAccount);
            let gone = relogin(&Saved::None, me, other, stores);
            assert_eq!(gone, Relogin::OtherAccount);
        }
    }
    // No record (the device the login asked for as the target): the same device has
    // no stores here; another device gets new ones.
    assert_eq!(relogin(&Saved::None, me, me, false), Relogin::StoresGone);
    assert_eq!(
        relogin(&Saved::None, me, other_device, false),
        Relogin::Fresh
    );
    // Another version's record, a damaged one, or another session's: never written
    // over, whichever device the server names.
    for saved in [Saved::OtherVersion, Saved::Damaged] {
        for new in [me, other_device, other_account] {
            for stores in [true, false] {
                assert_eq!(relogin(&saved, me, new, stores), Relogin::NotKept);
            }
        }
    }
    let theirs = Saved::Record(oauth_record());
    for new in [me, other_device] {
        assert_eq!(relogin(&theirs, other_device, new, true), Relogin::NotKept);
    }
}

#[test]
fn a_login_again_that_is_not_used_never_ends_the_device_it_was_for() {
    let me = ("@alice:example.org", "DEVICEA");
    let other_device = ("@alice:example.org", "DEVICEB");
    let other_account = ("@bob:example.org", "DEVICEA");
    let mut theirs = oauth_record();
    theirs.device = "DEVICEC".to_owned();
    // A newer build's session in another tab, one that cannot be read, another one:
    // the device the login was for may have its keys here all the same.
    for saved in [
        parse(r#"{"version":4294967295}"#),
        parse("not a record"),
        Saved::Record(theirs),
    ] {
        let ends = |new| relogin(&saved, me, new, true).ends(me, new);
        assert!(!ends(me));
        assert!(ends(other_device));
        assert!(ends(other_account));
    }
    let saved = Saved::Record(oauth_record());
    let rule = |new, stores| relogin(&saved, me, new, stores);
    // Another account's goes back, but not one that differs in the case of its name only.
    assert!(rule(other_account, true).ends(me, other_account));
    let me_again = ("@Alice:example.org", "DEVICEA");
    assert_eq!(rule(me_again, true), Relogin::OtherAccount);
    assert!(!rule(me_again, true).ends(me, me_again));
    // Another device whose stores could not be made goes back too.
    assert!(rule(other_device, true).ends(me, other_device));
    // Only a device whose keys are gone is ended itself.
    assert!(!rule(me, true).ends(me, me));
    assert!(rule(me, false).ends(me, me));
}

#[test]
fn a_browser_relogin_refuses_a_session_replaced_while_away() {
    use crate::matrix::auth::oauth::{Pending, Return, take_return};

    let reauth_pending = Pending {
        homeserver: "https://matrix.example.org/".to_owned(),
        issuer: "https://account.example.org/".to_owned(),
        client_id: "01CLIENT".to_owned(),
        token_endpoint: "https://account.example.org/oauth2/token".to_owned(),
        revocation_endpoint: "https://account.example.org/oauth2/revoke".to_owned(),
        redirect_uri: "https://app.example.org/matrix-rat/".to_owned(),
        state: "S7aTe".to_owned(),
        verifier: "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_owned(),
        device_id: "DEVICEA".to_owned(),
        iss_required: false,
        typed_homeserver: None,
        reauth: true,
        reauth_user: Some("@alice:example.org".to_owned()),
        again: false,
        copied: false,
    };
    let session = MemoryKv::default();
    reauth_pending.write(&session).unwrap();
    let Return::Answered {
        pending: returned, ..
    } = take_return(
        &session,
        &MemoryKv::default(),
        Some(zeroize::Zeroizing::new("?code=c&state=S7aTe".to_owned())),
        0.0,
    )
    else {
        panic!("the re-login under way was not read back");
    };
    assert_eq!(returned.reauth_user.as_deref(), Some("@alice:example.org"));

    let local = MemoryKv::default();
    let mut bob = oauth_record();
    bob.user = "@bob:example.org".to_owned();
    bob.device = "DEVICEB".to_owned();
    bob.store = OTHER.to_owned();
    write_new(&local, &bob, "bob-passphrase").unwrap();
    let before_record = local.get(RECORD);
    let before_pass = local.get(PASSPHRASE);

    // Another tab logged in as another account while this tab was away:
    // whatever the server returns, the re-login is not kept and bob's
    // session stays untouched (tokens go back).
    for new in [
        ("@alice:example.org", "DEVICEA"),
        ("@alice:example.org", "NEWDEV"),
        ("@bob:example.org", "DEVICEB"),
    ] {
        let target = returned.relogin_target(new.0);
        assert_eq!(relogin(&read(&local), target, new, true), Relogin::NotKept);
    }
    assert_eq!(local.get(RECORD), before_record);
    assert_eq!(local.get(PASSPHRASE), before_pass);

    // Another tab logged in as the same account on another device: not kept.
    let mut alice_other = oauth_record();
    alice_other.device = "DEVICEB".to_owned();
    alice_other.store = OTHER.to_owned();
    write_new(&local, &alice_other, "alice-b-passphrase").unwrap();
    for new in [
        ("@alice:example.org", "DEVICEA"),
        ("@alice:example.org", "DEVICEB"),
        ("@alice:example.org", "NEWDEV"),
    ] {
        let target = returned.relogin_target(new.0);
        assert_eq!(relogin(&read(&local), target, new, true), Relogin::NotKept);
    }

    // Another account sharing the device id: `reauth_user` still catches it.
    let mut bob_same_device = oauth_record();
    bob_same_device.user = "@bob:example.org".to_owned();
    bob_same_device.store = OTHER.to_owned();
    write_new(&local, &bob_same_device, "bob-a-passphrase").unwrap();
    for new in [
        ("@alice:example.org", "DEVICEA"),
        ("@bob:example.org", "DEVICEA"),
    ] {
        let target = returned.relogin_target(new.0);
        assert_eq!(relogin(&read(&local), target, new, true), Relogin::NotKept);
    }

    // The record was removed while away: the old device's stores are gone
    // (never fresh empty stores for DEVICEA); a server-issued new device is fresh.
    remove(&local);
    assert_eq!(
        relogin(
            &read(&local),
            returned.relogin_target("@alice:example.org"),
            ("@alice:example.org", "DEVICEA"),
            false,
        ),
        Relogin::StoresGone
    );
    assert_eq!(
        relogin(
            &read(&local),
            returned.relogin_target("@alice:example.org"),
            ("@alice:example.org", "NEWDEV"),
            false,
        ),
        Relogin::Fresh
    );

    // Another version's or damaged record: never written over.
    local.set(RECORD, r#"{"version":99}"#).unwrap();
    assert_eq!(
        relogin(
            &read(&local),
            returned.relogin_target("@alice:example.org"),
            ("@alice:example.org", "DEVICEA"),
            true,
        ),
        Relogin::NotKept
    );
    local.set(RECORD, "not json").unwrap();
    assert_eq!(
        relogin(
            &read(&local),
            returned.relogin_target("@alice:example.org"),
            ("@alice:example.org", "DEVICEA"),
            true,
        ),
        Relogin::NotKept
    );

    // When the same session is still saved: same device with stores keeps them,
    // without stores refuses empty stores, and a new device starts fresh.
    write_new(&local, &oauth_record(), "alice-passphrase").unwrap();
    assert_eq!(
        relogin(
            &read(&local),
            returned.relogin_target("@alice:example.org"),
            ("@alice:example.org", "DEVICEA"),
            true,
        ),
        Relogin::Keep
    );
    assert_eq!(
        relogin(
            &read(&local),
            returned.relogin_target("@alice:example.org"),
            ("@alice:example.org", "DEVICEA"),
            false,
        ),
        Relogin::StoresGone
    );
    assert_eq!(
        relogin(
            &read(&local),
            returned.relogin_target("@alice:example.org"),
            ("@alice:example.org", "NEWDEV"),
            true,
        ),
        Relogin::Fresh
    );

    // An older `Pending` written before `reauth_user` existed still rejects a
    // replaced session whose device differs, and guards against empty stores.
    let legacy_json = r#"{"homeserver":"https://matrix.example.org/",
            "issuer":"https://account.example.org/","client_id":"01CLIENT",
            "token_endpoint":"https://account.example.org/oauth2/token",
            "redirect_uri":"https://app.example.org/matrix-rat/",
            "state":"S7aTe","verifier":"v","device_id":"DEVICEA","reauth":true}"#;
    session
        .set(crate::matrix::auth::oauth::PENDING, legacy_json)
        .unwrap();
    let Return::Answered {
        pending: legacy, ..
    } = take_return(
        &session,
        &MemoryKv::default(),
        Some(zeroize::Zeroizing::new("?code=c&state=S7aTe".to_owned())),
        0.0,
    )
    else {
        panic!("the legacy re-login under way was not read back");
    };
    assert_eq!(legacy.reauth_user, None);
    write_new(&local, &bob, "bob-passphrase").unwrap();
    assert_eq!(
        relogin(
            &read(&local),
            legacy.relogin_target("@alice:example.org"),
            ("@alice:example.org", "DEVICEA"),
            true,
        ),
        Relogin::NotKept
    );
    write_new(&local, &alice_other, "alice-b-passphrase").unwrap();
    assert_eq!(
        relogin(
            &read(&local),
            legacy.relogin_target("@alice:example.org"),
            ("@alice:example.org", "DEVICEA"),
            true,
        ),
        Relogin::NotKept
    );
    remove(&local);
    assert_eq!(
        relogin(
            &read(&local),
            legacy.relogin_target("@alice:example.org"),
            ("@alice:example.org", "DEVICEA"),
            false,
        ),
        Relogin::StoresGone
    );
}
