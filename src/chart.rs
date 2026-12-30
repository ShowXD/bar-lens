//! What the market widget shows. Only this module combines the statuses, and it only calculates.
//! See DESIGN.md for the rules.

use crate::quotes::{
    ConnectionStatus, Instrument, MarketDataFreshness, MarketProviderStatus, Quotes,
};
use crate::sessions::{Day, MarketSessionStatus, Session};

/// A minute without trades is normal for some stocks, and the closing auction takes five.
const LONGEST_CONNECTED_SECONDS: i64 = 10 * 60;
/// The chart covers at least this share of the reference in both directions, so that tiny changes
/// do not look like turmoil.
const MINIMUM_RANGE: f64 = 0.002;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trend {
    Up,
    Down,
    /// Also when there is no reference to compare with.
    Neutral,
}

impl Trend {
    fn of(price: f64, reference: Option<f64>) -> Self {
        match reference {
            Some(reference) if price > reference => Self::Up,
            Some(reference) if price < reference => Self::Down,
            _ => Self::Neutral,
        }
    }
}

/// `x` and `y` go from 0 at the top left to 1 at the bottom right of the chart.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub from: Point,
    pub to: Point,
    pub trend: Trend,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Disconnected,
    /// The service, the key, the plan or the rate limit.
    Warning,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub name: String,
    /// The name again for an index, which has no code that people know.
    pub code: String,
    /// `None` without quotes.
    pub price: Option<String>,
    /// `None` without quotes or without a reference.
    pub change: Option<String>,
    pub trend: Trend,
    pub lines: Vec<Line>,
    /// The reference is always in the middle.
    pub has_reference: bool,
    pub note: Option<String>,
    pub icon: Option<Icon>,
    pub is_stale: bool,
    pub is_mock: bool,
}

impl Card {
    pub fn new(
        instrument: &Instrument,
        status: MarketSessionStatus,
        session: Option<&Session>,
        quotes: &Quotes,
    ) -> Self {
        // Before the market opens there may still be quotes of the session before.
        let has_quotes = status != MarketSessionStatus::BeforeOpen
            && quotes.freshness != MarketDataFreshness::Missing;
        let last = quotes.candles.last().filter(|_| has_quotes);
        let last = last.map(|candle| candle.close);
        let trend = last.map_or(Trend::Neutral, |last| Trend::of(last, quotes.reference));
        let change = last.zip(quotes.reference).map(|(last, reference)| {
            let percent = (last - reference).abs() / reference * 100.0;
            match trend {
                Trend::Up => format!("▲ {percent:.2}%"),
                Trend::Down => format!("▼ {percent:.2}%"),
                Trend::Neutral => format!("{percent:.2}%"),
            }
        });
        Self {
            name: instrument.name.to_string(),
            code: if instrument
                .id
                .starts_with(|first: char| first.is_ascii_digit())
            {
                instrument.id.to_string()
            } else {
                instrument.name.to_string()
            },
            price: last.map(|last| price_text(last, instrument.decimals)),
            change,
            trend,
            lines: match session {
                Some(session) if has_quotes => lines(session, quotes),
                _ => Vec::new(),
            },
            has_reference: quotes.reference.is_some(),
            note: match (status, session) {
                (MarketSessionStatus::Holiday, Some(session)) => {
                    let (month, day) = Day::at(session.start).month_and_day();
                    Some(format!("{month}/{day}"))
                }
                (MarketSessionStatus::Holiday, None) => Some("休市".into()),
                (MarketSessionStatus::Unknown, _) => Some("時段未知".into()),
                _ => None,
            },
            icon: match (quotes.provider, quotes.connection) {
                (
                    MarketProviderStatus::Available | MarketProviderStatus::Unknown,
                    ConnectionStatus::Connected,
                ) => None,
                (MarketProviderStatus::Available | MarketProviderStatus::Unknown, _) => {
                    Some(Icon::Disconnected)
                }
                _ => Some(Icon::Warning),
            },
            is_stale: quotes.freshness == MarketDataFreshness::Stale,
            is_mock: quotes.is_mock,
        }
    }

    /// The two lines of text.
    pub fn texts(&self, is_hovered: bool) -> (&str, &str) {
        let price = self.price.as_deref().unwrap_or("—");
        if is_hovered {
            (&self.code, self.change.as_deref().unwrap_or(price))
        } else {
            (&self.name, price)
        }
    }
}

