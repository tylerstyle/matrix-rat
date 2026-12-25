use std::cell::Cell;

use serde::Deserialize;

use super::super::kv::MemoryKv;
use super::super::record::{
    FORMAT, LOGGED_OUT, LOGGED_OUT_MOST, Login, PASSPHRASE, PREVIOUS_MOST, RECORD, Tokens,
    crypto_database, drop_for_logout, forget_logged_out, logged_out_listed, logged_out_stores,
    previous_keys, set_aside, start_deletes, write_new,
};
use super::*;

const ALICE: &str = "@alice:example.org";
const BOB: &str = "@bob:example.org";
/// The device of the running session.
const RUNNING: &str = "RUNNING";
const DAY: u64 = 24 * 60 * 60;
/// 2027-01-15.
const NOW: u64 = 1_800_000_000;

fn store(number: usize) -> String {
    format!("mr-{number:024x}")
}

fn login(user: &str, device: &str, store: String) -> Record {
    Record::new(
        "https://matrix.example.org/".to_owned(),
        store,
        Login::Password,
        user.to_owned(),
        device.to_owned(),
        Tokens {
            access: "access".to_owned(),
            refresh: None,
        },
    )
}

/// Alice's session runs, on the stores 100.
fn running() -> MemoryKv {
    let kv = MemoryKv::default();
    write_new(&kv, &login(ALICE, RUNNING, store(100)), "running").unwrap();
    kv.set(FORMAT, &format::mark()).unwrap();
    kv
}

/// A session of `user` in the place `n`, on the stores `n`, set aside at `at`.
fn put(kv: &MemoryKv, n: usize, user: &str, at: Option<u64>) {
    let mut record = login(user, "EARLIER", store(n));
    record.tokens = None;
    record.set_aside_at = at;
    let (record_key, passphrase) = previous_keys(n);
    kv.set(&record_key, &serde_json::to_string(&record).unwrap())
        .unwrap();
    kv.set(&passphrase, "earlier").unwrap();
}

/// The places taken, by a record or a passphrase.
fn taken(kv: &MemoryKv) -> Vec<usize> {
    (1..=PREVIOUS_MOST)
        .filter(|&n| {
            let (record, passphrase) = previous_keys(n);
            kv.peek(&record).is_some() || kv.peek(&passphrase).is_some()
        })
        .collect()
}

fn date(kv: &MemoryKv, n: usize) -> Option<u64> {
    match record::parse(&kv.peek(&previous_keys(n).0).unwrap()) {
        Saved::Record(record) => record.set_aside_at,
        Saved::None | Saved::OtherVersion | Saved::Damaged => panic!("no record in {n}"),
    }
}

/// Dated at `NOW`, or a few seconds before.
fn dated_now(kv: &MemoryKv, n: usize) -> bool {
    date(kv, n).is_some_and(|at| at <= NOW && at > NOW - 60)
}

/// The databases of these stores: the ones that hold their keys.
fn databases(stores: impl IntoIterator<Item = usize>) -> Vec<String> {
    stores
        .into_iter()
        .map(|n| crypto_database(&store(n)))
        .collect()
}

/// The running session's look, with the databases of every login there.
fn run(kv: &dyn Kv, now: u64) -> usize {
    drop_old(kv, &databases(0..=400), ALICE, RUNNING, now)
}

/// A page start: of the databases `names`, those it deletes go, as `restore` does it.
fn start(kv: &dyn Kv, names: &mut Vec<String>) {
    let logged_out = logged_out_stores(kv);
    let gone = start_deletes(kv, names, &logged_out);
    names.retain(|name| !gone.contains(name));
    forget_logged_out(kv, &logged_out);
}

