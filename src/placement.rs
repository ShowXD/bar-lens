//! Which taskbars show the widgets and where, as the user chose it.

use crate::layout::{Rect, Side};
use crate::platform;
use crate::taskbar::Screen;

const VIDEO_SETTING: &str = "VideoPlace";
const CHART_SETTING: &str = "ChartPlace";
/// Stored instead of the place of the chart.
const HIDDEN: &str = "hidden";
const SEPARATOR: char = '|';

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The name that Windows gives the monitor, or `None` for whichever is the primary one.
    pub monitor: Option<String>,
    pub side: Side,
}

impl Place {
    const DEFAULT: Self = Self {
        monitor: None,
        side: Side::NotificationArea,
    };

    pub fn load_video() -> Self {
        platform::read_setting(VIDEO_SETTING)
            .and_then(|text| Self::parse(&text))
            .unwrap_or(Self::DEFAULT)
    }

    pub fn save_video(&self) {
        save(VIDEO_SETTING, &self.to_text());
    }

    /// `None` when the user does not want to see the chart.
    pub fn load_chart() -> Option<Self> {
        let text = platform::read_setting(CHART_SETTING).unwrap_or_default();
        (text != HIDDEN).then(|| Self::parse(&text).unwrap_or(Self::DEFAULT))
    }

    pub fn save_chart(place: Option<&Self>) {
        let text = place.map_or_else(|| HIDDEN.into(), Self::to_text);
        save(CHART_SETTING, &text);
    }

    /// Both parts live in one text, so that they cannot get out of step.
    fn to_text(&self) -> String {
        let side = match self.side {
            Side::NotificationArea => "right",
            Side::Left => "left",
        };
        let monitor = self.monitor.as_deref().unwrap_or_default();
        format!("{side}{SEPARATOR}{monitor}")
    }

    fn parse(text: &str) -> Option<Self> {
        let (side, monitor) = text.split_once(SEPARATOR)?;
        Some(Self {
            monitor: (!monitor.is_empty()).then(|| monitor.into()),
            side: match side {
                "right" => Side::NotificationArea,
                "left" => Side::Left,
                _ => return None,
            },
        })
    }
}

fn save(setting: &str, text: &str) {
    if let Err(error) = platform::write_setting(setting, text) {
        eprintln!("cannot save the setting {setting}: {error}");
    }
}

/// Every place on these screens with its text for the menu. The primary screen comes first.
pub fn choices(screens: &[Screen]) -> Vec<(Place, String)> {
    let Some(primary) = screens.iter().find(|screen| screen.is_primary) else {
        return Vec::new();
    };
    let mut others: Vec<_> = screens.iter().filter(|screen| !screen.is_primary).collect();
    others.sort_by_key(|screen| (screen.area.left, screen.area.top));
    let directions: Vec<_> = others
        .iter()
        .map(|screen| direction(&primary.area, &screen.area))
        .collect();
    let mut choices = Vec::from(both_sides(None, "主螢幕", "通知區"));
    for (index, screen) in others.iter().enumerate() {
        let same = |others: &[&str]| {
            others
                .iter()
                .filter(|&&other| other == directions[index])
                .count()
        };
        let name = if same(&directions) > 1 {
            format!("{} {}", directions[index], same(&directions[..=index]))
        } else {
            directions[index].into()
        };
        choices.extend(both_sides(Some(&screen.monitor), &name, "時鐘"));
    }
    choices
}

fn both_sides(monitor: Option<&str>, name: &str, neighbor: &str) -> [(Place, String); 2] {
    [
        (Side::NotificationArea, format!("{name}：{neighbor}左側")),
        (Side::Left, format!("{name}：最左邊")),
    ]
    .map(|(side, text)| {
        let monitor = monitor.map(Into::into);
        (Place { monitor, side }, text)
    })
}

fn direction(primary: &Rect, other: &Rect) -> &'static str {
    if other.right <= primary.left {
        "左邊的螢幕"
    } else if other.left >= primary.right {
        "右邊的螢幕"
    } else if other.bottom <= primary.top {
        "上方的螢幕"
    } else {
        "下方的螢幕"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(monitor: &str, left: i32, top: i32) -> Screen {
        Screen {
            monitor: monitor.into(),
            is_primary: (left, top) == (0, 0),
            area: Rect {
                left,
                top,
                right: left + 1920,
                bottom: top + 1080,
            },
        }
    }

    fn texts(screens: &[Screen]) -> Vec<String> {
        choices(screens).into_iter().map(|(_, text)| text).collect()
    }

    #[test]
    fn reads_what_it_wrote() {
        for monitor in [None, Some(r"\\?\DISPLAY#ABC1234#5&1&0&UID1#{guid}".into())] {
            for side in [Side::NotificationArea, Side::Left] {
                let monitor = monitor.clone();
                let place = Place { monitor, side };
                assert_eq!(Place::parse(&place.to_text()), Some(place));
            }
        }
        assert_eq!(Place::parse("middle|"), None);
        assert_eq!(Place::parse(""), None);
    }

    #[test]
    fn names_screens_by_their_direction() {
        let screens = [
            screen("a", 1920, -2),
            screen("b", 0, 0),
            screen("c", -1920, -6),
        ];
        assert_eq!(
            texts(&screens),
            [
                "主螢幕：通知區左側",
                "主螢幕：最左邊",
                "左邊的螢幕：時鐘左側",
                "左邊的螢幕：最左邊",
                "右邊的螢幕：時鐘左側",
                "右邊的螢幕：最左邊",
            ]
        );
    }

    #[test]
    fn numbers_screens_in_the_same_direction() {
        let screens = [
            screen("a", 3840, 0),
            screen("b", 0, 0),
            screen("c", 1920, 0),
        ];
        let texts = texts(&screens);
        assert_eq!(texts[2], "右邊的螢幕 1：時鐘左側");
        assert_eq!(texts[4], "右邊的螢幕 2：時鐘左側");
        assert_eq!(choices(&screens)[2].0.monitor.as_deref(), Some("c"));
    }
}
