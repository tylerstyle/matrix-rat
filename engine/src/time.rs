//! The clock types of the whole crate: one `Instant`, one `SystemTime`, and the time zone
//! dates and times are shown in ([`Zone`]).
//!
//! On the terminal these are `std::time`'s own, so nothing changes. The browser has no
//! such clock (`std::time::Instant::now` panics there), so `web_time`, which reads
//! `performance.now()` and `Date.now()`, stands in. Use these, never `std::time::Instant`
//! or `std::time::SystemTime`; `Duration` is the same everywhere and stays in `std::time`.
//!
//! The tests and the fuzzers are built with an `Instant` of our own around `std`'s
//! (`given`): it is the same clock, unless a run asks for one that it moves on itself.

#[cfg(all(not(target_family = "wasm"), not(any(test, feature = "fuzzing"))))]
pub use std::time::Instant;
#[cfg(not(target_family = "wasm"))]
pub use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(all(not(target_family = "wasm"), any(test, feature = "fuzzing")))]
pub use given::Instant;

#[cfg(target_family = "wasm")]
pub use web_time::{Instant, SystemTime, UNIX_EPOCH};

use jiff::tz::{AmbiguousOffset, TimeZone};
use jiff::{SignedDuration, Timestamp, ZonedDateTime, civil};

/// The time zone dates and times are shown in.
#[derive(Clone, PartialEq, Eq)]
pub enum Zone {
    /// The user's: on the terminal the system's time zone (`TZ`, `/etc/localtime`; looked
    /// up again now and then, so a change shows), in the browser the browser's.
    Local,
    /// This one, whatever the user's (tests).
    #[cfg_attr(not(test), allow(dead_code))]
    Given(TimeZone),
}

impl Zone {
    /// Coordinated Universal Time.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const UTC: Zone = Zone::Given(TimeZone::UTC);

    /// `at` on this zone's clock: its date, its time of day and its offset there.
    pub fn at(&self, at: Timestamp) -> ZonedDateTime {
        match self {
            Self::Local => local::at(at),
            Self::Given(zone) => at.to_zoned_datetime(zone.clone()),
        }
    }

    /// `millis` since 1970 on this zone's clock; `None` from 9999-12-30 22:00 UTC on, where
    /// jiff's range ends (so that every offset still gives a date in the year 9999).
    pub fn at_millis(&self, millis: u64) -> Option<ZonedDateTime> {
        let millis = i64::try_from(millis).ok()?;
        Some(self.at(Timestamp::from_millisecond(millis).ok()?))
    }

    /// Now, on this zone's clock.
    pub fn now(&self) -> ZonedDateTime {
        #[cfg(all(not(target_family = "wasm"), any(test, feature = "fuzzing")))]
        if let Some(now) = given::wall() {
            return self.at(now);
        }
        self.at(Timestamp::now())
    }

    /// What tells this zone from another one: see [`Offsets`]. `now` is on this zone's clock.
    pub fn offsets(&self, now: &ZonedDateTime) -> Offsets {
        let ago = |days: i64| {
            let then = now.timestamp() - SignedDuration::from_hours(24 * days);
            self.at(then).offset().seconds()
        };
        Offsets([now.offset().seconds(), ago(91), ago(182), ago(273)])
    }

    /// The moment this zone's clock shows `wall`: of a time it shows twice (the clocks go
    /// back) the first, and `None` for a time it skips (they go forward), on the terminal
    /// and in the browser alike.
    pub fn earliest(&self, wall: civil::DateTime) -> Option<Timestamp> {
        match self {
            Self::Local => local::earliest(wall),
            Self::Given(zone) => earliest_in(zone, wall),
        }
    }
}

/// How far a zone's clock is ahead of UTC, in seconds: now, and three, six and nine months ago, as
/// two zones can agree in winter and not in summer. By this a change of the user's time zone is
/// noticed: the browser says nothing of it, and its clock does not give the zone's name.
///
/// (No `Debug`: it says roughly where the user is.)
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Offsets([i32; 4]);

