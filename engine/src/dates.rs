//! The date beside the time on the header row of a message from an earlier day (the
//! setting "Date style", `date_style` in the configuration file), and the label of the
//! day lines between days.
//!
//! Both depend on today's date, so the interface makes them while it lays the rows out,
//! from the day of each message (`Message::date`, worked out with its time) and its own
//! [`Clock`]: at midnight they change with no new message, and no row laid out the day
//! before is kept (see `ui::timeline::memo`). The worker's own day label
//! (`Message::day`) only tells the days apart.
//!
//! No style is guessed from the system's locale: plenty of systems run `C` or `en_US`
//! wherever their user lives, and the browser would guess apart from the terminal. Month
//! names are English, as everything else.

use jiff::ToSpan;
use jiff::civil::Date;
use serde::Deserialize;

/// How the date beside the time is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize)]
pub enum DateStyle {
    /// No date: the time only, as on today's messages.
    #[serde(rename = "off")]
    Off,
    /// `16 Dec`; `16 Dec 2025` from twelve months back, so that a date without its year
    /// can only mean the latest one. Four digits after a month's name: `16 Dec 25` reads
    /// like the 25th.
    #[default]
    #[serde(rename = "day-month")]
    DayMonth,
    /// `16.12.25`, always with the year: `16.12.` alone would look like a time.
    #[serde(rename = "dd.mm.yy")]
    Dotted,
    /// `2025-12-16`.
    #[serde(rename = "iso")]
    Iso,
    /// `12/16/25`, the month first.
    #[serde(rename = "us")]
    Us,
}

/// The months as the date shows them.
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

impl DateStyle {
    pub const ALL: [DateStyle; 5] = [Self::Off, Self::DayMonth, Self::Dotted, Self::Iso, Self::Us];

    /// The value in the configuration file.
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::DayMonth => "day-month",
            Self::Dotted => "dd.mm.yy",
            Self::Iso => "iso",
            Self::Us => "us",
        }
    }

    /// What the settings menu shows: the style by example.
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::DayMonth => "16 Dec",
            Self::Dotted => "16.12.25",
            Self::Iso => "2025-12-16",
            Self::Us => "12/16/25",
        }
    }

    /// The next (or previous, going back) of the styles, round.
    pub fn step(self, delta: isize) -> Self {
        let at = Self::ALL
            .iter()
            .position(|style| *style == self)
            .unwrap_or(0) as isize;
        Self::ALL[(at + delta).rem_euclid(Self::ALL.len() as isize) as usize]
    }

    /// The date beside the time of a message sent on `day`, seen on `today`: `None` for
    /// one of today (and in the style `Off`).
    pub fn date(self, day: Date, today: Date) -> Option<String> {
        if day == today {
            return None;
        }
        let (d, m) = (day.day(), day.month());
        // Two digits of the year: 2025 is 25, 2005 is 05.
        let yy = i32::from(day.year()).rem_euclid(100);
        Some(match self {
            Self::Off => return None,
            Self::DayMonth => {
                let month = MONTHS[usize::from(m.unsigned_abs().clamp(1, 12)) - 1];
                if within_a_year(day, today) {
                    format!("{d} {month}")
                } else {
                    format!("{d} {month} {}", day.year())
                }
            }
            Self::Dotted => format!("{d:02}.{m:02}.{yy:02}"),
            Self::Iso => format!("{:04}-{m:02}-{d:02}", day.year()),
            Self::Us => format!("{m:02}/{d:02}/{yy:02}"),
        })
    }
}

/// Whether `day` is one of the twelve months before `today` (`today` itself not): a date
/// without its year, `16 Dec`, means the latest 16 December, which is `day` only then.
/// One on or before the same day a year ago, or one still to come (a clock ahead), gets
/// its year.
fn within_a_year(day: Date, today: Date) -> bool {
    day < today && today.saturating_sub(1.year()) < day
}

/// The label of the day line over the messages of `day`, seen on `today`: "Today",
/// "Yesterday", or the date ("Tue 3 Nov 2026").
pub fn day_line(day: Date, today: Date) -> String {
    match (today - day).get_days() {
        0 => "Today".to_owned(),
        1 => "Yesterday".to_owned(),
        _ => day.strftime("%a %-d %b %Y").to_string(),
    }
}

/// What the dates of a layout are made with: the style, and today on the clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(test, derive(Default))]
pub struct Dates {
    pub style: DateStyle,
    pub today: Date,
}

impl Dates {
    /// The date beside the time of a message sent on `day` (see [`DateStyle::date`]).
    pub fn beside_time(self, day: Date) -> Option<String> {
        self.style.date(day, self.today)
    }

    /// The label of the day line over the messages of `day` (see [`day_line`]).
    pub fn day_line(self, day: Date) -> String {
        day_line(day, self.today)
    }
}

/// Where the interface takes today's date from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Clock {
    /// The system's clock, in the user's time zone (the browser's in the browser).
    #[default]
    System,
    /// A day that stays, for tests: they move it on by hand.
    #[cfg(test)]
    Fixed(Date),
}

impl Clock {
    /// Today, as this clock has it.
    pub fn today(self) -> Date {
        match self {
            Self::System => crate::time::Zone::Local.now().date(),
            #[cfg(test)]
            Self::Fixed(today) => today,
        }
    }

