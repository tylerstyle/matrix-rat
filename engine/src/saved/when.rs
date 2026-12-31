//! The times a reminder can be set to: a few fixed choices ([`Preset`]), or one that is typed
//! ([`parse_when`]). Either is a wait of some length, or a time on the wall clock ([`When`]). Which
//! moment that is depends on the time zone, whose clocks may jump in between ([`resolve`]).
//!
//! [`Clock`] says what time it is now. Tests can give it a moment at which it stands still.

use jiff::{SignedDuration, Timestamp, ZonedDateTime, civil};

use crate::time::Zone;

/// The farthest a reminder may lie ahead.
const MAX_AHEAD_DAYS: i64 = 5 * 366;
/// The hour "tomorrow" and a date without a time mean.
const MORNING: (i8, i8) = (9, 0);

/// Where "now" comes from, and how a time on the wall clock becomes a moment.
#[derive(Debug, Clone, Default)]
pub enum Clock {
    /// The system's clock and time zone.
    #[default]
    System,
    /// A moment that stands still, for tests.
    #[cfg(test)]
    Fixed(ZonedDateTime),
}

impl Clock {
    fn now(&self) -> ZonedDateTime {
        match self {
            Self::System => Zone::Local.now(),
            #[cfg(test)]
            Self::Fixed(now) => now.clone(),
        }
    }

    /// The time zone of the wall clock.
    fn zone(&self) -> Zone {
        match self {
            Self::System => Zone::Local,
            #[cfg(test)]
            Self::Fixed(now) => Zone::Given(now.time_zone().clone()),
        }
    }

    /// Seconds since 1970.
    pub fn now_secs(&self) -> i64 {
        self.now().timestamp().as_second()
    }

    /// The date and time the wall clock shows.
    pub fn now_local(&self) -> civil::DateTime {
        self.now().datetime()
    }

    /// The moment `when` means, seen from now (see [`resolve`]).
    pub fn resolve(&self, when: When) -> Result<i64, WhenError> {
        resolve(when, self.now_secs(), &self.zone())
    }

    /// What the wall clock shows at that moment.
    pub fn local_of(&self, secs: i64) -> Option<civil::DateTime> {
        let at = Timestamp::from_second(secs).ok()?;
        Some(self.zone().at(at).datetime())
    }
}

/// The moment the wall clock of `zone` shows `local`. `None` for a time that does not
/// exist (the hour skipped when the clocks go forward); of a time that comes twice,
/// the first.
fn moment(zone: &Zone, local: civil::DateTime) -> Option<i64> {
    zone.earliest(local).map(Timestamp::as_second)
}

/// A time for a reminder, as chosen or typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// This many seconds from now: "in 20 minutes" is twenty minutes of waiting,
    /// whatever the clocks do meanwhile.
    After(i64),
    /// When the wall clock shows this: "tomorrow at 9:00", "in a week" (the same
    /// time of day), a date.
    Wall(civil::DateTime),
}

/// The moment `when` means, in seconds since 1970, seen from `now_secs` in `zone`.
/// Refused: a wall time the zone skips, and what does not lie after now.
pub fn resolve(when: When, now_secs: i64, zone: &Zone) -> Result<i64, WhenError> {
    let secs = match when {
        When::After(span) => now_secs.checked_add(span).ok_or(WhenError::TooFar)?,
        When::Wall(local) => moment(zone, local).ok_or(WhenError::Skipped)?,
    };
    // Also for a wall time: where the clocks went back, "later today" on the wall
    // can be a moment that has passed.
    if secs <= now_secs {
        return Err(WhenError::Past);
    }
    // A day of slack for what the clocks do in five years.
    if secs.saturating_sub(now_secs) > (MAX_AHEAD_DAYS + 1) * 24 * 3600 {
        return Err(WhenError::TooFar);
    }
    Ok(secs)
}

/// The fixed choices of the reminder form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Minutes20,
    Hour1,
    Hours3,
    Tomorrow,
    Week1,
}

