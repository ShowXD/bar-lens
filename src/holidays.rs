//! The days on which Taiwan's markets are closed, as published by the stock exchange. The futures
//! exchange closes on the same days. See ARCHITECTURE.md for the source.

use std::collections::{BTreeMap, BTreeSet};
use std::thread;
use std::time::Duration;

use windows::Data::Json::JsonArray;
use windows::Win32::Foundation::E_INVALIDARG;
use windows::core::{Error, HSTRING, Result, h};

use crate::sessions::{Calendar, Day};
use crate::{http, platform};

const SERVER: &str = "openapi.twse.com.tw";
const PATH: &str = "/v1/holidaySchedule/holidaySchedule";
const UPDATE_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// Fewer mean that the list does not cover the whole year. Every year has more than twenty.
const FEWEST_PER_YEAR: usize = 10;
/// The years in the list count from 1911.
const FIRST_YEAR: i32 = 1911;

type Holidays = BTreeMap<i32, BTreeSet<Day>>;

fn invalid(reason: &str) -> Error {
    Error::new(E_INVALIDARG, reason)
}

/// Rejects the whole list if any part of it is unexpected.
fn parse(text: &str) -> Result<Holidays> {
    let mut holidays = Holidays::new();
    for entry in JsonArray::Parse(&HSTRING::from(text))? {
        let entry = entry.GetObject()?;
        let name = entry.GetNamedString(h!("Name"))?.to_string_lossy();
        let date = entry.GetNamedString(h!("Date"))?.to_string_lossy();
        let day = parse_date(&date).ok_or_else(|| invalid("unexpected date"))?;
        // The list also names the days on which trading ends before and starts after a holiday.
        if !["最後交易日", "開始交易日"]
            .iter()
            .any(|trading_day| name.contains(trading_day))
        {
            holidays.entry(day.year()).or_default().insert(day);
        }
    }
    holidays.retain(|_, days| days.len() >= FEWEST_PER_YEAR);
    if holidays.is_empty() {
        return Err(invalid("no complete year"));
    }
    Ok(holidays)
}

/// Reads dates like `1160101`.
fn parse_date(text: &str) -> Option<Day> {
    let (year, month_and_day) = text.split_at_checked(text.len().checked_sub(4)?)?;
    parse_day(FIRST_YEAR + year.parse::<u16>().ok()? as i32, month_and_day)
}

/// Reads dates like `0101`.
fn parse_day(year: i32, month_and_day: &str) -> Option<Day> {
    let (month, day) = month_and_day.split_at_checked(2)?;
    Day::from_date(year, month.parse().ok()?, day.parse().ok()?)
}

fn setting_name(year: i32) -> String {
    format!("Holidays{year}")
}

fn to_setting(days: &BTreeSet<Day>) -> String {
    let days: Vec<_> = days
        .iter()
        .map(|day| {
            let (month, day) = day.month_and_day();
            format!("{month:02}{day:02}")
        })
        .collect();
    days.join(" ")
}

fn from_setting(year: i32, text: &str) -> Option<BTreeSet<Day>> {
    text.split(' ').map(|day| parse_day(year, day)).collect()
}

/// The stored holidays around `today`. Years that were never downloaded stay unknown.
pub fn load(today: Day) -> Calendar {
    let mut calendar = Calendar::default();
    for year in today.year() - 1..=today.year() + 1 {
        let days =
            platform::read_setting(&setting_name(year)).and_then(|text| from_setting(year, &text));
        if let Some(days) = days {
            calendar.set_year(year, days);
        }
    }
    calendar
}

fn update() -> Result<()> {
    let body = http::get(SERVER, PATH, None)?;
    let text = String::from_utf8(body).map_err(|_| invalid("not UTF-8"))?;
    // Each year on its own, because the list drops the current year before it ends.
    for (year, days) in parse(&text)? {
        platform::write_setting(&setting_name(year), &to_setting(&days))?;
    }
    Ok(())
}

/// Keeps the stored holidays up to date and calls `on_update` after each download.
pub fn keep_updated(on_update: impl Fn() + Send + 'static) {
    thread::spawn(move || {
        loop {
            match update() {
                Ok(()) => {
                    println!("holidays updated");
                    on_update();
                    thread::sleep(UPDATE_INTERVAL);
                }
                Err(error) => {
                    eprintln!("cannot update the holidays: {error}");
                    thread::sleep(RETRY_INTERVAL);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, date: &str) -> String {
        format!(r#"{{"Name":"{name}","Date":"{date}","Weekday":"","Description":""}}"#)
    }

    /// Made up: the first ten days of April 2040.
    fn full_year() -> Vec<String> {
        (1..=10)
            .map(|day| entry("測試假日", &format!("12904{day:02}")))
            .collect()
    }

    fn parse_entries(entries: &[String]) -> Result<Holidays> {
        parse(&format!("[{}]", entries.join(",")))
    }

    fn day(month: u32, day: u32) -> Day {
        Day::from_date(2040, month, day).unwrap()
    }

    #[test]
    fn leaves_out_days_with_trading() {
        let mut entries = full_year();
        entries.push(entry("測試節前最後交易日", "1290501"));
        entries.push(entry("測試節後開始交易日", "1290502"));
        entries.push(entry("市場無交易，僅辦理結算交割作業。", "1290503"));
        let holidays = parse_entries(&entries).unwrap();
        let days = &holidays[&2040];
        assert_eq!(days.len(), 11);
        assert!(days.contains(&day(4, 1)) && days.contains(&day(5, 3)));
    }

    #[test]
    fn leaves_out_incomplete_years() {
        let mut entries = full_year();
        entries.push(entry("測試假日", "1300101"));
        let holidays = parse_entries(&entries).unwrap();
        assert_eq!(holidays.into_keys().collect::<Vec<_>>(), [2040]);
        assert!(parse_entries(&full_year()[1..]).is_err());
    }

    #[test]
    fn rejects_unexpected_answers() {
        for text in ["", "<html>", "{}", "[]", "[1]", r#"[{"Name":"測試假日"}]"#] {
            assert!(parse(text).is_err(), "{text}");
        }
        for date in [
            "",
            "0101",
            "1290230",
            "129-4-1",
            "2040年4月1日",
            "１２９０４０１",
        ] {
            let mut entries = full_year();
            entries.push(entry("測試假日", date));
            assert!(parse_entries(&entries).is_err(), "{date}");
        }
    }

    #[test]
    fn keeps_the_days_when_stored() {
        let days = BTreeSet::from([day(1, 2), day(2, 29), day(12, 31)]);
        assert_eq!(to_setting(&days), "0102 0229 1231");
        assert_eq!(from_setting(2040, "0102 0229 1231"), Some(days));
        assert_eq!(from_setting(2041, "0102 0229 1231"), None);
        assert_eq!(from_setting(2040, ""), None);
    }
}
