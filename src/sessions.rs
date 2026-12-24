//! When Taiwan's markets trade. Only calculates; the clock and the holidays come from the caller.
//! See ARCHITECTURE.md for the sources of the trading hours.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::RangeInclusive;

const MINUTE: i64 = 60;
const DAY: i64 = 24 * 60 * MINUTE;
/// Taiwan has no daylight saving time.
const UTC_OFFSET: i64 = 8 * 60 * MINUTE;
/// Since March 1 of the year 0.
const DAYS_BEFORE_1970: i64 = 719_468;
/// Longer than any holiday, so that a contract that expired long ago ends the search.
const SEARCHED_DAYS: i64 = 31;

const fn at(hour: i64, minute: i64) -> i64 {
    (hour * 60 + minute) * MINUTE
}

/// `None` when there is no such month.
fn days_in_month(year: i32, month: u32) -> Option<u32> {
    let is_leap_year = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    match month {
        2 if is_leap_year => Some(29),
        2 => Some(28),
        4 | 6 | 9 | 11 => Some(30),
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        _ => None,
    }
}

/// A date in Taiwan, as the number of days since 1970-01-01.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Day(i64);

impl Day {
    /// For contracts whose last day does not matter.
    pub const DISTANT: Self = Self(i64::MAX);

    /// The date in Taiwan at `time`, in seconds since 1970 in UTC.
    pub fn at(time: i64) -> Self {
        Self((time + UTC_OFFSET).div_euclid(DAY))
    }

    /// `None` when there is no such date.
    #[cfg_attr(not(test), expect(dead_code, reason = "the list of holidays needs it"))]
    pub fn from_date(year: i32, month: u32, day: u32) -> Option<Self> {
        if !(1..=days_in_month(year, month)?).contains(&day) {
            return None;
        }
        // Counting years from March puts the leap day at the end.
        let shifted_year = i64::from(year) - i64::from(month <= 2);
        let month_from_march = i64::from((month + 9) % 12);
        let day_of_year = (153 * month_from_march + 2) / 5 + i64::from(day) - 1;
        let leap_days = shifted_year.div_euclid(4) - shifted_year.div_euclid(100)
            + shifted_year.div_euclid(400);
        Some(Self(
            shifted_year * 365 + leap_days + day_of_year - DAYS_BEFORE_1970,
        ))
    }

    /// The year counted from March, and the days since that March 1.
    fn year_from_march(self) -> (i64, i64) {
        let days = self.0 + DAYS_BEFORE_1970;
        let era = days.div_euclid(146_097);
        let day_of_era = days.rem_euclid(146_097);
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        (era * 400 + year_of_era, day_of_year)
    }

    pub fn year(self) -> i32 {
        let (year, day_of_year) = self.year_from_march();
        // January 1 is 306 days after March 1.
        (year + i64::from(day_of_year >= 306)) as i32
    }

    pub fn month_and_day(self) -> (i64, i64) {
        let (_, day_of_year) = self.year_from_march();
        let month_from_march = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
        ((month_from_march + 2) % 12 + 1, day)
    }

    fn is_weekend(self) -> bool {
        // 1970-01-01 was a Thursday.
        (self.0 + 3).rem_euclid(7) >= 5
    }

    fn plus(self, days: i64) -> Self {
        Self(self.0 + days)
    }

    /// Seconds since 1970 in UTC when the clocks in Taiwan show `time_of_day` on this date.
    fn time(self, time_of_day: i64) -> i64 {
        self.0 * DAY + time_of_day - UTC_OFFSET
    }
}

/// The days without trading, as far as they are known.
#[derive(Clone, Debug, Default)]
pub struct Calendar {
    holidays: BTreeMap<i32, BTreeSet<Day>>,
}

impl Calendar {
    /// Without this, every weekday of `year` counts as unknown.
    pub fn set_year(&mut self, year: i32, holidays: BTreeSet<Day>) {
        self.holidays.insert(year, holidays);
    }

    /// `None` when the holidays of that year are unknown.
    pub fn is_trading_day(&self, day: Day) -> Option<bool> {
        if day.is_weekend() {
            return Some(false);
        }
        let holidays = self.holidays.get(&day.year())?;
        Some(!holidays.contains(&day))
    }