#[test]
fn an_old_login_goes_after_30_days_and_the_newest_stays_however_old() {
    let kv = running();
    // The newest is told by its date, not by its place.
    put(&kv, 1, ALICE, Some(NOW));
    put(&kv, 2, ALICE, Some(NOW - DAY));
    assert_eq!(run(&kv, NOW + 29 * DAY - 1), 0);
    assert_eq!(taken(&kv), [1, 2]);
    assert_eq!(run(&kv, NOW + 29 * DAY), 1);
    assert_eq!(taken(&kv), [1]);
    assert_eq!(logged_out_listed(&kv), [store(2)]);
    assert_eq!(run(&kv, NOW + 4000 * DAY), 0);
    assert_eq!(taken(&kv), [1]);
    // The next start deletes what was noted, and nothing else.
    let mut names = databases([1, 2, 100]);
    start(&kv, &mut names);
    assert_eq!(names, databases([1, 100]));
    assert_eq!(kv.peek(LOGGED_OUT), None);
    // The running session is as it was.
    assert_eq!(kv.peek(PASSPHRASE).as_deref(), Some("running"));
    assert!(matches!(record::read(&kv), Saved::Record(saved) if saved.tokens.is_some()));
}

#[test]
fn each_account_keeps_its_own_newest() {
    let kv = running();
    put(&kv, 1, BOB, Some(NOW - 300 * DAY));
    put(&kv, 2, ALICE, Some(NOW - 90 * DAY));
    put(&kv, 3, BOB, Some(NOW - 200 * DAY));
    put(&kv, 4, ALICE, Some(NOW - 80 * DAY));
    put(&kv, 5, "@carol:example.org", Some(NOW - 370 * DAY));
    assert_eq!(run(&kv, NOW), 2);
    assert_eq!(taken(&kv), [3, 4, 5]);
    let mut names = databases([1, 2, 3, 4, 5, 100]);
    start(&kv, &mut names);
    assert_eq!(names, databases([3, 4, 5, 100]));
}

#[test]
fn of_equal_dates_the_highest_place_is_the_newest() {
    let kv = running();
    for n in [2, 5, 7] {
        put(&kv, n, ALICE, Some(NOW));
    }
    assert_eq!(run(&kv, NOW + 30 * DAY), 2);
    assert_eq!(taken(&kv), [7]);
}

