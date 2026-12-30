use crate::youtube::{split, title_before};

/// The volume a video starts with, in percent. The page only tells it while it shows its controls.
pub const START_VOLUME: u8 = 50;

const HOSTS: [&str; 3] = ["www.twitch.tv", "twitch.tv", "m.twitch.tv"];
/// Pages whose address looks like that of a channel.
const OTHER_PAGES: [&str; 13] = [
    "",
    "directory",
    "downloads",
    "drops",
    "friends",
    "inventory",
    "jobs",
    "search",
    "settings",
    "subscriptions",
    "turbo",
    "videos",
    "wallet",
];
/// Twitch's own page for a player without the chat, which would cover the video in a small window.
const PLAYER: &str = "https://player.twitch.tv/?parent=twitch.tv&player=popout";

/// The address that plays the live stream or the recording at `address`.
pub fn video(address: &str) -> Option<String> {
    let (host, rest) = split(address);
    if !HOSTS.contains(&host) {
        return None;
    }
    let path = rest.split(['?', '#']).next()?.strip_prefix('/')?;
    let path = path.strip_suffix('/').unwrap_or(path);
    let source = if let Some(video) = path.strip_prefix("videos/") {
        let is_valid = !video.is_empty() && video.chars().all(|c| c.is_ascii_digit());
        is_valid.then(|| format!("video=v{video}"))
    } else {
        let is_valid = !OTHER_PAGES.contains(&path)
            && path.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        is_valid.then(|| format!("channel={path}"))
    }?;
    let volume = f32::from(START_VOLUME) / 100.0;
    Some(format!("{PLAYER}&volume={volume}&{source}"))
}

/// Like `video`, but starts where the link does.
pub fn copied_link(text: &str) -> Option<String> {
    let link = text.trim();
    let video = link.starts_with("https://").then(|| video(link))??;
    let (_, query) = link.split('#').next()?.split_once('?').unwrap_or_default();
    let start = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("t="))
        .filter(|start| {
            start
                .chars()
                .all(|c| c.is_ascii_digit() || "hms".contains(c))
        });
    Some(match start {
        Some(start) => format!("{video}&time={start}"),
        None => video,
    })
}

pub fn is_player(link: &str) -> bool {
    link.starts_with(PLAYER)
}

/// The title of the recording or the name of the channel. Other pages have such titles, too.
pub fn video_title(title: &str) -> Option<&str> {
    title_before(title, " - Twitch")
}

/// `artist` comes from the media controls. It ends with the login name if that is another one.
pub fn is_channel(name: &str, artist: &str) -> bool {
    artist
        .strip_prefix(name)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(" ("))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_links_into_player_links() {
        for (link, source) in [
            ("https://www.twitch.tv/some_channel", "channel=some_channel"),
            (" https://twitch.tv/Channel1/?x=1#y\r\n", "channel=Channel1"),
            ("https://m.twitch.tv/videos/123", "video=v123"),
            (
                "https://www.twitch.tv/videos/123?filter=all&t=1h2m3s",
                "video=v123&time=1h2m3s",
            ),
            ("https://www.twitch.tv/videos/123?t=1%26x", "video=v123"),
        ] {
            let player = copied_link(link).unwrap();
            assert_eq!(player, format!("{PLAYER}&volume=0.5&{source}"));
            assert!(is_player(&player));
        }
    }

    #[test]
    fn rejects_everything_else_on_the_clipboard() {
        for text in [
            "",
            "www.twitch.tv/channel",
            "http://www.twitch.tv/channel",
            "https://www.twitch.tv/",
            "https://www.twitch.tv/directory",
            "https://www.twitch.tv/videos/",
            "https://www.twitch.tv/videos/12a",
            "https://www.twitch.tv/channel/clip/abc",
            "https://www.twitch.tv/a&muted=true",
            "https://www.twitch.tv/a --load-extension=C:/x",
            "https://www.twitch.tv/a\nhttps://www.twitch.tv/b",
            "https://www.twitch.tv@example.com/channel",
            "https://www.twitch.tv.example.com/channel",
            "https://www.youtube.com/watch?v=1",
        ] {
            assert_eq!(copied_link(text), None, "{text}");
        }
    }

    #[test]
    fn finds_the_video_in_an_address_bar() {
        assert!(video("twitch.tv/channel?x=1").is_some());
        assert!(video("www.twitch.tv/videos/123?t=5s").is_some_and(|v| v.ends_with("=v123")));
        // The channel keeps playing in a corner of these pages.
        assert_eq!(video("twitch.tv/directory/following"), None);
        assert_eq!(video("twitch.tv/channel/about"), None);
    }
}
