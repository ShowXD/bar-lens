//! The episodes of this season on 動畫瘋, read from its public home page. See ARCHITECTURE.md for
//! the source.

use std::cmp::Reverse;
use std::ops::Range;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_INVALIDARG, HWND};
use windows::core::{Error, Result};

use crate::anigamer;
use crate::http;
use crate::platform::post;
use crate::sessions::Day;

const SERVER: &str = "ani.gamer.com.tw";
const PATH: &str = "/";
const UPDATE_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// While new episodes are expected, and after a failure.
const SHORT_UPDATE_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// When most episodes appear, in minutes of the day in Taiwan.
const RELEASE_TIMES: [Range<i64>; 4] = [
    0..90,
    11 * 60 + 50..12 * 60 + 30,
    20 * 60 + 25..21 * 60,
    22 * 60 + 55..24 * 60,
];
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Episode {
    pub link: String,
    /// The name, here after the day.
    pub text: String,
    /// About the episode, here its number and its views.
    pub detail: String,
}

/// The latest list, which nobody has to wait for.
pub struct Season {
    /// Gets a message after every attempt to read the page.
    window: HWND,
    message: u32,
    episodes: Vec<Episode>,
    updated: Option<Instant>,
    requested: Option<Instant>,
    update: Option<Receiver<Result<Vec<Episode>>>>,
}

impl Season {
    pub fn new(window: HWND, message: u32) -> Self {
        Self {
            window,
            message,
            episodes: Vec::new(),
            updated: None,
            requested: None,
            update: None,
        }
    }

    /// Keeps a list ready. Has to be called regularly.
    pub fn keep_updated(&mut self, now: i64) {
        self.receive();
        let was_just_requested = self
            .requested
            .is_some_and(|requested| requested.elapsed() < SHORT_UPDATE_INTERVAL);
        if !was_just_requested && (self.episodes.is_empty() || is_release_time(now)) {
            self.start_update();
        }
    }

    /// Reads the page in the background unless the list is recent.
    pub fn request(&mut self) {
        let is_recent = self
            .updated
            .is_some_and(|updated| updated.elapsed() < UPDATE_INTERVAL);
        if !is_recent {
            self.start_update();
        }
    }

    fn start_update(&mut self) {
        if self.update.is_some() {
            return;
        }
        self.requested = Some(Instant::now());
        let (sender, update) = channel();
        self.update = Some(update);
        let (window, message) = (self.window.0 as isize, self.message);
        std::thread::spawn(move || {
            // Fails when BarLens has ended meanwhile.
            let _ = sender.send(read());
            post(HWND(window as _), message);
        });
    }

    fn receive(&mut self) {
        let Some(outcome) = self.update.as_ref().map(Receiver::try_recv) else {
            return;
        };
        match outcome {
            Err(TryRecvError::Empty) => return,
            Ok(Ok(episodes)) => {
                self.episodes = episodes;
                self.updated = Some(Instant::now());
            }
            Ok(Err(error)) => eprintln!("cannot read the season: {error}"),
            Err(TryRecvError::Disconnected) => eprintln!("the thread for the season panicked"),
        }
        self.update = None;
    }

    /// The latest list, or why there is none.
    pub fn episodes(&mut self) -> std::result::Result<&[Episode], &'static str> {
        self.receive();
        if !self.episodes.is_empty() {
            Ok(&self.episodes)
        } else if self.update.is_some() {
            Err("載入中…")
        } else {
            Err("無法取得，稍後會自動重試")
        }
    }
}

fn is_release_time(now: i64) -> bool {
    let minute = (now - Day::at(now).time(0)) / 60;
    RELEASE_TIMES.iter().any(|times| times.contains(&minute))
}

fn read() -> Result<Vec<Episode>> {
    let page = http::get(SERVER, PATH, None)?;
    let episodes = parse(&String::from_utf8_lossy(&page));
    if episodes.is_empty() {
        return Err(Error::new(E_INVALIDARG, "the page has another format"));
    }
    Ok(episodes)
}