/// What an older build set aside has no date: its 30 days begin when this build first
/// looks. The rest of its record stays, also what this build does not know of.
#[test]
fn a_login_set_aside_by_an_older_build_gets_its_date_now() {
    let kv = running();
    put(&kv, 1, ALICE, None);
    put(&kv, 2, ALICE, None);
    put(&kv, 3, BOB, None);
    let (first, _) = previous_keys(1);
    let text = kv.peek(&first).unwrap();
    assert!(!text.contains(DATE));
    kv.set(&first, &text.replacen('{', r#"{"later":[1,"x"],"#, 1))
        .unwrap();
    assert_eq!(run(&kv, NOW), 0);
    assert_eq!(taken(&kv), [1, 2, 3]);
    assert!([1, 2, 3].iter().all(|&n| dated_now(&kv, n)));
    let fields: serde_json::Value = serde_json::from_str(&kv.peek(&first).unwrap()).unwrap();
    assert_eq!(fields["later"], serde_json::json!([1, "x"]));
    assert_eq!(fields["store"], serde_json::json!(store(1)));
    // Not dated again: the days count.
    assert_eq!(run(&kv, NOW + 29 * DAY), 0);
    assert_eq!(run(&kv, NOW + 30 * DAY), 1);
    assert_eq!(taken(&kv), [2, 3]);
}

/// A clock that was wrong when a login was set aside: its days begin now, and which one
/// was the newest is not forgotten.
#[test]
fn a_date_that_cannot_be_right_is_set_to_now_and_never_taken_as_old() {
    let kv = running();
    put(&kv, 1, ALICE, Some(NOW + 900 * DAY));
    put(&kv, 2, ALICE, Some(NOW + 800 * DAY));
    put(&kv, 3, BOB, Some(0));
    put(&kv, 4, BOB, Some(FIRST_DATE - 1));
    put(&kv, 5, BOB, Some(NOW - DAY));
    assert_eq!(run(&kv, NOW), 0);
    assert_eq!(taken(&kv), [1, 2, 3, 4, 5]);
    assert!([1, 2, 3, 4].iter().all(|&n| dated_now(&kv, n)));
    assert_eq!(date(&kv, 5), Some(NOW - DAY));
    assert_eq!(run(&kv, NOW + 30 * DAY), 3);
    assert_eq!(taken(&kv), [1, 4]);
}

/// Another version's record, a damaged one and one without an account stay as they are,
/// and do not keep the others from going.
#[test]
fn what_this_build_cannot_tell_is_never_touched() {
    let kv = running();
    put(&kv, 1, ALICE, Some(NOW - 60 * DAY));
    let no_account = serde_json::to_string(&login("", "EARLIER", store(5))).unwrap();
    let unknown = [
        (
            2,
            r#"{"version":2,"user":"@alice:example.org","set_aside_at":1770000000}"#,
        ),
        (3, "{ cut short"),
        (
            4,
            r#"{"user":"@alice:example.org","set_aside_at":1770000000}"#,
        ),
        (5, no_account.as_str()),
    ];
    for (n, text) in unknown {
        put(&kv, n, ALICE, None);
        kv.set(&previous_keys(n).0, text).unwrap();
    }
    put(&kv, 6, ALICE, Some(NOW - 50 * DAY));
    assert_eq!(run(&kv, NOW), 1);
    assert_eq!(taken(&kv), [2, 3, 4, 5, 6]);
    for (n, text) in unknown {
        let (record, passphrase) = previous_keys(n);
        assert_eq!(kv.peek(&record).as_deref(), Some(text));
        assert_eq!(kv.peek(&passphrase).as_deref(), Some("earlier"));
    }
    // Which stores they need is not known: only those that were noted are deleted.
    let mut names = databases([1, 2, 3, 6, 9, 100]);
    start(&kv, &mut names);
    assert_eq!(names, databases([2, 3, 6, 9, 100]));
}

/// One that cannot be read just now may be the newest, or name any store.
#[test]
fn nothing_goes_while_a_place_cannot_be_read() {
    let waiting = format!(r#"["{}"]"#, store(50));
    for unread in [
        previous_keys(9).0,
        previous_keys(1).0,
        previous_keys(1).1,
        LOGGED_OUT.to_owned(),
    ] {
        let kv = running();
        put(&kv, 1, ALICE, Some(NOW - 60 * DAY));
        put(&kv, 2, ALICE, Some(NOW - 50 * DAY));
        kv.set(LOGGED_OUT, &waiting).unwrap();
        kv.fail_reading(&unread);
        assert_eq!(run(&kv, NOW), 0, "{unread}");
        assert_eq!(taken(&kv), [1, 2], "{unread}");
        assert_eq!(kv.peek(LOGGED_OUT).as_ref(), Some(&waiting), "{unread}");
    }
}

#[test]
fn nothing_goes_unless_the_saved_session_is_the_running_one() {
    let ready = || {
        let kv = running();
        put(&kv, 1, ALICE, Some(NOW - 60 * DAY));
        put(&kv, 2, ALICE, Some(NOW - 50 * DAY));
        put(&kv, 3, ALICE, None);
        kv
    };
    let untouched = |kv: &MemoryKv| taken(kv) == [1, 2, 3] && date(kv, 3).is_none();
    let mut ended = login(ALICE, RUNNING, store(100));
    ended.mark_ended();
    for (about, saved) in [
        ("none", None),
        ("another version's", Some(r#"{"version":2}"#.to_owned())),
        ("damaged", Some("{ cut short".to_owned())),
        ("ended", Some(serde_json::to_string(&ended).unwrap())),
        (
            "another device's",
            Some(serde_json::to_string(&login(ALICE, "ANOTHER", store(100))).unwrap()),
        ),
        (
            "another account's",
            Some(serde_json::to_string(&login(BOB, RUNNING, store(100))).unwrap()),
        ),
    ] {
        let kv = ready();
        match &saved {
            Some(text) => kv.set(RECORD, text).unwrap(),
            None => kv.remove(RECORD),
        }
        assert_eq!(run(&kv, NOW), 0, "{about}");
        assert!(untouched(&kv), "{about}");
    }
    let kv = ready();
    kv.fail_reading(RECORD);
    assert_eq!(run(&kv, NOW), 0);
    assert!(untouched(&kv));
    // A mark of a newer build, or one that cannot be read; a clock that is wrong.
    let kv = ready();
    kv.set(FORMAT, r#"{"format":99,"since":"9.1.0"}"#).unwrap();
    assert_eq!(run(&kv, NOW), 0);
    assert!(untouched(&kv));
    let kv = ready();
    kv.fail_reading(FORMAT);
    assert_eq!(run(&kv, NOW), 0);
    assert!(untouched(&kv));
    let kv = ready();
    assert_eq!(run(&kv, FIRST_DATE - 1), 0);
    assert!(untouched(&kv));
    // The same, with nothing in the way.
    assert_eq!(run(&ready(), NOW), 2);
}

/// Stores that something else still names stay, with every entry that names them, and
/// a start deletes them for no list.
#[test]
fn stores_named_elsewhere_are_never_deleted_whatever_the_lists_say() {
    let kv = running();
    put(&kv, 1, ALICE, Some(NOW - 60 * DAY));
    put(&kv, 2, ALICE, Some(NOW - 55 * DAY));
    put(&kv, 3, ALICE, Some(NOW - 50 * DAY));
    // The newest is on the stores 1 too, a damaged one names 2, another version's 3.
    put(&kv, 4, ALICE, Some(NOW));
    let newest = kv.peek(&previous_keys(4).0).unwrap();
    kv.set(&previous_keys(4).0, &newest.replace(&store(4), &store(1)))
        .unwrap();
    kv.set(
        &previous_keys(5).0,
        &format!(r#"{{"store":"{}","#, store(2)),
    )
    .unwrap();
    kv.set(
        &previous_keys(6).0,
        &format!(r#"{{"version":2,"store":"{}"}}"#, store(3)),
    )
    .unwrap();
    assert_eq!(run(&kv, NOW), 0);
    assert_eq!(taken(&kv), [1, 2, 3, 4, 5, 6]);
    assert_eq!(kv.peek(LOGGED_OUT), None);

    let listed = serde_json::to_string(&[1, 2, 3, 7, 100].map(store)).unwrap();
    kv.set(LOGGED_OUT, &listed).unwrap();
    assert_eq!(logged_out_stores(&kv), [store(7)]);
    // Also where only what cannot be read as a record names them.
    kv.remove(&previous_keys(2).0);
    kv.remove(&previous_keys(3).0);
    assert_eq!(logged_out_stores(&kv), [store(7)]);
    let mut names = databases([1, 2, 3, 7, 100]);
    start(&kv, &mut names);
    assert_eq!(names, databases([1, 2, 3, 100]));
    // One that cannot be read just now may name any of them.
    let kv = running();
    put(&kv, 1, ALICE, Some(NOW));
    kv.set(LOGGED_OUT, &listed).unwrap();
    kv.fail_reading(&previous_keys(1).0);
    let mut names = databases([1, 7, 100]);
    start(&kv, &mut names);
    assert_eq!(names, databases([1, 7, 100]));
}

/// A page that ends in the middle of a login leaves a copy of the session that goes on
/// running. It is newer than the login that was really set aside last, which stays.
#[test]
fn a_copy_of_the_running_session_is_not_the_newest_earlier_login() {
    let kv = running();
    put(&kv, 1, ALICE, Some(NOW - 90 * DAY));
    put(&kv, 2, ALICE, Some(NOW - 60 * DAY));
    assert_eq!(set_aside(&kv, Some(NOW - 40 * DAY)), Ok(Some(3)));
    assert_eq!(run(&kv, NOW), 1);
    assert_eq!(taken(&kv), [2, 3]);
    let mut names = databases([1, 2, 100]);
    start(&kv, &mut names);
    assert_eq!(names, databases([2, 100]));
}

/// A login over a session whose stores or passphrase are gone sets that one aside too.
/// There is nothing left of it to open: the one before it is the newest that is.
#[test]
fn a_login_that_cannot_be_opened_does_not_take_the_place_of_one_that_can() {
    let kv = running();
    put(&kv, 1, ALICE, Some(NOW - 90 * DAY));
    put(&kv, 2, ALICE, Some(NOW - 80 * DAY));
    put(&kv, 3, ALICE, Some(NOW - 70 * DAY));
    put(&kv, 4, ALICE, Some(NOW - 60 * DAY));
    // 3 has no passphrase, 4 no databases.
    kv.remove(&previous_keys(3).1);
    let look = |names: &[String]| drop_old(&kv, names, ALICE, RUNNING, NOW);
    assert_eq!(look(&databases([1, 2, 3, 100])), 1);
    assert_eq!(taken(&kv), [2, 3, 4]);
    // None can be opened: none goes.
    assert_eq!(look(&databases([100])), 0);
    assert_eq!(taken(&kv), [2, 3, 4]);
    // A newer one that can: they all go.
    put(&kv, 5, ALICE, Some(NOW));
    assert_eq!(look(&databases([2, 3, 5, 100])), 3);
    assert_eq!(taken(&kv), [5]);
}

/// A page that ends after `steps` more writes and removals: the later ones never come.
struct Ends<'a> {
    kv: &'a MemoryKv,
    steps: Cell<usize>,
}

impl Ends<'_> {
    fn goes_on(&self) -> bool {
        let left = self.steps.get();
        self.steps.set(left.saturating_sub(1));
        left > 0
    }
}

impl Kv for Ends<'_> {
    fn read(&self, name: &str) -> Result<Option<String>, Unreadable> {
        self.kv.read(name)
    }
    fn set(&self, name: &str, value: &str) -> Result<(), Refused> {
        if self.goes_on() {
            self.kv.set(name, value)?;
        }
        Ok(())
    }
    fn remove(&self, name: &str) {
        if self.goes_on() {
            self.kv.remove(name);
        }
    }
}

/// Wherever the page ends, the next start deletes no store that an entry still names, and
/// the next running session brings it to the same end: nothing lost, nothing stuck.
#[test]
fn a_page_that_ends_at_any_step_leaves_nothing_lost_and_nothing_stuck() {
    // With and without a damaged place, which keeps a start from telling every store it
    // keeps: it then deletes only what is noted.
    for damaged in [false, true] {
        // Three dates, the note, and two entries of two values each.
        for steps in 0..=3 + 1 + 4 {
            let about = format!("{steps} steps, damaged: {damaged}");
            let kv = running();
            put(&kv, 1, ALICE, Some(NOW - 60 * DAY));
            put(&kv, 2, ALICE, Some(NOW - 50 * DAY));
            put(&kv, 3, ALICE, None);
            put(&kv, 4, ALICE, None);
            put(&kv, 5, BOB, None);
            if damaged {
                kv.set(&previous_keys(6).0, "{ cut short").unwrap();
            }
            let page = Ends {
                kv: &kv,
                steps: Cell::new(steps),
            };
            run(&page, NOW);
            assert_eq!(page.steps.get(), 0, "not as many steps: {about}");

            let mut names = databases([1, 2, 3, 4, 5, 100]);
            let named = (1..=5).filter(|&n| kv.peek(&previous_keys(n).0).is_some());
            let mut kept = databases(named);
            kept.extend(databases([100]));
            start(&kv, &mut names);
            assert!(
                kept.iter().all(|name| names.contains(name)),
                "a store that is named was deleted: {about}"
            );
            run(&kv, NOW + 5);
            start(&kv, &mut names);
            let mut left = vec![3, 4, 5];
            left.extend(damaged.then_some(6));
            assert_eq!(taken(&kv), left, "{about}");
            assert_eq!(names, databases([3, 4, 5, 100]), "{about}");
            assert_eq!(kv.peek(LOGGED_OUT), None, "{about}");
            // The newest is still the one it was.
            run(&kv, NOW + 40 * DAY);
            assert_eq!(taken(&kv), left[1..], "{about}");
        }
    }
}

/// Entries gone and their stores not noted (a browser that kept only a part of what the
/// page wrote): the start finds the stores unnamed, and deletes them. Beside a place whose
/// stores it cannot tell, they stay.
#[test]
fn stores_that_nothing_names_are_deleted_by_a_start_that_knows_the_others() {
    let kv = running();
    put(&kv, 2, ALICE, Some(NOW));
    let mut names = databases([1, 2, 100]);
    start(&kv, &mut names);
    assert_eq!(names, databases([2, 100]));
    kv.set(&previous_keys(3).0, "{ cut short").unwrap();
    let mut names = databases([1, 2, 100]);
    start(&kv, &mut names);
    assert_eq!(names, databases([1, 2, 100]));
}

/// Refuses to keep anything under one name, as a full storage might.
struct Full<'a>(&'a MemoryKv, &'a str);

impl Kv for Full<'_> {
    fn read(&self, name: &str) -> Result<Option<String>, Unreadable> {
        self.0.read(name)
    }
    fn set(&self, name: &str, value: &str) -> Result<(), Refused> {
        if name == self.1 {
            return Err(Refused);
        }
        self.0.set(name, value)
    }
    fn remove(&self, name: &str) {
        self.0.remove(name);
    }
}

#[test]
fn nothing_goes_when_the_browser_refuses_to_keep_a_date_or_the_note() {
    for refused in [LOGGED_OUT.to_owned(), previous_keys(3).0] {
        let kv = running();
        put(&kv, 1, ALICE, Some(NOW - 60 * DAY));
        put(&kv, 2, ALICE, Some(NOW - 50 * DAY));
        put(&kv, 3, ALICE, None);
        assert_eq!(run(&Full(&kv, &refused), NOW), 0, "{refused}");
        assert_eq!(taken(&kv), [1, 2, 3], "{refused}");
        assert_eq!(kv.peek(LOGGED_OUT), None, "{refused}");
        // Once there is room again, they go.
        assert_eq!(run(&kv, NOW), 2, "{refused}");
        assert_eq!(taken(&kv), [3], "{refused}");
    }
}

#[test]
fn twenty_taken_places_are_free_again_but_for_the_newest() {
    let kv = running();
    for n in 1..=PREVIOUS_MOST {
        put(&kv, n, ALICE, None);
    }
    assert!(set_aside(&kv, Some(NOW)).is_err());
    assert_eq!(run(&kv, NOW), 0);
    assert_eq!(run(&kv, NOW + 30 * DAY), PREVIOUS_MOST - 1);
    assert_eq!(taken(&kv), [PREVIOUS_MOST]);
    assert_eq!(logged_out_listed(&kv).len(), PREVIOUS_MOST - 1);
    // The next one is in a lower place, and the newest.
    assert_eq!(set_aside(&kv, Some(NOW + 30 * DAY)), Ok(Some(1)));
    write_new(&kv, &login(ALICE, RUNNING, store(101)), "running").unwrap();
    assert_eq!(run(&kv, NOW + 60 * DAY), 1);
    assert_eq!(taken(&kv), [1]);
}

/// The list of the stores to delete is bounded, and its oldest are pushed out beyond
/// that: this never does it, nor makes a logout do it. What finds no room stays.
#[test]
fn no_store_that_is_still_to_be_deleted_is_pushed_out_of_the_list() {
    let kv = running();
    for n in 1..=PREVIOUS_MOST {
        put(&kv, n, ALICE, Some(NOW - 60 * DAY));
    }
    let waiting: Vec<String> = (200..230).map(store).collect();
    kv.set(LOGGED_OUT, &serde_json::to_string(&waiting).unwrap())
        .unwrap();
    let room = NOTED_MOST - waiting.len();
    assert_eq!(run(&kv, NOW), room);
    assert_eq!(taken(&kv).len(), PREVIOUS_MOST - room);
    // A logout notes all of the account's.
    drop_for_logout(&kv, ALICE);
    let listed = logged_out_listed(&kv);
    assert!(listed.len() <= LOGGED_OUT_MOST);
    let mut every = waiting;
    every.extend((1..=PREVIOUS_MOST).map(store));
    every.push(store(100));
    assert!(every.iter().all(|store| listed.contains(store)));

    // With a full list nothing goes, but for a store that is noted already.
    let kv = running();
    put(&kv, 1, ALICE, Some(NOW - 60 * DAY));
    put(&kv, 2, ALICE, Some(NOW - 60 * DAY));
    put(&kv, 3, ALICE, Some(NOW));
    let mut full: Vec<String> = (200..199 + LOGGED_OUT_MOST).map(store).collect();
    full.push(store(2));
    kv.set(LOGGED_OUT, &serde_json::to_string(&full).unwrap())
        .unwrap();
    assert_eq!(run(&kv, NOW), 1);
    assert_eq!(taken(&kv), [1, 3]);
    assert_eq!(logged_out_listed(&kv), full);
}

/// The session set aside last is the newest by its date: later than those an older build
/// left without one, and than one from a clock that has been set back since.
#[test]
fn a_session_set_aside_is_dated_as_the_newest() {
    // The place 1 is free: the new one gets it, below the others.
    for (others, now, dated, gone) in [
        ([None, None], NOW, NOW, 0),
        ([Some(NOW - 60 * DAY), None], NOW, NOW, 1),
        ([Some(NOW + 90 * DAY), None], NOW, NOW + 90 * DAY + 2, 0),
        ([Some(NOW - DAY), Some(NOW)], NOW - 40 * DAY, NOW + 1, 0),
    ] {
        let kv = running();
        put(&kv, 2, ALICE, others[0]);
        put(&kv, 3, ALICE, others[1]);
        assert_eq!(set_aside(&kv, Some(now)), Ok(Some(1)));
        assert_eq!(date(&kv, 1), Some(dated));
        assert!(date(&kv, 2) < date(&kv, 1) && date(&kv, 3) < date(&kv, 1));
        write_new(&kv, &login(ALICE, RUNNING, store(101)), "running").unwrap();
        // The first sync comes a moment later.
        assert_eq!(run(&kv, NOW + 2), gone);
        run(&kv, NOW + 60 * DAY);
        assert_eq!(taken(&kv), [1]);
    }
    // No clock, or one that is wrong: no date, until the next look.
    for now in [None, Some(5)] {
        let kv = running();
        assert_eq!(set_aside(&kv, now), Ok(Some(1)));
        assert_eq!(date(&kv, 1), None);
    }
    // The saved session never has one.
    let kv = running();
    set_aside(&kv, Some(NOW)).unwrap();
    assert!(!kv.peek(RECORD).unwrap().contains(DATE));
}

/// Going back to matrix-rat 1.9.1: it reads the record of a session set aside, date and
/// all, as its own (its struct, as it was), so it keeps its stores.
#[test]
fn an_older_build_reads_a_dated_record_as_its_own() {
    #[derive(Deserialize)]
    struct Record191 {
        version: u32,
        homeserver: String,
        store: String,
        login: Login,
        user: String,
        device: String,
        #[serde(default)]
        tokens: Option<Tokens>,
        #[serde(default)]
        soft_logout: bool,
        #[serde(default)]
        ended: bool,
    }
    let kv = running();
    put(&kv, 2, BOB, None);
    assert_eq!(set_aside(&kv, Some(NOW)), Ok(Some(1)));
    // One dated as it was set aside, one dated later.
    for (n, user, device, number) in [(1, ALICE, RUNNING, 100), (2, BOB, "EARLIER", 2)] {
        let text = kv.peek(&previous_keys(n).0).unwrap();
        assert!(text.contains(DATE));
        let old: Record191 = serde_json::from_str(&text).unwrap();
        assert_eq!(old.version, 1);
        assert_eq!(old.homeserver, "https://matrix.example.org/");
        assert_eq!((old.user.as_str(), old.device.as_str()), (user, device));
        assert_eq!(old.store, store(number));
        assert!(old.login == Login::Password && old.tokens.is_none());
        assert!(!old.soft_logout && !old.ended);
    }
}
