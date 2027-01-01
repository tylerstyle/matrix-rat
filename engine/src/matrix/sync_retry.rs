//! Keeping the sync going when it fails, without a hot loop and without a blinking bar.
//!
//! matrix-sdk-ui's own offline mode starts the sync again as soon as the server
//! answers `/versions`: at once, however often the sync fails. On an iPhone
//! the browser could not take in a big batch of the room list; the sync failed, started
//! again and got the same batch, about once a second until the app was closed, and the bar
//! said offline and synced as often. So the session loop runs the sync without that mode
//! and asks [`Retry`] what to do when the sync ends with an error:
//!
//! - when to start it again: at once after the first failure, then after pauses that
//!   grow (1 s, 2 s, 4 s ... up to 30 s) while it keeps failing ([`pause`]);
//! - what the bar says: offline only once the failing has lasted [`GRACE`], and synced
//!   again only once the sync has held [`SETTLE`] after an answer, not each time it starts;
//! - when the pauses start small again: once the sync has held [`STEADY`];
//! - whether to repair what failed ([`REPAIR_AFTER`]) and, in the browser, to offer a
//!   reload ([`RELOAD_AFTER`]): when the app itself failed with what the server sent, several
//!   times in a row ([`local`]);
//! - whether to start the sync sessions anew because the server fails on them
//!   ([`SERVER_REPAIR_AFTER`]).
//!
//! What it was on the iPhone: one write of the event cache to IndexedDB failed, and matrix-sdk
//! keeps in memory what it could not store (see `sync_state::event_cache_failed`); every later
//! sync failed against the store ("item not found"), and only a reload ended it.
//!
//! An answer is a response the SDK has taken in (`Client::wait_for_sync`). One alone proves
//! little: on the iPhone a small answer came through on every start, just before the batch
//! that failed.
//!
//! That the sync runs says as little: `SyncService` says so as soon as its loops are started,
//! and until one of them fails, which takes a request that hangs a minute and more (in the
//! browser it never does). So the bar says synced from the first answer after a start on
//! ([`Retry::has_answered`]), and that no answer comes once none came for longer than a long
//! poll takes ([`Silence`]).
//!
//! Pure: the caller hands in the clock, so the tests need no runtime.

use std::time::Duration;

use super::reach::Reach;
use crate::logsafe::{self, Heard, Why};
use crate::time::Instant;

/// The pause before the second start in a row; each one after waits twice as long.
const FIRST_PAUSE: Duration = Duration::from_secs(1);
/// The longest pause between two starts.
const LONGEST_PAUSE: Duration = Duration::from_secs(30);
/// How long the failing must last before the bar says offline. A failure the next start
/// gets over says nothing: a phone back from the background often has one.
pub(super) const GRACE: Duration = Duration::from_secs(3);
/// How long the sync must hold after an answer before the bar says synced again.
pub(super) const SETTLE: Duration = Duration::from_secs(3);
/// How long the sync must hold after an answer before the pauses start small again.
pub(super) const STEADY: Duration = Duration::from_secs(10);
/// How long a sync that runs may go without an answer before the bar says so: a long poll
/// comes back within 30 s however quiet the account, so before that nobody can tell a quiet
/// account from a server that does not answer.
pub(super) const PATIENCE: Duration = Duration::from_secs(40);
/// How much longer than that it may take on a line whose answers come late. The watchdog
/// takes the answer for lost after [`super::SYNC_STALL`], and it is said well before that.
const LATE_MOST: Duration = Duration::from_secs(30);
const _: () = assert!(
    PATIENCE.as_secs() + LATE_MOST.as_secs() + 5 * GRACE.as_secs() < super::SYNC_STALL.as_secs()
);
/// Failures in a row that were the app's own ([`local`]) after which the session loop
/// repairs what it can, as a reload of the page would: the event cache starts anew when it
/// was the event cache that failed, else both sync sessions do (the server then sends a
/// fresh start, not the same batch again).
pub(super) const REPAIR_AFTER: u32 = 2;
/// Failures in a row that were the app's own after which the browser offers a reload.
pub(super) const RELOAD_AFTER: u32 = 3;
/// Failures in a row that were the server's own error (HTTP 500) after which the session
/// loop starts both sync sessions anew. A server can fail on one position of a session
/// for good: Continuwuity did so for every request from a position whose changes it could
/// not gather ("pdu should have a shortstatehash", the same position failing
/// for over a minute until the test gave up). The SDK asks from that position again and
/// again, so the sync never came back, and what changed meanwhile (a member who joined)
/// never came; a fresh start asks from no position, and the server answers it. Gateways
/// that cannot reach the server (502, 503, 504) say nothing of the position and bring no
/// repair.
pub(super) const SERVER_REPAIR_AFTER: u32 = 2;

/// What the session loop does after a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Failed {
    /// Wait this long before starting the sync again (zero: at once).
    pub pause: Duration,
    /// Repair what failed before that ([`REPAIR_AFTER`], [`SERVER_REPAIR_AFTER`]).
    pub repair: bool,
    /// The sync was through until now: what waits for it should know (the search
    /// history's catching up).
    pub went_down: bool,
    /// The bar says offline from now on.
    pub went_offline: bool,
    /// Failures in a row, this one included.
    pub in_a_row: u32,
    /// Worth offering a reload (in the browser).
    pub reload: bool,
}

/// What a timer of [`Retry::next_due`] brought.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Due {
    /// Start the sync again: its pause is over.
    pub start: bool,
    /// The bar says offline from now on.
    pub went_offline: bool,
    /// The sync holds again: the bar says what the sync says, and a reload is no longer
    /// offered.
    pub came_back: bool,
}

