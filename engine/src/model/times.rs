//! When something was, as the chat says it: the time of day and the day beside a message, and when
//! somebody read it.
//!
//! The worker writes these words with what it makes. The app writes them again when the user's time
//! zone becomes another one or a new day begins (`app/time_zone.rs`). Both do it here.

use jiff::ZonedDateTime;
use jiff::civil::Date;

use super::{Message, Reader};
use crate::dates::day_line;
use crate::time::Zone;

/// The time of day ("14:05") and the day at `millis` since 1970, in the user's time zone; `None`
/// where there is no such date.
pub fn time_and_day(millis: u64) -> Option<(String, Date)> {
    let when = Zone::Local.at_millis(millis)?;
    Some((when.strftime("%H:%M").to_string(), when.date()))
}

/// "14:05" today, otherwise with the day.
pub fn time_with_day(when: &ZonedDateTime, now: &ZonedDateTime) -> String {
    let time = when.strftime("%H:%M");
    if when.date() == now.date() {
        return time.to_string();
    }
    format!("{} {time}", day_line(when.date(), now.date()))
}

impl Message {
    /// Writes its time and day, seen at `now` in the user's time zone, and those of who read it. One
    /// that does not know when it was sent (the demo's) keeps what it has.
    pub(crate) fn tell_times(&mut self, now: &ZonedDateTime) {
        if let Some((time, date)) = self.sent_at.and_then(time_and_day) {
            self.time = time;
            self.day = day_line(date, now.date());
            self.date = Some(date);
        }
        self.tell_read_times(now);
    }

    /// Writes when it was read, seen at `now`: the day is among the words where it is not today.
    pub(crate) fn tell_read_times(&mut self, now: &ZonedDateTime) {
        for reader in &mut self.read_by.readers {
            reader.tell_time(now);
        }
    }
}

impl Reader {
    /// The same for when they read it.
    pub(crate) fn tell_time(&mut self, now: &ZonedDateTime) {
        if let Some(when) = self.at.and_then(|at| Zone::Local.at_millis(at)) {
            self.time = time_with_day(&when, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use jiff::SignedDuration;

    use super::*;

    #[test]
    fn times_name_the_day_unless_it_is_today() {
        let now = Zone::Local
            .earliest(jiff::civil::date(2026, 11, 12).at(15, 0, 0, 0))
            .unwrap();
        let before = |hours| Zone::Local.at(now - SignedDuration::from_hours(hours));
        let now = Zone::Local.at(now);
        let said = |hours| time_with_day(&before(hours), &now);
        assert_eq!(said(1), "14:00");
        assert_eq!(said(20), "Yesterday 19:00");
    }
}
