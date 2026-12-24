//! Quotes in the form every provider delivers them, and a provider that makes them up.

use std::collections::BTreeSet;

use crate::sessions::{Calendar, Day, Market, Session};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instrument {
    /// Identifies the instrument in the settings.
    pub id: &'static str,
    pub name: &'static str,
    pub market: Market,
    pub decimals: usize,
}

pub const INSTRUMENTS: [Instrument; 3] = [
    Instrument {
        id: "TAIEX",
        name: "加權指數",
        market: Market::Spot,
        decimals: 2,
    },
    Instrument {
        id: "TPEX",
        name: "櫃買指數",
        market: Market::Spot,
        decimals: 2,
    },
    Instrument {
        id: "TXF",
        name: "台指期",
        market: Market::IndexFutures {
            last_day: Day::DISTANT,
        },
        decimals: 0,
    },
];

/// What was traded within a minute.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candle {
    /// In seconds since 1970 in UTC.
    pub time: i64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
}

/// Whether the channel to the provider works.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(dead_code, reason = "the first real provider needs them")]
pub enum ConnectionStatus {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
}

/// How recent the quotes of an instrument are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarketDataFreshness {
    Missing,
    Fresh,
    Stale,
}

/// Whether the provider serves this user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(dead_code, reason = "the first real provider needs them")]
pub enum MarketProviderStatus {
    Available,
    Down,
    InvalidKey,
    PlanTooSmall,
    RateLimited,
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Quotes {
    /// Those of one session, sorted by time.
    pub candles: Vec<Candle>,
    /// What the change refers to. Never replaced by another price when it is missing.
    pub reference: Option<f64>,
    pub connection: ConnectionStatus,
    pub freshness: MarketDataFreshness,
    pub provider: MarketProviderStatus,
    pub is_mock: bool,
}

/// Made-up quotes until `now`. The round reference makes them hard to mistake for real ones.
pub fn mock_quotes(instrument: &Instrument, session: Option<&Session>, now: i64) -> Quotes {
    const REFERENCE: f64 = 10_000.0;
    let mut candles = Vec::new();
    if let Some(session) = session {
        // Differs between instruments and sessions, and stays the same when asked again.
        let seed = instrument.id.len() as f64 + (session.start / 3600 % 97) as f64;
        let price = |minute: i64| {
            let minute = minute as f64;
            let wave = |length: f64, height: f64| (minute / length + seed).sin() * height;
            REFERENCE * (1.0 + wave(53.0, 0.006) + wave(17.0, 0.002) + wave(2.3, 0.0005))
        };
        let last_minute = (now.min(session.end) - session.start).div_euclid(60);
        candles.extend((0..=last_minute).map(|minute| {
            let (open, close) = (price(minute - 1), price(minute));
            Candle {
                time: session.start + minute * 60,
                high: open.max(close),
                low: open.min(close),
                close,
            }
        }));
    }
    Quotes {
        freshness: if candles.is_empty() {
            MarketDataFreshness::Missing
        } else {
            MarketDataFreshness::Fresh
        },
        candles,
        reference: Some(REFERENCE),
        connection: ConnectionStatus::Connected,
        provider: MarketProviderStatus::Available,
        is_mock: true,
    }
}

/// A calendar for made-up quotes, on which every weekday around `now` is a trading day.
pub fn mock_calendar(now: i64) -> Calendar {
    let year = Day::at(now).year();
    let mut calendar = Calendar::default();
    for year in [year - 1, year] {
        calendar.set_year(year, BTreeSet::new());
    }
    calendar
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_up_quotes_until_now() {
        // 2026-12-24 10:00 in Taiwan, a Thursday.
        let now = 1_798_077_600;
        let taiex = &INSTRUMENTS[0];
        let (_, session) = taiex.market.status(now, &mock_calendar(now));
        let quotes = mock_quotes(taiex, session.as_ref(), now);
        assert!(quotes.is_mock);
        assert_eq!(quotes.candles.len(), 61);
        assert_eq!(quotes.candles[60].time, now);
        let later = mock_quotes(taiex, session.as_ref(), now + 600);
        assert_eq!(later.candles[..61], quotes.candles);
        let ended = mock_quotes(taiex, session.as_ref(), now + 86_400);
        assert_eq!(ended.candles.len(), 271);
    }

    #[test]
    fn has_no_quotes_before_the_session() {
        let now = 1_798_077_600 - 2 * 3600;
        let taiex = &INSTRUMENTS[0];
        let (_, session) = taiex.market.status(now, &mock_calendar(now));
        let quotes = mock_quotes(taiex, session.as_ref(), now);
        assert_eq!(quotes.candles, []);
        assert_eq!(quotes.freshness, MarketDataFreshness::Missing);
    }
}