/// Whether the bar says that no answer comes, of a sync that runs and has not failed. The
/// sync itself is left alone: a big answer on a slow line is on its way as long as nothing
/// else says otherwise.
#[derive(Debug)]
pub(super) struct Silence {
    /// How long without an answer before it is said ([`PATIENCE`]).
    patience: Duration,
    /// How much longer than that: on a line whose answers come late, by how much the last
    /// late one did and a little more ([`LATE_MOST`] at most), so that the bar does not say
    /// it and take it back each time.
    late: Duration,
    /// Since when the next answer is waited for.
    since: Option<Instant>,
    /// When it is said if none comes.
    due: Option<Instant>,
    /// The bar says it.
    said: bool,
}

impl Default for Silence {
    fn default() -> Self {
        Self::new(PATIENCE)
    }
}

impl Silence {
    fn new(patience: Duration) -> Self {
        Self {
            patience,
            late: Duration::ZERO,
            since: None,
            due: None,
            said: false,
        }
    }

    /// The sync runs: its requests go out at `now`.
    pub(super) fn waits(&mut self, now: Instant) {
        self.said = false;
        self.wait_from(now);
    }

    /// The sync does not run: the bar says something else.
    pub(super) fn over(&mut self) {
        self.said = false;
        self.since = None;
        self.due = None;
    }

    /// An answer came at `now`, of a sync that runs: whether the bar said that none comes,
    /// and no longer does.
    pub(super) fn answered(&mut self, now: Instant) -> bool {
        if let Some(since) = self.since {
            let took = now.saturating_duration_since(since);
            if self.said {
                let beyond = took.saturating_sub(self.patience);
                self.late = (beyond + GRACE).min(LATE_MOST);
            } else if took <= self.patience {
                self.late = self.late.saturating_sub(self.patience / 4);
            }
        }
        self.wait_from(now);
        std::mem::take(&mut self.said)
    }

    /// When [`Self::noticed`] has something to do (`None`: nothing waits).
    pub(super) fn next_due(&self) -> Option<Instant> {
        self.due
    }

    /// The timer of [`Self::next_due`] at `now`: whether the bar says from now on that no
    /// answer comes. Not when the timer comes late: the computer slept, and an answer may be
    /// just coming in.
    pub(super) fn noticed(&mut self, now: Instant) -> bool {
        let Some(due) = self.due.filter(|due| *due <= now) else {
            return false;
        };
        if slept(due, now) {
            self.since = Some(now);
            self.due = Some(now + GRACE);
            return false;
        }
        self.due = None;
        self.said = true;
        true
    }

    fn wait_from(&mut self, now: Instant) {
        self.since = Some(now);
        self.due = Some(now + self.patience + self.late);
    }
}

/// Whether a timer that was set for `due` and is looked at only at `now` comes so late that the
/// computer must have slept meanwhile. On Linux the clock stands still in a sleep, and the timer comes
/// in time after it. On Windows and in some browsers it goes on. (A page in the background whose
/// timers the browser holds back looks the same.)
pub(super) fn slept(due: Instant, now: Instant) -> bool {
    now > due + GRACE
}

/// See the module's documentation.
#[derive(Debug, Default)]
pub(super) struct Retry {
    /// Failures since the sync last held for [`STEADY`].
    streak: u32,
    /// The last of those in a row that were the app's own ([`local`]).
    local: u32,
    /// The last of those in a row that were the server's own error ([`server_failed`]).
    server: u32,
    /// The sync is failing, since this first failure; until it has held [`SETTLE`].
    down_since: Option<Instant>,
    /// The bar says offline.
    offline: bool,
    /// The start that waits for its pause.
    start_at: Option<Instant>,
    /// The first answer since the sync was last started.
    answered_at: Option<Instant>,
    /// A reload was offered ([`RELOAD_AFTER`]); it stays offered until the sync holds,
    /// whatever fails meanwhile (a phone that also loses its network still needs it).
    offered: bool,
    /// When the browser said that it has no network; until the app asks for the sync
    /// ([`Self::network_back`]), or an answer shows that there is one.
    gone: Option<Instant>,
    /// Whether the bar says that no answer comes. Nobody waits for one once the sync has
    /// failed or the network is gone; the next answer or start begins it anew.
    pub silence: Silence,
    /// Whether anybody was there, for the rest of the worker.
    reach: Reach,
}

impl Retry {
    /// `patience`: [`PATIENCE`], or less in a test.
    pub(super) fn new(patience: Duration) -> Self {
        Self {
            silence: Silence::new(patience),
            ..Self::default()
        }
    }

    /// Where it is noted whether the sync reaches the server.
    pub(super) fn reach(&self) -> Reach {
        self.reach.clone()
    }

    /// What the error of a sync that failed says of the server (`sync_state::sync_heard`), for
    /// those who ask [`Self::reach`]. Where it says nothing, what was known still holds.
    /// Whether it says that the server is there.
    pub(super) fn heard(&self, heard: Heard) -> bool {
        match heard {
            Heard::Nobody => self.reach.set_lost(true),
            // (What came right before the network went says nothing of it now.)
            Heard::Answered if self.gone.is_none() => {
                self.reach.set_lost(false);
                return true;
            }
            Heard::Answered | Heard::Unknown => {}
        }
        false
    }