    /// The day of `now`, a moment the app read from the system's clock for something
    /// it dates itself (with its time of day from the same moment). A fixed clock
    /// says its own day, so that such things agree with it in tests.
    pub fn day_of(self, now: &jiff::ZonedDateTime) -> Date {
        match self {
            Self::System => now.date(),
            #[cfg(test)]
            Self::Fixed(today) => today,
        }
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    const TODAY: Date = Date::constant(2026, 12, 16);

    fn all(day: Date) -> Vec<Option<String>> {
        DateStyle::ALL
            .iter()
            .map(|style| style.date(day, TODAY))
            .collect()
    }

    #[test]
    fn todays_messages_show_no_date_in_any_style() {
        assert_eq!(all(TODAY), vec![None; 5]);
    }

    #[test]
    fn each_style_writes_yesterday_as_the_user_chose() {
        let yesterday = date(2026, 12, 15);
        assert_eq!(
            all(yesterday),
            [
                None,
                Some("15 Dec"),
                Some("15.12.26"),
                Some("2026-12-15"),
                Some("12/15/26")
            ]
            .map(|date| date.map(str::to_owned))
        );
    }

    #[test]
    fn day_and_month_are_padded_in_the_number_styles_only() {
        let early = date(2026, 3, 1);
        assert_eq!(
            all(early),
            [
                None,
                Some("1 Mar"),
                Some("01.03.26"),
                Some("2026-03-01"),
                Some("03/01/26")
            ]
            .map(|date| date.map(str::to_owned))
        );
        // The year's last two digits, padded: 2005 is 05.
        assert_eq!(
            DateStyle::Dotted.date(date(2005, 7, 9), TODAY).as_deref(),
            Some("09.07.05")
        );
        assert_eq!(
            DateStyle::Us.date(date(2000, 1, 2), TODAY).as_deref(),
            Some("01/02/00")
        );
    }

    #[test]
    fn a_month_name_gets_its_year_from_twelve_months_back() {
        let style = DateStyle::DayMonth;
        // The day after the same day a year ago: the latest 17 December.
        assert_eq!(
            style.date(date(2025, 12, 17), TODAY).as_deref(),
            Some("17 Dec")
        );
        // The same day a year ago: "16 Dec" alone would be today.
        assert_eq!(
            style.date(date(2025, 12, 16), TODAY).as_deref(),
            Some("16 Dec 2025")
        );
        assert_eq!(
            style.date(date(2019, 1, 5), TODAY).as_deref(),
            Some("5 Jan 2019")
        );
        // A day still to come (the sender's clock is ahead) is no latest one.
        assert_eq!(
            style.date(date(2026, 12, 17), TODAY).as_deref(),
            Some("17 Dec 2026")
        );
        // Twelve months back from a 29 February is the 28th.
        let leap = date(2028, 2, 29);
        assert_eq!(
            style.date(date(2027, 2, 28), leap).as_deref(),
            Some("28 Feb 2027")
        );
        assert_eq!(style.date(date(2027, 3, 1), leap).as_deref(), Some("1 Mar"));
        // The number styles always have the year.
        assert_eq!(
            DateStyle::Dotted.date(date(2026, 12, 15), TODAY).as_deref(),
            Some("15.12.26")
        );
        assert_eq!(
            DateStyle::Iso.date(date(2019, 1, 5), TODAY).as_deref(),
            Some("2019-01-05")
        );
    }

    #[test]
    fn the_months_are_named_in_english() {
        let names: Vec<String> = (1..=12)
            .map(|month| {
                DateStyle::DayMonth
                    .date(date(2026, month, 2), date(2026, 12, 31))
                    .unwrap()
            })
            .collect();
        assert_eq!(
            names.join(" "),
            "2 Jan 2 Feb 2 Mar 2 Apr 2 May 2 Jun 2 Jul 2 Aug 2 Sep 2 Oct 2 Nov 2 Dec"
        );
    }

    #[test]
    fn styles_step_round_and_have_names_and_labels_of_their_own() {
        let mut style = DateStyle::default();
        assert_eq!(style, DateStyle::DayMonth);
        for _ in 0..DateStyle::ALL.len() {
            style = style.step(1);
        }
        assert_eq!(style, DateStyle::DayMonth);
        assert_eq!(DateStyle::Off.step(-1), DateStyle::Us);
        assert_eq!(DateStyle::Us.step(1), DateStyle::Off);
        let names: std::collections::HashSet<_> =
            DateStyle::ALL.iter().map(|style| style.name()).collect();
        let labels: std::collections::HashSet<_> =
            DateStyle::ALL.iter().map(|style| style.label()).collect();
        assert_eq!((names.len(), labels.len()), (5, 5));
    }

    #[test]
    fn day_lines_say_today_yesterday_or_the_whole_date() {
        assert_eq!(day_line(TODAY, TODAY), "Today");
        assert_eq!(day_line(date(2026, 12, 15), TODAY), "Yesterday");
        assert_eq!(day_line(date(2026, 11, 3), TODAY), "Tue 3 Nov 2026");
        assert_eq!(day_line(date(2026, 12, 17), TODAY), "Thu 17 Dec 2026");
        let dates = Dates {
            style: DateStyle::Off,
            today: TODAY,
        };
        assert_eq!(dates.day_line(date(2026, 12, 15)), "Yesterday");
        assert_eq!(dates.beside_time(date(2026, 12, 15)), None);
    }

    #[test]
    fn a_fixed_clock_says_its_own_day() {
        assert_eq!(Clock::Fixed(TODAY).today(), TODAY);
    }

    #[test]
    fn the_day_of_a_moment_is_its_own_unless_the_clock_is_fixed() {
        let new_year = crate::time::Zone::UTC.at_millis(1_798_761_600_000).unwrap();
        assert_eq!(Clock::System.day_of(&new_year), date(2027, 1, 1));
        assert_eq!(Clock::Fixed(TODAY).day_of(&new_year), TODAY);
    }
}