    /// The day an exchange assigns the session to: trades after hours belong to the next one.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the first provider of futures needs it")
    )]
    pub fn trading_day(&self, session: &Session) -> Option<Day> {
        let start = Day::at(session.start);
        if session.kind == SessionKind::Regular {
            return Some(start);
        }
        for days in 1..=SEARCHED_DAYS {
            if self.is_trading_day(start.plus(days))? {
                return Some(start.plus(days));
            }
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Market {
    /// Listed stocks and the indexes made of them.
    Spot,
    /// TAIEX futures of the contract that trades until `last_day`.
    IndexFutures { last_day: Day },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionKind {
    Regular,
    AfterHours,
}

/// `start` and `end` are in seconds since 1970 in UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Session {
    pub kind: SessionKind,
    pub start: i64,
    pub end: i64,
}

impl Session {
    /// Where `time` is within the session, from 0 to 1. The closing auction ends exactly at 1.
    pub fn position(&self, time: i64) -> Option<f64> {
        let times: RangeInclusive<i64> = self.start..=self.end;
        times
            .contains(&time)
            .then(|| (time - self.start) as f64 / (self.end - self.start) as f64)
    }
}

/// Follows from the clock and the calendar alone, never from whether quotes arrive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarketSessionStatus {
    BeforeOpen,
    Open,
    Closed,
    Holiday,
    /// The calendar does not cover the day.
    Unknown,
}

impl Market {
    /// The status at `now` and the session to show: the current or upcoming one, otherwise the
    /// latest. It is `None` when the calendar does not reach back to it.
    pub fn status(self, now: i64, calendar: &Calendar) -> (MarketSessionStatus, Option<Session>) {
        let today = Day::at(now);
        // Trading after hours continues after midnight, even into a holiday.
        for day in [today.plus(-1), today] {
            let current = self
                .sessions_from(day)
                .find(|session| (session.start..session.end).contains(&now));
            if let Some(session) = current {
                match calendar.is_trading_day(day) {
                    Some(true) => return (MarketSessionStatus::Open, Some(session)),
                    Some(false) => {}
                    None => return (MarketSessionStatus::Unknown, Some(session)),
                }
            }
        }
        let next = self
            .sessions_from(today)
            .find(|session| now < session.start);
        let is_before_open = matches!(next, Some(session) if session.kind == SessionKind::Regular);
        match calendar.is_trading_day(today) {
            Some(false) => (
                MarketSessionStatus::Holiday,
                self.latest_session(now, calendar),
            ),
            Some(true) if is_before_open => (MarketSessionStatus::BeforeOpen, next),
            Some(true) => (
                MarketSessionStatus::Closed,
                self.latest_session(now, calendar),
            ),
            None => {
                let ended = self
                    .sessions_from(today)
                    .filter(|session| session.end <= now)
                    .last();
                (MarketSessionStatus::Unknown, ended.or(next))
            }
        }
    }

    fn latest_session(self, now: i64, calendar: &Calendar) -> Option<Session> {
        let today = Day::at(now);
        for days in 0..=SEARCHED_DAYS {
            let day = today.plus(-days);
            if !calendar.is_trading_day(day)? {
                continue;
            }
            let ended = self
                .sessions_from(day)
                .filter(|session| session.end <= now)
                .last();
            if ended.is_some() {
                return ended;
            }
        }
        None
    }

    /// The sessions that start on `day` if it is a trading day, in order.
    fn sessions_from(self, day: Day) -> impl Iterator<Item = Session> {
        let session = |kind, start, end| {
            Some(Session {
                kind,
                start: day.time(start),
                end: day.time(end),
            })
        };
        let regular = |start, end| session(SessionKind::Regular, start, end);
        let after_hours = session(SessionKind::AfterHours, at(15, 0), DAY + at(5, 0));
        let sessions = match self {
            Self::Spot => [regular(at(9, 0), at(13, 30)), None],
            Self::IndexFutures { last_day } if day < last_day => {
                [regular(at(8, 45), at(13, 45)), after_hours]
            }
            Self::IndexFutures { last_day } if day == last_day => {
                [regular(at(8, 45), at(13, 30)), None]
            }
            Self::IndexFutures { .. } => [None, None],
        };
        sessions.into_iter().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::MarketSessionStatus::*;
    use super::*;

    fn day(year: i32, month: u32, day: u32) -> Day {
        Day::from_date(year, month, day).unwrap()
    }

    /// Made-up holidays: Friday 2026-12-25 and Friday 2027-01-01.
    fn calendar() -> Calendar {
        let mut calendar = Calendar::default();
        calendar.set_year(2026, BTreeSet::from([day(2026, 12, 25)]));
        calendar.set_year(2027, BTreeSet::from([day(2027, 1, 1)]));
        calendar
    }

    const FUTURES: Market = Market::IndexFutures {
        // 2027-01-20, the third Wednesday.
        last_day: Day(20_838),
    };

    fn status(market: Market, date: Day, hour: i64, minute: i64) -> MarketSessionStatus {
        market.status(date.time(at(hour, minute)), &calendar()).0
    }

    fn session(market: Market, date: Day, hour: i64, minute: i64) -> Option<Session> {
        market.status(date.time(at(hour, minute)), &calendar()).1
    }

    #[test]
    fn converts_dates() {
        assert_eq!(day(1970, 1, 1), Day(0));
        assert_eq!(day(2000, 3, 1), Day(11_017));
        assert_eq!(
            FUTURES,
            Market::IndexFutures {
                last_day: day(2027, 1, 20)
            }
        );
        for (year, month, date) in [(2024, 2, 29), (2026, 12, 31), (2027, 1, 1), (2000, 2, 29)] {
            assert_eq!(day(year, month, date).year(), year);
            assert_eq!(
                day(year, month, date).month_and_day(),
                (month.into(), date.into())
            );
        }
        assert_eq!(day(2027, 1, 1), day(2026, 12, 31).plus(1));
        assert_eq!(day(2024, 3, 1), day(2024, 2, 28).plus(2));
        for (year, month, date) in [(2027, 2, 29), (2026, 4, 31), (2026, 13, 1), (2026, 1, 0)] {
            assert_eq!(Day::from_date(year, month, date), None);
        }
    }

    #[test]
    fn uses_the_date_in_taiwan() {
        // 2026-12-23 16:00 UTC is midnight in Taiwan.
        assert_eq!(Day::at(1_798_041_600), day(2026, 12, 24));
        assert_eq!(Day::at(1_798_041_599), day(2026, 12, 23));
    }

    #[test]
    fn follows_the_spot_market_through_a_day() {
        let thursday = day(2026, 12, 24);
        assert_eq!(status(Market::Spot, thursday, 8, 59), BeforeOpen);
        assert_eq!(status(Market::Spot, thursday, 9, 0), Open);
        assert_eq!(status(Market::Spot, thursday, 13, 29), Open);
        assert_eq!(status(Market::Spot, thursday, 13, 30), Closed);
        assert_eq!(
            session(Market::Spot, thursday, 8, 0),
            session(Market::Spot, thursday, 20, 0)
        );
    }

    #[test]
    fn shows_the_latest_session_on_holidays_and_weekends() {
        let thursday = session(Market::Spot, day(2026, 12, 24), 10, 0);
        for date in [day(2026, 12, 25), day(2026, 12, 26), day(2026, 12, 27)] {
            assert_eq!(status(Market::Spot, date, 10, 0), Holiday);
            assert_eq!(session(Market::Spot, date, 10, 0), thursday);
        }
        assert_eq!(status(Market::Spot, day(2026, 12, 28), 10, 0), Open);
    }

    #[test]
    fn follows_the_futures_through_a_day() {
        let monday = day(2026, 12, 28);
        assert_eq!(status(FUTURES, monday, 8, 44), BeforeOpen);
        assert_eq!(status(FUTURES, monday, 8, 45), Open);
        assert_eq!(status(FUTURES, monday, 13, 45), Closed);
        assert_eq!(status(FUTURES, monday, 14, 59), Closed);
        assert_eq!(status(FUTURES, monday, 15, 0), Open);
        assert_eq!(status(FUTURES, monday.plus(1), 4, 59), Open);
        assert_eq!(status(FUTURES, monday.plus(1), 5, 0), BeforeOpen);
        let kind = |date, hour| session(FUTURES, date, hour, 0).unwrap().kind;
        assert_eq!(kind(monday, 14), SessionKind::Regular);
        assert_eq!(kind(monday, 23), SessionKind::AfterHours);
        assert_eq!(kind(monday.plus(1), 6), SessionKind::Regular);
    }

    #[test]
    fn continues_after_midnight_into_a_holiday() {
        let holiday = day(2026, 12, 25);
        assert_eq!(status(FUTURES, holiday, 3, 0), Open);
        assert_eq!(status(FUTURES, holiday, 5, 0), Holiday);
        // Nothing starts on the evening of a holiday.
        assert_eq!(status(FUTURES, holiday, 16, 0), Holiday);
        assert_eq!(status(FUTURES, holiday.plus(1), 3, 0), Holiday);
        let latest = session(FUTURES, holiday, 16, 0).unwrap();
        assert_eq!(latest.kind, SessionKind::AfterHours);
        assert_eq!(latest.start, day(2026, 12, 24).time(at(15, 0)));
    }

    #[test]
    fn ends_early_on_the_last_day_of_a_contract() {
        let last_day = day(2027, 1, 20);
        assert_eq!(status(FUTURES, last_day, 13, 29), Open);
        assert_eq!(status(FUTURES, last_day, 13, 30), Closed);
        assert_eq!(status(FUTURES, last_day, 16, 0), Closed);
        assert_eq!(status(FUTURES, last_day.plus(1), 10, 0), Closed);
        let length = |date| {
            let session = session(FUTURES, date, 10, 0).unwrap();
            (session.end - session.start) / MINUTE
        };
        assert_eq!(length(last_day), 285);
        assert_eq!(length(last_day.plus(-1)), 300);
    }

    #[test]
    fn places_times_across_midnight() {
        let monday = day(2026, 12, 28);
        let night = session(FUTURES, monday, 20, 0).unwrap();
        assert_eq!((night.end - night.start) / MINUTE, 840);
        assert_eq!(night.position(monday.time(at(15, 0))), Some(0.0));
        assert_eq!(night.position(monday.time(at(22, 0))), Some(0.5));
        assert_eq!(night.position(monday.plus(1).time(at(5, 0))), Some(1.0));
        assert_eq!(night.position(monday.time(at(14, 59))), None);
        assert_eq!(night.position(monday.plus(1).time(at(5, 1))), None);
    }

    #[test]
    fn assigns_nights_to_the_next_trading_day() {
        let trading_day = |date, hour| {
            let session = session(FUTURES, date, hour, 0).unwrap();
            calendar().trading_day(&session)
        };
        let thursday = day(2026, 12, 24);
        assert_eq!(trading_day(thursday, 10), Some(thursday));
        assert_eq!(trading_day(thursday, 16), Some(day(2026, 12, 28)));
        assert_eq!(trading_day(day(2026, 12, 31), 16), Some(day(2027, 1, 4)));
    }

    #[test]
    fn does_not_guess_without_the_holidays_of_a_year() {
        let mut calendar = calendar();
        calendar.holidays.remove(&2026);
        let status =
            |market: Market, date: Day, hour| market.status(date.time(at(hour, 0)), &calendar);
        let thursday = day(2026, 12, 24);
        for hour in [8, 10, 14] {
            let (status, session) = status(Market::Spot, thursday, hour);
            assert_eq!(status, Unknown);
            assert_eq!(session.unwrap().start, thursday.time(at(9, 0)));
        }
        assert_eq!(status(FUTURES, thursday, 20).0, Unknown);
        assert_eq!(status(FUTURES, day(2027, 1, 1), 3).0, Unknown);
        // Weekends are certain, but not which day came before.
        assert_eq!(status(Market::Spot, day(2026, 12, 26), 10), (Holiday, None));
    }
}