    /// The sync failed at `now` for `why`.
    pub(super) fn failed(&mut self, why: Why, now: Instant) -> Failed {
        self.silence.over();
        // Only `due` brings the sync back (and tells the loop); a failure that comes with
        // that timer still finds it down.
        self.steady(now);
        let answered = self.answered_at.take().is_some();
        let went_down = self.down_since.is_none();
        let since = *self.down_since.get_or_insert(now);
        self.streak += 1;
        self.local = if local(why, answered) {
            self.local + 1
        } else {
            0
        };
        self.server = if server_failed(why) {
            self.server + 1
        } else {
            0
        };
        let went_offline = !self.offline && now >= since + GRACE;
        self.offline |= went_offline;
        self.offered |= self.local >= RELOAD_AFTER;
        let pause = pause(self.streak);
        self.start_at = (!pause.is_zero()).then(|| now + pause);
        Failed {
            pause,
            repair: self.local == REPAIR_AFTER || self.server == SERVER_REPAIR_AFTER,
            went_down,
            went_offline,
            in_a_row: self.streak,
            reload: self.reload(),
        }
    }

    /// The sync stalled at `now`: it runs, and has had no answer for long (the session
    /// loop's watchdog, which starts it again at once). A failure like one that got no
    /// answer: answers before it say nothing of the app, so it is never the app's own
    /// ([`local`]) and brings neither a repair nor the offer of a reload.
    pub(super) fn stalled(&mut self, now: Instant) -> Failed {
        // What holding brought before the stall still counts (the pauses start small).
        self.steady(now);
        self.answered_at = None;
        self.failed(logsafe::TIMED_OUT, now)
    }

    /// The SDK took in an answer of the server at `now`.
    pub(super) fn answered(&mut self, now: Instant) {
        match self.gone {
            // It can have been on its way already when the network went.
            Some(gone) if now < gone + GRACE => return,
            // There is a network after all.
            Some(_) => self.gone = None,
            None => {}
        }
        self.reach.set_lost(false);
        self.answered_at.get_or_insert(now);
    }

    /// Whether an answer came since the sync was last started.
    pub(super) fn has_answered(&self) -> bool {
        self.answered_at.is_some()
    }

    /// The browser says at `now` that it has no network: whether the bar says offline from
    /// now on. At once, as there is nothing to wait for; it is through again as after any
    /// failure, once an answer has come and it has held.
    pub(super) fn network_gone(&mut self, now: Instant) -> bool {
        self.gone = Some(now);
        self.reach.set_lost(true);
        self.silence.over();
        self.answered_at = None;
        self.down_since.get_or_insert(now);
        !std::mem::replace(&mut self.offline, true)
    }

    /// The app asks for the sync ([`Self::nudged`]): whether the network was gone before.
    /// What was on its way then may hang, so the sync is started again.
    pub(super) fn network_back(&mut self) -> bool {
        let was_gone = self.gone.take().is_some();
        if was_gone {
            // Whether the server can be reached again only the next try tells.
            self.reach.set_lost(false);
        }
        was_gone
    }

    /// The loop started the sync (again) at `now`, by itself or for [`Self::nudged`].
    pub(super) fn started(&mut self) {
        self.answered_at = None;
        self.start_at = None;
    }

    /// The app asked for the sync now (back from the background, back online): whether a
    /// start was waiting for its pause, and should come at once. What failed before still
    /// counts, so a server that still fails gets the long pauses at once.
    pub(super) fn nudged(&mut self) -> bool {
        self.start_at.take().is_some()
    }

    /// Schedules a start after `pause` if none is already scheduled sooner. Used when
    /// `SyncService` unexpectedly lands in `Idle` or `Terminated` without an `Error`
    /// (for example after a timed-out nudge stop completes late).
    pub(super) fn schedule_start(&mut self, now: Instant, pause: Duration) {
        let at = now + pause;
        self.start_at = Some(self.start_at.map_or(at, |existing| existing.min(at)));
    }

    /// Clears a pending restart once `SyncService` reports `Running`: a sync that runs
    /// needs no start. Also in a streak of failures: a stall's restart stops the sync
    /// (`Idle`, which schedules a start) and starts it at once; that start, left waiting,
    /// came a second later over a sync that had answered meanwhile, forgot the answer, and
    /// put the bar offline for a long poll.
    pub(super) fn observed_running(&mut self) {
        self.start_at = None;
    }

    /// When [`Self::due`] has something to do (`None`: nothing waits).
    pub(super) fn next_due(&self) -> Option<Instant> {
        let mut next = self.start_at;
        let mut at = |when: Instant| next = Some(next.map_or(when, |next| next.min(when)));
        match (self.down_since, self.answered_at) {
            (Some(_), Some(answered)) => at(answered + SETTLE),
            (Some(since), None) if !self.offline => at(since + GRACE),
            (None, Some(answered)) if self.streak > 0 => at(answered + STEADY),
            _ => {}
        }
        next
    }

    /// What is due at `now`.
    pub(super) fn due(&mut self, now: Instant) -> Due {
        let start = self.start_at.is_some_and(|at| at <= now);
        if start {
            self.start_at = None;
        }
        let was_down = self.down_since.is_some();
        self.settle(now);
        let went_offline = match self.down_since {
            Some(since) if !self.offline && self.answered_at.is_none() && now >= since + GRACE => {
                self.offline = true;
                true
            }
            _ => false,
        };
        Due {
            start,
            went_offline,
            came_back: was_down && self.down_since.is_none(),
        }
    }

    /// The sync is failing: while it is, the bar says what [`Retry`] says, not what the
    /// sync's state says (it says running on each start).
    pub(super) fn down(&self) -> bool {
        self.down_since.is_some()
    }

    /// Whether the bar says offline.
    #[cfg(test)]
    fn offline(&self) -> bool {
        self.offline
    }

