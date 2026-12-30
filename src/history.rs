//! What the user watched last on 動畫瘋, read from the page of the account in the browser of BarLens.
//! Only on request. The titles are private: never log or store them.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_FAIL, HWND};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IUIAutomation, TreeScope_Descendants, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId,
    UIA_DocumentControlTypeId, UIA_HyperlinkControlTypeId, UIA_NamePropertyId,
    UIA_TextControlTypeId, UIA_ValueValuePropertyId,
};
use windows::core::{BSTR, Error, Result};

use crate::anigamer;
use crate::automation::ComApartment;
use crate::browser::{self, Browser, FocusLock};
use crate::platform::post;
use crate::season::Episode;

const PAGE: &str = "https://ani.gamer.com.tw/viewList.php";
/// Where the site sends visitors who have not signed in.
const SIGN_IN_PAGE: &str = "https://user.gamer.com.tw/";
const INTERVAL: Duration = Duration::from_millis(500);
const TIMEOUT: Duration = Duration::from_secs(20);
const MAXIMUM_EPISODES: usize = 10;

/// Reads the page once on a thread of its own.
pub struct HistoryReader {
    /// Dropping it asks the worker to stop.
    stop: Option<Sender<()>>,
    outcome: Receiver<Result<Vec<Episode>>>,
    worker: Option<JoinHandle<()>>,
}

impl HistoryReader {
    /// Starts after `previous` has closed its browser, and posts `message` to `controller` at the
    /// end.
    pub fn start(previous: Option<Self>, controller: HWND, message: u32) -> Self {
        let (stop_sender, stop) = channel();
        let (sender, outcome) = channel();
        let controller = controller.0 as isize;
        let worker = std::thread::spawn(move || {
            drop(previous);
            // Fails when nobody waits any longer.
            let _ = sender.send(read(&stop));
            post(HWND(controller as _), message);
        });
        Self {
            stop: Some(stop_sender),
            outcome,
            worker: Some(worker),
        }
    }

    /// Asks the browser to close without waiting for it.
    pub fn stop(&mut self) {
        self.stop = None;
    }

    /// `None` until the browser has closed, and after `stop`.
    pub fn outcome(&self) -> Option<Result<Vec<Episode>>> {
        self.stop.as_ref()?;
        self.outcome.try_recv().ok()
    }
}

/// Waits for the browser to close, because only one browser can use the profile.
impl Drop for HistoryReader {
    fn drop(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            eprintln!("the thread for the history panicked");
        }
    }
}

fn read(stop: &Receiver<()>) -> Result<Vec<Episode>> {
    let executable = browser::find_default()?;
    let profile = browser::profile_of(&executable)?;
    let wait = |duration| browser::pause(stop, duration);
    let apartment = ComApartment::enter()?;
    let automation = apartment.automation()?;
    let _focus_lock = FocusLock::acquire();
    let browser = Browser::start(&executable, &profile, PAGE, true, &wait)?;
    let start = Instant::now();
    let mut last = Vec::new();
    while start.elapsed() < TIMEOUT {
        wait(INTERVAL)?;
        // Errors are expected while the page loads.
        let Ok(elements) = elements(&automation, browser.window) else {
            continue;
        };
        let page = elements.iter().find(|element| element.is_page);
        if page.is_some_and(|page| page.address.starts_with(SIGN_IN_PAGE)) {
            return Err(Error::new(
                E_FAIL,
                "尚未登入動畫瘋，請從選單的「設定 → 影片瀏覽器」登入。",
            ));
        }
        let episodes = parse(&elements);
        // The browser may not have reported the whole page at first.
        if !episodes.is_empty() && episodes == last {
            return Ok(episodes);
        }
        last = episodes;
    }
    Err(Error::new(E_FAIL, "讀不到觀看紀錄。"))
}

/// A page, a link or a text.
#[derive(Default)]
struct Element {
    class: String,
    text: String,
    address: String,
    is_page: bool,
}