/// Where a text of this size hides the least of the chart, as one of a few places. Stays at
/// `previous` unless another one is much better, so that the text does not jump back and forth.
/// All sizes are shares of the chart, and `taken` are areas with other texts.
pub fn free_place(
    lines: &[Line],
    taken: &[(Point, Point)],
    (width, height): (f64, f64),
    previous: Option<Point>,
) -> Point {
    /// How much further away the places are from each other horizontally.
    const ASPECT: f64 = 3.0;
    const STEPS_PER_LINE: usize = 8;
    let hidden_length = |place: Point| {
        let (right, bottom) = (place.x + width, place.y + height);
        let is_taken = taken.iter().any(|(from, to)| {
            place.x < to.x && right > from.x && place.y < to.y && bottom > from.y
        });
        let hidden = lines.iter().map(|Line { from, to, .. }| {
            let (x, y) = (to.x - from.x, to.y - from.y);
            let steps = (0..STEPS_PER_LINE).filter(|step| {
                let share = (*step as f64 + 0.5) / STEPS_PER_LINE as f64;
                let (x, y) = (from.x + x * share, from.y + y * share);
                (place.x..right).contains(&x) && (place.y..bottom).contains(&y)
            });
            (x * ASPECT).hypot(y) * steps.count() as f64 / STEPS_PER_LINE as f64
        });
        // Longer than any chart.
        hidden.sum::<f64>() + if is_taken { 1000.0 } else { 0.0 }
    };
    // The middle comes first, for charts that leave the choice.
    let places = [0.5, 0.25, 0.75, 0.0, 1.0].into_iter().flat_map(|x| {
        [0.5, 0.0, 1.0].map(|y| Point {
            x: x * (1.0 - width).max(0.0),
            y: y * (1.0 - height).max(0.0),
        })
    });
    let mut best = (f64::INFINITY, Point { x: 0.0, y: 0.0 });
    for place in places {
        let hidden = hidden_length(place);
        if hidden < best.0 {
            best = (hidden, place);
        }
    }
    match previous {
        Some(previous) if hidden_length(previous) * 0.7 <= best.0 => previous,
        _ => best.1,
    }
}