impl Preset {
    pub const ALL: [Preset; 5] = [
        Preset::Minutes20,
        Preset::Hour1,
        Preset::Hours3,
        Preset::Tomorrow,
        Preset::Week1,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Preset::Minutes20 => "in 20 minutes",
            Preset::Hour1 => "in 1 hour",
            Preset::Hours3 => "in 3 hours",
            Preset::Tomorrow => "tomorrow at 9:00",
            Preset::Week1 => "in a week",
        }
    }

    /// The time it means, where the wall clock shows `now`.
    pub fn when(self, now: civil::DateTime) -> Option<When> {
        Some(match self {
            Preset::Minutes20 => When::After(20 * 60),
            Preset::Hour1 => When::After(3600),
            Preset::Hours3 => When::After(3 * 3600),
            Preset::Tomorrow => When::Wall(morning(now.date().tomorrow().ok()?)?),
            Preset::Week1 => When::Wall(now.checked_add(days(7)).ok()?),
        })
    }
}

fn morning(day: civil::Date) -> Option<civil::DateTime> {
    let time = civil::Time::new(MORNING.0, MORNING.1, 0, 0).ok()?;
    Some(day.to_datetime(time))
}

/// `count` days of 24 hours: on the wall clock (a `civil::DateTime`), that many days on
/// the calendar at the same time of day.
fn days(count: i64) -> SignedDuration {
    SignedDuration::from_hours(count * 24)
}

/// Why a typed time was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenError {
    Empty,
    /// Not one of the forms that are understood.
    Unknown,
    /// A date or a time of day that does not exist (the 31st of June, 25:00).
    NoSuchTime,
    /// A time the wall clock skips on that day (the clocks go forward).
    Skipped,
    /// Not after now.
    Past,
    TooFar,
}

/// The forms a time can be typed in, for the form's hint and its errors.
pub const WHEN_FORMS: &str = "45m, 2h, 3d, 1w, 18:30, tomorrow 8:00, 2027-01-31 10:00";

impl WhenError {
    pub fn message(self) -> String {
        match self {
            Self::Empty => format!("Type a time: {WHEN_FORMS}"),
            Self::Unknown => format!("Not understood. Try: {WHEN_FORMS}"),
            Self::NoSuchTime => "There is no such date or time".to_owned(),
            Self::Skipped => "That time does not exist on that day (the clocks change)".to_owned(),
            Self::Past => "That time has passed".to_owned(),
            Self::TooFar => "That is more than five years from now".to_owned(),
        }
    }
}

/// The time that `text` means, where the wall clock shows `now`. Understood are:
/// a span (`45m`, `2h`, `3d`, `1w`, also with `in` before and the unit written out),
/// a time of day (`18:30`: today, or tomorrow if that has passed), `tomorrow` with or
/// without a time of day, and a date `2027-01-31` with or without a time of day
/// (without: at 9:00). Minutes and hours are a wait of that length; days and weeks
/// keep the time of day. The result lies after `now` and at most five years ahead
/// (for a wall time [`resolve`] has the last word on both).
pub fn parse_when(text: &str, now: civil::DateTime) -> Result<When, WhenError> {
    let text = text.trim().to_lowercase();
    let text = text.strip_prefix("in ").unwrap_or(&text).trim();
    let text = text.strip_prefix("at ").unwrap_or(text).trim();
    if text.is_empty() {
        return Err(WhenError::Empty);
    }
    let at = if let Some(span) = parse_span(text) {
        match span? {
            Span::Seconds(seconds) => return Ok(When::After(seconds)),
            Span::Days(count) => now
                .checked_add(days(count))
                .map_err(|_| WhenError::TooFar)?,
        }
    } else if let Some(rest) = text.strip_prefix("tomorrow") {
        let day = now.date().tomorrow().map_err(|_| WhenError::TooFar)?;
        on_day(day, rest)?
    } else if let Some(time) = parse_time(text) {
        let today = now.date().to_datetime(time?);
        if today > now {
            today
        } else {
            today.checked_add(days(1)).map_err(|_| WhenError::TooFar)?
        }
    } else {
        let (date, rest) = match text.split_once(char::is_whitespace) {
            Some((date, rest)) => (date, rest),
            None => (text, ""),
        };
        on_day(parse_date(date).ok_or(WhenError::Unknown)??, rest)?
    };
    if at <= now {
        return Err(WhenError::Past);
    }
    if at.duration_since(now) > days(MAX_AHEAD_DAYS) {
        return Err(WhenError::TooFar);
    }
    Ok(When::Wall(at))
}

