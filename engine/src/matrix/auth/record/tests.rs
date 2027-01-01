use matrix_sdk::AuthSession;

use super::super::kv::MemoryKv;
use super::databases::stores_kept;
use super::logged_out::note_logged_out;
use super::login_screen::{LAST_HOMESERVER, last_homeserver, remember_homeserver};
use super::set_aside::{NotSetAside, PREVIOUS_MOST, previous_keys, set_aside};
use super::{
    FORMAT, Login, NOTICE_KEY, PASSPHRASE, RECORD, Record, Saved, Tokens, VERSION, anything_kept,
    format_found, keep_ended, mark_format, parse, read, remove, save_refreshed, stores_of_ended,
    write_new,
};
use crate::matrix::auth::kv::{Kv, Refused, Unreadable};
use crate::matrix::auth::{ReauthKind, format};
use crate::storage::DRAFTS_LEFT_KEY;

pub(super) const STORE: &str = "mr-00112233445566778899aabb";
pub(super) const OTHER: &str = "mr-ffeeddccbbaa998877665544";

fn tokens(access: &str) -> Tokens {
    Tokens {
        access: access.to_owned(),
        refresh: Some(format!("{access}-refresh")),
    }
}

pub(super) fn oauth_record() -> Record {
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

pub(super) fn read_back(kv: &MemoryKv) -> Record {
    match read(kv) {
        Saved::Record(record) => record,
        Saved::None | Saved::OtherVersion | Saved::Damaged => panic!("no record"),
    }
}

/// A record the browser would not let be read is no "no session": it is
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

/// What a page left of its drafts is in the same storage as the login. A login that finds no room
/// for its record because of that goes first.
#[test]
fn a_login_is_kept_before_the_drafts_that_a_page_left() {
    let kv = MemoryKv::default();
    oauth_record().write(&kv).unwrap();
    let record = kv.get(RECORD).map_or(0, |text| text.len());
    kv.remove(RECORD);
    kv.hold_at_most(record + 100);
    kv.set(DRAFTS_LEFT_KEY, &"x".repeat(100)).unwrap();
    write_new(&kv, &oauth_record(), "new-passphrase").unwrap();
    assert!(matches!(read(&kv), Saved::Record(_)));
    assert_eq!(kv.get(PASSPHRASE).as_deref(), Some("new-passphrase"));
    assert_eq!(kv.get(DRAFTS_LEFT_KEY), None);

    // With room for both they stay.
    kv.set(DRAFTS_LEFT_KEY, "x").unwrap();
    oauth_record().write(&kv).unwrap();
    assert!(kv.get(DRAFTS_LEFT_KEY).is_some());

    // A session that is set aside for a new login is a part of that.
    kv.hold_at_most(3 * record);
    let room = 3 * record - kv.get(RECORD).unwrap().len() - "new-passphrase".len();
    kv.set(DRAFTS_LEFT_KEY, &"x".repeat(room)).unwrap();
    assert!(set_aside(&kv, None).is_ok_and(|place| place.is_some()));
    assert_eq!(kv.get(DRAFTS_LEFT_KEY), None);
}

/// What the next login asks again, or the next start makes anew, is worth no draft.
#[test]
fn nothing_but_a_login_takes_the_room_of_the_drafts_that_a_page_left() {
    let kv = MemoryKv::default();
    kv.hold_at_most(100);
    kv.set(DRAFTS_LEFT_KEY, &"x".repeat(100)).unwrap();
    remember_homeserver(&kv, "matrix.example.org");
    mark_format(&kv);
    note_logged_out(&kv, &[]);
    assert_eq!(kv.set("mr.oauth.clients", "{}"), Err(Refused));
    assert_eq!(kv.get(DRAFTS_LEFT_KEY).map(|left| left.len()), Some(100));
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
