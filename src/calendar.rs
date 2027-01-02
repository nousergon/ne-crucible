//! NYSE trading days and session hours, with full-day closures from a fixed table.

use serde::{Deserialize, Serialize};

use crate::{Fault, timing::Time};

/// The open in New York, in seconds since midnight.
pub(crate) const OPEN: Time = 9 * 3600 + 30 * 60;

/// The exchange's full-day closures from 2024 to 2032. A date outside those years is refused, never guessed.
const HOLIDAYS: [&str; 90] = [
    "2024-01-01",
    "2024-01-15",
    "2024-02-19",
    "2024-03-29",
    "2024-05-27",
    "2024-06-19",
    "2024-07-04",
    "2024-09-02",
    "2024-11-28",
    "2024-12-25",
    "2025-01-01",
    "2025-01-09",
    "2025-01-20",
    "2025-02-17",
    "2025-04-18",
    "2025-05-26",
    "2025-06-19",
    "2025-07-04",
    "2025-09-01",
    "2025-11-27",
    "2025-12-25",
    "2026-01-01",
    "2026-01-19",
    "2026-02-16",
    "2026-04-03",
    "2026-05-25",
    "2026-06-19",
    "2026-07-03",
    "2026-09-07",
    "2026-11-26",
    "2026-12-25",
    "2027-01-01",
    "2027-01-18",
    "2027-02-15",
    "2027-03-26",
    "2027-05-31",
    "2027-06-18",
    "2027-07-05",
    "2027-09-06",
    "2027-11-25",
    "2027-12-24",
    "2028-01-17",
    "2028-02-21",
    "2028-04-14",
    "2028-05-29",
    "2028-06-19",
    "2028-07-04",
    "2028-09-04",
    "2028-11-23",
    "2028-12-25",
    "2029-01-01",
    "2029-01-15",
    "2029-02-19",
    "2029-03-30",
    "2029-05-28",
    "2029-06-19",
    "2029-07-04",
    "2029-09-03",
    "2029-11-22",
    "2029-12-25",
    "2030-01-01",
    "2030-01-21",
    "2030-02-18",
    "2030-04-19",
    "2030-05-27",
    "2030-06-19",
    "2030-07-04",
    "2030-09-02",
    "2030-11-28",
    "2030-12-25",
    "2031-01-01",
    "2031-01-20",
    "2031-02-17",
    "2031-04-11",
    "2031-05-26",
    "2031-06-19",
    "2031-07-04",
    "2031-09-01",
    "2031-11-27",
    "2031-12-25",
    "2032-01-01",
    "2032-01-19",
    "2032-02-16",
    "2032-03-26",
    "2032-05-31",
    "2032-06-18",
    "2032-07-05",
    "2032-09-06",
    "2032-11-25",
    "2032-12-24",
];
const FIRST_YEAR: i64 = 2024;
const LAST_YEAR: i64 = 2032;

/// A calendar date, as days since 1970-01-01.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Date(i64);

impl TryFrom<String> for Date {
    type Error = Fault;

    fn try_from(text: String) -> Result<Self, Fault> {
        Self::parse(&text)
    }
}

impl From<Date> for String {
    fn from(date: Date) -> Self {
        date.to_string()
    }
}

impl Date {
    pub fn parse(text: &str) -> Result<Self, Fault> {
        let bad = || Fault::Input("this is not a date".into());
        let parts: Vec<&str> = text.split('-').collect();
        let [y, m, d] = parts.as_slice() else { return Err(bad()) };
        // `parse` below would also take a sign.
        let digits = parts.iter().all(|part| part.bytes().all(|byte| byte.is_ascii_digit()));
        if !digits || (y.len(), m.len(), d.len()) != (4, 2, 2) {
            return Err(bad());
        }
        let number = |part: &str| part.parse::<i64>().map_err(|_| bad());
        let (y, m, d) = (number(y)?, number(m)?, number(d)?);
        let date = Self::from_civil(y, m, d);
        if !(1..=12).contains(&m) || date.civil() != (y, m, d) {
            return Err(bad());
        }
        Ok(date)
    }

    /// Howard Hinnant's days_from_civil.
    fn from_civil(y: i64, m: i64, d: i64) -> Self {
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let year = y - era * 400;
        let day_of_year = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
        let day_of_era = year * 365 + year / 4 - year / 100 + day_of_year;
        Self(era * 146_097 + day_of_era - 719_468)
    }