/// Sorted by the views per episode and then by the number of the episode.
fn parse(page: &str) -> Vec<Episode> {
    let Some((_, list)) = page.split_once("id='blockVideoInSeason'") else {
        return Vec::new();
    };
    let mut episodes: Vec<_> = list
        .split("<div class='newanime-date-area")
        .skip(1)
        // The same series follow again without a day, sorted by their popularity.
        .filter_map(|card| {
            let id = between(card, "href='animeVideo.php?sn=", "'")?;
            let link = anigamer::copied_link(&format!("https://{SERVER}/animeVideo.php?sn={id}"))?;
            let number = text_after(card, "class='anime-episode'")?;
            let name = text_after(card, "class='anime-name'")?;
            let views = text_after(card, "class='anime-watch-number'")?;
            let day = between(card, "class='anime-date-info ", "</span>")?;
            let day = day.rsplit("</svg>").next()?.split('(').next()?.trim();
            let text = format!("{day}　{name}");
            let detail = format!("{number}・{views}");
            let number = episode_number(&number);
            let average = view_count(&views) as f64 / episodes_this_season(number, day);
            let order = Reverse((average as u64, (number * 10.0) as u64));
            Some((order, Episode { link, text, detail }))
        })
        .collect();
    episodes.sort_by_key(|(order, _)| *order);
    episodes.into_iter().map(|(_, episode)| episode).collect()
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(start)?;
    Some(rest.split_once(end)?.0)
}

/// The text of the first paragraph in or at the element with `attribute`.
fn text_after(card: &str, attribute: &str) -> Option<String> {
    let (start, _) = card.split_once(attribute)?;
    // The paragraph itself can have the attribute.
    let element = &card[start.rfind('<')?..];
    let paragraph = &element[element.find("<p")?..];
    let text = between(paragraph, ">", "</p>")?.trim();
    (!text.is_empty()).then(|| decode(text))
}

/// Only what appears in titles.
fn decode(text: &str) -> String {
    [
        ("&#039;", "'"),
        ("&quot;", "\""),
        ("&#91;", "["),
        ("&#93;", "]"),
        ("&nbsp;", " "),
        ("&lt;", "<"),
        ("&gt;", ">"),
        // Last, because the other ones start with it.
        ("&amp;", "&"),
    ]
    .iter()
    .fold(text.into(), |text, (code, character)| {
        text.replace(code, character)
    })
}

/// Reads texts like `第12集` and `第23.5集`. Others, like films, count as 1.
fn episode_number(text: &str) -> f64 {
    let number = text.trim_matches(|character: char| !character.is_ascii_digit());
    number.parse().map_or(1.0, |number: f64| number.max(1.0))
}

/// How many episodes the views belong to. Some series go on counting from earlier seasons, which
/// had 12 episodes or a few more. Of the numbers this leaves, takes the one that fits best to one
/// episode per week since the season began. `day` is like `12/27`.
fn episodes_this_season(number: f64, day: &str) -> f64 {
    if number <= 13.0 {
        return number;
    }
    let (month, day) = day.split_once('/').unwrap_or_default();
    let [month, day] = [month, day].map(|part| part.parse().unwrap_or(1.0_f64));
    let weeks = (((month - 1.0) % 3.0) * 30.0 + day) / 7.0 + 1.0;
    let distance = |episodes: &f64| (episodes - weeks).abs();
    (0..)
        .map(|season| number - 12.0 * f64::from(season))
        .take_while(|episodes| *episodes >= 1.0)
        .min_by(|first, second| distance(first).total_cmp(&distance(second)))
        .unwrap_or(number)
}

