use crate::youtube::split;

/// The volume a video starts with, in percent. The page only tells it while it shows its controls.
pub const START_VOLUME: u8 = 50;

const HOSTS: [&str; 3] = ["www.twitch.tv", "twitch.tv", "m.twitch.tv"];
/// Twitch's own page for a player without the chat, which would cover the video in a small window.
const PLAYER: &str = "https://player.twitch.tv/?parent=twitch.tv&player=popout";

/// The address that plays the live stream or the recording to which `text` links.
pub fn player_link(text: &str) -> Option<String> {
    let link = text.trim();
    let (host, rest) = split(link);
    if !link.starts_with("https://") || !HOSTS.contains(&host) {
        return None;
    }
    let rest = rest.split('#').next()?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = path.strip_prefix('/')?;
    let path = path.strip_suffix('/').unwrap_or(path);
    let source = if let Some(video) = path.strip_prefix("videos/") {
        let is_valid = !video.is_empty() && video.chars().all(|c| c.is_ascii_digit());
        let start = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("t="))
            .filter(|start| {
                start
                    .chars()
                    .all(|c| c.is_ascii_digit() || "hms".contains(c))
            })
            .map_or(String::new(), |start| format!("&time={start}"));
        is_valid.then(|| format!("video=v{video}{start}"))
    } else {
        let is_valid = !["", "videos"].contains(&path)
            && path.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        is_valid.then(|| format!("channel={path}"))
    }?;
    let volume = f32::from(START_VOLUME) / 100.0;
    Some(format!("{PLAYER}&volume={volume}&{source}"))
}

pub fn is_player(link: &str) -> bool {
    link.starts_with(PLAYER)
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
            let player = player_link(link).unwrap();
            assert_eq!(player, format!("{PLAYER}&volume=0.5&{source}"));
            assert!(is_player(&player));
        }
    }

    #[test]
    fn rejects_everything_else() {
        for text in [
            "",
            "www.twitch.tv/channel",
            "http://www.twitch.tv/channel",
            "https://www.twitch.tv/",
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
            assert_eq!(player_link(text), None, "{text}");
        }
    }
}