    fn civil(self) -> (i64, i64, i64) {
        let z = self.0 + 719_468;
        let era = z.div_euclid(146_097);
        let day_of_era = z - era * 146_097;
        let year = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year + year / 4 - year / 100);
        let mp = (5 * day_of_year + 2) / 153;
        let d = day_of_year - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        (year + era * 400 + i64::from(m <= 2), m, d)
    }

    // Monday is 0; 1970-01-01 was a Thursday.
    fn weekday(self) -> i64 {
        (self.0 + 3).rem_euclid(7)
    }

    fn is_weekday(self) -> bool {
        self.weekday() < 5
    }

    fn weekday_on_or_after(self, weekday: i64) -> Self {
        self.days_later((weekday - self.weekday()).rem_euclid(7))
    }

    pub fn is_trading_day(self) -> Result<bool, Fault> {
        let (y, _, _) = self.civil();
        if !(FIRST_YEAR..=LAST_YEAR).contains(&y) {
            return Err(Fault::Input("the calendar doesn't have this year".into()));
        }
        Ok(self.is_weekday() && !HOLIDAYS.contains(&self.to_string().as_str()))
    }

    /// The opening and closing times in Unix seconds, or no session on a closed day.
    pub fn session(self) -> Result<Option<(i64, i64)>, Fault> {
        if !self.is_trading_day()? {
            return Ok(None);
        }
        let (year, month, day) = self.civil();
        // U.S. daylight saving time: second Sunday in March to first Sunday in November.
        let dst_start = Self::from_civil(year, 3, 8).weekday_on_or_after(6);
        let dst_end = Self::from_civil(year, 11, 1).weekday_on_or_after(6);
        let hours_to_utc = if (dst_start..dst_end).contains(&self) { 4 } else { 5 };
        const HOUR: i64 = 60 * 60;
        let midnight_utc = self.0 * 24 * HOUR;

        // NYSE's published "Holidays & Trading Hours" gives the core session and early closes.
        // Thanksgiving is the fourth Thursday in November.
        let thanksgiving = Self::from_civil(year, 11, 22).weekday_on_or_after(3);
        let early_close = self == thanksgiving.next()
            || (month, day) == (7, 3) && self.next().is_weekday()
            || (month, day) == (12, 24);
        let close_hour = if early_close { 13 } else { 16 };
        let to_utc = |hour: i64| midnight_utc + (hour + hours_to_utc) * HOUR;
        Ok(Some((to_utc(0) + i64::from(OPEN), to_utc(close_hour))))
    }

    /// The number of trading days since the calendar begins, with this one.
    pub fn sessions(self) -> Result<usize, Fault> {
        // A day before the calendar begins is refused, and doesn't count as none.
        self.is_trading_day()?;
        let mut count = 0;
        let mut day = Self::from_civil(FIRST_YEAR, 1, 1);
        while day <= self {
            count += usize::from(day.is_trading_day()?);
            day = day.next();
        }
        Ok(count)
    }

    /// In days, as Parquet counts them.
    pub fn since_1970(self) -> Result<i32, Fault> {
        i32::try_from(self.0).map_err(|_| Fault::Input("the date is too far away".into()))
    }

    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }

    /// Below zero if `earlier` is later.
    pub fn days_since(self, earlier: Self) -> i64 {
        self.0 - earlier.0
    }

    pub fn days_later(self, days: i64) -> Self {
        Self(self.0 + days)
    }

    /// The last trading day before this day.
    pub fn session_before(self) -> Result<Self, Fault> {
        let mut before = self.days_later(-1);
        while !before.is_trading_day()? {
            before = before.days_later(-1);
        }
        Ok(before)
    }

    /// The newest last day of a quarter that is not after this day.
    pub fn newest_quarter_end(self) -> Self {
        let (year, month, _) = self.next().civil();
        Self(Self::from_civil(year, (month - 1) / 3 * 3 + 1, 1).0 - 1)
    }

    /// The last day of the quarter before, or nothing if this is not the last day of a quarter.
    pub fn quarter_end_before(self) -> Option<Self> {
        let (year, month, day) = self.next().civil();
        let (year, month) = match (month, day) {
            (1, 1) => (year - 1, 10),
            (4 | 7 | 10, 1) => (year, month - 3),
            _ => return None,
        };
        Some(Self(Self::from_civil(year, month, 1).0 - 1))
    }
}