/// Hand-written: a zone's name says where the user is.
impl std::fmt::Debug for Zone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Local => "Local",
            Self::Given(_) => "Given",
        })
    }
}

/// [`Zone::earliest`] in a zone jiff knows.
fn earliest_in(zone: &TimeZone, wall: civil::DateTime) -> Option<Timestamp> {
    let moments = zone.to_ambiguous_timestamp(wall);
    match moments.offset() {
        AmbiguousOffset::Gap { .. } => None,
        AmbiguousOffset::Unambiguous { .. } | AmbiguousOffset::Fold { .. } => {
            moments.earlier().ok()
        }
    }
}

/// Whether a browser `Date` shows `wall` on its clock: its year (`year`, `wall`'s moved by
/// whole 400-year cycles where `Date` needs it), month (from 0), day, hour, minute and
/// second, as `getFullYear` and the others give them. Not so for a time the clocks skip.
#[cfg_attr(not(any(test, target_family = "wasm")), allow(dead_code))]
fn shows_wall(shown: (u32, u32, u32, u32, u32, u32), year: i32, wall: civil::DateTime) -> bool {
    let wanted = (
        u32::try_from(year).ok(),
        u32::try_from(i32::from(wall.month()) - 1).ok(),
        u32::try_from(wall.day()).ok(),
        u32::try_from(wall.hour()).ok(),
        u32::try_from(wall.minute()).ok(),
        u32::try_from(wall.second()).ok(),
    );
    wanted
        == (
            Some(shown.0),
            Some(shown.1),
            Some(shown.2),
            Some(shown.3),
            Some(shown.4),
            Some(shown.5),
        )
}

/// The system's time zone, as jiff finds it.
#[cfg(not(target_family = "wasm"))]
mod local {
    use jiff::tz::TimeZone;
    use jiff::{Timestamp, ZonedDateTime, civil};

    /// The system's; Coordinated Universal Time with a clock that was given, so that a run
    /// is the same on every machine.
    fn zone() -> TimeZone {
        #[cfg(test)]
        if let Some(zone) = super::given::zone() {
            return zone;
        }
        #[cfg(any(test, feature = "fuzzing"))]
        if super::given::wall().is_some() {
            return TimeZone::UTC;
        }
        TimeZone::system()
    }

    pub(super) fn at(at: Timestamp) -> ZonedDateTime {
        at.to_zoned_datetime(zone())
    }

    pub(super) fn earliest(wall: civil::DateTime) -> Option<Timestamp> {
        super::earliest_in(&zone(), wall)
    }
}

/// The clock of the tests and the fuzzers: `std`'s, until a run on this thread starts one
/// of its own ([`GivenClock`]), which stands still but for what the run adds to it. The
/// same steps then take the same time on every machine, a busy one too. Never in the app.
#[cfg(all(not(target_family = "wasm"), any(test, feature = "fuzzing")))]
pub(crate) mod given {
    use std::cell::Cell;
    use std::ops::{Add, AddAssign, Sub, SubAssign};
    use std::sync::OnceLock;
    use std::time::Duration;

    use jiff::Timestamp;

    thread_local! {
        /// How far the clock of this thread's run has gone; `None` without one.
        static GONE: Cell<Option<Duration>> = const { Cell::new(None) };
    }

    /// Where a given clock starts, for `Instant`: any moment will do, the same one for the
    /// whole program.
    static START: OnceLock<std::time::Instant> = OnceLock::new();

    /// Where it starts, for dates: 2026-12-16 12:00 UTC, in milliseconds.
    const WALL_START: i64 = 1_797_422_400_000;

    /// The moment on the given clock's calendar, if this thread has one.
    pub(super) fn wall() -> Option<Timestamp> {
        let gone = i64::try_from(GONE.get()?.as_millis()).ok()?;
        Timestamp::from_millisecond(WALL_START.checked_add(gone)?).ok()
    }

    /// A clock for a run on this thread, until it is dropped (after a panic too).
    pub(crate) struct GivenClock(());

    impl GivenClock {
        pub(crate) fn start() -> Self {
            GONE.set(Some(Duration::ZERO));
            Self(())
        }

