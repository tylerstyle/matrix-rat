//! What the fixed choices and typed times mean, what is refused with which reason, and what becomes
//! of a time on the days when the clocks change.

use super::*;
use crate::saved::tests::{at, friday, jumpy_zone};

fn now() -> civil::DateTime {
    friday().datetime()
}

/// What the wall clock shows at `when`, where it shows `now` and never jumps.
fn on_wall(when: When, now: civil::DateTime) -> civil::DateTime {
    match when {
        When::After(seconds) => now + SignedDuration::from_secs(seconds),
        When::Wall(local) => local,
    }
}

/// The moment the jumpy zone's wall clock shows that time (the first, if twice).
fn jumpy(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> i64 {
    moment(&jumpy_zone(), at(y, mo, d, h, mi)).unwrap()
}

/// What the jumpy zone's wall clock shows at that moment.
fn jumpy_wall(secs: i64) -> civil::DateTime {
    jumpy_zone()
        .at(Timestamp::from_second(secs).unwrap())
        .datetime()
}

#[test]
fn minutes_and_hours_are_a_wait_and_days_keep_the_time_of_day() {
    assert_eq!(Preset::Minutes20.when(now()), Some(When::After(1200)));
    assert_eq!(Preset::Hour1.when(now()), Some(When::After(3600)));
    assert_eq!(Preset::Hours3.when(now()), Some(When::After(10_800)));
    assert_eq!(
        Preset::Tomorrow.when(now()),
        Some(When::Wall(at(2026, 11, 21, 9, 0)))
    );
    assert_eq!(
        Preset::Week1.when(now()),
        Some(When::Wall(at(2026, 11, 27, 14, 30)))
    );
    assert_eq!(parse_when("45m", now()), Ok(When::After(2700)));
    assert_eq!(parse_when("in 2 hours", now()), Ok(When::After(7200)));
    assert_eq!(
        parse_when("3d", now()),
        Ok(When::Wall(at(2026, 11, 23, 14, 30)))
    );
    assert_eq!(
        parse_when("1w", now()),
        Ok(When::Wall(at(2026, 11, 27, 14, 30)))
    );
    assert_eq!(
        parse_when("18:30", now()),
        Ok(When::Wall(at(2026, 11, 20, 18, 30)))
    );
}

#[test]
fn a_wait_is_that_long_across_a_change_of_the_clocks() {
    // 01:30 on the night the clocks go forward: in an hour the wall shows 03:30.
    let start = jumpy(2026, 3, 29, 1, 30);
    let hour = resolve(When::After(3600), start, &jumpy_zone()).unwrap();
    assert_eq!(hour, start + 3600);
    assert_eq!(jumpy_wall(hour), at(2026, 3, 29, 3, 30));
    // 02:30 for the first time on the night they go back: in an hour it is
    // 02:30 again, and twenty minutes are twenty minutes.
    let start = jumpy(2026, 10, 25, 2, 30);
    let hour = resolve(When::After(3600), start, &jumpy_zone()).unwrap();
    assert_eq!(hour, start + 3600);
    assert_eq!(jumpy_wall(hour), at(2026, 10, 25, 2, 30));
    assert_eq!(
        resolve(When::After(1200), start, &jumpy_zone()),
        Ok(start + 1200)
    );
}

#[test]
fn a_wall_time_the_clocks_skip_is_refused_and_one_that_comes_twice_is_the_first() {
    let evening = jumpy(2026, 3, 28, 20, 0);
    let skipped = When::Wall(at(2026, 3, 29, 2, 30));
    assert_eq!(
        resolve(skipped, evening, &jumpy_zone()),
        Err(WhenError::Skipped)
    );
    assert!(!WhenError::Skipped.message().is_empty());
    // Either side of the gap is there, an hour of the wall clock apart and one
    // second of time.
    let before = resolve(When::Wall(at(2026, 3, 29, 1, 59)), evening, &jumpy_zone()).unwrap();
    let after = resolve(When::Wall(at(2026, 3, 29, 3, 0)), evening, &jumpy_zone()).unwrap();
    assert_eq!(after - before, 60);
    // "Tomorrow at 9:00" over the change is 9:00 on the wall, an hour sooner.
    let morning = resolve(When::Wall(at(2026, 3, 29, 9, 0)), evening, &jumpy_zone()).unwrap();
    assert_eq!(morning - evening, 12 * 3600);

    let evening = jumpy(2026, 10, 24, 20, 0);
    let twice = resolve(When::Wall(at(2026, 10, 25, 2, 30)), evening, &jumpy_zone()).unwrap();
    // The first 02:30, in summer time: six and a half hours on.
    assert_eq!(twice - evening, 6 * 3600 + 1800);
}

#[test]
fn a_wall_time_that_has_passed_as_a_moment_is_refused() {
    // 02:50 for the second time. 02:40 "today" lies ahead on no clock; 02:55 is
    // ahead on the wall, but its first coming (the one that is meant) has passed.
    let second = jumpy(2026, 10, 25, 2, 50) + 3600;
    assert_eq!(
        resolve(When::Wall(at(2026, 10, 25, 2, 55)), second, &jumpy_zone()),
        Err(WhenError::Past)
    );
    assert_eq!(
        resolve(When::After(0), second, &jumpy_zone()),
        Err(WhenError::Past)
    );
    assert_eq!(
        resolve(When::After(-5), second, &jumpy_zone()),
        Err(WhenError::Past)
    );
    assert_eq!(
        resolve(When::After(i64::MAX), second, &jumpy_zone()),
        Err(WhenError::TooFar)
    );
    assert_eq!(
        resolve(When::After(6 * 366 * 86_400), second, &jumpy_zone()),
        Err(WhenError::TooFar)
    );
    assert_eq!(
        resolve(When::Wall(at(2040, 1, 1, 9, 0)), second, &jumpy_zone()),
        Err(WhenError::TooFar)
    );
}

#[test]
fn the_fixed_choices_mean_what_they_say() {
    assert_eq!(
        Preset::Minutes20
            .when(now())
            .map(|when| on_wall(when, now())),
        Some(at(2026, 11, 20, 14, 50))
    );
    assert_eq!(
        Preset::Hour1.when(now()).map(|when| on_wall(when, now())),
        Some(at(2026, 11, 20, 15, 30))
    );
    assert_eq!(
        Preset::Hours3.when(now()).map(|when| on_wall(when, now())),
        Some(at(2026, 11, 20, 17, 30))
    );
    assert_eq!(
        Preset::Tomorrow
            .when(now())
            .map(|when| on_wall(when, now())),
        Some(at(2026, 11, 21, 9, 0))
    );
    assert_eq!(
        Preset::Week1.when(now()).map(|when| on_wall(when, now())),
        Some(at(2026, 11, 27, 14, 30))
    );
    // Late in the evening "tomorrow" is still the next day, and "in 3 hours" too.
    let late = at(2026, 12, 31, 23, 0);
    assert_eq!(
        Preset::Tomorrow.when(late).map(|when| on_wall(when, late)),
        Some(at(2027, 1, 1, 9, 0))
    );
    assert_eq!(
        Preset::Hours3.when(late).map(|when| on_wall(when, late)),
        Some(at(2027, 1, 1, 2, 0))
    );
}

#[test]
fn a_span_is_counted_from_now() {
    for (text, wanted) in [
        ("45m", at(2026, 11, 20, 15, 15)),
        ("45 min", at(2026, 11, 20, 15, 15)),
        ("in 45 minutes", at(2026, 11, 20, 15, 15)),
        ("2h", at(2026, 11, 20, 16, 30)),
        ("  2 Hours ", at(2026, 11, 20, 16, 30)),
        ("3d", at(2026, 11, 23, 14, 30)),
        ("1 day", at(2026, 11, 21, 14, 30)),
        ("1w", at(2026, 11, 27, 14, 30)),
        ("in 2 weeks", at(2026, 12, 4, 14, 30)),
    ] {
        assert_eq!(
            parse_when(text, now()).map(|when| on_wall(when, now())),
            Ok(wanted),
            "{text}"
        );
    }
}

#[test]
fn a_time_of_day_is_today_or_if_it_has_passed_tomorrow() {
    assert_eq!(
        parse_when("18:30", now()).map(|when| on_wall(when, now())),
        Ok(at(2026, 11, 20, 18, 30))
    );
    assert_eq!(
        parse_when("at 18:30", now()).map(|when| on_wall(when, now())),
        Ok(at(2026, 11, 20, 18, 30))
    );
    assert_eq!(
        parse_when("8:05", now()).map(|when| on_wall(when, now())),
        Ok(at(2026, 11, 21, 8, 5))
    );
    // Exactly now has passed.
    assert_eq!(
        parse_when("14:30", now()).map(|when| on_wall(when, now())),
        Ok(at(2026, 11, 21, 14, 30))
    );
    assert_eq!(
        parse_when("14:31", now()).map(|when| on_wall(when, now())),
        Ok(at(2026, 11, 20, 14, 31))
    );
    assert_eq!(
        parse_when("0:00", now()).map(|when| on_wall(when, now())),
        Ok(at(2026, 11, 21, 0, 0))
    );
}

#[test]
fn tomorrow_and_a_date_take_a_time_of_day_or_mean_the_morning() {
    assert_eq!(
        parse_when("tomorrow", now()).map(|when| on_wall(when, now())),
        Ok(at(2026, 11, 21, 9, 0))
    );
    assert_eq!(
        parse_when("Tomorrow 8:00", now()).map(|when| on_wall(when, now())),
        Ok(at(2026, 11, 21, 8, 0))
    );
    assert_eq!(
        parse_when("tomorrow at 17:45", now()).map(|when| on_wall(when, now())),
        Ok(at(2026, 11, 21, 17, 45))
    );
    assert_eq!(
        parse_when("2026-12-24", now()).map(|when| on_wall(when, now())),
        Ok(at(2026, 12, 24, 9, 0))
    );
    assert_eq!(
        parse_when("2026-12-24 10:00", now()).map(|when| on_wall(when, now())),
        Ok(at(2026, 12, 24, 10, 0))
    );
    assert_eq!(
        parse_when("2027-1-5 7:30", now()).map(|when| on_wall(when, now())),
        Ok(at(2027, 1, 5, 7, 30))
    );
    // Today, later.
    assert_eq!(
        parse_when("2026-11-20 23:00", now()).map(|when| on_wall(when, now())),
        Ok(at(2026, 11, 20, 23, 0))
    );
}

#[test]
fn what_is_not_a_time_is_refused_with_its_reason() {
    for (text, why) in [
        ("", WhenError::Empty),
        ("   ", WhenError::Empty),
        ("in", WhenError::Unknown),
        ("soon", WhenError::Unknown),
        ("5", WhenError::Unknown),
        ("5 parsecs", WhenError::Unknown),
        ("-5m", WhenError::Unknown),
        ("1.5h", WhenError::Unknown),
        ("18:3", WhenError::Unknown),
        ("18:300", WhenError::Unknown),
        ("18:30:00", WhenError::Unknown),
        ("tomorrow morning", WhenError::Unknown),
        ("2026-12-24 noon", WhenError::Unknown),
        ("24.12.2026", WhenError::Unknown),
        ("26-12-24", WhenError::Unknown),
        ("25:00", WhenError::NoSuchTime),
        ("12:60", WhenError::NoSuchTime),
        ("2026-06-31", WhenError::NoSuchTime),
        ("2027-02-29", WhenError::NoSuchTime),
        ("2026-13-01", WhenError::NoSuchTime),
        ("0m", WhenError::Past),
        ("2026-11-20", WhenError::Past),
        ("2026-11-20 14:30", WhenError::Past),
        ("2020-01-01 10:00", WhenError::Past),
        ("9999w", WhenError::TooFar),
        ("99999999999999999999999d", WhenError::TooFar),
        ("2040-01-01", WhenError::TooFar),
    ] {
        assert_eq!(
            parse_when(text, now()).map(|when| on_wall(when, now())),
            Err(why),
            "{text:?}"
        );
        assert!(!why.message().is_empty());
    }
}

#[test]
fn a_time_is_shown_by_its_day_seen_from_now() {
    assert_eq!(when_label(at(2026, 11, 20, 9, 5), now()), "today 09:05");
    assert_eq!(when_label(at(2026, 11, 21, 9, 0), now()), "tomorrow 09:00");
    assert_eq!(
        when_label(at(2026, 11, 19, 23, 59), now()),
        "yesterday 23:59"
    );
    assert_eq!(
        when_label(at(2026, 11, 27, 14, 30), now()),
        "2026-11-27 14:30"
    );
    assert_eq!(when_label(at(2025, 1, 2, 3, 4), now()), "2025-01-02 03:04");
}

#[test]
fn the_clock_turns_wall_time_into_moments_and_back() {
    let clock = Clock::Fixed(friday());
    assert_eq!(clock.now_local(), at(2026, 11, 20, 14, 30));
    let secs = clock.now_secs();
    assert_eq!(
        clock.resolve(When::Wall(at(2026, 11, 20, 14, 30))),
        Err(WhenError::Past)
    );
    assert_eq!(
        clock.resolve(When::Wall(at(2026, 11, 20, 15, 30))),
        Ok(secs + 3600)
    );
    assert_eq!(clock.resolve(When::After(60)), Ok(secs + 60));
    assert_eq!(clock.local_of(secs + 60), Some(at(2026, 11, 20, 14, 31)));
}