/// Reads numbers like `9481` and `254.7萬`. Others count as 0.
fn view_count(text: &str) -> u64 {
    let (number, unit) = match text.strip_suffix('萬') {
        Some(number) => (number, 10_000.0),
        None => (text, 1.0),
    };
    (number.replace(',', "").parse::<f64>().unwrap_or(0.0) * unit) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: &str, name: &str, views: &str, day: &str) -> String {
        format!(
            "<div class='newanime-date-area x' data-animesn='1'>
            <a class='anime-card-block' href='animeVideo.php?sn={id}'>
            <div class='anime-episode'> <img alt='pic-tv'><p>第2集</p> </div>
            <p class='anime-name'>{name}</p>
            <div class='anime-watch-number'> <i>eye</i> <p>{views}</p> </div></a>
            <span class='anime-date-info anime-date-info-block-arrow'> <svg>x</svg>
            {day} (二) </span></div>"
        )
    }

    fn page(cards: &[String]) -> String {
        format!("<div id='blockVideoInSeason'>{}</div>", cards.concat())
    }

    #[test]
    fn sorts_by_views_per_episode() {
        let episodes = parse(&page(&[
            card("1", "甲", "9481", "01/02"),
            card("2", "乙 &amp; &#039;丙&#039;", "1.5萬", "01/02"),
            card("3", "丁", "300萬", "12/31"),
            card("4", "戊", "100萬", "12/31").replace("第2集", "第24集"),
            card("5", "己", "1.5萬", "12/31").replace("第2集", "第1集"),
        ]));
        let texts = episodes.iter();
        let texts: Vec<_> = texts
            .map(|episode| (&*episode.text, &*episode.detail))
            .collect();
        assert_eq!(
            texts,
            [
                ("12/31　丁", "第2集・300萬"),
                ("12/31　戊", "第24集・100萬"),
                ("12/31　己", "第1集・1.5萬"),
                ("01/02　乙 & '丙'", "第2集・1.5萬"),
                ("01/02　甲", "第2集・9481"),
            ]
        );
        assert_eq!(
            episodes[0].link,
            "https://ani.gamer.com.tw/animeVideo.php?sn=3"
        );
    }

    #[test]
    fn leaves_out_what_it_does_not_understand() {
        let no_day = card("2", "乙", "1", "").replace("anime-date-info", "other");
        assert!(parse(&page(&[no_day, card("1x", "甲", "1", "01/02")])).is_empty());
        assert!(parse(&card("1", "甲", "1", "01/02")).is_empty());
        assert!(parse("id='blockVideoInSeason'").is_empty());
    }

    #[test]
    fn knows_when_episodes_appear() {
        let is_release_time = |hour: i64, minute: i64| {
            let day = Day::from_date(2026, 12, 30).unwrap();
            is_release_time(day.time((hour * 60 + minute) * 60))
        };
        for (hour, minute) in [(0, 0), (1, 29), (12, 0), (20, 30), (23, 0), (23, 59)] {
            assert!(is_release_time(hour, minute), "{hour}:{minute}");
        }
        for (hour, minute) in [(1, 30), (11, 49), (12, 30), (21, 0), (22, 54)] {
            assert!(!is_release_time(hour, minute), "{hour}:{minute}");
        }
    }

    #[test]
    fn leaves_out_the_episodes_of_earlier_seasons() {
        for (number, day, expected) in [
            ("第3集", "12/27", 3.0),
            ("第13集", "01/03", 13.0),
            ("第24集", "12/27", 12.0),
            ("第25集", "12/27", 13.0),
            ("第25集", "01/03", 1.0),
            ("第183集", "12/26", 15.0),
            ("第23.5集", "12/26", 11.5),
            ("電影", "12/26", 1.0),
        ] {
            let episodes = episodes_this_season(episode_number(number), day);
            assert_eq!(episodes, expected, "{number} {day}");
        }
    }

    #[test]
    fn reads_view_counts() {
        assert_eq!(view_count("9,481"), 9481);
        assert_eq!(view_count("254.7萬"), 2_547_000);
        assert_eq!(view_count("統計中"), 0);
    }

    /// Run it by hand to find out whether the page still has the expected format.
    #[test]
    #[ignore = "needs the internet"]
    fn reads_the_real_page() {
        for episode in read().unwrap() {
            println!("{} {} {}", episode.link, episode.text, episode.detail);
        }
    }
}