        /// Time passes.
        pub(crate) fn pass(&self, time: Duration) {
            GONE.set(GONE.get().map(|gone| gone.saturating_add(time)));
        }
    }

    #[cfg(test)]
    thread_local! {
        /// The user's time zone, as a test on this thread has it.
        static ZONE: std::cell::RefCell<Option<jiff::tz::TimeZone>> =
            const { std::cell::RefCell::new(None) };
    }

    #[cfg(test)]
    pub(super) fn zone() -> Option<jiff::tz::TimeZone> {
        ZONE.with_borrow(Clone::clone)
    }

    /// The user's time zone for a test on this thread, until it is dropped. ([`super::Zone::Given`]
    /// is for what is told its zone; this is for what asks for the user's.)
    #[cfg(test)]
    pub(crate) struct GivenZone(());

    #[cfg(test)]
    impl GivenZone {
        pub(crate) fn hours_east(hours: i8) -> Self {
            let zone = Self(());
            zone.goes(hours);
            zone
        }

        /// The user is so many hours east of Greenwich now.
        pub(crate) fn goes(&self, hours: i8) {
            self.becomes(jiff::tz::TimeZone::fixed(jiff::tz::Offset::constant(hours)));
        }

        pub(crate) fn becomes(&self, zone: jiff::tz::TimeZone) {
            ZONE.set(Some(zone));
        }
    }

    #[cfg(test)]
    impl Drop for GivenZone {
        fn drop(&mut self) {
            ZONE.set(None);
        }
    }

    /// Whether this thread is in such a run, which is to be the same on every machine.
    pub(crate) fn running() -> bool {
        GONE.get().is_some()
    }

    impl Drop for GivenClock {
        fn drop(&mut self) {
            GONE.set(None);
        }
    }

    /// `std::time::Instant`, but for `now` and `elapsed`, which go by the given clock of
    /// this thread, if it has one.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct Instant(std::time::Instant);

    impl Instant {
        #[must_use]
        pub fn now() -> Self {
            Self(match GONE.get() {
                Some(gone) => *START.get_or_init(std::time::Instant::now) + gone,
                None => std::time::Instant::now(),
            })
        }

        #[must_use]
        pub fn elapsed(&self) -> Duration {
            Self::now().saturating_duration_since(*self)
        }

        #[must_use]
        pub fn duration_since(&self, earlier: Self) -> Duration {
            self.0.duration_since(earlier.0)
        }

        #[must_use]
        pub fn saturating_duration_since(&self, earlier: Self) -> Duration {
            self.0.saturating_duration_since(earlier.0)
        }

        #[must_use]
        pub fn checked_duration_since(&self, earlier: Self) -> Option<Duration> {
            self.0.checked_duration_since(earlier.0)
        }

        #[must_use]
        pub fn checked_add(&self, time: Duration) -> Option<Self> {
            self.0.checked_add(time).map(Self)
        }

        #[must_use]
        pub fn checked_sub(&self, time: Duration) -> Option<Self> {
            self.0.checked_sub(time).map(Self)
        }
    }

    impl Add<Duration> for Instant {
        type Output = Self;
        fn add(self, time: Duration) -> Self {
            Self(self.0 + time)
        }
    }

    impl AddAssign<Duration> for Instant {
        fn add_assign(&mut self, time: Duration) {
            self.0 += time;
        }
    }

    impl Sub<Duration> for Instant {
        type Output = Self;
        fn sub(self, time: Duration) -> Self {
            Self(self.0 - time)
        }
    }

    impl SubAssign<Duration> for Instant {
        fn sub_assign(&mut self, time: Duration) {
            self.0 -= time;
        }
    }

    impl Sub for Instant {
        type Output = Duration;
        fn sub(self, earlier: Self) -> Duration {
            self.0 - earlier.0
        }
    }

    /// For tokio's timers (`crate::rt`).
    impl From<Instant> for tokio::time::Instant {
        fn from(at: Instant) -> Self {
            at.0.into()
        }
    }

