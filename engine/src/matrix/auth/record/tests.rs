use super::super::kv::MemoryKv;
use super::*;

const STORE: &str = "mr-00112233445566778899aabb";
const OTHER: &str = "mr-ffeeddccbbaa998877665544";

fn tokens(access: &str) -> Tokens {
    Tokens {
        access: access.to_owned(),
        refresh: Some(format!("{access}-refresh")),
    }
}

fn oauth_record() -> Record {
    Record::new(
        "https://matrix.example.org/".to_owned(),
        STORE.to_owned(),
        Login::Oauth {
            issuer: "https://account.example.org/".to_owned(),
            client_id: Some("01CLIENT".to_owned()),
        },
        "@alice:example.org".to_owned(),
        "DEVICEA".to_owned(),
        tokens("at1"),
    )
}

fn read_back(kv: &MemoryKv) -> Record {
    match read(kv) {
        Saved::Record(record) => record,
        Saved::None | Saved::OtherVersion | Saved::Damaged => panic!("no record"),
    }
}

/// C8-10: a record the browser would not let be read is no "no session": it is
/// held as damaged, no store is taken for unused, it is not set aside (nor written
/// over), and it counts as something there.
#[test]
fn a_record_that_cannot_be_read_keeps_every_store() {
    let kv = MemoryKv::default();
    oauth_record().write(&kv).unwrap();
    kv.set(PASSPHRASE, "passphrase").unwrap();
    kv.fail_reading(RECORD);
    assert!(matches!(read(&kv), Saved::Damaged));
    assert!(stores_kept(&kv).is_none());
    assert_eq!(set_aside(&kv, None), Err(NotSetAside::Refused));
    assert!(anything_kept(&kv, Some(&[])));
    // A session set aside that cannot be read may name any store.
    let other = MemoryKv::default();
    let (previous, _) = previous_keys(2);
    other.set(&previous, "x").unwrap();
    other.fail_reading(&previous);
    assert!(stores_kept(&other).is_none());
    // Nor is that place taken for another.
    oauth_record().write(&other).unwrap();
    assert_eq!(set_aside(&other, None), Ok(Some(1)));
    let third = MemoryKv::default();
    oauth_record().write(&third).unwrap();
    for n in 1..=PREVIOUS_MOST {
        third.fail_reading(&previous_keys(n).0);
    }
    // Not "full" (that would ask to clear the site's data): refused.
    assert_eq!(set_aside(&third, None), Err(NotSetAside::Refused));
    // A mark that cannot be read decides nothing and is not written over.
    let marked = MemoryKv::default();
    marked.set(FORMAT, r#"{"format":99}"#).unwrap();
    marked.fail_reading(FORMAT);
    assert_eq!(format_found(&marked), format::Found::Usable { due: false });
    mark_format(&marked);
    assert_eq!(marked.peek(FORMAT).as_deref(), Some(r#"{"format":99}"#));
}

#[test]
fn a_newer_builds_mark_holds_while_anything_of_the_page_is_there() {
    let kv = MemoryKv::default();
    let newer = r#"{"format":99,"since":"9.1.0"}"#;
    kv.set(FORMAT, newer).unwrap();
    assert_eq!(
        format_found(&kv),
        format::Found::Newer(Some("9.1.0".to_owned()))
    );
    // Nothing kept: the mark speaks for nothing.
    let unrelated = ["mr-keep-test".to_owned(), "other".to_owned()];
    assert!(!anything_kept(&kv, Some(&unrelated)));
    // A database of ours, one that could not be listed, a record, a passphrase, a
    // session set aside: each is enough.
    assert!(anything_kept(
        &kv,
        Some(&[format!("{STORE}::matrix-sdk-crypto")])
    ));
    assert!(anything_kept(&kv, Some(&[format!("backup-{STORE}-1")])));
    assert!(anything_kept(&kv, None));
    for key in [
        RECORD,
        PASSPHRASE,
        "mr.previous.3.session",
        "mr.previous.20.passphrase",
    ] {
        kv.set(key, "x").unwrap();
        assert!(anything_kept(&kv, Some(&unrelated)), "{key}");
        kv.remove(key);
    }
    // A good open writes this build's mark over one that speaks for nothing, and
    // leaves its own as it is.
    mark_format(&kv);
    let ours = kv.get(FORMAT).unwrap();
    assert_eq!(ours, format::mark());
    assert_eq!(format_found(&kv), format::Found::Usable { due: false });
    kv.set(FORMAT, r#"{"format":0}"#).unwrap();
    mark_format(&kv);
    assert_eq!(kv.get(FORMAT).unwrap(), ours);
    // A logout's removal leaves it (the page drops it itself, browser.rs `clear`).
    remove(&kv);
    assert_eq!(kv.get(FORMAT).unwrap(), ours);
}

#[test]
fn the_record_comes_back_as_written() {
    let kv = MemoryKv::default();
    assert!(matches!(read(&kv), Saved::None));
    oauth_record().write(&kv).unwrap();
    let back = read_back(&kv);
    assert_eq!(back.version, VERSION);
    assert_eq!(back.homeserver, "https://matrix.example.org/");
    assert_eq!(back.store, STORE);
    assert!(
        back.login
            == Login::Oauth {
                issuer: "https://account.example.org/".to_owned(),
                client_id: Some("01CLIENT".to_owned()),
            }
    );
    assert_eq!(back.user, "@alice:example.org");
    assert_eq!(back.device, "DEVICEA");
    assert!(back.tokens == Some(tokens("at1")));
    assert!(!back.soft_logout && !back.needs_reauth());
    // No mark is written while there is none.
    assert!(!kv.get(RECORD).unwrap().contains("soft_logout"));

    let target = back.target();
    assert_eq!(target.kind, ReauthKind::Browser);
    assert_eq!(target.client_id.as_deref(), Some("01CLIENT"));
    assert_eq!(target.device_id, "DEVICEA");
    let Some(AuthSession::OAuth(session)) = back.auth_session() else {
        panic!("an OAuth session");
    };
    assert_eq!(session.client_id.as_str(), "01CLIENT");
    assert_eq!(session.user.meta.device_id.as_str(), "DEVICEA");
    assert_eq!(session.user.tokens.access_token, "at1");
    assert_eq!(
        session.user.tokens.refresh_token.as_deref(),
        Some("at1-refresh")
    );
}

#[test]
fn a_password_login_restores_as_one() {
    let kv = MemoryKv::default();
    let mut record = oauth_record();
    record.login = Login::Password;
    record.write(&kv).unwrap();
    let back = read_back(&kv);
    assert_eq!(back.target().kind, ReauthKind::Password);
    assert_eq!(back.target().client_id, None);
    let Some(AuthSession::Matrix(session)) = back.auth_session() else {
        panic!("a Matrix session");
    };
    assert_eq!(session.meta.user_id.as_str(), "@alice:example.org");
    assert_eq!(session.tokens.access_token, "at1");
}

#[test]
fn a_record_of_another_format_or_a_damaged_one_is_not_used() {
    let written = serde_json::to_value(oauth_record()).unwrap();
    let with = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut value = written.clone();
        change(&mut value);
        parse(&value.to_string())
    };
    assert!(matches!(
        with(&|v| v["version"] = 2.into()),
        Saved::OtherVersion
    ));
    assert!(matches!(
        with(&|v| v["version"] = 0.into()),
        Saved::OtherVersion
    ));
    // A newer format may change anything else too.
    assert!(matches!(
        with(&|v| {
            v["version"] = 7.into();
            v["login"] = "something new".into();
        }),
        Saved::OtherVersion
    ));
    let damaged: [&dyn Fn(&mut serde_json::Value); 7] = [
        &|v| {
            v.as_object_mut().unwrap().remove("version");
        },
        &|v| v["version"] = "1".into(),
        &|v| v["store"] = "mrw-0011223344aa".into(),
        &|v| v["store"] = format!("{STORE}x").into(),
        &|v| v["user"] = "alice".into(),
        &|v| v["homeserver"] = "not an address".into(),
        // A login by the browser with tokens but no client id cannot be refreshed.
        &|v| {
            v["login"].as_object_mut().unwrap().remove("client_id");
        },
    ];
    for change in damaged {
        assert!(matches!(with(change), Saved::Damaged));
    }
    assert!(matches!(parse("not json"), Saved::Damaged));
    assert!(matches!(parse("[1]"), Saved::Damaged));
    assert!(matches!(parse(""), Saved::Damaged));
}

#[test]
fn the_soft_logout_mark_comes_back_and_a_new_login_clears_it() {
    let kv = MemoryKv::default();
    let mut record = oauth_record();
    record.mark_soft_logout();
    record.write(&kv).unwrap();
    let mut back = read_back(&kv);
    assert!(back.soft_logout && back.needs_reauth());
    assert!(back.tokens.is_none() && back.auth_session().is_none());
    // Logging in again keeps the server, the account, the device and the client.
    let target = back.target();
    assert_eq!(target.homeserver, "https://matrix.example.org/");
    assert_eq!(target.user_id, "@alice:example.org");
    assert_eq!(target.device_id, "DEVICEA");
    assert_eq!(target.client_id.as_deref(), Some("01CLIENT"));

    // Tokens of another account or device are not this session's.
    assert!(!back.take_tokens("@bob:example.org", "DEVICEA", tokens("x"), None));
    assert!(!back.take_tokens("@alice:example.org", "DEVICEB", tokens("x"), None));
    assert!(back.needs_reauth());
    assert!(back.take_tokens("@alice:example.org", "DEVICEA", tokens("at2"), None));
    back.write(&kv).unwrap();
    let again = read_back(&kv);
    assert!(!again.soft_logout && !again.needs_reauth());
    assert!(again.tokens == Some(tokens("at2")));
}

#[test]
fn a_client_id_that_did_not_come_back_is_dropped_from_the_record() {
    let mut record = oauth_record();
    record.mark_soft_logout();
    assert!(!record.drop_client_id("ANOTHER"));
    assert_eq!(record.target().client_id.as_deref(), Some("01CLIENT"));
    assert!(record.drop_client_id("01CLIENT"));
    assert!(record.needs_reauth());
    assert_eq!(record.target().client_id, None);
    // Still a record to log in again with.
    let kv = MemoryKv::default();
    record.write(&kv).unwrap();
    assert!(read_back(&kv).needs_reauth());
    let mut password = oauth_record();
    password.login = Login::Password;
    password.mark_soft_logout();
    assert!(!password.drop_client_id("01CLIENT"));
}

/// A login again that did not come back (in a page that is not current) never
/// takes the client id and the tokens of a session that runs: renewed meanwhile,
/// the record no longer waits for a login again.
#[test]
fn a_running_session_keeps_its_client_id_and_tokens() {
    let mut record = oauth_record();
    assert!(!record.needs_reauth());
    assert!(!record.drop_client_id("01CLIENT"));
    assert_eq!(record.target().client_id.as_deref(), Some("01CLIENT"));
    assert!(record.tokens == Some(tokens("at1")));
    // Renewed after a soft logout: the same.
    record.mark_soft_logout();
    assert!(record.take_tokens("@alice:example.org", "DEVICEA", tokens("at2"), None));
    assert!(!record.drop_client_id("01CLIENT"));
    assert!(record.tokens == Some(tokens("at2")) && !record.needs_reauth());
}

/// Tokens are never kept in a login by the browser's record without the client id
/// that refreshes them: the running client's is taken with them.
#[test]
fn refreshed_tokens_come_with_the_running_clients_id() {
    let mut record = oauth_record();
    record.mark_soft_logout();
    assert!(record.drop_client_id("01CLIENT"));
    // Without one: refused (the record would read as damaged).
    assert!(!record.take_tokens("@alice:example.org", "DEVICEA", tokens("at2"), None));
    assert!(record.tokens.is_none());
    // With the running client's: kept, and the record is sound again.
    assert!(record.take_tokens(
        "@alice:example.org",
        "DEVICEA",
        tokens("at2"),
        Some("01RUNNING")
    ));
    assert_eq!(record.target().client_id.as_deref(), Some("01RUNNING"));
    let kv = MemoryKv::default();
    record.write(&kv).unwrap();
    assert!(read_back(&kv).tokens == Some(tokens("at2")));
    // A password login's record has no client id to take.
    let mut password = oauth_record();
    password.login = Login::Password;
    assert!(password.take_tokens("@alice:example.org", "DEVICEA", tokens("x"), None));
    assert!(password.login == Login::Password);
}

/// A [`Kv`] that refuses to write the record.
#[derive(Default)]
struct NoRecord(MemoryKv);

impl Kv for NoRecord {
    fn read(&self, name: &str) -> Result<Option<String>, Unreadable> {
        self.0.read(name)
    }
    fn set(&self, name: &str, value: &str) -> Result<(), Refused> {
        if name == RECORD {
            return Err(Refused);
        }
        self.0.set(name, value)
    }
    fn remove(&self, name: &str) {
        self.0.remove(name);
    }
}

#[test]
fn a_new_login_keeps_its_record_and_passphrase_together_or_neither() {
    let kv = MemoryKv::default();
    write_new(&kv, &oauth_record(), "new-passphrase").unwrap();
    assert_eq!(kv.get(PASSPHRASE).as_deref(), Some("new-passphrase"));
    assert!(matches!(read(&kv), Saved::Record(_)));

    // The record cannot be written: the old pair stays as it was.
    let full = NoRecord::default();
    full.0.set(RECORD, "old record").unwrap();
    full.0.set(PASSPHRASE, "old-passphrase").unwrap();
    assert!(write_new(&full, &oauth_record(), "new-passphrase").is_err());
    assert_eq!(full.get(PASSPHRASE).as_deref(), Some("old-passphrase"));
    assert_eq!(full.get(RECORD).as_deref(), Some("old record"));
    // With no old passphrase, none is left behind.
    let empty = NoRecord::default();
    assert!(write_new(&empty, &oauth_record(), "new-passphrase").is_err());
    assert_eq!(empty.get(PASSPHRASE), None);
}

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
    use super::super::oauth::{Pending, Return, take_return};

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
        .set(super::super::oauth::PENDING, legacy_json)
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

#[test]
fn the_stores_are_there_when_their_crypto_store_is() {
    let names: Vec<String> = [
        format!("{STORE}::matrix-sdk-state"),
        format!("{STORE}::matrix-sdk-crypto"),
        format!("{OTHER}::matrix-sdk-state"),
    ]
    .into();
    assert!(stores_exist(&names, STORE));
    // Without its crypto store, a store is not there (its keys are gone).
    assert!(!stores_exist(&names, OTHER));
    assert!(!stores_exist(&[], STORE));
    assert!(!stores_exist(
        &[format!("{STORE}::matrix-sdk-crypto-meta")],
        STORE
    ));
}

#[test]
fn only_known_notes_go_over_a_reload() {
    // Ours, beside the record and the passphrase (in `sessionStorage`).
    assert!(NOTE.starts_with("mr.") && NOTE != RECORD && NOTE != PASSPHRASE);
    for note in [LOGGED_OUT_UNTOLD, LOGGED_OUT_EXPIRED] {
        let code = note_code(note).expect("a known note");
        assert!(!code.contains(' '));
        assert_eq!(note_text(code), Some(note));
    }
    assert_eq!(note_code("Something else."), None);
    assert_eq!(note_text("Something else."), None);
    assert_eq!(note_text(""), None);

    // Consuming `mr.note` clears it so a reload / bfcache restore never replays it,
    // and unknown raw text is never stored or returned.
    let session = MemoryKv::default();
    keep_note_in(&session, "raw untrusted text <script>");
    assert_eq!(session.get(NOTE), None);

    keep_note_in(&session, LOGGED_OUT_UNTOLD);
    assert_eq!(session.get(NOTE).as_deref(), Some("logged-out-untold"));
    assert_eq!(take_note_from(&session), Some(LOGGED_OUT_UNTOLD));
    assert_eq!(session.get(NOTE), None);
    assert_eq!(take_note_from(&session), None);

    // Even a planted arbitrary mr.note value is deleted and yields None.
    session.set(NOTE, "user@example.org secret").unwrap();
    assert_eq!(take_note_from(&session), None);
    assert_eq!(session.get(NOTE), None);
}

#[test]
fn removing_the_session_takes_the_passphrase_too() {
    let kv = MemoryKv::default();
    oauth_record().write(&kv).unwrap();
    kv.set(PASSPHRASE, "secret").unwrap();
    kv.set(NOTICE_KEY, "00112233").unwrap();
    remember_homeserver(&kv, "matrix.example.org");
    kv.set("mr.config", "kept").unwrap();
    remove(&kv);
    assert!(matches!(read(&kv), Saved::None));
    assert_eq!(kv.get(PASSPHRASE), None);
    assert_eq!(kv.get(NOTICE_KEY), None);
    assert_eq!(last_homeserver(&kv).as_deref(), Some("matrix.example.org"));
    assert_eq!(kv.get("mr.config").as_deref(), Some("kept"));

    // Preserves bare names, host:port, and explicit http(s) URLs as typed; strips
    // control characters on write and refuses planted control characters, overlong
    // strings, userinfo, and non-http(s) schemes on read.
    remember_homeserver(&kv, "  localhost:6167\t\n ");
    assert_eq!(last_homeserver(&kv).as_deref(), Some("localhost:6167"));
    remember_homeserver(&kv, "http://127.0.0.1:6167");
    assert_eq!(
        last_homeserver(&kv).as_deref(),
        Some("http://127.0.0.1:6167")
    );
    remember_homeserver(&kv, "https://example.org/matrix");
    assert_eq!(
        last_homeserver(&kv).as_deref(),
        Some("https://example.org/matrix")
    );
    // Bare name with a single trailing `/` stores the bare name; double slash is refused.
    remember_homeserver(&kv, "matrix.org/");
    assert_eq!(last_homeserver(&kv).as_deref(), Some("matrix.org"));
    remember_homeserver(&kv, "matrix.org:8448/");
    assert_eq!(last_homeserver(&kv).as_deref(), Some("matrix.org:8448"));
    kv.remove(LAST_HOMESERVER);
    remember_homeserver(&kv, "matrix.org//");
    assert_eq!(last_homeserver(&kv), None);
    remember_homeserver(&kv, "matrix.org/path/");
    assert_eq!(last_homeserver(&kv), None);
    // URL form keeps its trailing `/` when clean, but refuses any query or fragment
    // on both write and read.
    remember_homeserver(&kv, "https://hs.example/");
    assert_eq!(last_homeserver(&kv).as_deref(), Some("https://hs.example/"));
    kv.remove(LAST_HOMESERVER);
    remember_homeserver(&kv, "https://hs.example/?token=secret");
    assert_eq!(last_homeserver(&kv), None);
    remember_homeserver(&kv, "https://hs.example/#frag");
    assert_eq!(last_homeserver(&kv), None);
    remember_homeserver(&kv, "https://hs.example/?");
    assert_eq!(last_homeserver(&kv), None);
    remember_homeserver(&kv, "https://hs.example/#");
    assert_eq!(last_homeserver(&kv), None);
    kv.set(LAST_HOMESERVER, "https://hs.example/?token=secret")
        .unwrap();
    assert_eq!(last_homeserver(&kv), None);
    kv.set(LAST_HOMESERVER, "https://hs.example/#frag").unwrap();
    assert_eq!(last_homeserver(&kv), None);
    kv.set(LAST_HOMESERVER, "https://matrix.example.org\t\n")
        .unwrap();
    assert_eq!(last_homeserver(&kv), None);
    kv.set(LAST_HOMESERVER, "matrix.org\r\nbar").unwrap();
    assert_eq!(last_homeserver(&kv), None);
    kv.set(LAST_HOMESERVER, "matrix.org\x1b[31m").unwrap();
    assert_eq!(last_homeserver(&kv), None);
    kv.set(LAST_HOMESERVER, "user:pass@matrix.org").unwrap();
    assert_eq!(last_homeserver(&kv), None);
    kv.set(LAST_HOMESERVER, &format!("{}.org", "a".repeat(253)))
        .unwrap();
    assert_eq!(last_homeserver(&kv), None);
    kv.set(LAST_HOMESERVER, "javascript:alert(1)").unwrap();
    assert_eq!(last_homeserver(&kv), None);
    kv.set(LAST_HOMESERVER, "not a url").unwrap();
    assert_eq!(last_homeserver(&kv), None);
}

#[test]
fn new_names_and_passphrases_are_hex_of_the_random_bytes() {
    let store = new_store_prefix(&[0xab; STORE_RANDOM]);
    assert_eq!(store, format!("mr-{}", "ab".repeat(STORE_RANDOM)));
    assert!(is_store_prefix(&store));
    assert_eq!(
        new_passphrase(&[7; PASSPHRASE_RANDOM]),
        "07".repeat(PASSPHRASE_RANDOM)
    );
}

#[test]
fn at_start_our_databases_not_in_use_are_deleted() {
    let names: Vec<String> = [
        STORE,
        &format!("{STORE}::matrix-sdk-state"),
        &format!("{STORE}::matrix-sdk-crypto"),
        &format!("{STORE}::matrix-sdk-crypto-meta"),
        &format!("{STORE}::media"),
        &format!("backup-{STORE}-1764300000000"),
        OTHER,
        &format!("{OTHER}::matrix-sdk-crypto"),
        &format!("{OTHER}::event-cache"),
        &format!("backup-{OTHER}-1764300000000"),
        // The test build's (step 19), another site's, and look-alikes.
        "mrw-0a1b2c3d4e5f",
        "mrw-0a1b2c3d4e5f::matrix-sdk-crypto",
        "keyval-store",
        "mr-00112233",
        &format!("{STORE}0"),
        &format!("{STORE}-x"),
        &format!("backup-{STORE}"),
        &format!("backup-{STORE}::x"),
        "MR-00112233445566778899AABB",
    ]
    .iter()
    .map(|name| (*name).to_owned())
    .collect();
    let others = [
        OTHER.to_owned(),
        format!("{OTHER}::matrix-sdk-crypto"),
        format!("{OTHER}::event-cache"),
        format!("backup-{OTHER}-1764300000000"),
    ];
    assert_eq!(unused_databases(&names, &[STORE.to_owned()]), others);
    // No session: every store of ours goes, nothing else.
    let mut all: Vec<String> = names[..6].to_vec();
    all.extend(others.iter().cloned());
    assert_eq!(unused_databases(&names, &[]), all);
    // Both kept: none of ours goes.
    assert!(unused_databases(&names, &[STORE.to_owned(), OTHER.to_owned()]).is_empty());

    // Another version's record or a damaged one: no store is known to be unused.
    assert_eq!(Saved::OtherVersion.stores_in_use(), None);
    assert_eq!(Saved::Damaged.stores_in_use(), None);
    assert_eq!(Saved::None.stores_in_use(), Some(None));
    assert_eq!(
        Saved::Record(oauth_record()).stores_in_use(),
        Some(Some(STORE))
    );
}

/// A store's databases, as the browser lists them.
fn databases_of(store: &str) -> Vec<String> {
    vec![
        store.to_owned(),
        format!("{store}::matrix-sdk-crypto"),
        format!("{store}::event-cache"),
    ]
}

/// A new login over a saved session that could not be opened (another version's, a
/// damaged one, or one whose stores would not open) sets it aside with its
/// passphrase: the next start deletes none of its stores, and logging out does.
#[test]
fn a_new_login_over_a_saved_session_keeps_it_and_its_stores_until_a_logout() {
    let mut names = databases_of(STORE);
    names.extend(databases_of(OTHER));
    for (saved, ours) in [
        (
            r#"{"version":99,"store":"mr-00112233445566778899aabb"}"#.to_owned(),
            false,
        ),
        ("not json".to_owned(), false),
        (serde_json::to_string(&oauth_record()).unwrap(), true),
    ] {
        let local = MemoryKv::default();
        local.set(RECORD, &saved).unwrap();
        local.set(PASSPHRASE, "old-passphrase").unwrap();
        // The new login: the old one set aside, then its own record written.
        let now = Some(1_800_000_000);
        assert_eq!(set_aside(&local, now), Ok(Some(1)));
        let mut new = oauth_record();
        new.store = OTHER.to_owned();
        new.device = "DEVICEB".to_owned();
        write_new(&local, &new, "new-passphrase").unwrap();
        assert_eq!(read_back(&local).store, OTHER);
        let (record, passphrase) = previous_keys(1);
        // A record of ours goes without its tokens, dated; anything else as it was.
        let aside = if ours {
            let mut stripped = oauth_record();
            stripped.tokens = None;
            stripped.set_aside_at = now;
            serde_json::to_string(&stripped).unwrap()
        } else {
            saved.clone()
        };
        assert_eq!(local.get(&record).as_deref(), Some(aside.as_str()));
        assert_eq!(local.get(&passphrase).as_deref(), Some("old-passphrase"));
        // The next start deletes nothing of the old stores.
        let unused = match stores_kept(&local) {
            Some(keep) => unused_databases(&names, &keep),
            None => Vec::new(),
        };
        assert!(unused.is_empty(), "{unused:?}");
        // A second new login takes the next place.
        assert_eq!(set_aside(&local, None), Ok(Some(2)));
        assert_eq!(
            previous_of(&local, "@alice:example.org").len(),
            if ours { 2 } else { 1 }
        );
        // Logging out as alice discards hers: the next start deletes their stores.
        // One whose account is not known stays, and with it every store.
        remove(&local);
        remove_previous(&local, Some("@alice:example.org"));
        let (first, _) = previous_keys(1);
        let (second, _) = previous_keys(2);
        assert_eq!(local.get(&second), None);
        if ours {
            assert_eq!(local.get(&first), None);
            assert_eq!(stores_kept(&local), Some(Vec::new()));
            assert_eq!(unused_databases(&names, &[]), names);
        } else {
            assert_eq!(local.get(&first).as_deref(), Some(saved.as_str()));
            assert_eq!(stores_kept(&local), None);
        }
    }
}

/// A logout keeps the sessions set aside of other accounts, with their passphrases
/// and stores; without an account it keeps them all.
#[test]
fn a_logout_keeps_the_sessions_set_aside_of_other_accounts() {
    let local = MemoryKv::default();
    let mut bobs = oauth_record();
    bobs.user = "@bob:example.org".to_owned();
    bobs.store = OTHER.to_owned();
    bobs.write(&local).unwrap();
    local.set(PASSPHRASE, "bobs-passphrase").unwrap();
    assert_eq!(set_aside(&local, None), Ok(Some(1)));
    // Alice logs in over it, then again (her first session set aside too).
    write_new(&local, &oauth_record(), "alices-passphrase").unwrap();
    assert_eq!(set_aside(&local, None), Ok(Some(2)));
    write_new(&local, &oauth_record(), "alices-second").unwrap();
    assert_eq!(previous_of(&local, "@alice:example.org"), [2]);
    assert_eq!(previous_of(&local, "@bob:example.org"), [1]);
    remove_previous(&local, None);
    assert_eq!(previous_of(&local, "@alice:example.org"), [2]);
    remove(&local);
    remove_previous(&local, Some("@alice:example.org"));
    let (record, passphrase) = previous_keys(1);
    assert!(local.get(&record).is_some());
    assert_eq!(local.get(&passphrase).as_deref(), Some("bobs-passphrase"));
    assert_eq!(
        previous_of(&local, "@alice:example.org"),
        Vec::<usize>::new()
    );
    // Bob's stores are not unused.
    assert_eq!(stores_kept(&local), Some(vec![OTHER.to_owned()]));
}

#[test]
fn a_set_aside_that_cannot_be_made_changes_nothing() {
    // As many as the terminal keeps.
    assert_eq!(PREVIOUS_MOST, crate::storage::ASIDE_MOST);
    // Nothing saved: nothing to set aside.
    let local = MemoryKv::default();
    assert_eq!(set_aside(&local, None), Ok(None));
    local.set(PASSPHRASE, "lone").unwrap();
    assert_eq!(set_aside(&local, None), Ok(None));
    // Every place taken: the login is not kept, and no place is written over.
    let local = MemoryKv::default();
    oauth_record().write(&local).unwrap();
    local.set(PASSPHRASE, "old-passphrase").unwrap();
    for n in 1..=PREVIOUS_MOST {
        assert_eq!(set_aside(&local, None), Ok(Some(n)));
    }
    let everything = |kv: &MemoryKv| {
        let mut names = vec![RECORD.to_owned(), PASSPHRASE.to_owned()];
        for n in 1..=PREVIOUS_MOST + 1 {
            let (record, passphrase) = previous_keys(n);
            names.extend([record, passphrase]);
        }
        names
            .into_iter()
            .map(|name| kv.get(&name))
            .collect::<Vec<_>>()
    };
    let before = everything(&local);
    assert_eq!(set_aside(&local, None), Err(NotSetAside::Full));
    assert_eq!(everything(&local), before);
    // A copy whose login was not kept goes again.
    unset_aside(&local, 3);
    assert_eq!(set_aside(&local, None), Ok(Some(3)));
    // The browser refuses to keep it: nothing half-written is left.
    let refusing = NoPrevious::default();
    oauth_record().write(&refusing.0).unwrap();
    refusing.0.set(PASSPHRASE, "old-passphrase").unwrap();
    assert_eq!(set_aside(&refusing, None), Err(NotSetAside::Refused));
    let (record, passphrase) = previous_keys(1);
    assert_eq!(refusing.get(&record), None);
    assert_eq!(refusing.get(&passphrase), None);
}

/// Refuses the set-aside passphrase, as a full storage might.
#[derive(Default)]
struct NoPrevious(MemoryKv);

impl Kv for NoPrevious {
    fn read(&self, name: &str) -> Result<Option<String>, Unreadable> {
        self.0.read(name)
    }
    fn set(&self, name: &str, value: &str) -> Result<(), Refused> {
        if name.starts_with(PREVIOUS) && name.ends_with(".passphrase") {
            return Err(Refused);
        }
        self.0.set(name, value)
    }
    fn remove(&self, name: &str) {
        self.0.remove(name);
    }
}

/// An error as the SDK's IndexedDB stores give it, around the browser's exception.
#[derive(Debug)]
struct Wrapped(&'static str, Option<Box<Wrapped>>);

impl std::fmt::Display for Wrapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Wrapped {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.1.as_deref().map(|inner| inner as _)
    }
}

/// Each store's words for a database of a newer version, as the SDK writes them:
/// the state and crypto stores' `DomException`, the event cache and media
/// stores' as a transaction's error, and the crypto store's own check.
#[test]
fn stores_of_a_newer_version_are_told_from_other_failures() {
    for text in [
        "DomException VersionError (0): The requested version (1) is less than the existing version (3).",
        "transaction: DomException VersionError (0): The requested version (11) is less than the existing version (999).",
        "The schema version of the crypto store is too new. Existing version: 999; max supported version: 13",
    ] {
        assert!(written_by_newer(&Wrapped(text, None)), "{text}");
    }
    let direct = Wrapped(
        "DomException VersionError (0): The requested version (1) is less than the existing version (3).",
        None,
    );
    assert!(written_by_newer(&direct));
    let nested = Wrapped(
        "the state store failed",
        Some(Box::new(Wrapped("DomException VersionError (0): …", None))),
    );
    assert!(written_by_newer(&nested));
    for other in [
        "DomException UnknownError (0): Connection to Indexed Database server lost.",
        "DomException QuotaExceededError (22): …",
        "failed to load store cipher",
    ] {
        assert!(!written_by_newer(&Wrapped(other, None)), "{other}");
    }
}

/// A session set aside keeps no tokens (they would be live ones, kept for nothing),
/// and places that cannot be read are not "every place taken".
#[test]
fn a_session_set_aside_keeps_no_tokens_and_unread_places_are_not_full() {
    let kv = MemoryKv::default();
    oauth_record().write(&kv).unwrap();
    kv.set(PASSPHRASE, "passphrase").unwrap();
    assert_eq!(set_aside(&kv, None), Ok(Some(1)));
    let (record, passphrase) = previous_keys(1);
    match parse(&kv.peek(&record).unwrap()) {
        Saved::Record(previous) => {
            assert!(previous.tokens.is_none());
            assert_eq!(previous.store, STORE);
        }
        _ => panic!("the session set aside is not a record"),
    }
    assert_eq!(kv.peek(&passphrase).as_deref(), Some("passphrase"));
    // The live session keeps its own.
    assert!(read_back(&kv).tokens.is_some());

    let unread = MemoryKv::default();
    oauth_record().write(&unread).unwrap();
    for n in 1..=PREVIOUS_MOST {
        unread.fail_reading(&previous_keys(n).0);
    }
    assert_eq!(set_aside(&unread, None), Err(NotSetAside::Refused));
}

/// The page's loader tells by these names whose login the record is, and whether the
/// server ended it (`savedLogin` in `web/crash_overlay.js`).
#[test]
fn the_loader_reads_the_login_off_the_record_by_its_names() {
    let kv = MemoryKv::default();
    let named = |kv: &MemoryKv| {
        let record: serde_json::Value = serde_json::from_str(&kv.peek(RECORD).unwrap()).unwrap();
        serde_json::json!([record["user"], record["device"], record["ended"]])
    };
    oauth_record().write(&kv).unwrap();
    let running = serde_json::json!(["@alice:example.org", "DEVICEA", null]);
    assert_eq!(named(&kv), running);
    assert!(keep_ended(&kv, None));
    let ended = serde_json::json!(["@alice:example.org", "DEVICEA", true]);
    assert_eq!(named(&kv), ended);
}

/// The server ending the session keeps its record in place, ended and without
/// tokens, with its passphrase: the next start keeps its stores, also where no
/// place to set it aside is free; a record that cannot be written is left as it is.
#[test]
fn an_ended_session_keeps_its_record_and_stores_where_it_is() {
    let kv = MemoryKv::default();
    oauth_record().write(&kv).unwrap();
    kv.set(PASSPHRASE, "passphrase").unwrap();
    for n in 1..=PREVIOUS_MOST {
        let (record, _) = previous_keys(n);
        kv.set(&record, "x").unwrap();
    }
    // (Another page has logged in here since.)
    assert!(!keep_ended(&kv, Some(("@alice:example.org", "ANOTHER"))));
    assert!(!read_back(&kv).ended);
    assert!(keep_ended(&kv, Some(("@alice:example.org", "DEVICEA"))));
    let ended = read_back(&kv);
    assert!(ended.ended && ended.tokens.is_none() && !ended.soft_logout);
    assert_eq!(kv.peek(PASSPHRASE).as_deref(), Some("passphrase"));
    assert_eq!(read(&kv).stores_in_use(), Some(Some(STORE)));
    // A save of refreshed tokens tried again after the end brings none back.
    assert_eq!(
        save_refreshed(
            &kv,
            "@alice:example.org",
            "DEVICEA",
            tokens("at2"),
            Some("01CLIENT")
        ),
        Ok(())
    );
    let still = read_back(&kv);
    assert!(still.ended && still.tokens.is_none());

    struct NoWrites(MemoryKv);
    impl Kv for NoWrites {
        fn read(&self, name: &str) -> Result<Option<String>, Unreadable> {
            self.0.read(name)
        }
        fn set(&self, _name: &str, _value: &str) -> Result<(), Refused> {
            Err(Refused)
        }
        fn remove(&self, name: &str) {
            self.0.remove(name);
        }
    }
    let full = NoWrites(MemoryKv::default());
    oauth_record().write(&full.0).unwrap();
    full.0.set(PASSPHRASE, "passphrase").unwrap();
    assert!(!keep_ended(&full, None));
    assert!(full.0.peek(RECORD).is_some() && full.0.peek(PASSPHRASE).is_some());
}

/// The last drafts of a session that has ended go into its own stores, as long as nobody has
/// logged in here since: neither into those of a new device, nor into its own once another page
/// has it again.
#[test]
fn the_stores_of_a_session_that_has_ended_are_nobodys_yet() {
    let its = |kv: &MemoryKv| stores_of_ended(kv, "passphrase");
    let ways: [fn(&mut Record); 2] = [Record::mark_ended, Record::mark_soft_logout];
    for ends in ways {
        let kv = MemoryKv::default();
        assert_eq!(its(&kv), None);
        let mut ended = oauth_record();
        ends(&mut ended);
        ended.write(&kv).unwrap();
        assert_eq!(its(&kv), None);
        kv.set(PASSPHRASE, "passphrase").unwrap();
        assert_eq!(its(&kv).as_deref(), Some(STORE));
        assert_eq!(stores_of_ended(&kv, "of the login before"), None);
        // Another page has logged in the same device again.
        oauth_record().write(&kv).unwrap();
        assert_eq!(its(&kv), None);
        ended.write(&kv).unwrap();
        kv.fail_reading(PASSPHRASE);
        assert_eq!(its(&kv), None);
    }
}

/// A passphrase that cannot be read is not written over by a new login's (it could
/// not be put back), and refreshed tokens that cannot be kept say so.
#[test]
fn what_cannot_be_read_is_neither_written_over_nor_taken_for_nothing() {
    let kv = MemoryKv::default();
    oauth_record().write(&kv).unwrap();
    kv.set(PASSPHRASE, "old-passphrase").unwrap();
    kv.fail_reading(PASSPHRASE);
    assert_eq!(
        write_new(&kv, &oauth_record(), "new-passphrase"),
        Err(Refused)
    );
    assert_eq!(kv.peek(PASSPHRASE).as_deref(), Some("old-passphrase"));

    let me = ("@alice:example.org", "DEVICEA");
    let saved = MemoryKv::default();
    oauth_record().write(&saved).unwrap();
    assert_eq!(
        save_refreshed(&saved, me.0, me.1, tokens("at2"), Some("01CLIENT")),
        Ok(())
    );
    assert!(read_back(&saved).tokens == Some(tokens("at2")));
    saved.fail_reading(RECORD);
    assert_eq!(
        save_refreshed(&saved, me.0, me.1, tokens("at3"), Some("01CLIENT")),
        Err(Refused)
    );
    // Logged out meanwhile: nothing to keep, and nothing wrong.
    assert_eq!(
        save_refreshed(&MemoryKv::default(), me.0, me.1, tokens("at3"), None),
        Ok(())
    );
}

/// A logout under way sets nothing aside (the session's tokens would stay, live,
/// were the page closed before the server answered): the record and the passphrase
/// go, and the stores are noted for the next start.
#[test]
fn a_logout_under_way_sets_nothing_aside() {
    let kv = MemoryKv::default();
    oauth_record().write(&kv).unwrap();
    kv.set(PASSPHRASE, "passphrase").unwrap();
    drop_for_logout(&kv, "@alice:example.org");
    assert_eq!(kv.peek(RECORD), None);
    assert_eq!(kv.peek(PASSPHRASE), None);
    for n in 1..=PREVIOUS_MOST {
        let (record, passphrase) = previous_keys(n);
        assert!(kv.peek(&record).is_none() && kv.peek(&passphrase).is_none());
    }
    assert_eq!(logged_out_stores(&kv), [STORE.to_owned()]);
}

/// A logout under way takes the account's sessions set aside with it at once, as
/// the logout that finishes does: a page closed before the server answers leaves
/// none of them. Those of another account stay, with their passphrases.
#[test]
fn a_logout_under_way_takes_the_account_s_earlier_sessions_too() {
    let kv = MemoryKv::default();
    let mut earlier = oauth_record();
    earlier.store = OTHER.to_owned();
    earlier.write(&kv).unwrap();
    kv.set(PASSPHRASE, "earlier-passphrase").unwrap();
    assert_eq!(set_aside(&kv, None), Ok(Some(1)));
    let mut bob = oauth_record();
    bob.user = "@bob:example.org".to_owned();
    bob.store = "mr-0123456789abcdef01234567".to_owned();
    bob.write(&kv).unwrap();
    kv.set(PASSPHRASE, "bob-passphrase").unwrap();
    assert_eq!(set_aside(&kv, None), Ok(Some(2)));
    oauth_record().write(&kv).unwrap();
    kv.set(PASSPHRASE, "passphrase").unwrap();

    drop_for_logout(&kv, "@alice:example.org");
    let (alice_record, alice_passphrase) = previous_keys(1);
    assert!(kv.peek(&alice_record).is_none() && kv.peek(&alice_passphrase).is_none());
    let (bob_record, bob_passphrase) = previous_keys(2);
    assert!(kv.peek(&bob_record).is_some());
    assert_eq!(kv.peek(&bob_passphrase).as_deref(), Some("bob-passphrase"));
    let mut gone = logged_out_stores(&kv);
    gone.sort();
    let mut both = vec![STORE.to_owned(), OTHER.to_owned()];
    both.sort();
    assert_eq!(gone, both);
}

/// The stores of a logout are noted, and the start may delete them even where a
/// damaged place keeps it from telling every store it keeps; a store a record names
/// is never among them.
#[test]
fn the_stores_of_a_logout_go_even_beside_a_damaged_place() {
    let kv = MemoryKv::default();
    oauth_record().write(&kv).unwrap();
    let mine = stores_of_user(&kv, Some("@alice:example.org"));
    assert_eq!(mine, [STORE.to_owned()]);
    note_logged_out(&kv, &mine);
    remove(&kv);
    let (damaged, _) = previous_keys(4);
    kv.set(&damaged, "{ cut short").unwrap();
    assert_eq!(stores_kept(&kv), None);
    assert_eq!(logged_out_stores(&kv), [STORE.to_owned()]);
    let names = [
        format!("{STORE}::matrix-sdk-crypto"),
        format!("{STORE}::matrix-sdk-state"),
        "mr-ffffffffffffffffffffffff::matrix-sdk-crypto".to_owned(),
        "other".to_owned(),
    ];
    assert_eq!(
        super::databases_of(&names, &logged_out_stores(&kv)),
        names[..2].to_vec()
    );
    // A record that names it again keeps it, and one that cannot be read may.
    oauth_record().write(&kv).unwrap();
    assert!(logged_out_stores(&kv).is_empty());
    kv.set(RECORD, "{ cut short").unwrap();
    assert!(logged_out_stores(&kv).is_empty());
    remove(&kv);
    forget_logged_out(&kv, &[STORE.to_owned()]);
    assert!(logged_out_stores(&kv).is_empty());
    assert_eq!(kv.peek(LOGGED_OUT), None);
}

/// Only what was deleted leaves the list: not what came to it since, nor what this
/// build does not take from it. One that cannot be read, or is none, stays.
#[test]
fn the_list_of_a_logout_loses_only_the_stores_that_are_gone() {
    let kv = MemoryKv::default();
    let list = |stores: &[&str]| serde_json::to_string(stores).unwrap();
    // Another page noted one while these were deleted, and a later build something else.
    kv.set(LOGGED_OUT, &list(&[STORE, OTHER, "later"])).unwrap();
    forget_logged_out(&kv, &[STORE.to_owned()]);
    assert_eq!(kv.peek(LOGGED_OUT), Some(list(&[OTHER, "later"])));
    // As many as a start takes from it, and the rest of a longer one.
    let many: Vec<String> = (0..LOGGED_OUT_MOST + 3)
        .map(|n| format!("mr-{n:024x}"))
        .collect();
    kv.set(LOGGED_OUT, &serde_json::to_string(&many).unwrap())
        .unwrap();
    let taken = logged_out_stores(&kv);
    assert_eq!(taken, many[..LOGGED_OUT_MOST]);
    forget_logged_out(&kv, &taken);
    assert_eq!(logged_out_stores(&kv), many[LOGGED_OUT_MOST..]);
    // Nothing was deleted, or the list is none.
    for text in ["[]", "[\"mr-0000", r#"{"later":[]}"#] {
        kv.set(LOGGED_OUT, text).unwrap();
        forget_logged_out(&kv, &[]);
        forget_logged_out(&kv, &[STORE.to_owned()]);
        assert_eq!(kv.peek(LOGGED_OUT).as_deref(), Some(text));
    }
    let kept = list(&[STORE]);
    kv.set(LOGGED_OUT, &kept).unwrap();
    kv.fail_reading(LOGGED_OUT);
    assert!(logged_out_stores(&kv).is_empty());
    forget_logged_out(&kv, &[]);
    forget_logged_out(&kv, &[STORE.to_owned()]);
    assert_eq!(kv.peek(LOGGED_OUT), Some(kept));
}

/// A logout notes its stores whatever the list was: it is what the user wants gone now.
#[test]
fn a_logout_notes_its_stores_also_over_a_list_that_is_none() {
    for (before, unreadable) in [
        ("[\"mr-0000", false),
        (r#"{"later":[]}"#, false),
        (r#"["mr-000000000000000000000001"]"#, true),
    ] {
        let kv = MemoryKv::default();
        oauth_record().write(&kv).unwrap();
        // Beside a damaged place no start would find these stores unused.
        kv.set(&previous_keys(4).0, "{ cut short").unwrap();
        kv.set(LOGGED_OUT, before).unwrap();
        if unreadable {
            kv.fail_reading(LOGGED_OUT);
        }
        drop_for_logout(&kv, "@alice:example.org");
        let list = serde_json::to_string(&[STORE]).unwrap();
        assert_eq!(kv.peek(LOGGED_OUT), Some(list), "{before}");
    }
    // To a longer one they are added as well, among those that a start takes.
    let kv = MemoryKv::default();
    oauth_record().write(&kv).unwrap();
    let many: Vec<String> = (0..LOGGED_OUT_MOST + 3)
        .map(|n| format!("mr-{n:024x}"))
        .collect();
    kv.set(LOGGED_OUT, &serde_json::to_string(&many).unwrap())
        .unwrap();
    drop_for_logout(&kv, "@alice:example.org");
    assert!(logged_out_stores(&kv).contains(&STORE.to_owned()));
}

#[test]
fn event_cache_reset_targets_only_event_cache_db_and_preserves_crypto_state_and_session() {
    let local = MemoryKv::default();
    write_new(&local, &oauth_record(), "keep-this-passphrase").unwrap();

    let targets = event_cache_reset_databases(STORE);
    assert_eq!(targets, vec![format!("{STORE}::event_cache")]);
    // Never touch crypto, crypto-meta, state, media, backup, or localStorage session/passphrase.
    for protected in [
        STORE.to_owned(),
        format!("{STORE}::matrix-sdk-crypto"),
        format!("{STORE}::matrix-sdk-crypto-meta"),
        format!("{STORE}::matrix-sdk-state"),
        format!("{STORE}::media"),
        format!("{STORE}::event-cache"),
        RECORD.to_owned(),
        PASSPHRASE.to_owned(),
    ] {
        assert!(
            !targets.contains(&protected),
            "must never delete {protected}"
        );
    }
    // Invalid store prefixes produce an empty delete set.
    assert!(event_cache_reset_databases("mrw-0011223344aa").is_empty());
    assert!(event_cache_reset_databases("").is_empty());

    // Single crash within 60 s does NOT trigger reset and keeps timestamp for crash #2.
    let session = MemoryKv::default();
    let after_one = crate::crash::record_crash_loop(None, 1000);
    session
        .set(crate::crash::CRASH_LOOP_KEY, &after_one)
        .unwrap();
    assert_eq!(take_event_cache_reset(&session, Some(1005)), None);
    assert_eq!(
        session.get(crate::crash::CRASH_LOOP_KEY).as_deref(),
        Some("1000")
    );

    // Second crash AFTER > 60 s (at 1061) prunes first crash and does NOT trigger reset.
    let after_late =
        crate::crash::record_crash_loop(session.get(crate::crash::CRASH_LOOP_KEY).as_deref(), 1061);
    session
        .set(crate::crash::CRASH_LOOP_KEY, &after_late)
        .unwrap();
    assert_eq!(take_event_cache_reset(&session, Some(1065)), None);

    // Second crash WITHIN 60 s (1061 -> 1100) triggers CrashLoop reset once and clears key.
    let after_two =
        crate::crash::record_crash_loop(session.get(crate::crash::CRASH_LOOP_KEY).as_deref(), 1100);
    session
        .set(crate::crash::CRASH_LOOP_KEY, &after_two)
        .unwrap();
    assert_eq!(
        take_event_cache_reset(&session, Some(1110)),
        Some(EventCacheReset::CrashLoop)
    );
    assert_eq!(session.get(crate::crash::CRASH_LOOP_KEY), None);
    assert_eq!(take_event_cache_reset(&session, Some(1111)), None);

    // Explicit button request (`mr.reset_event_cache = "1"`) triggers Requested once and clears both keys.
    session.set(crate::crash::CRASH_LOOP_KEY, "1200").unwrap();
    session
        .set(crate::crash::RESET_EVENT_CACHE_KEY, "1")
        .unwrap();
    assert_eq!(
        take_event_cache_reset(&session, Some(1205)),
        Some(EventCacheReset::Requested)
    );
    assert_eq!(session.get(crate::crash::RESET_EVENT_CACHE_KEY), None);
    assert_eq!(session.get(crate::crash::CRASH_LOOP_KEY), None);

    // localStorage session and passphrase remain completely untouched.
    assert!(matches!(read(&local), Saved::Record(_)));
    assert_eq!(
        local.get(PASSPHRASE).as_deref(),
        Some("keep-this-passphrase")
    );
}

#[test]
fn event_cache_reset_outcome_reports_real_result_and_never_claims_reset_on_failure() {
    let (log_req, note_req) =
        event_cache_reset_outcome(EventCacheReset::Requested, DeleteOutcome::Deleted);
    assert_eq!(log_req, "message cache reset as requested");
    assert!(note_req.contains("Message cache was reset"));

    let (log_loop, note_loop) =
        event_cache_reset_outcome(EventCacheReset::CrashLoop, DeleteOutcome::Deleted);
    assert_eq!(log_loop, "message cache reset after repeated crash");
    assert!(note_loop.contains("after repeated crashes"));

    for reason in [EventCacheReset::Requested, EventCacheReset::CrashLoop] {
        let (log_blk, note_blk) = event_cache_reset_outcome(reason, DeleteOutcome::Blocked);
        assert!(log_blk.contains("skipped"), "{log_blk}");
        assert_eq!(
            note_blk,
            "Couldn't reset the message cache while another tab uses it."
        );
        assert!(!note_blk.contains("was reset"), "{note_blk}");

        let (log_unsup, note_unsup) = event_cache_reset_outcome(reason, DeleteOutcome::Unsupported);
        assert!(log_unsup.contains("skipped"), "{log_unsup}");
        assert!(
            note_unsup.contains("cannot be done in this browser"),
            "{note_unsup}"
        );
        assert!(!note_unsup.contains("try again"), "{note_unsup}");
        assert!(!note_unsup.contains("was reset"), "{note_unsup}");

        let (log_probe, note_probe) =
            event_cache_reset_outcome(reason, DeleteOutcome::ProbeTimedOut);
        assert!(log_probe.contains("could not check"), "{log_probe}");
        assert!(!log_probe.contains("cannot check"), "{log_probe}");
        assert!(note_probe.starts_with("Could not check"), "{note_probe}");
        assert!(!note_probe.contains("was reset"), "{note_probe}");

        for outcome in [DeleteOutcome::TimedOut, DeleteOutcome::Failed] {
            let (log, note) = event_cache_reset_outcome(reason, outcome);
            assert!(!log.contains("after repeated crash"), "{log}");
            assert!(!log.contains("as requested"), "{log}");
            assert!(!note.contains("was reset"), "{note}");
            assert!(note.starts_with("Couldn't reset"), "{note}");
        }
    }
}