    /// Worth offering a reload: the app failed with what the server sent, several times in
    /// a row, and the sync has not held since.
    pub(super) fn reload(&self) -> bool {
        self.offered
    }

    /// What holding brings at `now`: after [`SETTLE`], the sync is through again; after
    /// [`STEADY`], the pauses start small again.
    fn settle(&mut self, now: Instant) {
        if self.down_since.is_some()
            && self
                .answered_at
                .is_some_and(|answered| now >= answered + SETTLE)
        {
            self.down_since = None;
            self.offline = false;
            self.local = 0;
            self.server = 0;
            self.offered = false;
        }
        self.steady(now);
    }

    /// After [`STEADY`] of holding, the pauses start small again.
    fn steady(&mut self, now: Instant) {
        if self.down_since.is_none()
            && self
                .answered_at
                .is_some_and(|answered| now >= answered + STEADY)
        {
            self.streak = 0;
        }
    }
}

/// The pause before the start after the `streak`th failure in a row.
fn pause(streak: u32) -> Duration {
    match streak.checked_sub(2) {
        None => Duration::ZERO,
        Some(doublings) => FIRST_PAUSE
            .saturating_mul(1 << doublings.min(16))
            .min(LONGEST_PAUSE),
    }
}

/// Whether a failure was the app's own, with what the server sent: not a refusal of the
/// server (loading the page anew changes nothing about that), and not a request that got
/// no answer, unless an answer came since the sync was started (then the server is there).
fn local(why: Why, answered: bool) -> bool {
    match why {
        Why::Http { .. } => false,
        Why::Network(_) => answered,
        why if why == logsafe::TIMED_OUT => answered,
        Why::Io(_) | Why::Word(_) => true,
    }
}