    impl From<std::time::Instant> for Instant {
        fn from(at: std::time::Instant) -> Self {
            Self(at)
        }
    }
}

/// The browser's time zone, from its `Date`, for each moment (as chrono's `wasmbind` did).
/// jiff learns the zone's name from the browser (`Intl`), but needs a time zone database to
/// look the name up, and the browser has none for it: bundling jiff's
/// (`tzdb-bundle-platform`) costs about 230 KB of the module, and its rules could fall behind
/// the browser's.
#[cfg(target_family = "wasm")]
mod local {
    use jiff::tz::{Offset, TimeZone};
    use jiff::{Timestamp, ZonedDateTime, civil};
    use wasm_bindgen::JsValue;

    pub(super) fn at(at: Timestamp) -> ZonedDateTime {
        // Milliseconds as a JS number: exact for every date jiff knows (below 2^53).
        let date = js_sys::Date::new(&JsValue::from_f64(at.as_millisecond() as f64));
        at.to_zoned_datetime(TimeZone::fixed(west(date.get_timezone_offset())))
    }

    pub(super) fn earliest(wall: civil::DateTime) -> Option<Timestamp> {
        // `Date` takes years 0 to 99 for 1900 to 1999 and none below 0: such a year moves
        // by whole 400-year cycles (the same calendar) to 100 or later.
        let mut year = i32::from(wall.year());
        if year < 100 {
            year -= (year - 100).div_euclid(400) * 400;
        }
        let date = js_sys::Date::new_with_year_month_day_hr_min_sec(
            year.unsigned_abs(),
            i32::from(wall.month()) - 1,
            i32::from(wall.day()),
            i32::from(wall.hour()),
            i32::from(wall.minute()),
            i32::from(wall.second()),
        );
        // A time the clocks skip is moved on by `Date` (02:30 to 03:30): its offset would
        // put `wall` an hour early. Only a `Date` that shows `wall` itself is taken.
        let shown = (
            date.get_full_year(),
            date.get_month(),
            date.get_date(),
            date.get_hours(),
            date.get_minutes(),
            date.get_seconds(),
        );
        if date.get_time().is_nan() || !super::shows_wall(shown, year, wall) {
            return None;
        }
        let zone = TimeZone::fixed(west(date.get_timezone_offset()));
        Some(wall.to_zoned_datetime(zone).ok()?.timestamp())
    }