/// A typed span: a wait, or days on the calendar.
enum Span {
    Seconds(i64),
    Days(i64),
}

/// `day` at the time of day `rest` names, or in the morning if it names none.
fn on_day(day: civil::Date, rest: &str) -> Result<civil::DateTime, WhenError> {
    let rest = rest.trim();
    let rest = rest.strip_prefix("at ").unwrap_or(rest).trim();
    if rest.is_empty() {
        return morning(day).ok_or(WhenError::NoSuchTime);
    }
    Ok(day.to_datetime(parse_time(rest).ok_or(WhenError::Unknown)??))
}

/// `None` if `text` is not a number and a unit.
fn parse_span(text: &str) -> Option<Result<Span, WhenError>> {
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let unit = text[digits..].trim();
    // Minutes each, and whether the unit counts days on the calendar.
    let (minutes_each, days): (i64, bool) = match unit {
        "m" | "min" | "mins" | "minute" | "minutes" => (1, false),
        "h" | "hr" | "hrs" | "hour" | "hours" => (60, false),
        "d" | "day" | "days" => (24 * 60, true),
        "w" | "week" | "weeks" => (7 * 24 * 60, true),
        _ => return None,
    };
    // A number too long to be read is a span too long to be wanted.
    let Ok(count) = text[..digits].parse::<i64>() else {
        return Some(Err(WhenError::TooFar));
    };
    if count == 0 {
        return Some(Err(WhenError::Past));
    }
    Some(match count.checked_mul(minutes_each) {
        Some(minutes) if minutes <= MAX_AHEAD_DAYS * 24 * 60 => Ok(if days {
            Span::Days(minutes / (24 * 60))
        } else {
            Span::Seconds(minutes * 60)
        }),
        _ => Err(WhenError::TooFar),
    })
}

/// `None` if `text` is not `H:MM` or `HH:MM`.
fn parse_time(text: &str) -> Option<Result<civil::Time, WhenError>> {
    let (hour, minute) = text.split_once(':')?;
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !digits(hour) || hour.len() > 2 || !digits(minute) || minute.len() != 2 {
        return None;
    }
    let (hour, minute) = (hour.parse().ok()?, minute.parse().ok()?);
    Some(civil::Time::new(hour, minute, 0, 0).map_err(|_| WhenError::NoSuchTime))
}

/// `None` if `text` is not `YYYY-MM-DD`.
fn parse_date(text: &str) -> Option<Result<civil::Date, WhenError>> {
    let mut parts = text.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || year.len() != 4 || month.len() > 2 || day.len() > 2 {
        return None;
    }
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !(digits(year) && digits(month) && digits(day)) {
        return None;
    }
    // At most four digits, and two: they fit.
    let (year, month, day) = (year.parse().ok()?, month.parse().ok()?, day.parse().ok()?);
    Some(civil::Date::new(year, month, day).map_err(|_| WhenError::NoSuchTime))
}

/// A time as the list shows it, seen from `now`: "today 14:05", "tomorrow 09:00",
/// "yesterday 08:30", else the date.
pub fn when_label(at: civil::DateTime, now: civil::DateTime) -> String {
    let time = at.strftime("%H:%M");
    match (at.date() - now.date()).get_days() {
        0 => format!("today {time}"),
        1 => format!("tomorrow {time}"),
        -1 => format!("yesterday {time}"),
        _ => format!("{} {time}", at.strftime("%Y-%m-%d")),
    }
}

#[cfg(test)]
mod tests;