/// Whether the server itself failed on the sync (HTTP 500), as it can on one position of a
/// session for good ([`SERVER_REPAIR_AFTER`]).
fn server_failed(why: Why) -> bool {
    matches!(why, Why::Http { status: 500, .. })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STORE: Why = Why::Word("store");
    const NO_ANSWER: Why = Why::Network("request failed");
    const SERVER: Why = Why::Http {
        status: 502,
        code: None,
    };

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Fails at `now` and goes on as the session loop does until the sync is started
    /// again: at once after no pause, else when the timers say so. What the timers brought
    /// on the way, and when the start came.
    fn fail_and_restart(
        retry: &mut Retry,
        why: Why,
        now: Instant,
    ) -> (Failed, Vec<(Instant, Due)>, Instant) {
        let failed = retry.failed(why, now);
        let mut dues = Vec::new();
        let mut at = now;
        if !failed.pause.is_zero() {
            loop {
                at = retry.next_due().expect("a start waits");
                let due = retry.due(at);
                dues.push((at, due));
                if due.start {
                    break;
                }
            }
        }
        retry.started();
        (failed, dues, at)
    }

    #[test]
    fn the_pauses_grow_from_none_to_half_a_minute() {
        let pauses: Vec<_> = (1..=9).map(|n| pause(n).as_secs()).collect();
        assert_eq!(pauses, [0, 1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(pause(u32::MAX), LONGEST_PAUSE);
    }

    /// Answers `answers` long polls, each `gap` after the one before, and counts how often
    /// the bar says meanwhile that none comes.
    fn said_with(silence: &mut Silence, mut now: Instant, gap: Duration, answers: u32) -> u32 {
        let mut said = 0;
        for _ in 0..answers {
            let next = now + gap;
            while let Some(due) = silence.next_due().filter(|due| *due < next) {
                said += u32::from(silence.noticed(due));
            }
            silence.answered(next);
            now = next;
        }
        said
    }

    /// The long polls of a quiet account come back empty every half minute: never a word.
    #[test]
    fn a_quiet_account_is_not_taken_for_a_silent_server() {
        let t0 = Instant::now();
        let mut silence = Silence::new(PATIENCE);
        silence.waits(t0);
        assert_eq!(said_with(&mut silence, t0, ms(31_000), 500), 0);
    }

    /// No answer for longer than a long poll takes: said once, and taken back with the next
    /// answer. A sync that ends meanwhile says something else.
    #[test]
    fn a_silent_server_is_said_once_until_it_answers() {
        let t0 = Instant::now();
        let mut silence = Silence::new(PATIENCE);
        assert_eq!(silence.next_due(), None, "nothing runs yet");
        silence.waits(t0);
        assert_eq!(silence.next_due(), Some(t0 + PATIENCE));
        assert!(!silence.noticed(t0 + PATIENCE - ms(1)));
        assert!(silence.noticed(t0 + PATIENCE));
        assert_eq!(silence.next_due(), None, "said once");
        assert!(silence.answered(t0 + ms(60_000)));
        assert!(!silence.answered(t0 + ms(61_000)));

        assert!(silence.noticed(silence.next_due().unwrap()));
        silence.over();
        assert_eq!(silence.next_due(), None);
        assert!(!silence.answered(t0 + ms(200_000)));
    }

    /// What a late answer took is not added to the patience once more: after one it is said
    /// as much later as that one came after it was said, and always well before the watchdog
    /// takes the answer for lost.
    #[test]
    fn after_a_late_answer_it_is_said_a_little_later_but_before_the_watchdog() {
        let t0 = Instant::now();
        let after = |took: u64| {
            let mut silence = Silence::default();
            silence.waits(t0);
            assert!(silence.noticed(t0 + PATIENCE));
            let answered = t0 + ms(took);
            assert!(silence.answered(answered));
            silence.next_due().unwrap() - answered
        };
        assert_eq!(after(45_000), ms(48_000));
        assert_eq!(after(60_000), ms(63_000));
        for took in [70_000, 85_000, 3_600_000] {
            assert_eq!(after(took), ms(70_000), "{took}");
        }
        assert!(ms(70_000) + 5 * GRACE < crate::matrix::SYNC_STALL);
    }

    /// Nobody waits for an answer while the network is gone or once the sync has stalled:
    /// how long that lasts says nothing of how late the answers come. Whichever comes first,
    /// an answer or a start, it is waited for again, as long as ever.
    #[test]
    fn a_network_that_is_gone_is_no_late_answer() {
        nobody_waits_after(|retry, now| {
            assert!(retry.network_gone(now));
        });
    }

    #[test]
    fn a_stall_is_no_late_answer() {
        nobody_waits_after(|retry, now| {
            retry.stalled(now);
        });
    }

    fn nobody_waits_after(ended: fn(&mut Retry, Instant)) {
        let t0 = Instant::now();
        for starts in [false, true] {
            let mut retry = Retry::default();
            retry.silence.waits(t0);
            assert!(retry.silence.noticed(t0 + PATIENCE));
            ended(&mut retry, t0 + ms(50_000));
            assert_eq!(retry.silence.next_due(), None);
            let later = t0 + ms(600_000);
            if starts {
                retry.silence.waits(later);
            } else {
                assert!(!retry.silence.answered(later), "it is not said any more");
            }
            assert_eq!(retry.silence.next_due(), Some(later + PATIENCE));
        }
    }

    /// On a line whose every answer comes late it is said once, not again and again; once
    /// the answers come in time, it is said as soon as before.
    #[test]
    fn a_slow_line_does_not_make_the_bar_blink() {
        let t0 = Instant::now();
        for gap in [45_000, 60_000, 69_000] {
            let mut silence = Silence::new(PATIENCE);
            silence.waits(t0);
            assert_eq!(said_with(&mut silence, t0, ms(gap), 100), 1, "{gap}");
            let later = t0 + ms(gap * 100);
            assert_eq!(said_with(&mut silence, later, ms(30_000), 10), 0);
            let last = later + ms(300_000);
            assert_eq!(silence.next_due(), Some(last + PATIENCE));
        }
    }

    /// The timer comes hours late: the computer slept, and the answer may be just coming.
    #[test]
    fn a_computer_that_slept_waits_a_moment_more() {
        let t0 = Instant::now();
        let mut silence = Silence::new(PATIENCE);
        silence.waits(t0);
        let woke = t0 + ms(7_200_000);
        assert!(!silence.noticed(woke));
        assert_eq!(silence.next_due(), Some(woke + GRACE));
        assert!(!silence.answered(woke + ms(500)));
        assert_eq!(silence.next_due(), Some(woke + ms(500) + PATIENCE));

        silence.waits(t0);
        assert!(!silence.noticed(woke));
        assert!(silence.noticed(woke + GRACE), "nothing came after all");
    }

    /// Without a network the bar says so at once, and nothing but an answer that holds
    /// brings it back. The next time the app asks for the sync, it is started again, once.
    #[test]
    fn without_a_network_it_is_offline_at_once() {
        let t0 = Instant::now();
        let mut retry = Retry::default();
        retry.answered(t0);
        assert!(retry.has_answered());
        assert!(retry.network_gone(t0 + ms(5_000)));
        assert!(retry.down() && retry.offline() && !retry.has_answered());
        assert!(!retry.network_gone(t0 + ms(6_000)), "said once");
        assert_eq!(retry.next_due(), None);

        assert!(retry.network_back());
        assert!(!retry.network_back());
        retry.started();
        let answered = t0 + ms(9_000);
        retry.answered(answered);
        assert!(!retry.due(answered + SETTLE - ms(1)).came_back);
        assert!(retry.due(answered + SETTLE).came_back);
        assert!(!retry.down() && !retry.offline());
    }

    /// Others ask whether anybody is there where their own error does not say it: nobody is only
    /// where a try of the sync found nobody, or the browser says so, and until something is heard.
    #[test]
    fn nobody_is_there_only_while_a_try_found_nobody() {
        let t0 = Instant::now();
        let mut retry = Retry::default();
        let reach = retry.reach();
        let fails = |retry: &mut Retry, why: Why, now| {
            let there = retry.heard(why.heard());
            retry.failed(why, now);
            there
        };
        assert!(!reach.is_lost(), "nothing was tried yet");
        fails(&mut retry, NO_ANSWER, t0);
        assert!(reach.is_lost());
        retry.started();
        assert!(reach.is_lost(), "a start alone reaches nobody");
        retry.answered(t0 + ms(100));
        assert!(!reach.is_lost());

        // A server that answers is there, whatever it says. One that hangs may be there or not, and
        // what fails on this device has nothing to do with it.
        for (why, lost) in [
            (SERVER, false),
            (logsafe::PLAIN_HTTP, false),
            (logsafe::BROKEN_ANSWER, false),
            (logsafe::UNREADABLE_ANSWER, false),
            (Why::Network("timed out"), true),
            (logsafe::TIMED_OUT, true),
            (STORE, true),
        ] {
            fails(&mut retry, NO_ANSWER, t0 + ms(200));
            let there = fails(&mut retry, why, t0 + ms(300));
            assert_eq!(reach.is_lost(), lost, "{why}");
            assert_eq!(there, !lost, "{why}");
            // Nor does any of them say that nobody is there.
            retry.answered(t0 + ms(400));
            fails(&mut retry, why, t0 + ms(500));
            assert!(!reach.is_lost(), "{why}");
        }
        fails(&mut retry, NO_ANSWER, t0 + ms(600));
        retry.stalled(t0 + ms(700));
        assert!(reach.is_lost(), "a stall is no answer");

        // What comes right after the network went was on its way before.
        retry.network_gone(t0 + ms(20_000));
        assert!(reach.is_lost());
        retry.answered(t0 + ms(20_100));
        assert!(!fails(&mut retry, SERVER, t0 + ms(20_200)));
        assert!(reach.is_lost());
        retry.stalled(t0 + ms(21_000));
        assert!(reach.is_lost(), "there is still no network");
        assert!(retry.network_back());
        assert!(!reach.is_lost(), "the next try tells");
        fails(&mut retry, NO_ANSWER, t0 + ms(22_000));
        assert!(!retry.network_back());
        assert!(reach.is_lost(), "the network was never gone, the server is");
    }

    /// The browser can be wrong (a server on this very machine): the answers go on, and the
    /// next time the app asks for the sync, it is left as it is. What came right after the
    /// network went had been on its way before, and shows nothing.
    #[test]
    fn a_network_that_was_never_gone_starts_nothing_again() {
        let t0 = Instant::now();
        let mut retry = Retry::default();
        retry.answered(t0);
        assert!(retry.network_gone(t0 + ms(5_000)));
        retry.answered(t0 + ms(5_100));
        assert!(!retry.has_answered());
        assert_eq!(retry.next_due(), None);

        let answered = t0 + ms(30_000);
        retry.answered(answered);
        assert!(retry.due(answered + SETTLE).came_back);
        assert!(!retry.network_back());

        // One that was gone is started again, whatever was still on its way.
        assert!(retry.network_gone(t0 + ms(50_000)));
        retry.answered(t0 + ms(50_100));
        assert!(retry.network_back());
    }

    /// One failure that the next start gets over: started again at once, the bar never
    /// says offline, and the sync is through once it has held.
    #[test]
    fn a_single_failure_starts_again_at_once_and_says_nothing() {
        let t0 = Instant::now();
        let mut retry = Retry::default();
        let failed = retry.failed(NO_ANSWER, t0);
        assert_eq!(failed.pause, Duration::ZERO);
        assert!(failed.went_down);
        assert!(!failed.went_offline);
        assert!(!failed.repair && !failed.reload);
        retry.started();
        retry.answered(t0 + ms(300));
        // The grace is over before the sync has held, but an answer came: no offline.
        assert_eq!(retry.next_due(), Some(t0 + ms(300) + SETTLE));
        assert_eq!(retry.due(t0 + GRACE), Due::default());
        let due = retry.due(t0 + ms(300) + SETTLE);
        assert!(due.came_back && !due.went_offline && !due.start);
        assert!(!retry.down() && !retry.offline());
    }

    /// The iPhone's loop: each start gets a small answer through, then fails within a
    /// second. The pauses grow, the bar says offline after the grace and stays there, the
    /// sessions start anew once, and a reload is offered from the third failure on.
    #[test]
    fn a_loop_that_fails_after_an_answer_slows_down_and_stays_offline() {
        let t0 = Instant::now();
        let mut retry = Retry::default();
        let mut now = t0;
        let mut pauses = Vec::new();
        let mut offline_at = None;
        let mut repaired = 0;
        let mut reload_from = None;
        for n in 1..=8_u32 {
            // A start: a small answer comes at once, the failure 0.75 s later.
            retry.answered(now + ms(15));
            // Nothing in between brings the bar back: the failure comes before SETTLE.
            assert_eq!(retry.due(now + ms(700)), Due::default());
            now += ms(750);
            let (failed, dues, start) = fail_and_restart(&mut retry, STORE, now);
            assert_eq!(failed.in_a_row, n);
            assert_eq!(failed.went_down, n == 1);
            if failed.went_offline {
                offline_at.get_or_insert(now);
            }
            repaired += u32::from(failed.repair);
            if failed.reload {
                reload_from.get_or_insert(n);
            }
            pauses.push(failed.pause.as_secs());
            // The grace may end in the pause.
            for (at, due) in dues {
                assert!(!due.came_back);
                if due.went_offline {
                    offline_at.get_or_insert(at);
                }
            }
            assert!(retry.down());
            now = start;
        }
        assert_eq!(pauses, [0, 1, 2, 4, 8, 16, 30, 30]);
        // The failing began with the first failure.
        assert_eq!(offline_at, Some(t0 + ms(750) + GRACE));
        assert_eq!(repaired, 1);
        assert_eq!(reload_from, Some(RELOAD_AFTER));
        assert!(retry.offline() && retry.reload());
        // About a minute and a half for eight failures (the SDK's own mode: about 0.8 s).
        assert!(now - t0 > Duration::from_secs(90));
    }

    /// Once the sync holds after such a loop, the bar comes back and the reload offer goes;
    /// the pauses start small again only after STEADY.
    #[test]
    fn holding_brings_the_bar_back_first_and_short_pauses_later() {
        let t0 = Instant::now();
        let mut retry = Retry::default();
        let mut now = t0;
        for _ in 0..4 {
            retry.answered(now + ms(10));
            now += ms(500);
            now = fail_and_restart(&mut retry, STORE, now).2;
        }
        assert!(retry.reload() && retry.offline());
        let answered = now + ms(10);
        retry.answered(answered);
        let due = retry.due(answered + SETTLE);
        assert!(due.came_back);
        assert!(!retry.reload() && !retry.offline() && !retry.down());
        // Held a little longer, not STEADY: the next failure still pauses long (the 5th).
        let mut early = Retry {
            streak: retry.streak,
            answered_at: retry.answered_at,
            ..Retry::default()
        };
        let failed = early.failed(STORE, answered + SETTLE + ms(100));
        assert_eq!(failed.pause, pause(5));
        assert!(failed.went_down && !failed.went_offline);
        // Held STEADY: the next failure is a first one again.
        assert_eq!(retry.next_due(), Some(answered + STEADY));
        assert_eq!(retry.due(answered + STEADY), Due::default());
        let failed = retry.failed(STORE, answered + STEADY + ms(1));
        assert_eq!(failed.pause, Duration::ZERO);
        assert_eq!(failed.in_a_row, 1);
    }

    /// No network: no answer ever comes. Offline once the grace is over; no reload is
    /// offered (it would change nothing), nor are the sessions started anew.
    #[test]
    fn no_answer_at_all_says_offline_and_offers_nothing() {
        let t0 = Instant::now();
        let mut retry = Retry::default();
        let mut now = t0;
        for _ in 0..6 {
            now += ms(50);
            let (failed, _, start) = fail_and_restart(&mut retry, NO_ANSWER, now);
            assert!(!failed.repair && !failed.reload);
            now = start;
        }
        assert!(retry.offline() && !retry.reload());
    }

    /// The server refuses (a 5xx): slowed down the same, but nothing to offer.
    #[test]
    fn refusals_of_the_server_offer_no_reload() {
        let mut retry = Retry::default();
        let t0 = Instant::now();
        for n in 0..5 {
            retry.started();
            retry.answered(t0 + ms(n * 100));
            let failed = retry.failed(SERVER, t0 + ms(n * 100 + 50));
            assert!(!failed.repair && !failed.reload);
        }
    }

    /// The server fails on the sync itself (500), start after start: the sync sessions start
    /// anew once, at the second in a row, and not again while it goes on failing. A gateway
    /// that cannot reach the server (502) brings no repair, nor does a 500 whose run another
    /// failure broke; once the sync holds, a new run counts from one.
    #[test]
    fn a_server_that_fails_on_the_sync_twice_in_a_row_gets_fresh_sessions_once() {
        const INTERNAL: Why = Why::Http {
            status: 500,
            code: None,
        };
        let t0 = Instant::now();
        let mut retry = Retry::default();
        let mut now = t0;
        let mut repairs = Vec::new();
        for _ in 0..5 {
            now += ms(50);
            let (failed, _, start) = fail_and_restart(&mut retry, INTERNAL, now);
            repairs.push(failed.repair);
            assert!(!failed.reload, "{failed:?}");
            now = start;
        }
        assert_eq!(repairs, [false, true, false, false, false]);

        let mut gateway = Retry::default();
        for n in 0..5 {
            assert!(!gateway.failed(SERVER, t0 + ms(n)).repair);
        }

        let mut broken = Retry::default();
        assert!(!broken.failed(INTERNAL, t0).repair);
        assert!(!broken.failed(NO_ANSWER, t0 + ms(1)).repair);
        assert!(!broken.failed(INTERNAL, t0 + ms(2)).repair);
        assert!(broken.failed(INTERNAL, t0 + ms(3)).repair);

        // It holds: the trouble is over, and a new run is repaired again at its second.
        broken.started();
        broken.answered(t0 + ms(10));
        assert!(broken.due(t0 + ms(10) + SETTLE).came_back);
        assert!(!broken.failed(INTERNAL, t0 + ms(20) + SETTLE).repair);
        assert!(broken.failed(INTERNAL, t0 + ms(30) + SETTLE).repair);
    }

    /// Once offered, the reload stays offered through a failure that is not the app's own
    /// (the network goes too), until the sync holds again.
    #[test]
    fn the_reload_offer_stays_until_the_sync_holds() {
        let mut retry = Retry::default();
        let t0 = Instant::now();
        for n in 0..3 {
            retry.started();
            retry.failed(STORE, t0 + ms(n * 10));
        }
        assert!(retry.reload());
        retry.started();
        let failed = retry.failed(NO_ANSWER, t0 + ms(40));
        assert!(failed.reload && retry.reload() && !failed.repair);
        assert_eq!(retry.local, 0);
        // Two more of the app's own: repaired again, still offered.
        retry.started();
        retry.failed(STORE, t0 + ms(50));
        retry.started();
        assert!(retry.failed(STORE, t0 + ms(60)).repair);
        // It holds: the offer goes with the trouble.
        retry.started();
        retry.answered(t0 + ms(100));
        let due = retry.due(t0 + ms(100) + SETTLE);
        assert!(due.came_back);
        assert!(!retry.reload());
    }

    /// A store failure without any answer (the very first batch could not be taken in)
    /// counts as the app's own; a network failure after an answer too; the run of them is
    /// broken by one that is not.
    #[test]
    fn what_counts_as_the_apps_own() {
        assert!(local(STORE, false));
        assert!(local(Why::Io(std::io::ErrorKind::Other), false));
        assert!(!local(NO_ANSWER, false));
        assert!(local(NO_ANSWER, true));
        assert!(!local(logsafe::TIMED_OUT, false));
        assert!(local(logsafe::TIMED_OUT, true));
        assert!(!local(SERVER, true));
        let mut retry = Retry::default();
        let t0 = Instant::now();
        retry.failed(STORE, t0);
        retry.failed(STORE, t0 + ms(1));
        retry.failed(SERVER, t0 + ms(2));
        assert_eq!(retry.local, 0);
        assert!(!retry.failed(STORE, t0 + ms(3)).repair);
    }

    /// Back from the background during a long pause: the start comes at once, and the
    /// failures before still count.
    #[test]
    fn a_nudge_ends_the_pause_but_not_the_count() {
        let t0 = Instant::now();
        let mut retry = Retry::default();
        assert!(!retry.nudged());
        for n in 0..5 {
            retry.failed(NO_ANSWER, t0 + ms(n));
        }
        assert!(retry.next_due().is_some());
        assert!(retry.nudged());
        retry.started();
        assert!(!retry.nudged());
        let failed = retry.failed(NO_ANSWER, t0 + ms(10));
        assert_eq!(failed.in_a_row, 6);
        assert_eq!(failed.pause, pause(6));
    }

    /// A failure that comes once the grace is over says offline at once (the grace's timer
    /// waited for an answer that then failed).
    #[test]
    fn a_failure_after_the_grace_says_offline_at_once() {
        let t0 = Instant::now();
        let mut retry = Retry::default();
        retry.failed(NO_ANSWER, t0);
        retry.started();
        retry.answered(t0 + ms(100));
        assert_eq!(retry.due(t0 + GRACE + ms(1)), Due::default());
        let failed = retry.failed(STORE, t0 + GRACE + ms(50));
        assert!(failed.went_offline && !failed.went_down);
        // Said once only.
        assert!(!retry.failed(STORE, t0 + GRACE + ms(60)).went_offline);
    }

    /// The timer that would bring the sync back and a failure come together, the failure
    /// first: it finds the sync still down, so the bar (offline) and the policy agree.
    #[test]
    fn a_failure_that_comes_with_the_settle_timer_finds_the_sync_down() {
        let t0 = Instant::now();
        let mut retry = Retry::default();
        let mut now = t0;
        for _ in 0..3 {
            retry.answered(now + ms(10));
            now += ms(500);
            now = fail_and_restart(&mut retry, STORE, now).2;
        }
        assert!(retry.offline());
        retry.answered(now + ms(10));
        let failed = retry.failed(STORE, now + ms(10) + SETTLE + ms(1));
        assert!(!failed.went_down && !failed.went_offline);
        assert!(retry.down() && retry.offline());
    }

    /// Nothing waits while the sync runs well: no timer.
    #[test]
    fn nothing_is_due_while_all_is_well() {
        let mut retry = Retry::default();
        assert_eq!(retry.next_due(), None);
        retry.started();
        retry.answered(Instant::now());
        assert_eq!(retry.next_due(), None);
        assert!(!retry.down());
    }

    /// A sync that stalls (a hung server, a black-holed network): each stall is a failure
    /// in a row, as one that got no answer is, and says offline after the grace (the
    /// session loop starts a stalled sync again at once, whatever pause it brings: the
    /// watchdog's wait is longer than any). Never the app's own, even with answers before it (they would count a
    /// timeout as the app's): no repair, no reload offered.
    #[test]
    fn a_stalled_sync_fails_like_one_without_an_answer_and_is_never_the_apps_own() {
        const STALL: Duration = Duration::from_secs(90);
        let t0 = Instant::now();
        let mut retry = Retry::default();
        // It held for a while, then nothing came.
        retry.answered(t0);
        let mut now = t0 + Duration::from_secs(1);
        retry.answered(now);
        now += STALL;
        let mut pauses = Vec::new();
        let mut offline = false;
        for n in 1..=6_u32 {
            let failed = retry.stalled(now);
            assert_eq!(failed.in_a_row, n);
            assert_eq!(failed.went_down, n == 1);
            assert!(!failed.repair && !failed.reload, "{failed:?}");
            offline |= failed.went_offline;
            pauses.push(failed.pause.as_secs());
            if !failed.pause.is_zero() {
                loop {
                    let at = retry.next_due().expect("a start waits");
                    let due = retry.due(at);
                    offline |= due.went_offline;
                    assert!(!due.came_back);
                    if due.start {
                        now = at;
                        break;
                    }
                }
            }
            retry.started();
            // The grace ends while the next start hangs.
            if let Some(at) = retry.next_due() {
                offline |= retry.due(at).went_offline;
            }
            now += STALL;
        }
        assert_eq!(pauses, [0, 1, 2, 4, 8, 16]);
        assert!(offline && retry.offline() && !retry.reload());

        // Answers came since the start, and it stalls once more: still not the app's.
        retry.answered(now);
        let failed = retry.stalled(now + STALL);
        assert!(!failed.repair && !failed.reload, "{failed:?}");

        // After the sync held STEADY, a stall is a first failure again.
        let mut held = Retry::default();
        held.answered(t0);
        let failed = held.stalled(t0 + STEADY + STALL);
        assert_eq!((failed.in_a_row, failed.pause), (1, Duration::ZERO));
        assert!(failed.went_down);
    }

    /// A stall's restart: the stop brings `Idle` (a start scheduled a second later), the
    /// start `Running`, then an answer. The scheduled start never comes, the bar never
    /// says offline, and the sync is through once it has held.
    #[test]
    fn a_stalled_sync_started_again_and_answering_is_not_put_offline_by_its_own_stop() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut retry = Retry::default();
        retry.answered(t0);
        let stall = t0 + Duration::from_secs(90);
        retry.stalled(stall);
        retry.started();
        retry.schedule_start(stall + ms(10), Duration::from_secs(1));
        retry.observed_running();
        retry.answered(stall + ms(200));
        let due = retry.due(stall + ms(1100));
        assert!(!due.start && !due.went_offline, "{due:?}");
        let due = retry.due(stall + GRACE + ms(1));
        assert!(!due.start && !due.went_offline, "{due:?}");
        let due = retry.due(stall + ms(200) + SETTLE);
        assert!(due.came_back, "{due:?}");
    }
}