    /// The offset `Date.getTimezoneOffset` gives in minutes west of Greenwich (whole
    /// minutes, as chrono took them).
    fn west(minutes: f64) -> Offset {
        Offset::from_seconds((minutes as i32).saturating_mul(-60)).unwrap_or(Offset::UTC)
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use jiff::tz::Offset;

    use super::*;

    /// One hour east of Greenwich, two in summer: on 2026-03-29 the clocks go from 02:00
    /// to 03:00 (01:00 UTC), on 2026-10-25 from 03:00 back to 02:00 (01:00 UTC).
    fn berlin() -> Zone {
        Zone::Given(TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap())
    }

    fn utc(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> Timestamp {
        date(y, mo, d)
            .at(h, mi, 0, 0)
            .to_zoned_datetime(TimeZone::UTC)
            .unwrap()
            .timestamp()
    }

    /// The clock of a run on given time stands still but for what the run adds, dates and
    /// times go by it, and once it is dropped the machine's clock is back.
    #[test]
    fn a_given_clock_moves_only_when_it_is_told_to() {
        use std::time::Duration;
        let clock = given::GivenClock::start();
        let began = Instant::now();
        assert_eq!(
            Zone::Local.now().datetime(),
            date(2026, 12, 16).at(12, 0, 0, 0)
        );
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(began.elapsed(), Duration::ZERO);
        clock.pass(Duration::from_secs(13 * 60 * 60));
        assert_eq!(began.elapsed(), Duration::from_secs(13 * 60 * 60));
        assert_eq!(
            Zone::Local.now().datetime(),
            date(2026, 12, 17).at(1, 0, 0, 0)
        );
        drop(clock);
        let began = Instant::now();
        std::thread::sleep(Duration::from_millis(5));
        assert!(began.elapsed() >= Duration::from_millis(5));
    }

    #[test]
    fn a_moment_shows_the_offset_of_its_season() {
        let zone = berlin();
        let winter = zone.at(utc(2026, 1, 15, 12, 0));
        assert_eq!(winter.datetime(), date(2026, 1, 15).at(13, 0, 0, 0));
        assert_eq!(winter.offset(), Offset::constant(1));
        let summer = zone.at(utc(2026, 7, 15, 12, 0));
        assert_eq!(summer.datetime(), date(2026, 7, 15).at(14, 0, 0, 0));
        assert_eq!(summer.offset(), Offset::constant(2));
        // A minute either side of the change.
        assert_eq!(
            zone.at(utc(2026, 3, 29, 0, 59)).datetime(),
            date(2026, 3, 29).at(1, 59, 0, 0)
        );
        assert_eq!(
            zone.at(utc(2026, 3, 29, 1, 0)).datetime(),
            date(2026, 3, 29).at(3, 0, 0, 0)
        );
    }

    /// Berlin's clock agrees with that of Lagos in winter, and with that of Johannesburg in summer.
    #[test]
    fn a_zone_is_told_from_one_that_agrees_with_it_now() {
        let fixed = |hours| Zone::Given(TimeZone::fixed(Offset::constant(hours)));
        for (month, other) in [(1, fixed(1)), (4, fixed(2)), (7, fixed(2)), (11, fixed(1))] {
            let now = utc(2026, month, 2, 12, 0);
            let (here, there) = (berlin().at(now), other.at(now));
            assert_eq!(here.offset(), there.offset());
            assert!(berlin().offsets(&here) != other.offsets(&there), "{month}");
            assert!(berlin().offsets(&here) == berlin().offsets(&here));
        }
    }

    #[test]
    fn a_skipped_wall_time_is_none_and_a_repeated_one_is_the_first() {
        let zone = berlin();
        assert_eq!(zone.earliest(date(2026, 3, 29).at(2, 30, 0, 0)), None);
        assert_eq!(
            zone.earliest(date(2026, 3, 29).at(3, 0, 0, 0)),
            Some(utc(2026, 3, 29, 1, 0))
        );
        // 02:30 comes at 00:30 UTC (summer) and at 01:30 UTC (winter again).
        assert_eq!(
            zone.earliest(date(2026, 10, 25).at(2, 30, 0, 0)),
            Some(utc(2026, 10, 25, 0, 30))
        );
        assert_eq!(
            zone.earliest(date(2026, 11, 1).at(0, 0, 0, 0)),
            Some(utc(2026, 10, 31, 23, 0))
        );
    }

    #[test]
    fn milliseconds_past_the_end_of_jiffs_range_have_no_date() {
        let zone = Zone::UTC;
        let at = zone.at_millis(1_700_000_000_123).unwrap();
        assert_eq!(
            at.datetime(),
            date(2023, 11, 14).at(22, 13, 20, 123_000_000)
        );
        // 9999-12-30 22:00:00.999 UTC is the last millisecond jiff knows.
        let last = zone.at_millis(253_402_207_200_999).unwrap();
        assert_eq!(
            last.datetime(),
            date(9999, 12, 30).at(22, 0, 0, 999_000_000)
        );
        assert_eq!(zone.at_millis(253_402_207_201_000), None);
        assert_eq!(zone.at_millis(253_402_300_799_999), None);
        assert_eq!(zone.at_millis(u64::MAX), None);
    }

    #[test]
    fn the_local_zone_is_the_systems() {
        let at = utc(2026, 7, 15, 12, 0);
        let system = at.to_zoned_datetime(TimeZone::system());
        assert_eq!(Zone::Local.at(at), system);
        assert_eq!(Zone::Local.earliest(system.datetime()), Some(at));
    }

    #[test]
    fn a_browser_date_counts_only_when_it_shows_the_wall_time() {
        let wall = date(2026, 3, 29).at(2, 30, 0, 0);
        // What `Date` gives for 02:30 on a night the clocks go from 02:00 to 03:00.
        assert!(!shows_wall((2026, 2, 29, 3, 30, 0), 2026, wall));
        assert!(shows_wall((2026, 2, 29, 2, 30, 0), 2026, wall));
        // Midnight skipped (00:00 to 01:00): the day stays, the hour does not.
        let midnight = date(2026, 3, 8).at(0, 0, 0, 0);
        assert!(!shows_wall((2026, 2, 8, 1, 0, 0), 2026, midnight));
        // A year moved by 400-year cycles is compared as moved.
        let early = date(50, 6, 1).at(12, 0, 0, 0);
        assert!(shows_wall((450, 5, 1, 12, 0, 0), 450, early));
        assert!(!shows_wall((450, 5, 1, 12, 0, 0), 50, early));
    }

    #[test]
    fn debug_names_no_zone() {
        assert_eq!(format!("{:?}", berlin()), "Given");
        assert_eq!(format!("{:?}", Zone::Local), "Local");
    }

    /// The lines of a clippy configuration that say something.
    fn rules(text: &str) -> Vec<&str> {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect()
    }

    /// The rules of `text` with each of `bans` taken out of its list of banned methods;
    /// the error says which ban is missing from that list.
    fn without_bans<'a>(text: &'a str, bans: &[&str]) -> Result<Vec<&'a str>, String> {
        let mut rules = rules(text);
        let methods = rules
            .iter()
            .position(|line| *line == "disallowed-methods = [")
            .ok_or("no list of banned methods")?;
        let mut end = methods
            + rules
                .iter()
                .skip(methods)
                .position(|line| *line == "]")
                .ok_or("no end of the list")?;
        for method in bans {
            let ban = format!("{{ path = \"{method}\",");
            let at = rules
                .iter()
                .position(|line| line.starts_with(&ban))
                .ok_or(format!("no ban of {method}"))?;
            if !(methods < at && at < end) {
                return Err(format!("{method} is banned outside the methods"));
            }
            rules.remove(at);
            // The list is a line shorter: a ban written after its end must not slip in.
            end -= 1;
        }
        Ok(rules)
    }

