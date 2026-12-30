//! Links and buttons of the site 動畫瘋 (ani.gamer.com.tw).

use crate::youtube::split;

const PLAYER: &str = "https://ani.gamer.com.tw/animeVideo.php?sn=";

/// A button that the user has to press before the page goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompt {
    /// Confirms the age rating.
    Agree,
    SkipAd,
    NextEpisode,
}

impl Prompt {
    pub fn text(self) -> &'static str {
        match self {
            Self::Agree => "同意觀賞",
            Self::SkipAd => "跳過廣告",
            Self::NextEpisode => "下一集",
        }
    }
}

/// The page that plays the episode in `text`, which the user copied.
pub fn copied_link(text: &str) -> Option<String> {
    let link = text.trim();
    let address = link.strip_prefix("https://")?;
    let (host, rest) = split(address);
    if host != "ani.gamer.com.tw" {
        return None;
    }
    let query = rest.split('#').next()?.strip_prefix("/animeVideo.php?")?;
    let episode = query.split('&').find_map(|pair| pair.strip_prefix("sn="))?;
    let is_valid = !episode.is_empty() && episode.chars().all(|c| c.is_ascii_digit());
    is_valid.then(|| format!("{PLAYER}{episode}"))
}

pub fn is_player(link: &str) -> bool {
    link.starts_with(PLAYER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_episode_in_a_link() {
        let link = "https://ani.gamer.com.tw/animeVideo.php?sn=12";
        assert_eq!(copied_link(link).as_deref(), Some(link));
        let long = " https://ani.gamer.com.tw/animeVideo.php?a=b&sn=12&c#d\n";
        assert_eq!(copied_link(long).as_deref(), Some(link));
        assert!(is_player(link));
    }

    #[test]
    fn rejects_other_pages() {
        for link in [
            "https://ani.gamer.com.tw/",
            "https://ani.gamer.com.tw/animeRef.php?sn=12",
            "https://ani.gamer.com.tw/animeVideo.php?sn=",
            "https://ani.gamer.com.tw/animeVideo.php?sn=1%20--x",
            "https://ani.gamer.com.tw.example.com/animeVideo.php?sn=12",
            "http://ani.gamer.com.tw/animeVideo.php?sn=12",
        ] {
            assert_eq!(copied_link(link), None, "{link}");
        }
    }
}