/// In the order of the page.
fn elements(automation: &IUIAutomation, window: HWND) -> Result<Vec<Element>> {
    // SAFETY: `automation` belongs to this thread. A stale window makes the calls fail. Only what
    // the request names is read from the cache.
    unsafe {
        let is_type = |control_type: i32| {
            automation
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(control_type))
        };
        let is_wanted = automation.CreateOrCondition(
            &is_type(UIA_TextControlTypeId.0)?,
            &automation.CreateOrCondition(
                &is_type(UIA_HyperlinkControlTypeId.0)?,
                &is_type(UIA_DocumentControlTypeId.0)?,
            )?,
        )?;
        let request = automation.CreateCacheRequest()?;
        for property in [
            UIA_ClassNamePropertyId,
            UIA_NamePropertyId,
            UIA_ValueValuePropertyId,
            UIA_ControlTypePropertyId,
        ] {
            request.AddProperty(property)?;
        }
        let found = automation.ElementFromHandle(window)?.FindAllBuildCache(
            TreeScope_Descendants,
            &is_wanted,
            &request,
        )?;
        (0..found.Length()?)
            .map(|index| {
                let element = found.GetElement(index)?;
                let text = |text: BSTR| String::from_utf16_lossy(&text);
                let address = element.GetCachedPropertyValue(UIA_ValueValuePropertyId)?;
                Ok(Element {
                    class: text(element.CachedClassName()?),
                    text: text(element.CachedName()?),
                    // Texts have no value.
                    address: BSTR::try_from(&address).map(text).unwrap_or_default(),
                    is_page: element.CachedControlType()? == UIA_DocumentControlTypeId,
                })
            })
            .collect()
    }
}

/// The latest series, each with the episode to go on with.
fn parse(elements: &[Element]) -> Vec<Episode> {
    // Every series begins with a link that covers it.
    let series = elements.chunk_by(|_, next| next.class != "click-area");
    series.filter_map(episode).take(MAXIMUM_EPISODES).collect()
}

fn episode(series: &[Element]) -> Option<Episode> {
    let (watched, rest) = series.split_first()?;
    if watched.class != "click-area" {
        return None;
    }
    let watched = anigamer::copied_link(&watched.address)?;
    let texts = rest.iter().filter(|element| element.class.is_empty());
    let texts: Vec<_> = texts.map(|element| element.text.trim()).collect();
    let progress = texts.iter().position(|text| text.starts_with("觀看至"))?;
    let title = *texts[..progress].first()?;
    let number = *texts.get(progress + 1)?;
    let number = if number.chars().all(|character| character.is_ascii_digit()) {
        format!("第{number}集")
    } else {
        number.into()
    };
    let next = rest
        .iter()
        .find(|element| element.class.starts_with("next-btn"))
        .and_then(|next| anigamer::copied_link(&next.address));
    let (link, detail) = match (texts.contains(&"觀看結束"), next) {
        (false, _) => (watched, format!("續看{number}")),
        (true, Some(next)) => (next, format!("{number}的下一集")),
        (true, None) => (watched, format!("重看{number}")),
    };
    Some(Episode {
        link,
        text: title.into(),
        detail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Element {
        Element {
            text: text.into(),
            ..Default::default()
        }
    }

    fn link(class: &str, episode: &str) -> Element {
        Element {
            class: class.into(),
            address: format!("https://ani.gamer.com.tw/animeVideo.php?sn={episode}"),
            ..Default::default()
        }
    }

    fn series(title: &str, progress: &str, next: Option<&str>) -> Vec<Element> {
        let texts = [title, "觀看至 ", "3", " 集", progress, "close"];
        let mut elements = vec![link("click-area", "1")];
        elements.extend(texts.map(text));
        elements.extend(next.map(|next| link("next-btn round-btn", next)));
        elements.push(link("play-btn round-btn", "1"));
        elements
    }

    #[test]
    fn goes_on_after_a_finished_episode() {
        let elements = [
            vec![text("觀看紀錄"), link("a-mercy-d", "9")],
            series("甲 & 乙", "12:34", Some("2")),
            series("丙", "觀看結束", Some("2")),
            series("丁", "觀看結束", None),
        ];
        let elements: Vec<_> = elements.into_iter().flatten().collect();
        let episodes = parse(&elements);
        let found: Vec<_> = episodes
            .iter()
            .map(|episode| (&*episode.text, &*episode.detail, &episode.link[43..]))
            .collect();
        assert_eq!(
            found,
            [
                ("甲 & 乙", "續看第3集", "1"),
                ("丙", "第3集的下一集", "2"),
                ("丁", "重看第3集", "1"),
            ]
        );
    }

    #[test]
    fn leaves_out_what_it_does_not_understand() {
        let mut elsewhere = series("甲", "12:34", None);
        elsewhere[0].address = "https://example.com/animeVideo.php?sn=1".into();
        // Empty places on the page.
        let blank = vec![Element {
            class: "click-area".into(),
            ..Default::default()
        }];
        let cut = vec![link("click-area", "1"), text("乙"), text("觀看至 ")];
        let elements: Vec<_> = [elsewhere, blank, cut].into_iter().flatten().collect();
        assert!(parse(&elements).is_empty());
        assert!(parse(&[]).is_empty());
    }

    #[test]
    fn limits_the_list() {
        let all: Vec<_> = (0..MAXIMUM_EPISODES + 2)
            .flat_map(|_| series("甲", "12:34", None))
            .collect();
        assert_eq!(parse(&all).len(), MAXIMUM_EPISODES);
    }
}
