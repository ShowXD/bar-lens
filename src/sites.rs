//! What the supported video sites have in common. A video is the link that plays it from its
//! start, or at the live edge.

use crate::{anigamer, twitch, youtube};

/// The link to the video in `text`, which the user copied.
pub fn copied_link(text: &str) -> Option<String> {
    youtube::link(text)
        .map(Into::into)
        .or_else(|| twitch::copied_link(text))
        .or_else(|| anigamer::copied_link(text))
}

/// The video at an address from an address bar.
pub fn video(address: &str) -> Option<String> {
    youtube::video(address).or_else(|| twitch::video(address))
}

/// The title of the video, or the channel of a live stream on Twitch, in the title of a page, a
/// window or a tab.
pub fn title(title: &str) -> Option<&str> {
    youtube::video_title(title).or_else(|| twitch::video_title(title))
}

/// Whether the title of a tab is that of a page without a video.
pub fn is_other_page(tab: &str) -> bool {
    title(tab).is_none() && (tab.contains("YouTube") || tab.contains("Twitch"))
}

pub fn link_at(video: &str, position: f64) -> String {
    let seconds = position.max(0.0) as u64;
    // A live stream would start at its beginning instead of now.
    if seconds == 0 {
        return video.into();
    }
    if twitch::is_player(video) {
        let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
        return format!("{video}&time={hours}h{minutes}m{}s", seconds % 60);
    }
    format!("{video}&t={seconds}s")
}

/// Window titles have repeated spaces collapsed as HTML requires, but media titles do not.
fn collapse_whitespace(title: &str) -> String {
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether the tab or window called `tab` shows the media with this title and artist.
pub fn shows(tab: &str, media_title: &str, artist: &str) -> bool {
    let media_title = collapse_whitespace(media_title);
    let tab = collapse_whitespace(tab);
    (!media_title.is_empty() && tab.contains(&media_title))
        || twitch::video_title(&tab).is_some_and(|channel| twitch::is_channel(channel, artist))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_out_the_start_of_a_video() {
        let video = video("youtube.com/watch?v=a&t=9").unwrap();
        assert_eq!(link_at(&video, 0.4), "https://www.youtube.com/watch?v=a");
        assert_eq!(
            link_at(&video, 5.9),
            "https://www.youtube.com/watch?v=a&t=5s"
        );
    }

    #[test]
    fn starts_a_recording_later() {
        let video = video("twitch.tv/videos/12").unwrap();
        assert!(link_at(&video, 0.0).ends_with("video=v12"));
        assert!(link_at(&video, 3723.9).ends_with("video=v12&time=1h2m3s"));
    }

    #[test]
    fn matches_media_with_tabs() {
        let shows_live = |tab, artist| shows(tab, "Playing a game!", artist);
        assert!(shows("Live news - YouTube", " Live  news\u{3000}", ""));
        assert!(shows("A game - Twitch - 120 MB", "A game", "Name (login)"));
        // The tab of a live stream has the name of the channel instead.
        assert!(shows_live("Name - Twitch", "Name (login)"));
        assert!(shows_live("Name - Twitch - Brave", "Name"));
        assert!(!shows_live("Name - Twitch", "Name2 (login)"));
        assert!(!shows_live("Name - YouTube", "Name"));
        assert!(!shows_live("Browse - Twitch", "Name (login)"));
        assert!(!shows("Name - Twitch", "", ""));
    }

    #[test]
    fn tells_other_pages_apart() {
        assert!(is_other_page("(3) YouTube"));
        assert!(is_other_page("Twitch"));
        assert!(!is_other_page("Name - Twitch"));
        assert!(!is_other_page("News"));
    }
}
