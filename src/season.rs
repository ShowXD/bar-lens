//! The episodes of this season on 動畫瘋, read from its public home page. See ARCHITECTURE.md for
//! the source.

use std::cmp::Reverse;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::E_INVALIDARG;
use windows::core::{Error, Result};

use crate::anigamer;
use crate::http;
use crate::preview::short_title;

const SERVER: &str = "ani.gamer.com.tw";
const PATH: &str = "/";
const UPDATE_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// The menu has no more identifiers for them. A season has about half as many.
const MAXIMUM_EPISODES: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Episode {
    pub link: String,
    /// For the menu.
    pub text: String,
}

/// The list for the menu, which never waits for it.
#[derive(Default)]
pub struct Season {
    episodes: Vec<Episode>,
    updated: Option<Instant>,
    update: Option<Receiver<Result<Vec<Episode>>>>,
}

impl Season {
    /// Reads the page in the background unless the list is recent.
    pub fn request(&mut self) {
        let is_recent = self
            .updated
            .is_some_and(|updated| updated.elapsed() < UPDATE_INTERVAL);
        if is_recent || self.update.is_some() {
            return;
        }
        let (sender, update) = channel();
        self.update = Some(update);
        std::thread::spawn(move || {
            // Fails when BarLens has ended meanwhile.
            let _ = sender.send(read());
        });
    }

    /// The latest list, or why there is none.
    pub fn episodes(&mut self) -> std::result::Result<&[Episode], &'static str> {
        match self.update.as_ref().map(Receiver::try_recv) {
            Some(Err(TryRecvError::Empty)) if self.episodes.is_empty() => {
                return Err("載入中，請稍後再開啟選單");
            }
            None | Some(Err(TryRecvError::Empty)) => {}
            Some(outcome) => {
                self.update = None;
                match outcome {
                    Ok(Ok(episodes)) => {
                        self.episodes = episodes;
                        self.updated = Some(Instant::now());
                    }
                    // The next menu tries again.
                    Ok(Err(error)) => eprintln!("cannot read the season: {error}"),
                    Err(_) => eprintln!("the thread for the season panicked"),
                }
            }
        }
        if self.episodes.is_empty() {
            return Err("無法取得");
        }
        Ok(&self.episodes)
    }
}

fn read() -> Result<Vec<Episode>> {
    let page = http::get(SERVER, PATH, None)?;
    let episodes = parse(&String::from_utf8_lossy(&page));
    if episodes.is_empty() {
        return Err(Error::new(E_INVALIDARG, "the page has another format"));
    }
    Ok(episodes)
}

/// The page lists the days from the newest to the oldest. Within a day, the episodes are sorted by
/// their views here.
fn parse(page: &str) -> Vec<Episode> {
    let Some((_, list)) = page.split_once("id='blockVideoInSeason'") else {
        return Vec::new();
    };
    let mut days: Vec<&str> = Vec::new();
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
            if !days.contains(&day) {
                days.push(day);
            }
            let text = format!("{day} {}　{number}・{views}", short_title(&name));
            let order = (days.len(), Reverse(view_count(&views)));
            Some((order, Episode { link, text }))
        })
        .collect();
    episodes.sort_by_key(|(order, _)| *order);
    episodes.truncate(MAXIMUM_EPISODES);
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
    fn sorts_by_day_and_views() {
        let episodes = parse(&page(&[
            card("1", "甲", "9481", "01/02"),
            card("2", "乙 &amp; &#039;丙&#039;", "1.5萬", "01/02"),
            card("3", "丁", "300萬", "12/31"),
        ]));
        let texts: Vec<_> = episodes.iter().map(|episode| &*episode.text).collect();
        assert_eq!(
            texts,
            [
                "01/02 乙 & '丙'　第2集・1.5萬",
                "01/02 甲　第2集・9481",
                "12/31 丁　第2集・300萬",
            ]
        );
        assert_eq!(
            episodes[0].link,
            "https://ani.gamer.com.tw/animeVideo.php?sn=2"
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
    fn limits_the_list() {
        let cards = vec![card("1", "甲", "1", "01/02"); MAXIMUM_EPISODES + 1];
        assert_eq!(parse(&page(&cards)).len(), MAXIMUM_EPISODES);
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
            println!("{} {}", episode.link, episode.text);
        }
    }
}
