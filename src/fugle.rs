//! Quotes of the weighted index and of stocks from Fugle, with the user's own key. See
//! ARCHITECTURE.md for the limits and the terms.

use std::borrow::Cow;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use windows::Data::Json::JsonObject;
use windows::Win32::Foundation::{E_INVALIDARG, ERROR_TIMEOUT};
use windows::core::{Error, HSTRING, Result, h};

use crate::http::{self, WebSocket};
use crate::key;
use crate::quotes::{
    Candle, ConnectionStatus, Instrument, MarketDataFreshness, MarketProviderStatus, Quotes, TAIEX,
    TXF,
};
use crate::sessions::{Day, Market, Session};
use crate::watchlist;

const SERVER: &str = "api.fugle.tw";
const STREAM_PATH: &str = "/marketdata/v1.0/stock/streaming";
const REST_PATH: &str = "/marketdata/v1.0/stock/intraday";
/// What Fugle calls the weighted index.
const TAIEX_SYMBOL: &str = "IX0001";

/// Fugle sends a heartbeat every 30 seconds.
const LONGEST_SILENCE: Duration = Duration::from_secs(75);
/// How often to look for changed settings while nothing arrives.
const KEY_INTERVAL: Duration = Duration::from_secs(1);
/// Fugle allows only one connection, so the old one should be gone before the next one.
const LONGEST_CLOSING: Duration = Duration::from_secs(2);
const FIRST_DELAY_SECONDS: u64 = 5;
const LONGEST_DELAY_SECONDS: u64 = 300;
/// The limits of Fugle count per minute.
const LIMITED_DELAY_SECONDS: u64 = 60;
/// The index changes every few seconds. A candle carries the time at which its minute began.
const STALE_AFTER_SECONDS: i64 = 150;

const NOT_FOUND: u32 = 404;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    /// The channel broke, which says nothing about the service.
    Connection,
    Provider(MarketProviderStatus),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        eprintln!("Fugle: {error}");
        match http::status_of(&error) {
            Some(401) => Self::Provider(MarketProviderStatus::InvalidKey),
            Some(403) => Self::Provider(MarketProviderStatus::PlanTooSmall),
            Some(429) => Self::Provider(MarketProviderStatus::RateLimited),
            Some(_) => Self::Provider(MarketProviderStatus::Down),
            None => Self::Connection,
        }
    }
}

impl Failure {
    /// Fugle uses the same code for several problems.
    fn of_message(code: f64, text: &str) -> Self {
        Self::Provider(match code as i64 {
            1000 if text.contains("plan") => MarketProviderStatus::PlanTooSmall,
            1000 => MarketProviderStatus::InvalidKey,
            // Too many subscriptions or connections, for example of another program.
            1001 | 1003 => MarketProviderStatus::RateLimited,
            _ => MarketProviderStatus::Down,
        })
    }

