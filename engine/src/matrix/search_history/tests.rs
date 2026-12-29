mod fake_server;
mod measure;
mod server;

use super::*;

fn date(y: i16, m: i8, d: i8) -> civil::Date {
    civil::date(y, m, d)
}

#[test]
fn short_date_says_the_year_only_when_it_is_another() {
    assert_eq!(short_date(date(2026, 8, 28), date(2026, 11, 27)), "28 Aug");
    assert_eq!(
        short_date(date(2026, 11, 11), date(2027, 2, 10)),
        "11 Nov 2026"
    );
    assert_eq!(
        short_date(date(2026, 12, 31), date(2027, 1, 1)),
        "31 Dec 2026"
    );
    assert_eq!(short_date(date(2027, 1, 1), date(2027, 1, 1)), "1 Jan");
    // 13 weeks back.
    assert_eq!(back_to(date(2026, 11, 27)), "28 Aug");
    assert_eq!(back_to(date(2027, 2, 10)), "11 Nov 2026");
    // From a day in February of a leap year: still in the last one.
    assert_eq!(back_to(date(2028, 2, 29)), "30 Nov 2027");
    // From April on, the same year.
    assert_eq!(back_to(date(2027, 4, 1)), "31 Dec 2026");
    assert_eq!(back_to(date(2027, 4, 2)), "1 Jan");
}

fn started(delay: bool, catch_up: bool) -> Step {
    Step::Start { delay, catch_up }
}

/// The setting on, the room list in, the first run going.
fn running() -> Rules {
    let mut rules = Rules::default();
    assert_eq!(rules.on(Input::Setting(true)), Step::Nothing);
    assert_eq!(rules.on(Input::CaughtUp), started(true, false));
    rules
}

#[test]
fn the_first_run_starts_once_the_room_list_is_in_and_only_once() {
    let mut rules = Rules::default();
    assert_eq!(rules.on(Input::Setting(true)), Step::Nothing);
    assert_eq!(rules.on(Input::Online), Step::Nothing);
    // After the start delay, the first time only.
    assert_eq!(rules.on(Input::CaughtUp), started(true, false));
    // Never a second run while one goes.
    assert_eq!(rules.on(Input::Setting(true)), Step::Nothing);
    assert_eq!(rules.on(Input::Online), Step::Nothing);
    // No outage, no catch-up: done for the session.
    assert_eq!(rules.on(Input::Ended { finished: true }), Step::Nothing);
    assert!(rules.done);
    assert_eq!(rules.on(Input::Offline), Step::Nothing);
    assert_eq!(rules.on(Input::Online), Step::Nothing);
    // On after Done starts nothing.
    assert_eq!(rules.on(Input::Setting(true)), Step::Nothing);
}

#[test]
fn off_at_the_start_and_on_later_fetches_at_once() {
    let mut rules = Rules::default();
    assert_eq!(rules.on(Input::Setting(false)), Step::Nothing);
    assert_eq!(rules.on(Input::CaughtUp), Step::Nothing);
    assert_eq!(rules.on(Input::Setting(true)), started(false, false));
    // Before the room list is in, it waits for it.
    let mut rules = Rules::default();
    assert_eq!(rules.on(Input::Setting(true)), Step::Nothing);
    assert_eq!(rules.on(Input::Setting(true)), Step::Nothing);
    assert_eq!(rules.on(Input::CaughtUp), started(true, false));
}

#[test]
fn an_outage_during_a_run_brings_one_catch_up_when_it_ends_online() {
    let mut rules = running();
    assert_eq!(rules.on(Input::Offline), Step::Nothing);
    assert_eq!(rules.on(Input::Online), Step::Nothing);
    // The sync is up when the run ends: at once.
    assert_eq!(
        rules.on(Input::Ended { finished: true }),
        started(false, true)
    );
    // The catch-up sees no outage: that is the last.
    assert_eq!(rules.on(Input::Ended { finished: true }), Step::Nothing);
    assert!(rules.done);
}

#[test]
fn an_outage_that_lasts_past_the_run_brings_the_catch_up_when_it_is_over() {
    let mut rules = running();
    assert_eq!(rules.on(Input::Offline), Step::Nothing);
    // Still offline when the run ends: not yet.
    assert_eq!(rules.on(Input::Ended { finished: true }), Step::Nothing);
    assert!(!rules.done);
    assert_eq!(rules.on(Input::Offline), Step::Nothing);
    // Offline → Running: at once, without the start delay.
    assert_eq!(rules.on(Input::Online), started(false, true));
    assert_eq!(rules.on(Input::Online), Step::Nothing);
    // A catch-up is caught up only if it too sees an outage.
    assert_eq!(rules.on(Input::Offline), Step::Nothing);
    assert_eq!(rules.on(Input::Online), Step::Nothing);
    assert_eq!(
        rules.on(Input::Ended { finished: true }),
        started(false, true)
    );
    assert_eq!(rules.on(Input::Ended { finished: true }), Step::Nothing);
    assert!(rules.done);
}

