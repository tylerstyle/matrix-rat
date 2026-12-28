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
/// How many made-up histories a test run goes through.
const HISTORIES: u64 = 400;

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

/// A session of `user` in the place `n`, on the stores `n`, set aside at `at`, whose queue was
/// looked into.
fn put(kv: &MemoryKv, n: usize, user: &str, at: Option<u64>) {
    put_on(kv, n, user, n, at);
}

/// The same on the stores `number`.
fn put_on(kv: &MemoryKv, n: usize, user: &str, number: usize, at: Option<u64>) {
    put_with(kv, n, user, number, at, Some(true));
}

/// A session whose queue nobody has looked into, on the stores `number`.
fn put_unread(kv: &MemoryKv, n: usize, user: &str, number: usize, at: Option<u64>) {
    put_with(kv, n, user, number, at, None);
}

fn put_with(
    kv: &MemoryKv,
    n: usize,
    user: &str,
    number: usize,
    at: Option<u64>,
    queue_taken: Option<bool>,
) {
    let mut record = login(user, "EARLIER", store(number));
    record.tokens = None;
    record.set_aside_at = at;
    record.queue_taken = queue_taken;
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

/// The databases of these stores: the ones that hold their keys, and what waits to be sent.
fn databases(stores: impl IntoIterator<Item = usize>) -> Vec<String> {
    let of = |n: usize| {
        let state = record::state_databases(&store(n));
        [crypto_database(&store(n))].into_iter().chain(state)
    };
    stores.into_iter().flat_map(of).collect()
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
    assert_eq!(run(&kv, NOW - DAY + KEPT_FOR - 1), 0);
    assert_eq!(taken(&kv), [1, 2]);
    assert_eq!(run(&kv, NOW - DAY + KEPT_FOR), 1);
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
    assert_eq!(run(&kv, NOW + KEPT_FOR), 2);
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
    // Not dated again: the days count. All 30, though its date is a little before `NOW`.
    assert_eq!(run(&kv, NOW + 30 * DAY - 1), 0);
    assert_eq!(run(&kv, NOW + KEPT_FOR), 1);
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
    assert_eq!(run(&kv, NOW + KEPT_FOR), 3);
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
        previous_keys(9).1,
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
    for wrong in [0, FIRST_DATE - 1, FIRST_NOW - 1] {
        let kv = ready();
        assert_eq!(run(&kv, wrong), 0);
        assert!(untouched(&kv));
    }
    // The same, with nothing in the way.
    assert_eq!(run(&ready(), NOW), 2);
}

/// Stores that something else still names stay, with every entry that names them, and
/// a start deletes them for no list.
#[test]
fn stores_named_elsewhere_are_never_deleted_whatever_the_lists_say() {
    // By the one session of another account, which stays.
    let kv = running();
    put(&kv, 1, ALICE, Some(NOW - 60 * DAY));
    put(&kv, 2, ALICE, Some(NOW - 50 * DAY));
    put_on(&kv, 3, BOB, 1, Some(NOW - 70 * DAY));
    assert_eq!(run(&kv, NOW), 0);
    assert_eq!(taken(&kv), [1, 2, 3]);
    assert_eq!(kv.peek(LOGGED_OUT), None);

    let kv = running();
    put(&kv, 1, ALICE, Some(NOW - 60 * DAY));
    put(&kv, 2, ALICE, Some(NOW - 55 * DAY));
    put(&kv, 3, ALICE, Some(NOW - 50 * DAY));
    // The newest is on the stores 1 too, a damaged one names 2, another version's 3.
    put_on(&kv, 4, ALICE, 1, Some(NOW));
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
    assert_eq!(kv.peek(LOGGED_OUT).as_ref(), Some(&listed));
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

/// What goes wrong with a page.
enum Fault {
    None,
    /// It ends after so many writes and removals.
    Ends(usize),
    /// The browser refuses the write after so many, that one only.
    RefusesOne(usize),
    /// The same, and all after it.
    Refuses(usize),
    /// It keeps nothing new under this name, as a full storage might.
    RefusesFor(String),
    /// The browser does not let the value of this name be read.
    Unread(String),
}

struct Page<'a> {
    kv: &'a MemoryKv,
    fault: Fault,
    /// How many writes and removals there were.
    steps: Cell<usize>,
}

impl<'a> Page<'a> {
    fn with(kv: &'a MemoryKv, fault: Fault) -> Self {
        Self {
            kv,
            fault,
            steps: Cell::new(0),
        }
    }

    fn has_ended(&self) -> bool {
        matches!(self.fault, Fault::Ends(most) if self.steps.get() > most)
    }
}

impl Kv for Page<'_> {
    fn read(&self, name: &str) -> Result<Option<String>, Unreadable> {
        match &self.fault {
            Fault::Unread(unread) if unread == name => Err(Unreadable),
            _ => self.kv.read(name),
        }
    }
    fn set(&self, name: &str, value: &str) -> Result<(), Refused> {
        let before = self.steps.replace(self.steps.get() + 1);
        match &self.fault {
            Fault::Ends(most) if before >= *most => Ok(()),
            Fault::RefusesOne(most) if before == *most => Err(Refused),
            Fault::Refuses(most) if before >= *most => Err(Refused),
            Fault::RefusesFor(refused) if refused == name => Err(Refused),
            _ => self.kv.set(name, value),
        }
    }
    fn remove(&self, name: &str) {
        let before = self.steps.replace(self.steps.get() + 1);
        if !matches!(self.fault, Fault::Ends(most) if before >= most) {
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
            let page = Page::with(&kv, Fault::Ends(steps));
            run(&page, NOW);
            assert!(page.steps.get() >= steps, "not as many steps: {about}");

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

#[test]
fn nothing_goes_when_the_browser_refuses_to_keep_a_date_or_the_note() {
    for refused in [LOGGED_OUT.to_owned(), previous_keys(3).0] {
        let kv = running();
        put(&kv, 1, ALICE, Some(NOW - 60 * DAY));
        put(&kv, 2, ALICE, Some(NOW - 50 * DAY));
        put(&kv, 3, ALICE, None);
        let page = Page::with(&kv, Fault::RefusesFor(refused.clone()));
        assert_eq!(run(&page, NOW), 0, "{refused}");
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
    assert_eq!(run(&kv, NOW + KEPT_FOR), PREVIOUS_MOST - 1);
    assert_eq!(taken(&kv), [PREVIOUS_MOST]);
    assert_eq!(logged_out_listed(&kv).len(), PREVIOUS_MOST - 1);
    // The next one is in a lower place, and the newest.
    assert_eq!(set_aside(&kv, Some(NOW + KEPT_FOR)), Ok(Some(1)));
    write_new(&kv, &login(ALICE, RUNNING, store(101)), "running").unwrap();
    assert_eq!(run(&kv, NOW + 2 * KEPT_FOR), 1);
    assert_eq!(taken(&kv), [1]);
}

/// The list of the stores to delete is bounded, and its oldest are pushed out beyond
/// that: this never does it, nor makes a logout do it. What finds no room stays.
#[test]
fn no_store_that_is_still_to_be_deleted_is_pushed_out_of_the_list() {
    for room in [13, 1, 0] {
        let kv = running();
        for n in 1..=PREVIOUS_MOST {
            put(&kv, n, ALICE, Some(NOW - 60 * DAY));
        }
        let waiting: Vec<String> = (200..200 + NOTED_MOST - room).map(store).collect();
        kv.set(LOGGED_OUT, &serde_json::to_string(&waiting).unwrap())
            .unwrap();
        assert_eq!(run(&kv, NOW), room);
        assert_eq!(taken(&kv).len(), PREVIOUS_MOST - room);
        // A logout notes all that are left of the account's.
        drop_for_logout(&kv, ALICE);
        let listed = logged_out_listed(&kv);
        let mut every = waiting;
        every.extend((1..=PREVIOUS_MOST).map(store));
        every.push(store(100));
        assert_eq!(listed.len(), every.len());
        assert!(listed.len() <= LOGGED_OUT_MOST);
        assert!(every.iter().all(|store| listed.contains(store)));
    }
    // The last of these filled it.
    assert_eq!(NOTED_MOST + PREVIOUS_MOST + 1, LOGGED_OUT_MOST);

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

/// A list this build cannot read, or that is longer than its own, stays as it is, and so do
/// the sessions whose stores it would have to take. Without it they go.
#[test]
fn nothing_goes_beside_a_list_that_is_not_ours() {
    let longer: Vec<String> = (200..203 + LOGGED_OUT_MOST).map(store).collect();
    let longer = serde_json::to_string(&longer).unwrap();
    for list in [
        "[\"mr-0000",
        r#"{"later":["mr-000000000000000000000200"]}"#,
        "[1,2]",
        longer.as_str(),
    ] {
        let kv = running();
        put(&kv, 1, ALICE, Some(NOW - 60 * DAY));
        put(&kv, 2, ALICE, Some(NOW - 50 * DAY));
        kv.set(LOGGED_OUT, list).unwrap();
        assert_eq!(run(&kv, NOW), 0, "{list}");
        assert_eq!(taken(&kv), [1, 2], "{list}");
        assert_eq!(kv.peek(LOGGED_OUT).as_deref(), Some(list));
        kv.remove(LOGGED_OUT);
        assert_eq!(run(&kv, NOW), 1, "{list}");
    }
    // What the list holds that no build of today writes stays in it.
    let kv = running();
    put(&kv, 1, ALICE, Some(NOW - 60 * DAY));
    put(&kv, 2, ALICE, Some(NOW - 50 * DAY));
    kv.set(LOGGED_OUT, r#"["later"]"#).unwrap();
    assert_eq!(run(&kv, NOW), 1);
    let list = format!(r#"["later","{}"]"#, store(1));
    assert_eq!(kv.peek(LOGGED_OUT), Some(list));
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
        // The first sync, still in the same second.
        assert_eq!(run(&kv, NOW), gone);
        run(&kv, NOW + 60 * DAY);
        assert_eq!(taken(&kv), [1]);
    }
    // No clock, or one that is wrong: a date in the future, until the next look.
    for now in [None, Some(5), Some(FIRST_NOW - 1)] {
        let kv = running();
        put(&kv, 2, ALICE, Some(NOW - 90 * DAY));
        put(&kv, 3, ALICE, None);
        assert_eq!(set_aside(&kv, now), Ok(Some(1)));
        assert_eq!(date(&kv, 2), Some(NOW - 90 * DAY));
        assert!(date(&kv, 3) > Some(NOW) && date(&kv, 1) > date(&kv, 3));
        write_new(&kv, &login(ALICE, RUNNING, store(101)), "running").unwrap();
        assert_eq!(run(&kv, NOW), 1);
        assert_eq!((date(&kv, 3), date(&kv, 1)), (Some(NOW - 1), Some(NOW)));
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

/// The newest is dated a few seconds ahead of the clock where others need the seconds before
/// it, and drawn back to the clock at the next look. An older one that is dated just then
/// stays the older one, whatever their places.
#[test]
fn the_newest_stays_the_newest_when_its_date_is_drawn_back() {
    // Three undated, one dated in this very second.
    let kv = running();
    for n in 2..=4 {
        put(&kv, n, ALICE, None);
    }
    put(&kv, 5, ALICE, Some(NOW));
    assert_eq!(set_aside(&kv, Some(NOW)), Ok(Some(1)));
    write_new(&kv, &login(ALICE, RUNNING, store(101)), "running").unwrap();
    assert_eq!(run(&kv, NOW + 3), 0);
    let dates = [5, 2, 3, 4, 1].map(|n| date(&kv, n).unwrap());
    assert_eq!(dates, [NOW - 1, NOW, NOW + 1, NOW + 2, NOW + 3]);
    run(&kv, NOW + 40 * DAY);
    assert_eq!(taken(&kv), [1]);

    // One dated in this very second, and the look in it as well.
    let kv = running();
    put(&kv, 3, ALICE, Some(NOW));
    assert_eq!(set_aside(&kv, Some(NOW)), Ok(Some(1)));
    write_new(&kv, &login(ALICE, RUNNING, store(101)), "running").unwrap();
    assert_eq!(run(&kv, NOW), 0);
    assert_eq!((date(&kv, 3), date(&kv, 1)), (Some(NOW - 1), Some(NOW)));
    run(&kv, NOW + 40 * DAY);
    assert_eq!(taken(&kv), [1]);

    // Two accounts, and a clock set back by some seconds.
    let kv = running();
    put(&kv, 5, ALICE, Some(NOW - 1));
    put(&kv, 1, ALICE, Some(NOW + 5));
    put(&kv, 2, BOB, Some(NOW + 10));
    assert_eq!(run(&kv, NOW), 0);
    let dates = [5, 1, 2].map(|n| date(&kv, n).unwrap());
    assert_eq!(dates, [NOW - 2, NOW - 1, NOW]);
    run(&kv, NOW + 40 * DAY);
    assert_eq!(taken(&kv), [1, 2]);
}

/// The first date there can be, and the first clock that is believed.
#[test]
fn the_first_dates_there_can_be_are_dates() {
    // A date from that second counts, one before it does not.
    let kv = running();
    put(&kv, 1, ALICE, Some(FIRST_DATE));
    put(&kv, 2, ALICE, Some(FIRST_DATE - 1));
    assert_eq!(run(&kv, NOW), 1);
    assert_eq!(taken(&kv), [2]);
    assert_eq!(date(&kv, 2), Some(NOW));
    // Every place taken, on the first clock: all dates are ones that count.
    let kv = running();
    for n in 1..PREVIOUS_MOST {
        put(&kv, n, ALICE, None);
    }
    assert_eq!(set_aside(&kv, Some(FIRST_NOW)), Ok(Some(PREVIOUS_MOST)));
    write_new(&kv, &login(ALICE, RUNNING, store(101)), "running").unwrap();
    assert_eq!(run(&kv, FIRST_NOW), 0);
    let dates: Vec<u64> = (1..=PREVIOUS_MOST).map(|n| date(&kv, n).unwrap()).collect();
    assert_eq!(dates, (FIRST_DATE + 1..=FIRST_NOW).collect::<Vec<_>>());
    // And the last ones, which nothing is later than.
    let kv = running();
    put(&kv, 2, ALICE, Some(u64::MAX));
    put(&kv, 3, ALICE, None);
    assert_eq!(set_aside(&kv, Some(NOW)), Ok(Some(1)));
    let dates = [2, 3, 1].map(|n| date(&kv, n).unwrap());
    assert_eq!(dates, [u64::MAX - 2, u64::MAX - 1, u64::MAX]);
}

/// While a place cannot be read, the new one cannot be dated later than what is in it. It
/// has no date then, and is later than all that have: the others get theirs.
#[test]
fn a_session_set_aside_beside_a_place_that_cannot_be_read_stays_the_newest() {
    let kv = running();
    put(&kv, 2, ALICE, Some(NOW + DAY));
    put(&kv, 3, ALICE, None);
    let page = Page::with(&kv, Fault::Unread(previous_keys(2).0));
    assert_eq!(set_aside(&page, Some(NOW)), Ok(Some(1)));
    assert_eq!((date(&kv, 1), date(&kv, 3)), (None, Some(NOW - 1)));
    write_new(&kv, &login(ALICE, RUNNING, store(101)), "running").unwrap();
    assert_eq!(run(&kv, NOW), 0);
    run(&kv, NOW + 40 * DAY);
    assert_eq!(taken(&kv), [1]);
}

/// Where the browser refuses the date of another one, the new one could lose its place to
/// it: it is not set aside then, and the login over it not kept. Nothing is lost.
#[test]
fn a_session_is_not_set_aside_while_another_one_cannot_be_dated() {
    let kv = running();
    put(&kv, 2, ALICE, None);
    put(&kv, 3, ALICE, None);
    let page = Page::with(&kv, Fault::RefusesFor(previous_keys(3).0));
    let refused = Err(record::NotSetAside::Refused);
    assert_eq!(set_aside(&page, Some(NOW)), refused);
    assert_eq!(taken(&kv), [2, 3]);
    assert!(kv.peek(RECORD).is_some());
    assert_eq!((date(&kv, 2), date(&kv, 3)), (Some(NOW - 2), None));
}

// ----- made-up histories ------------------------------------------------------------

/// Numbers that look like chance, and are the same at every run (SplitMix64).
struct Numbers(u64);

impl Numbers {
    /// One of the `most` numbers from 0.
    fn below(&mut self, most: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^= mixed >> 31;
        usize::try_from(mixed % most as u64).unwrap()
    }

    fn one_of<T: Copy>(&mut self, these: &[T]) -> T {
        these[self.below(these.len())]
    }
}

/// A login that was really set aside.
struct Past {
    user: &'static str,
    /// The number of its stores.
    number: usize,
    /// Its place.
    n: usize,
    /// When that was.
    at: u64,
    /// What the page's clock said when it was set aside, or first dated: its 30 days are
    /// counted from there.
    begun: Option<u64>,
}

/// Logins of three accounts over one another, looks, starts, logouts and accidents, with
/// what really happened kept beside what the page keeps.
struct History {
    number: u64,
    kv: MemoryKv,
    names: Vec<String>,
    chance: Numbers,
    /// The time it is.
    now: u64,
    /// Whether the page's clock is always right.
    right: bool,
    user: &'static str,
    /// The number of the running session's stores; the next login's are one more.
    running: usize,
    /// In the order they were set aside.
    past: Vec<Past>,
    /// What happened, for a failure.
    said: Vec<String>,
}

impl History {
    const USERS: [&'static str; 3] = [ALICE, BOB, "@carol:example.org"];

    fn new(number: u64) -> Self {
        Self {
            number,
            kv: running(),
            names: databases([100]),
            chance: Numbers(number),
            now: NOW,
            right: number.is_multiple_of(2),
            user: ALICE,
            running: 100,
            past: Vec::new(),
            said: Vec::new(),
        }
    }

    fn about(&self) -> String {
        format!("history {}:\n{}", self.number, self.said.join("\n"))
    }

    fn clock(&mut self) -> Option<u64> {
        if self.right {
            return Some(self.now);
        }
        let days = DAY * self.chance.one_of(&[1, 5, 20, 29, 40, 90]);
        let seconds = self.chance.one_of(&[1, 2, 5, 30]);
        self.chance.one_of(&[
            Some(self.now),
            Some(self.now),
            Some(self.now - seconds),
            Some(self.now + seconds),
            Some(self.now - days),
            Some(self.now + days),
            Some(5),
            None,
        ])
    }

    fn fault(&mut self) -> Fault {
        let after = self.chance.below(8);
        match self.chance.below(8) {
            0 => Fault::Ends(after),
            1 => Fault::RefusesOne(after),
            2 => Fault::Refuses(after),
            _ => Fault::None,
        }
    }

    /// The date in the place `n`, if there is a record.
    fn date(&self, n: usize) -> Option<Option<u64>> {
        self.kv
            .peek(&previous_keys(n).0)
            .is_some()
            .then(|| date(&self.kv, n))
    }

    fn dates(&self) -> Vec<Option<Option<u64>>> {
        (0..=PREVIOUS_MOST).map(|n| self.date(n)).collect()
    }

    /// The numbers of the logins set aside that can still be opened. One may have two places:
    /// a page that ended in the middle of a login left the first.
    fn can_open(&self) -> Vec<usize> {
        let kept: Vec<String> = (1..=PREVIOUS_MOST)
            .map(previous_keys)
            .filter(|(_, passphrase)| self.kv.peek(passphrase).is_some())
            .filter_map(|(record, _)| self.kv.peek(&record))
            .collect();
        let kept: Vec<&String> = kept
            .iter()
            .filter(|text| matches!(record::parse(text), Saved::Record(_)))
            .collect();
        self.past
            .iter()
            .map(|one| one.number)
            .filter(|&number| {
                self.names.contains(&crypto_database(&store(number)))
                    && kept.iter().any(|text| text.contains(&store(number)))
            })
            .collect()
    }

    /// The newest of each account's that can be opened.
    fn newest(&self) -> Vec<usize> {
        let open = self.can_open();
        Self::USERS
            .iter()
            .filter_map(|user| {
                self.past
                    .iter()
                    .rev()
                    .find(|one| one.user == *user && open.contains(&one.number))
            })
            .map(|one| one.number)
            .collect()
    }

    /// The new login is there: the running session went to the place `n`, if to any.
    fn logged_in(&mut self, aside: Option<(usize, Option<u64>)>) {
        if let Some((n, begun)) = aside {
            self.past.push(Past {
                user: self.user,
                number: self.running,
                n,
                at: self.now,
                begun,
            });
        }
        self.user = self.chance.one_of(&Self::USERS);
        self.running += 1;
        let record = login(self.user, RUNNING, store(self.running));
        write_new(&self.kv, &record, "running").unwrap();
        self.names.extend(databases([self.running]));
        self.said
            .push(format!("  {} runs on {}", self.user, self.running));
    }

    /// What was dated in this step, on this clock, has its days begin by it.
    fn begin(&mut self, before: &[Option<Option<u64>>], clock: Option<u64>) {
        let Some(clock) = clock.filter(|clock| *clock >= FIRST_NOW) else {
            return;
        };
        let after = self.dates();
        for one in &mut self.past {
            if after[one.n] != before[one.n] && after[one.n].is_some() {
                one.begun = Some(one.begun.map_or(clock, |begun| begun.min(clock)));
            }
        }
    }

    fn log_in(&mut self) {
        let clock = self.clock();
        let fault = self.fault();
        let before = self.dates();
        let page = Page::with(&self.kv, fault);
        let aside = set_aside(&page, clock);
        // It may also end before the new record is written: a copy stays, as well.
        let ended = page.has_ended() || self.chance.below(10) == 0;
        self.said.push(format!(
            "{}: login, clock {clock:?}: {aside:?}, ended {ended}",
            self.now
        ));
        self.begin(&before, clock);
        if let (Ok(Some(n)), false) = (aside, ended) {
            self.logged_in(Some((n, clock.filter(|clock| *clock >= FIRST_NOW))));
        } else if ended {
            self.start();
        }
    }

    /// matrix-rat 1.9.1 sets it aside: in the first free place, without a date.
    fn log_in_with_an_older_build(&mut self) {
        let Some(n) = (1..=PREVIOUS_MOST).find(|n| !taken(&self.kv).contains(n)) else {
            return;
        };
        // The known limit: of several without a date the place tells, so none of the
        // account's may be in a higher one.
        let above = |one: &Past| one.user == self.user && one.n > n;
        if (self.past.iter().filter(|one| above(one))).any(|one| self.date(one.n) == Some(None)) {
            return;
        }
        put_on(&self.kv, n, self.user, self.running, None);
        self.said
            .push(format!("{}: login with an older build: {n}", self.now));
        self.logged_in(Some((n, None)));
    }

    /// Every account has been back since, and what waited in its old logins was looked for.
    fn queues_are_read(&self) {
        for user in Self::USERS {
            for queue in left_queues(&self.kv, user) {
                mark_queue_taken(&self.kv, &queue).unwrap();
            }
        }
    }

    fn look(&mut self) {
        let Some(clock) = self.clock() else {
            return;
        };
        self.queues_are_read();
        let mut fault = self.fault();
        if self.chance.below(10) == 0 {
            let (record, passphrase) = previous_keys(1 + self.chance.below(PREVIOUS_MOST));
            fault = Fault::Unread(match self.chance.below(5) {
                0 => LOGGED_OUT.to_owned(),
                1 | 2 => passphrase,
                _ => record,
            });
        }
        let (before, open, newest) = (self.dates(), self.can_open(), self.newest());
        let page = Page::with(&self.kv, fault);
        let gone = drop_old(&page, &self.names, self.user, RUNNING, clock);
        let ended = page.has_ended();
        self.said.push(format!(
            "{}: look, clock {clock}: {gone} gone, ended {ended}",
            self.now
        ));
        self.begin(&before, Some(clock));
        let left = self.can_open();
        let about = self.about();
        for number in newest {
            assert!(
                left.contains(&number),
                "the newest one {number} is gone, {about}"
            );
        }
        for one in &self.past {
            if !open.contains(&one.number) || left.contains(&one.number) {
                continue;
            }
            let days = |from: u64, to: u64| to >= from + 30 * DAY;
            assert!(
                one.begun.is_some_and(|begun| days(begun, clock)),
                "{} went too early, {about}",
                one.number
            );
            assert!(
                !self.right || days(one.at, self.now),
                "{} went before its 30 days, {about}",
                one.number
            );
        }
        if ended {
            self.start();
        }
    }

    /// No start deletes what can be opened.
    fn start(&mut self) {
        let open = self.can_open();
        start(&self.kv, &mut self.names);
        self.said.push(format!("{}: start", self.now));
        assert_eq!(self.can_open(), open, "{}", self.about());
    }

    fn log_out(&mut self) {
        self.said
            .push(format!("{}: {} logs out", self.now, self.user));
        drop_for_logout(&self.kv, self.user);
        self.past.retain(|one| one.user != self.user);
        self.start();
        self.logged_in(None);
    }

    /// The browser loses the databases, or the passphrase, of one set aside.
    fn lose_one(&mut self) {
        if self.past.is_empty() {
            return;
        }
        let one = &self.past[self.chance.below(self.past.len())];
        self.said
            .push(format!("{}: {} cannot be opened", self.now, one.number));
        if self.chance.below(2) == 0 {
            let lost = crypto_database(&store(one.number));
            self.names.retain(|name| *name != lost);
        } else {
            self.kv.remove(&previous_keys(one.n).1);
        }
    }

    fn step(&mut self) {
        match self.chance.below(16) {
            0..=4 => self.log_in(),
            5 | 6 => self.log_in_with_an_older_build(),
            7..=11 => self.look(),
            12 | 13 => self.start(),
            14 => self.log_out(),
            _ => self.lose_one(),
        }
        let mut dates: Vec<u64> = self.dates().into_iter().flatten().flatten().collect();
        let many = dates.len();
        dates.sort_unstable();
        dates.dedup();
        assert_eq!(dates.len(), many, "two dates are equal, {}", self.about());
        self.now += self
            .chance
            .one_of(&[0, 0, 0, 1, 2, 5, 60, DAY, 9 * DAY, 30 * DAY]);
    }

    /// With all well, each account comes to its newest one, and no other is left.
    fn end(&mut self) {
        let newest = self.newest();
        self.start();
        self.queues_are_read();
        for _ in 0..2 {
            drop_old(&self.kv, &self.names, self.user, RUNNING, self.now);
            self.start();
            self.now += KEPT_FOR;
        }
        self.said.push(format!("{}: the end", self.now));
        let mut left = self.can_open();
        left.sort_unstable();
        let mut expected = newest;
        expected.sort_unstable();
        assert_eq!(left, expected, "{}", self.about());
    }
}

/// Whatever comes together (places freed in between, several accounts, the same second,
/// logins without a date, a clock set back and forth, a page that ends or a browser that
/// refuses at any write): of each account the login that was really set aside last stays as
/// long as it can be opened, no other goes before its 30 days, and no two dates are equal.
#[test]
fn in_every_history_the_login_that_was_set_aside_last_stays() {
    for number in 0..HISTORIES {
        let mut history = History::new(number);
        for _ in 0..40 {
            history.step();
        }
        history.end();
    }
}

/// What waits to be sent in the logins set aside is looked for once in each, the oldest first,
/// and only for their own account.
#[test]
fn a_queue_is_looked_into_once_and_for_its_own_account() {
    let kv = running();
    put_unread(&kv, 1, ALICE, 1, Some(NOW));
    put_unread(&kv, 2, BOB, 2, Some(NOW - DAY));
    put_unread(&kv, 3, ALICE, 3, Some(NOW - DAY));
    let queues = |user: &str| left_queues(&kv, user);
    let stores = |queues: Vec<Queue>| queues.into_iter().map(|queue| queue.store);
    assert!(stores(queues(ALICE)).eq([store(3), store(1)]));
    let [oldest, _] = &queues(ALICE)[..] else {
        panic!("two are hers");
    };
    assert!(!oldest.ended_here, "a build before ended it");
    let passphrase = passphrase_of(&kv, oldest);
    assert_eq!(passphrase.as_ref().map(|it| it.as_str()), Some("earlier"));

    // The mark leaves the rest as it is, also what this build does not know.
    let (key, _) = previous_keys(3);
    let text = kv
        .peek(&key)
        .unwrap()
        .replacen('{', r#"{"later":[1,"x"],"#, 1);
    kv.set(&key, &text).unwrap();
    mark_queue_taken(&kv, oldest).unwrap();
    let marked = kv.peek(&key).unwrap();
    let mut fields: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&marked).unwrap();
    assert_eq!(fields.remove(QUEUE), Some(true.into()));
    assert_eq!(
        serde_json::Value::from(fields),
        text.parse::<serde_json::Value>().unwrap()
    );
    assert!(stores(queues(ALICE)).eq([store(1)]));
    assert!(stores(queues(BOB)).eq([store(2)]));

    // Its place has another login by now.
    let [left] = &queues(ALICE)[..] else {
        panic!("one is hers");
    };
    put_unread(&kv, 1, ALICE, 7, Some(NOW));
    assert!(mark_queue_taken(&kv, left).is_err());
    assert!(stores(queues(ALICE)).eq([store(7)]));
}

/// A page that ended in the middle of a login leaves a copy of the running session: what waits
/// there goes out by itself. Nobody knows which one that is while the session cannot be read.
#[test]
fn the_queue_of_the_running_session_is_not_an_old_one() {
    let kv = running();
    put_unread(&kv, 1, ALICE, 100, Some(NOW));
    put_unread(&kv, 2, ALICE, 2, Some(NOW));
    let stores = |queues: Vec<Queue>| queues.into_iter().map(|queue| queue.store);
    assert!(stores(left_queues(&kv, ALICE)).eq([store(2)]));
    kv.set(RECORD, "{").unwrap();
    assert!(left_queues(&kv, ALICE).is_empty());
}

/// An old login is not deleted before somebody has looked for what waits in it, as long as that
/// can be done.
#[test]
fn an_old_login_stays_until_its_queue_was_looked_into() {
    let kv = running();
    for n in [1, 2] {
        put_unread(&kv, n, ALICE, n, Some(NOW - n as u64 * DAY));
    }
    let late = NOW + 40 * DAY;
    assert_eq!(run(&kv, late), 0);
    let [oldest, _] = &left_queues(&kv, ALICE)[..] else {
        panic!("two are hers");
    };
    assert_eq!(oldest.store, store(2));
    mark_queue_taken(&kv, oldest).unwrap();
    assert_eq!(run(&kv, late), 1);
    assert_eq!(taken(&kv), [1]);
}

/// Without either of the two databases that have it, there is nothing left to look for.
#[test]
fn an_old_login_whose_queue_is_gone_goes_after_30_days() {
    for lost in record::state_databases(&store(2)) {
        let kv = running();
        for n in [1, 2] {
            put_unread(&kv, n, ALICE, n, Some(NOW - n as u64 * DAY));
        }
        let mut names = databases([1, 2]);
        names.retain(|name| *name != lost);
        let gone = drop_old(&kv, &names, ALICE, RUNNING, NOW + 40 * DAY);
        assert_eq!((gone, taken(&kv)), (1, vec![1]), "without {lost}");
    }
}

/// The drafts of an old login come back too if this build saw its session end, for good or until
/// a login again, which was one on a new device then. A login again that keeps the device makes
/// it a running session, and a build before this one leaves nothing of the mark.
#[test]
fn an_old_login_gives_its_drafts_only_where_its_end_was_seen() {
    let gives = |record: &Record| {
        let kv = running();
        let (key, passphrase) = previous_keys(1);
        kv.set(&key, &serde_json::to_string(record).unwrap())
            .unwrap();
        kv.set(&passphrase, "earlier").unwrap();
        let queues = left_queues(&kv, ALICE);
        assert_eq!(queues.len(), 1);
        queues[0].gives_drafts
    };
    let mut record = login(ALICE, "EARLIER", store(1));
    assert!(!gives(&record), "nobody saw it end");
    record.mark_soft_logout();
    assert!(gives(&record));
    let tokens = record::Tokens {
        access: "again".to_owned(),
        refresh: None,
    };
    assert!(record.take_tokens(ALICE, "EARLIER", tokens, None));
    assert!(!gives(&record), "it went on");
    assert!(!serde_json::to_string(&record).unwrap().contains("drafts"));
    record.mark_ended();
    assert!(gives(&record));
}

/// A build that knew nothing of its drafts may have taken what waited in an old login, and marked
/// it: the drafts are still to come, once.
#[test]
fn the_drafts_that_an_older_build_left_in_an_old_login_are_still_to_come() {
    for left_behind in [false, true] {
        let kv = running();
        let mut record = login(ALICE, "EARLIER", store(1));
        record.mark_ended();
        if left_behind {
            record.queue_taken = Some(true);
        }
        let (key, passphrase) = previous_keys(1);
        let record = serde_json::to_string(&record).unwrap();
        kv.set(&key, &record).unwrap();
        kv.set(&passphrase, "earlier").unwrap();
        let queues = left_queues(&kv, ALICE);
        let [queue] = &queues[..] else {
            panic!("nobody has its drafts");
        };
        assert_eq!((queue.gives_drafts, queue.only_drafts), (true, left_behind));
        mark_queue_taken(&kv, queue).unwrap();
        assert!(left_queues(&kv, ALICE).is_empty(), "{left_behind}");
    }
}

/// The end of a session says that nobody has looked into its queue yet, whatever stood there.
#[test]
fn a_session_that_ends_has_a_queue_nobody_looked_into() {
    let mut record = login(ALICE, RUNNING, store(1));
    record.queue_taken = Some(true);
    record.mark_ended();
    assert_eq!(record.queue_taken, Some(false));
    let text = serde_json::to_string(&record).unwrap();
    assert!(matches!(record::parse(&text), Saved::Record(read) if read.queue_taken == Some(false)));
}