    /// How long to wait after this many failures in a row. `None` when only the user can help.
    fn delay(self, failures: u32) -> Option<Duration> {
        let seconds = FIRST_DELAY_SECONDS << failures.saturating_sub(1).min(10);
        let seconds = match self {
            Self::Provider(
                MarketProviderStatus::InvalidKey | MarketProviderStatus::PlanTooSmall,
            ) => return None,
            Self::Provider(MarketProviderStatus::RateLimited) => seconds.max(LIMITED_DELAY_SECONDS),
            _ => seconds,
        };
        Some(Duration::from_secs(seconds.min(LONGEST_DELAY_SECONDS)))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
enum Name {
    #[default]
    Unknown,
    Known(String),
    /// Fugle does not know the symbol.
    NotFound,
}

/// The latest trading day of one instrument.
#[derive(Clone, Debug, Default, PartialEq)]
struct Series {
    /// What Fugle calls the instrument.
    symbol: String,
    name: Name,
    day: Option<Day>,
    /// Sorted by time, one per minute.
    candles: Vec<Candle>,
    reference: Option<(Day, f64)>,
}

impl Series {
    fn new(symbol: &str) -> Self {
        Self {
            symbol: symbol.into(),
            ..Default::default()
        }
    }

    fn is_index(&self) -> bool {
        self.symbol == TAIEX_SYMBOL
    }

    fn instrument(&self) -> Instrument {
        if self.is_index() {
            return TAIEX;
        }
        let code = &self.symbol;
        Instrument {
            id: Cow::Owned(code.clone()),
            name: Cow::Owned(match &self.name {
                Name::Unknown => code.clone(),
                Name::Known(name) => name.clone(),
                Name::NotFound => format!("{code} 找不到"),
            }),
            market: Market::Spot,
            decimals: 2,
        }
    }

    /// Adds what was traded just now. Returns whether that began another minute.
    fn add(&mut self, candle: Candle) -> bool {
        let day = Day::at(candle.time);
        if self.day.is_some_and(|known| day < known) {
            return false;
        }
        if self.day != Some(day) {
            self.day = Some(day);
            self.candles.clear();
        }
        match self
            .candles
            .binary_search_by_key(&candle.time, |known| known.time)
        {
            Ok(index) => {
                self.candles[index] = candle;
                false
            }
            Err(index) => {
                self.candles.insert(index, candle);
                true
            }
        }
    }

    /// Fills the gaps. The history is complete, but it may end before the live candles do.
    fn add_history(&mut self, day: Day, mut history: Vec<Candle>) {
        if self.day.is_some_and(|known| day < known) {
            return;
        }
        history.sort_by_key(|candle| candle.time);
        history.dedup_by_key(|candle| candle.time);
        let last = history.last().map_or(i64::MIN, |candle| candle.time);
        if self.day == Some(day) {
            history.extend(self.candles.iter().filter(|candle| candle.time > last));
        }
        self.day = Some(day);
        self.candles = history;
    }

    fn quotes(&self, session: Option<&Session>, now: i64, state: &State) -> Quotes {
        let candles: Vec<_> = session.map_or(Vec::new(), |session| {
            let candles = self.candles.iter();
            candles
                .filter(|candle| (session.start..=session.end).contains(&candle.time))
                .copied()
                .collect()
        });
        let day = session.map(|session| Day::at(session.start));
        let is_recent = |last: &Candle, session: &Session| {
            if self.is_index() {
                now.min(session.end) - last.time <= STALE_AFTER_SECONDS
            } else {
                // Nobody may trade a stock for minutes. Its last price is still the current one.
                state.connection == ConnectionStatus::Connected
            }
        };
        let freshness = match (candles.last(), session) {
            (Some(last), Some(session)) if is_recent(last, session) => MarketDataFreshness::Fresh,
            (Some(_), _) => MarketDataFreshness::Stale,
            (None, _) => MarketDataFreshness::Missing,
        };
        Quotes {
            candles,
            // That of another day would make the change wrong.
            reference: self
                .reference
                .filter(|(known, _)| Some(*known) == day)
                .map(|(_, price)| price),
            connection: state.connection,
            freshness,
            provider: state.provider,
            is_mock: false,
        }
    }
}

struct State {
    has_key: bool,
    connection: ConnectionStatus,
    provider: MarketProviderStatus,
    /// The index and the stocks of the user. Empty without a key.
    series: Vec<Series>,
}

impl State {
    /// Keeps what is known about the instruments that stay.
    fn select(&mut self, stocks: &[String]) {
        let mut known = std::mem::take(&mut self.series);
        let symbols = [TAIEX_SYMBOL]
            .into_iter()
            .chain(stocks.iter().map(|code| &**code));
        self.series = symbols
            .map(|symbol| {
                let index = known.iter().position(|series| series.symbol == symbol);
                index.map_or_else(|| Series::new(symbol), |index| known.swap_remove(index))
            })
            .collect();
    }
}

/// The connection to Fugle, kept up by a thread of its own until the process ends.
pub struct Fugle {
    state: Arc<Mutex<State>>,
    changes: Sender<()>,
}

impl Fugle {
    /// Calls `on_change` on another thread after every change.
    pub fn start(on_change: impl Fn() + Send + 'static) -> Self {
        let state = Arc::new(Mutex::new(State {
            has_key: false,
            connection: ConnectionStatus::Disconnected,
            provider: MarketProviderStatus::Unknown,
            series: Vec::new(),
        }));
        let (change_sender, changes) = mpsc::channel();
        let worker = Worker {
            state: state.clone(),
            changes,
            on_change: Box::new(on_change),
        };
        thread::spawn(move || worker.run());
        Self {
            state,
            changes: change_sender,
        }
    }

    /// Never empty. Without a key they only have made-up quotes.
    pub fn instruments(&self) -> Vec<Instrument> {
        let state = lock(&self.state);
        if state.has_key {
            state.series.iter().map(Series::instrument).collect()
        } else {
            vec![TAIEX, TXF]
        }
    }

    /// `None` without a key, or when the instrument is not among `instruments`.
    pub fn quotes(
        &self,
        instrument: &Instrument,
        session: Option<&Session>,
        now: i64,
    ) -> Option<Quotes> {
        let state = lock(&self.state);
        let series = state
            .series
            .iter()
            .find(|series| series.instrument().id == instrument.id)?;
        Some(series.quotes(session, now, &state))
    }

    pub fn provider(&self) -> MarketProviderStatus {
        lock(&self.state).provider
    }

    pub fn show_key_window(&self) {
        key::show_window(self.reload());
    }

    pub fn show_watchlist_window(&self) {
        watchlist::show_window(self.reload());
    }

    /// Lets the worker begin again with the stored key and stocks.
    fn reload(&self) -> impl FnOnce() + Send + 'static {
        let changes = self.changes.clone();
        move || {
            // Fails only when the worker is gone, together with the process.
            let _ = changes.send(());
        }
    }
}

/// Every change of the state is complete, so a panic elsewhere does not harm it.
fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Worker {
    state: Arc<Mutex<State>>,
    /// Of the key or of the stocks.
    changes: Receiver<()>,
    on_change: Box<dyn Fn() + Send>,
}

impl Worker {
    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut lock(&self.state));
        (self.on_change)();
    }

    fn run(&self) {
        // Every round begins with the stored key and stocks.
        loop {
            let key = key::load().unwrap_or_else(|error| {
                eprintln!("cannot read the key: {error}");
                None
            });
            let stocks = watchlist::load();
            self.change(|state| {
                state.has_key = key.is_some();
                state.connection = ConnectionStatus::Disconnected;
                state.provider = MarketProviderStatus::Unknown;
                if key.is_some() {
                    state.select(&stocks);
                } else {
                    state.series.clear();
                }
            });
            let is_running = match key {
                Some(key) => self.keep_connected(&key),
                None => self.changes.recv().is_ok(),
            };
            if !is_running {
                return;
            }
        }
    }

    /// Returns when the settings changed, or `false` when nobody needs quotes any more.
    fn keep_connected(&self, key: &str) -> bool {
        let mut failures = 0;
        let mut attempt = ConnectionStatus::Connecting;
        loop {
            self.change(|state| state.connection = attempt);
            attempt = ConnectionStatus::Reconnecting;
            let Err(failure) = self.receive(key, &mut failures) else {
                return true;
            };
            failures += 1;
            let delay = failure.delay(failures);
            self.change(|state| {
                state.connection = match delay {
                    Some(_) => ConnectionStatus::Reconnecting,
                    None => ConnectionStatus::Disconnected,
                };
                if let Failure::Provider(status) = failure {
                    state.provider = status;
                }
            });
            println!("Fugle: {failure:?}, next attempt after {delay:?}");
            let change = match delay {
                Some(delay) => self.changes.recv_timeout(delay),
                None => self
                    .changes
                    .recv()
                    .map_err(|_| RecvTimeoutError::Disconnected),
            };
            match change {
                Ok(()) => return true,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        }
    }

    /// Connects and receives quotes until the key changes or something fails.
    fn receive(&self, key: &str, failures: &mut u32) -> std::result::Result<(), Failure> {
        let socket = Arc::new(WebSocket::open(SERVER, STREAM_PATH)?);
        let (sender, messages) = mpsc::channel();
        let receiving = socket.clone();
        thread::spawn(move || {
            loop {
                let message = receiving.receive();
                let is_over = message.is_err();
                if sender.send(message).is_err() || is_over {
                    return;
                }
            }
        });
        let outcome = self.follow(key, failures, &socket, &messages);
        socket.shut_down();
        let deadline = Instant::now() + LONGEST_CLOSING;
        while messages
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_ok()
        {}
        outcome
    }

    fn follow(
        &self,
        key: &str,
        failures: &mut u32,
        socket: &WebSocket,
        messages: &Receiver<Result<Vec<u8>>>,
    ) -> std::result::Result<(), Failure> {
        let mut last_message = Instant::now();
        socket.send(&format!(
            r#"{{"event":"auth","data":{{"apikey":"{key}"}}}}"#
        ))?;
        loop {
            match self.changes.try_recv() {
                Ok(()) | Err(TryRecvError::Disconnected) => return Ok(()),
                Err(TryRecvError::Empty) => {}
            }
            let message = match messages.recv_timeout(KEY_INTERVAL) {
                Ok(message) => message?,
                Err(_) if last_message.elapsed() < LONGEST_SILENCE => continue,
                Err(_) => return Err(Error::from(ERROR_TIMEOUT).into()),
            };
            last_message = Instant::now();
            match parse_message(&message)? {
                Message::Authenticated => {
                    self.change(|state| {
                        state.connection = ConnectionStatus::Connected;
                        state.provider = MarketProviderStatus::Available;
                    });
                    let count = lock(&self.state).series.len();
                    for index in 0..count {
                        // A wrong code must not end the subscriptions of the others.
                        if !self.load_ticker(key, index)? {
                            continue;
                        }
                        let symbol = self.symbol(index);
                        socket.send(&format!(
                            r#"{{"event":"subscribe","data":{{"channel":"candles","symbol":"{symbol}"}}}}"#
                        ))?;
                        // Live candles wait in the channel meanwhile, so nothing gets lost.
                        self.load_history(key, index)?;
                    }
                    *failures = 0;
                    println!("Fugle: connected");
                }
                Message::Candle(symbol, candle) => {
                    let index = lock(&self.state)
                        .series
                        .iter()
                        .position(|series| series.symbol == symbol);
                    let Some(index) = index else {
                        continue;
                    };
                    let mut needs_history = false;
                    self.change(|state| {
                        let series = &mut state.series[index];
                        let is_new_minute = series.add(candle);
                        let reference_day = series.reference.map(|(day, _)| day);
                        // Another trading day began. Asks once a minute until Fugle knows it.
                        needs_history = is_new_minute && reference_day != series.day;
                    });
                    if needs_history {
                        self.load_ticker(key, index)?;
                        self.load_history(key, index)?;
                    }
                }
                Message::Error(failure) => return Err(failure),
                Message::Other => {}
            }
        }
    }

    fn symbol(&self, index: usize) -> String {
        lock(&self.state).series[index].symbol.clone()
    }

    /// `None` when Fugle has nothing, for example for a day without trades.
    fn get(
        &self,
        key: &str,
        kind: &str,
        index: usize,
    ) -> std::result::Result<Option<Vec<u8>>, Failure> {
        let path = format!("{REST_PATH}/{kind}/{}", self.symbol(index));
        match http::get(SERVER, &path, Some(&format!("X-API-KEY: {key}"))) {
            Err(error) if http::status_of(&error) == Some(NOT_FOUND) => Ok(None),
            answer => Ok(Some(answer?)),
        }
    }

    /// Asks for the name and the reference. Returns `false` when there is no such stock.
    fn load_ticker(&self, key: &str, index: usize) -> std::result::Result<bool, Failure> {
        let ticker = self.get(key, "ticker", index)?;
        let ticker = ticker.map(|body| parse_ticker(&body)).transpose()?;
        let mut is_found = true;
        self.change(|state| {
            let series = &mut state.series[index];
            if let Some(Ticker { name, reference }) = ticker {
                series.name = name.map_or(Name::Unknown, Name::Known);
                series.reference = reference;
            } else if !series.is_index() {
                series.name = Name::NotFound;
                is_found = false;
            }
        });
        Ok(is_found)
    }

    fn load_history(&self, key: &str, index: usize) -> std::result::Result<(), Failure> {
        if let Some(body) = self.get(key, "candles", index)? {
            let (day, candles) = parse_history(&body)?;
            self.change(|state| state.series[index].add_history(day, candles));
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
enum Message {
    Authenticated,
    Candle(String, Candle),
    Error(Failure),
    Other,
}

fn invalid(reason: &str) -> Error {
    Error::new(E_INVALIDARG, reason)
}

fn parse_object(body: &[u8]) -> Result<JsonObject> {
    let text = std::str::from_utf8(body).map_err(|_| invalid("not UTF-8"))?;
    JsonObject::Parse(&HSTRING::from(text))
}

fn parse_message(body: &[u8]) -> Result<Message> {
    let message = parse_object(body)?;
    match message
        .GetNamedString(h!("event"))?
        .to_string_lossy()
        .as_str()
    {
        "authenticated" => Ok(Message::Authenticated),
        "data" if message.GetNamedString(h!("channel"))? == *h!("candles") => {
            let data = message.GetNamedObject(h!("data"))?;
            let symbol = data.GetNamedString(h!("symbol"))?.to_string_lossy();
            Ok(Message::Candle(symbol, parse_candle(&data)?))
        }
        "error" => {
            let data = message.GetNamedObject(h!("data"))?;
            let text = data.GetNamedString(h!("message"))?.to_string_lossy();
            let code = message.GetNamedNumber(h!("code"))?;
            Ok(Message::Error(Failure::of_message(code, &text)))
        }
        _ => Ok(Message::Other),
    }
}

fn parse_candle(object: &JsonObject) -> Result<Candle> {
    let date = object.GetNamedString(h!("date"))?.to_string_lossy();
    let candle = Candle {
        time: parse_time(&date).ok_or_else(|| invalid("unexpected time"))?,
        high: object.GetNamedNumber(h!("high"))?,
        low: object.GetNamedNumber(h!("low"))?,
        close: object.GetNamedNumber(h!("close"))?,
    };
    if candle.low > 0.0 && (candle.low..=candle.high).contains(&candle.close) {
        Ok(candle)
    } else {
        Err(invalid("impossible prices"))
    }
}

/// The trading day and its candles.
fn parse_history(body: &[u8]) -> Result<(Day, Vec<Candle>)> {
    let history = parse_object(body)?;
    let candles = history.GetNamedArray(h!("data"))?.into_iter();
    let candles = candles.map(|candle| parse_candle(&candle.GetObject()?));
    Ok((day_of(&history)?, candles.collect::<Result<_>>()?))
}

#[derive(Debug, PartialEq)]
struct Ticker {
    name: Option<String>,
    /// With the day it is meant for.
    reference: Option<(Day, f64)>,
}

fn parse_ticker(body: &[u8]) -> Result<Ticker> {
    let ticker = parse_object(body)?;
    let price = |name| {
        let price = ticker.GetNamedNumber(name).ok();
        price.filter(|price| *price > 0.0)
    };
    // The two differ after a dividend, for example. Indexes only have the previous close.
    let reference = price(h!("referencePrice")).or_else(|| price(h!("previousClose")));
    let day = day_of(&ticker)?;
    let name = ticker.GetNamedString(h!("name")).ok();
    Ok(Ticker {
        name: name.map(|name| name.to_string_lossy()),
        reference: reference.map(|price| (day, price)),
    })
}

fn day_of(object: &JsonObject) -> Result<Day> {
    let date = object.GetNamedString(h!("date"))?.to_string_lossy();
    parse_day(&date).ok_or_else(|| invalid("unexpected date"))
}

/// Reads dates like `2026-12-24`.
fn parse_day(text: &str) -> Option<Day> {
    let mut parts = text.split('-');
    let day = Day::from_date(
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    day.filter(|_| parts.next().is_none())
}

/// Reads times like `2026-12-24T09:00:00.000+08:00`. Fugle always uses the time of Taiwan.
fn parse_time(text: &str) -> Option<i64> {
    let (date, time) = text.strip_suffix("+08:00")?.split_once('T')?;
    let mut parts = time.splitn(3, ':');
    let hour: u8 = parts.next()?.parse().ok()?;
    let minute: u8 = parts.next()?.parse().ok()?;
    let second: f64 = parts.next()?.parse().ok()?;
    if hour >= 24 || minute >= 60 || !(0.0..60.0).contains(&second) {
        return None;
    }
    let time_of_day = (i64::from(hour) * 60 + i64::from(minute)) * 60 + second as i64;
    Some(parse_day(date)?.time(time_of_day))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::SessionKind;

    // All prices are made up. 2026-12-24 09:00 to 13:30 in Taiwan.
    const SESSION: Session = Session {
        kind: SessionKind::Regular,
        start: 1_798_074_000,
        end: 1_798_090_200,
    };

    fn candle(minute: i64, close: f64) -> Candle {
        Candle {
            time: SESSION.start + minute * 60,
            high: close,
            low: close,
            close,
        }
    }

    fn series(prices: &[(i64, f64)]) -> Series {
        Series {
            symbol: TAIEX_SYMBOL.into(),
            name: Name::Unknown,
            day: Some(Day::at(SESSION.start)),
            candles: prices
                .iter()
                .map(|&(at, price)| candle(at, price))
                .collect(),
            reference: Some((Day::at(SESSION.start), 100.0)),
        }
    }

    fn state() -> State {
        State {
            has_key: true,
            connection: ConnectionStatus::Connected,
            provider: MarketProviderStatus::Available,
            series: Vec::new(),
        }
    }

    #[test]
    fn replaces_the_running_minute_and_sorts_late_ones() {
        let mut quotes = series(&[(0, 100.0), (2, 102.0)]);
        assert!(!quotes.add(candle(2, 103.0)));
        assert!(quotes.add(candle(1, 101.0)));
        assert_eq!(quotes, series(&[(0, 100.0), (1, 101.0), (2, 103.0)]));
    }

    #[test]
    fn fills_the_gap_after_a_reconnection() {
        let mut quotes = series(&[(0, 100.0), (1, 101.0), (5, 105.0)]);
        let history = [(3, 103.0), (0, 100.0), (1, 101.5), (3, 103.0)];
        let history = history.map(|(at, price)| candle(at, price)).to_vec();
        quotes.add_history(Day::at(SESSION.start), history);
        let expected = [(0, 100.0), (1, 101.5), (3, 103.0), (5, 105.0)];
        assert_eq!(quotes, series(&expected));
    }

    #[test]
    fn keeps_trading_days_apart() {
        const NEXT_DAY: i64 = 24 * 60;
        let mut quotes = series(&[(0, 100.0)]);
        assert!(quotes.add(candle(NEXT_DAY, 110.0)));
        assert_eq!(quotes.candles, [candle(NEXT_DAY, 110.0)]);
        // What still belongs to the day before.
        assert!(!quotes.add(candle(1, 101.0)));
        quotes.add_history(Day::at(SESSION.start), vec![candle(1, 101.0)]);
        assert_eq!(quotes.candles, [candle(NEXT_DAY, 110.0)]);

        let next = Session {
            start: SESSION.start + NEXT_DAY * 60,
            end: SESSION.end + NEXT_DAY * 60,
            ..SESSION
        };
        let shown = quotes.quotes(Some(&next), next.start, &state());
        assert_eq!(shown.candles.len(), 1);
        assert_eq!(shown.reference, None);
        let shown = quotes.quotes(Some(&SESSION), next.start, &state());
        assert_eq!(shown.candles, []);
        assert_eq!(shown.freshness, MarketDataFreshness::Missing);
    }

    #[test]
    fn freshness_follows_from_the_last_candle() {
        let quotes = series(&[(0, 100.0)]);
        let freshness = |now| {
            quotes
                .quotes(Some(&SESSION), SESSION.start + now, &state())
                .freshness
        };
        assert_eq!(freshness(60), MarketDataFreshness::Fresh);
        assert_eq!(
            freshness(STALE_AFTER_SECONDS + 1),
            MarketDataFreshness::Stale
        );
        // After the close it only matters whether the session is complete.
        let complete = series(&[(270, 100.0)]);
        let later = complete.quotes(Some(&SESSION), SESSION.end + 40_000, &state());
        assert_eq!(later.freshness, MarketDataFreshness::Fresh);
    }

    #[test]
    fn a_stock_without_trades_is_only_stale_without_a_connection() {
        let stock = Series {
            symbol: "2330".into(),
            ..series(&[(0, 100.0)])
        };
        let mut state = state();
        let freshness = |state: &State| {
            let later = SESSION.start + 3600;
            stock.quotes(Some(&SESSION), later, state).freshness
        };
        assert_eq!(freshness(&state), MarketDataFreshness::Fresh);
        state.connection = ConnectionStatus::Reconnecting;
        assert_eq!(freshness(&state), MarketDataFreshness::Stale);
    }

    #[test]
    fn keeps_the_quotes_of_instruments_that_stay() {
        let mut state = state();
        state.select(&["2330".into(), "0050".into()]);
        state.series[1].name = Name::Known("測試".into());
        state.series[2].name = Name::NotFound;
        state.select(&["0050".into(), "2317".into(), "2330".into()]);
        let instruments: Vec<_> = state.series.iter().map(Series::instrument).collect();
        let names: Vec<_> = instruments.iter().map(|known| &*known.name).collect();
        assert_eq!(names, ["加權指數", "0050 找不到", "2317", "測試"]);
        assert_eq!(instruments[3].id, "2330");
    }

    #[test]
    fn waits_longer_after_every_failure() {
        let seconds =
            |failure: Failure, failures| failure.delay(failures).map(|delay| delay.as_secs());
        let delays: Vec<_> = (1..=8)
            .map(|failures| seconds(Failure::Connection, failures).unwrap())
            .collect();
        assert_eq!(delays, [5, 10, 20, 40, 80, 160, 300, 300]);
        assert_eq!(seconds(Failure::Connection, u32::MAX), Some(300));
        let provider = Failure::Provider;
        assert_eq!(
            seconds(provider(MarketProviderStatus::RateLimited), 1),
            Some(60)
        );
        assert_eq!(seconds(provider(MarketProviderStatus::InvalidKey), 1), None);
        assert_eq!(
            seconds(provider(MarketProviderStatus::PlanTooSmall), 1),
            None
        );
    }

    #[test]
    fn tells_failures_apart() {
        let message = |code, text: &str| {
            let text =
                format!(r#"{{"event":"error","code":{code},"data":{{"message":"{text}"}}}}"#);
            parse_message(text.as_bytes()).unwrap()
        };
        for (code, text, status) in [
            (
                1000,
                "Invalid authentication credentials",
                MarketProviderStatus::InvalidKey,
            ),
            (
                1000,
                "Your plan does not support this product type",
                MarketProviderStatus::PlanTooSmall,
            ),
            (
                1001,
                "Subscription limit exceeded",
                MarketProviderStatus::RateLimited,
            ),
            (
                1003,
                "Maximum number of connections reached",
                MarketProviderStatus::RateLimited,
            ),
            (1011, "Internal server error", MarketProviderStatus::Down),
        ] {
            assert_eq!(
                message(code, text),
                Message::Error(Failure::Provider(status))
            );
        }
        let of_status = |status: u32| {
            Failure::from(Error::from_hresult(windows::core::HRESULT(
                (0x8019_0000 | status) as i32,
            )))
        };
        assert_eq!(
            of_status(401),
            Failure::Provider(MarketProviderStatus::InvalidKey)
        );
        assert_eq!(
            of_status(403),
            Failure::Provider(MarketProviderStatus::PlanTooSmall)
        );
        assert_eq!(
            of_status(429),
            Failure::Provider(MarketProviderStatus::RateLimited)
        );
        assert_eq!(
            of_status(502),
            Failure::Provider(MarketProviderStatus::Down)
        );
        assert_eq!(Failure::from(invalid("test")), Failure::Connection);
    }

    #[test]
    fn reads_messages() {
        let message = r#"{"event":"data","data":{"symbol":"IX0001","type":"INDEX",
            "exchange":"TWSE","date":"2026-12-24T09:01:00.000+08:00","open":100,"high":102.5,
            "low":99,"close":101,"volume":5},"id":"x","channel":"candles"}"#;
        let expected = Candle {
            time: SESSION.start + 60,
            high: 102.5,
            low: 99.0,
            close: 101.0,
        };
        assert_eq!(
            parse_message(message.as_bytes()),
            Ok(Message::Candle("IX0001".into(), expected))
        );
        let heartbeat = br#"{"event":"heartbeat","data":{"time":"1"}}"#;
        assert_eq!(parse_message(heartbeat), Ok(Message::Other));
        assert!(parse_message(b"not JSON").is_err());
        let impossible = message.replace("102.5", "50");
        assert!(parse_message(impossible.as_bytes()).is_err());
    }

    #[test]
    fn reads_history_and_reference() {
        let history = br#"{"date":"2026-12-24","symbol":"IX0001","data":[
            {"date":"2026-12-24T09:00:00.000+08:00","open":1,"high":1,"low":1,"close":1}]}"#;
        let (day, candles) = parse_history(history).unwrap();
        assert_eq!(day, Day::at(SESSION.start));
        assert_eq!(candles, [candle(0, 1.0)]);
        let day = Day::at(SESSION.start);
        let reference = |prices: &str| {
            let ticker = format!(r#"{{"date":"2026-12-24","name":"測試"{prices}}}"#);
            let ticker = parse_ticker(ticker.as_bytes()).unwrap();
            assert_eq!(ticker.name.as_deref(), Some("測試"));
            ticker.reference
        };
        assert_eq!(reference(""), None);
        let previous = r#","previousClose":100.5"#;
        assert_eq!(reference(previous), Some((day, 100.5)));
        let both = r#","previousClose":100.5,"referencePrice":98"#;
        assert_eq!(reference(both), Some((day, 98.0)));
        for time in [
            "2026-12-24T09:00:00Z",
            "2026-12-24T24:00:00+08:00",
            "2026-13-01T09:00:00+08:00",
        ] {
            assert_eq!(parse_time(time), None);
        }
    }
}