impl std::fmt::Display for Date {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (y, m, d) = self.civil();
        write!(f, "{y:04}-{m:02}-{d:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_holiday_counts_as_a_session_or_a_session_is_missing() {
        // The exchange had 252 sessions in 2024 and 250 in 2025.
        for (day, sessions) in [
            ("2024-01-01", 0),
            ("2024-01-02", 1),
            ("2024-12-31", 252),
            ("2025-12-31", 502),
        ] {
            assert_eq!(Date::parse(day).unwrap().sessions().unwrap(), sessions, "{day}");
        }
        for unknown in ["2023-12-29", "2033-01-03"] {
            assert!(Date::parse(unknown).unwrap().sessions().is_err(), "{unknown}");
        }
    }

    #[test]
    fn session_opens_an_hour_late_after_spring_clock_change() {
        for (day, open) in [("2026-03-06", 1_772_807_400), ("2026-03-09", 1_773_063_000)] {
            let session = Date::parse(day).unwrap().session().unwrap().unwrap();
            assert_eq!(session.0, open, "{day}");
        }
    }

    #[test]
    fn session_closes_an_hour_early_after_autumn_clock_change() {
        for (day, close) in [("2026-10-30", 1_793_390_400), ("2026-11-02", 1_793_653_200)] {
            let session = Date::parse(day).unwrap().session().unwrap().unwrap();
            assert_eq!(session.1, close, "{day}");
        }
    }

    #[test]
    fn session_closes_late_on_an_early_close_day() {
        for (day, close) in [
            ("2026-11-27", 1_795_802_400),
            ("2026-12-24", 1_798_135_200),
            ("2028-07-03", 1_846_256_400),
        ] {
            let session = Date::parse(day).unwrap().session().unwrap().unwrap();
            assert_eq!(session.1, close, "{day}");
        }
    }

    #[test]
    fn july_early_close_moves_to_the_previous_trading_day() {
        let session = Date::parse("2026-07-02").unwrap().session().unwrap().unwrap();
        assert_eq!(session.1, 1_783_022_400);
    }

    #[test]
    fn a_holiday_or_weekend_has_session_hours() {
        for day in ["2026-07-03", "2026-12-25", "2026-12-26"] {
            assert_eq!(Date::parse(day).unwrap().session().unwrap(), None, "{day}");
        }
    }

    #[test]
    fn a_year_outside_the_calendar_is_treated_as_known() {
        for day in ["2023-12-29", "2033-01-03"] {
            assert!(Date::parse(day).unwrap().session().is_err(), "{day}");
        }
    }

    #[test]
    fn a_date_that_reads_back_as_another() {
        for text in ["2026-12-28", "2028-02-29", "2032-12-31", "2025-01-01"] {
            assert_eq!(Date::parse(text).unwrap().to_string(), text);
        }
        for text in [
            "2026-02-30",
            "2025-02-29",
            "99999999999999-01-01",
            "2026-13-01",
            "26-01-01",
            "2026-1-01",
            "+026-01-01",
            "2026-+1-01",
            "2026-01-+1",
        ] {
            let fault = Date::parse(text).unwrap_err().to_string();
            assert!(!fault.contains(text), "{fault}");
        }
    }

    #[test]
    fn a_quarter_follows_another_than_the_one_before_it() {
        let ends = ["2025-12-31", "2026-03-31", "2026-06-30", "2026-09-30", "2026-12-31"];
        let ends = ends.map(|text| Date::parse(text).unwrap());
        for two in ends.windows(2) {
            assert_eq!(two[1].quarter_end_before(), Some(two[0]));
        }
        for (text, newest) in [
            ("2026-04-30", "2026-03-31"),
            ("2026-03-30", "2025-12-31"),
            ("2026-04-01", "2026-03-31"),
        ] {
            let day = Date::parse(text).unwrap();
            assert_eq!(day.quarter_end_before(), None, "{text}");
            assert_eq!(day.newest_quarter_end().to_string(), newest);
        }
        assert!(ends.iter().all(|end| end.newest_quarter_end() == *end));
    }

    #[test]
    fn a_day_written_one_day_off() {
        for (text, days) in [("1970-01-01", 0), ("2000-03-01", 11_017), ("2026-12-23", 20_810)] {
            assert_eq!(Date::parse(text).unwrap().since_1970().unwrap(), days);
        }
    }

    #[test]
    fn a_weekend_or_holiday_counted_as_a_session() {
        let day = |text| Date::parse(text).unwrap().is_trading_day().unwrap();
        assert!(day("2026-12-24") && day("2026-12-28"));
        assert!(!day("2026-12-25") && !day("2026-12-26") && !day("2026-12-27"));
        assert!(day("2032-12-31"));
        assert!(Date::parse("2033-01-03").unwrap().is_trading_day().is_err());
    }
}