#[test]
fn an_outage_while_no_run_goes_brings_nothing() {
    let mut rules = Rules::default();
    assert_eq!(rules.on(Input::Setting(false)), Step::Nothing);
    assert_eq!(rules.on(Input::CaughtUp), Step::Nothing);
    assert_eq!(rules.on(Input::Offline), Step::Nothing);
    assert_eq!(rules.on(Input::Online), Step::Nothing);
    assert!(!rules.saw_offline);
    // Switched on while offline, it waits for the connection.
    assert_eq!(rules.on(Input::Offline), Step::Nothing);
    assert_eq!(rules.on(Input::Setting(true)), Step::Nothing);
    assert_eq!(rules.on(Input::Online), started(false, false));
}

#[test]
fn off_stops_the_run_and_clears_the_outage() {
    let mut rules = running();
    assert_eq!(rules.on(Input::Offline), Step::Nothing);
    assert_eq!(rules.on(Input::Setting(false)), Step::Stop);
    assert_eq!(rules.on(Input::Setting(false)), Step::Nothing);
    assert!(!rules.running && !rules.saw_offline && !rules.done);
    assert_eq!(rules.on(Input::Online), Step::Nothing);
    // A run stopped by the setting has not finished: on starts one, not a catch-up.
    assert_eq!(rules.on(Input::Setting(true)), started(false, false));
}

#[test]
fn a_run_stopped_at_the_time_limit_is_not_started_again_by_itself() {
    let mut rules = running();
    assert_eq!(rules.on(Input::Offline), Step::Nothing);
    assert_eq!(rules.on(Input::Online), Step::Nothing);
    assert_eq!(rules.on(Input::Ended { finished: false }), Step::Nothing);
    assert_eq!(rules.on(Input::Offline), Step::Nothing);
    assert_eq!(rules.on(Input::Online), Step::Nothing);
    // The user may try again.
    assert_eq!(rules.on(Input::Setting(true)), started(false, false));
}

#[test]
fn a_later_start_leaves_the_sdk_sweep_out_unless_the_index_is_due() {
    assert_eq!(plan(false, false), Some(Sweep::Whole));
    assert_eq!(plan(false, true), Some(Sweep::Whole));
    assert_eq!(plan(true, true), Some(Sweep::Index));
    assert_eq!(plan(true, false), None);
}

/// Real production `Marks::put`, `Marks::has`, and `Marks::remove`
/// all execute disk I/O on a Tokio blocking thread (different `ThreadId` from a
/// `current_thread` async runtime), never inline on the async worker thread.
#[tokio::test(flavor = "current_thread")]
async fn marks_async_offload_reads_writes_and_cleans_leftovers() {
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-marks-async-{}-{}",
        std::process::id(),
        crate::time::Instant::now().elapsed().as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);

    let async_thread = std::thread::current().id();
    let mut marks = Marks::new(Some(dir.clone()));

    marks.put(DONE).await;
    let put_thread = marks.take_last_io_thread().expect("Marks::put ran I/O");
    assert_ne!(
        put_thread, async_thread,
        "production Marks::put must run off the async worker thread"
    );

    assert!(marks.has(DONE).await);
    let has_thread = marks.take_last_io_thread().expect("Marks::has ran I/O");
    assert_ne!(
        has_thread, async_thread,
        "production Marks::has must run off the async worker thread"
    );

    marks.remove(DONE).await;
    let remove_thread = marks.take_last_io_thread().expect("Marks::remove ran I/O");
    assert_ne!(
        remove_thread, async_thread,
        "production Marks::remove must run off the async worker thread"
    );

    assert!(!marks.has(INDEXING).await);
    marks.fetching().await;
    assert!(marks.has(INDEXING).await);
    marks.put(REINDEXED).await;
    assert!(marks.has(REINDEXED).await);

    marks.catch_up_on_leftovers().await;
    assert!(
        !marks.has(REINDEXED).await,
        "leftover INDEXING mark must clear REINDEXED via spawn_blocking"
    );
    marks.remove(INDEXING).await;
    assert!(!marks.has(INDEXING).await);

    let _ = std::fs::remove_dir_all(&dir);
}

/// `SearchHistory::stop()` waits for an in-flight background `DONE` mark write so
/// shutdown or logout never races it.
#[tokio::test(flavor = "multi_thread")]
async fn stop_awaits_in_flight_done_mark_before_returning() {
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-stop-done-{}-{}",
        std::process::id(),
        crate::time::Instant::now().elapsed().as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);

    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:9")
        .build()
        .await
        .unwrap();
    let (events, _rx) = crate::matrix::matrix_event_channel();
    let mut history = SearchHistory::new(client, events, true, Some(dir.clone()));
    history.rules.running = true;
    history.rules.done = false;
    history.run = 1;

    history.on_report(Report::Ended {
        run: 1,
        finished: true,
        clean: true,
    });
    assert!(
        history.pending_done.is_some(),
        "clean finish must retain background DONE mark handle"
    );
    history.stop().await;
    assert!(
        history.pending_done.is_none(),
        "stop() must drain pending_done handle"
    );
    assert!(
        dir.join(DONE).exists(),
        "DONE mark must be on disk before stop().await returns"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