    /// The browser's clippy configuration bans std's clocks (`now`, and `elapsed`, which
    /// reads the clock too), which this module replaces there; on the terminal they are
    /// the same types, so the bans live in a file of their own. That file must stay the
    /// workspace's rules plus the bans: a rule added to clippy.toml alone would go
    /// unchecked for the browser.
    #[test]
    fn the_browser_clippy_rules_are_the_workspace_rules_and_its_own_bans() {
        let workspace = rules(include_str!("../../clippy.toml"));
        let browser = without_bans(
            include_str!("../../scripts/wasm32/clippy.toml"),
            &[
                "std::time::Instant::now",
                "std::time::SystemTime::now",
                "std::time::Instant::elapsed",
                "std::time::SystemTime::elapsed",
                "web_sys::EventTarget::add_event_listener_with_callback",
                "web_sys::EventTarget::add_event_listener_with_callback_and_add_event_listener_options",
            ],
        );
        assert_eq!(browser, Ok(workspace.clone()));
        assert!(!workspace.iter().any(|line| line.contains("std::time::")));
    }

    /// The end of the list was taken once: with two bans removed before it, a third
    /// written just after the list was taken as in it.
    #[test]
    fn a_ban_after_the_list_of_banned_methods_does_not_count() {
        let text = "disallowed-methods = [\n\
                    { path = \"a\", reason = \"\" },\n\
                    { path = \"b\", reason = \"\" },\n\
                    ]\n\
                    { path = \"c\", reason = \"\" },\n";
        assert_eq!(
            without_bans(text, &["a", "b"]),
            Ok(vec![
                "disallowed-methods = [",
                "]",
                "{ path = \"c\", reason = \"\" },"
            ])
        );
        assert_eq!(
            without_bans(text, &["a", "b", "c"]),
            Err("c is banned outside the methods".to_owned())
        );
    }
}