fn price_text(price: f64, decimals: usize) -> String {
    let text = format!("{price:.decimals$}");
    let whole_length = text.find('.').unwrap_or(text.len());
    let mut grouped = String::new();
    for (index, digit) in text.char_indices() {
        if index > 0 && index < whole_length && (whole_length - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// The course of the price. The line changes its color where it crosses the reference and breaks
/// where nothing was traded for long.
fn lines(session: &Session, quotes: &Quotes) -> Vec<Line> {
    let high = quotes.candles.iter().map(|candle| candle.high);
    let low = quotes.candles.iter().map(|candle| candle.low);
    let (high, low) = (high.fold(f64::MIN, f64::max), low.fold(f64::MAX, f64::min));
    let middle = quotes.reference.unwrap_or((high + low) / 2.0);
    let range = (high - middle)
        .max(middle - low)
        .max(middle.abs() * MINIMUM_RANGE);
    let place = |time, price: f64| {
        Some(Point {
            x: session.position(time)?,
            y: 0.5 - (price - middle) / range / 2.0,
        })
    };
    let mut lines = Vec::new();
    for pair in quotes.candles.windows(2) {
        let (earlier, later) = (&pair[0], &pair[1]);
        let (Some(from), Some(to)) = (
            place(earlier.time, earlier.close),
            place(later.time, later.close),
        ) else {
            continue;
        };
        if later.time - earlier.time > LONGEST_CONNECTED_SECONDS {
            continue;
        }
        let trends = [earlier, later].map(|candle| Trend::of(candle.close, quotes.reference));
        match trends {
            [Trend::Up, Trend::Down] | [Trend::Down, Trend::Up] => {
                let share = (0.5 - from.y) / (to.y - from.y);
                let crossing = Point {
                    x: from.x + (to.x - from.x) * share,
                    y: 0.5,
                };
                lines.push(Line {
                    from,
                    to: crossing,
                    trend: trends[0],
                });
                lines.push(Line {
                    from: crossing,
                    to,
                    trend: trends[1],
                });
            }
            // A line that starts at the reference takes the color of where it goes.
            [Trend::Neutral, trend] | [trend, _] => lines.push(Line { from, to, trend }),
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quotes::{Candle, TAIEX};
    use crate::sessions::SessionKind;

    const SESSION: Session = Session {
        kind: SessionKind::Regular,
        // 2026-12-24 09:00 to 13:30 in Taiwan.
        start: 1_798_074_000,
        end: 1_798_090_200,
    };

    /// Quotes at these minutes of the session.
    fn quotes(prices: &[(i64, f64)], reference: Option<f64>) -> Quotes {
        Quotes {
            candles: prices
                .iter()
                .map(|&(minute, price)| Candle {
                    time: SESSION.start + minute * 60,
                    high: price,
                    low: price,
                    close: price,
                })
                .collect(),
            reference,
            connection: ConnectionStatus::Connected,
            freshness: MarketDataFreshness::Fresh,
            provider: MarketProviderStatus::Available,
            is_mock: false,
        }
    }

    #[test]
    fn keeps_texts_off_the_chart() {
        let line = |from: (f64, f64), to: (f64, f64)| Line {
            from: Point {
                x: from.0,
                y: from.1,
            },
            to: Point { x: to.0, y: to.1 },
            trend: Trend::Up,
        };
        let size = (0.4, 0.6);
        let rising = [line((0.0, 1.0), (1.0, 0.0))];
        let falling = [line((0.0, 0.0), (1.0, 1.0))];
        let is_left = |lines, taken: &[_], previous| {
            let place = free_place(lines, taken, size, previous);
            (place.x < 0.2, place.y < 0.2)
        };
        assert_eq!(is_left(&rising, &[], None), (true, true));
        assert_eq!(is_left(&falling, &[], None), (true, false));
        let corner = (Point { x: 0.0, y: 0.8 }, Point { x: 0.3, y: 1.0 });
        assert_eq!(is_left(&falling, &[corner], None), (false, true));

        let middle = Point { x: 0.3, y: 0.2 };
        assert_eq!(free_place(&[], &[], size, None), middle);
        let flat = [line((0.0, 0.5), (1.0, 0.5))];
        assert_eq!(free_place(&flat, &[], size, Some(middle)), middle);
    }

    #[test]
    fn shows_the_price_and_on_hover_the_change() {
        let stock = Instrument {
            id: "2330".into(),
            name: "台積電".into(),
            ..TAIEX
        };
        let texts = |instrument, prices: &[(i64, f64)], reference, is_hovered| {
            let quotes = quotes(prices, reference);
            let status = MarketSessionStatus::Open;
            let card = Card::new(instrument, status, Some(&SESSION), &quotes);
            let (first, second) = card.texts(is_hovered);
            format!("{first} {second}")
        };
        let prices = [(0, 110.0)];
        let reference = Some(100.0);
        assert_eq!(texts(&stock, &prices, reference, false), "台積電 110.00");
        assert_eq!(texts(&stock, &prices, reference, true), "2330 ▲ 10.00%");
        assert_eq!(texts(&TAIEX, &prices, reference, true), "加權指數 ▲ 10.00%");
        assert_eq!(texts(&stock, &prices, None, true), "2330 110.00");
        assert_eq!(texts(&stock, &[], reference, true), "2330 —");
    }

    fn card(status: MarketSessionStatus, quotes: &Quotes) -> Card {
        Card::new(&TAIEX, status, Some(&SESSION), quotes)
    }

    fn close(left: f64, right: f64) -> bool {
        (left - right).abs() < 1e-9
    }

    #[test]
    fn keeps_the_axis_fixed_and_the_reference_in_the_middle() {
        let lines = lines(
            &SESSION,
            &quotes(&[(0, 100.0), (1, 110.0), (2, 105.0)], Some(100.0)),
        );
        assert!(close(lines[0].from.x, 0.0) && close(lines[0].from.y, 0.5));
        // The highest price touches the top; the lower half has the same range.
        assert!(close(lines[0].to.y, 0.0));
        assert!(close(lines[1].to.x, 2.0 / 270.0) && close(lines[1].to.y, 0.25));
    }

    #[test]
    fn keeps_tiny_changes_small() {
        let lines = lines(&SESSION, &quotes(&[(0, 1000.0), (1, 1000.2)], Some(1000.0)));
        assert!(close(lines[0].to.y, 0.45));
    }

    #[test]
    fn changes_the_color_at_the_reference() {
        let lines = lines(&SESSION, &quotes(&[(0, 90.0), (4, 130.0)], Some(100.0)));
        assert_eq!(lines.len(), 2);
        assert_eq!((lines[0].trend, lines[1].trend), (Trend::Down, Trend::Up));
        assert_eq!(lines[0].to, lines[1].from);
        assert!(close(lines[0].to.x, 1.0 / 270.0) && close(lines[0].to.y, 0.5));
    }

    #[test]
    fn colors_lines_that_only_touch_the_reference() {
        let prices = [(0, 100.0), (1, 101.0), (2, 100.0), (3, 100.0), (4, 99.0)];
        let trends: Vec<_> = lines(&SESSION, &quotes(&prices, Some(100.0)))
            .iter()
            .map(|line| line.trend)
            .collect();
        assert_eq!(trends, [Trend::Up, Trend::Up, Trend::Neutral, Trend::Down]);
    }

    #[test]
    fn breaks_the_line_at_gaps() {
        let prices = [(0, 101.0), (1, 102.0), (12, 103.0), (13, 104.0)];
        let lines = lines(&SESSION, &quotes(&prices, Some(100.0)));
        assert_eq!(lines.len(), 2);
        // The closing auction is no gap.
        let auction = quotes(&[(264, 101.0), (270, 102.0)], Some(100.0));
        assert_eq!(super::lines(&SESSION, &auction).len(), 1);
    }

    #[test]
    fn stays_neutral_without_a_reference() {
        let card = card(
            MarketSessionStatus::Open,
            &quotes(&[(0, 100.0), (1, 110.0)], None),
        );
        assert_eq!((card.trend, card.change), (Trend::Neutral, None));
        assert_eq!(card.price.as_deref(), Some("110.00"));
        assert_eq!(card.lines[0].trend, Trend::Neutral);
        assert!(!card.has_reference);
    }

    #[test]
    fn describes_the_change() {
        let change = |price| {
            let quotes = quotes(&[(0, price)], Some(20_000.0));
            card(MarketSessionStatus::Open, &quotes).change.unwrap()
        };
        assert_eq!(change(20_084.0), "▲ 0.42%");
        assert_eq!(change(19_900.0), "▼ 0.50%");
        assert_eq!(change(20_000.0), "0.00%");
    }

    #[test]
    fn groups_digits() {
        assert_eq!(price_text(23_150.2, 2), "23,150.20");
        assert_eq!(price_text(1_234_567.0, 0), "1,234,567");
        assert_eq!(price_text(999.5, 1), "999.5");
    }

    #[test]
    fn follows_the_session_status() {
        let quotes = quotes(&[(0, 100.0), (1, 101.0)], Some(100.0));
        let before = card(MarketSessionStatus::BeforeOpen, &quotes);
        assert_eq!((before.price, before.change), (None, None));
        assert!(before.lines.is_empty() && before.has_reference);
        for (status, note) in [
            (MarketSessionStatus::Open, None),
            (MarketSessionStatus::Closed, None),
            (MarketSessionStatus::Holiday, Some("12/24")),
            (MarketSessionStatus::Unknown, Some("時段未知")),
        ] {
            let card = card(status, &quotes);
            assert_eq!(card.note.as_deref(), note);
            assert_eq!(card.lines.len(), 1);
        }
    }

    #[test]
    fn keeps_the_other_statuses_apart() {
        let mut quotes = quotes(&[(0, 100.0), (1, 101.0)], Some(100.0));
        let look = |quotes: &Quotes| {
            let card = card(MarketSessionStatus::Open, quotes);
            (card.is_stale, card.icon)
        };
        quotes.freshness = MarketDataFreshness::Stale;
        assert_eq!(look(&quotes), (true, None));
        quotes.freshness = MarketDataFreshness::Fresh;
        quotes.connection = ConnectionStatus::Reconnecting;
        assert_eq!(look(&quotes), (false, Some(Icon::Disconnected)));
        quotes.provider = MarketProviderStatus::InvalidKey;
        assert_eq!(look(&quotes), (false, Some(Icon::Warning)));
        quotes.freshness = MarketDataFreshness::Missing;
        assert_eq!(card(MarketSessionStatus::Open, &quotes).price, None);
    }
}
