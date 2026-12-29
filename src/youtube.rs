/// Hosts whose pages contain the player that BarLens looks for.
const HOSTS: [&str; 5] = [
    "www.youtube.com",
    "youtube.com",
    "m.youtube.com",
    "music.youtube.com",
    "youtu.be",
];

/// Returns `text` without surrounding whitespace if it is a link to YouTube.
pub fn link(text: &str) -> Option<&str> {
    let link = text.trim();
    let is_single_link = !link.contains(|c: char| c.is_whitespace() || c.is_control());
    (link.starts_with("https://") && is_youtube(link) && is_single_link).then_some(link)
}

/// Splits an address from an address bar, which may leave out the scheme.
pub fn split(address: &str) -> (&str, &str) {
    let address = address.strip_prefix("https://").unwrap_or(address);
    address.split_at(address.find(['/', '?', '#']).unwrap_or(address.len()))
}

pub fn is_youtube(address: &str) -> bool {
    HOSTS.contains(&split(address).0)
}

/// The identifier of the video that `address` shows.
pub fn video_id(address: &str) -> Option<&str> {
    let (host, rest) = split(address);
    if !HOSTS.contains(&host) {
        return None;
    }
    let rest = rest.split('#').next()?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let id = if host == "youtu.be" {
        path.strip_prefix('/')?
    } else if path == "/watch" {
        query.split('&').find_map(|pair| pair.strip_prefix("v="))?
    } else {
        path.strip_prefix("/shorts/")
            .or_else(|| path.strip_prefix("/live/"))?
    };
    let is_valid = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    is_valid.then_some(id)
}

/// The title of the video in the title of a page, a window or a tab. `None` for other pages.
pub fn video_title(title: &str) -> Option<&str> {
    let (title, _) = title.rsplit_once(" - YouTube")?;
    // The number of notifications comes first.
    let title = match title
        .strip_prefix('(')
        .and_then(|rest| rest.split_once(") "))
    {
        Some((count, rest)) if count.trim_end_matches('+').parse::<u32>().is_ok() => rest,
        _ => title,
    };
    let title = title.trim();
    (!title.is_empty()).then_some(title)
}

pub fn link_at(video: &str, position: f64) -> String {
    let seconds = position.max(0.0) as u64;
    // A live stream would start at its beginning instead of now.
    if seconds == 0 {
        return format!("https://www.youtube.com/watch?v={video}");
    }
    format!("https://www.youtube.com/watch?v={video}&t={seconds}s")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_title_of_the_video() {
        assert_eq!(video_title("News - YouTube"), Some("News"));
        assert_eq!(video_title("(3) News - YouTube"), Some("News"));
        assert_eq!(video_title("(99+) News - YouTube"), Some("News"));
        // What a browser adds to the name of a tab.
        assert_eq!(
            video_title("(live) A - B - YouTube - 120 MB"),
            Some("(live) A - B")
        );
        assert_eq!(video_title("YouTube"), None);
        assert_eq!(video_title("(3) YouTube"), None);
        assert_eq!(video_title("News"), None);
    }

    #[test]
    fn accepts_youtube_links() {
        for url in [
            "https://www.youtube.com/watch?v=aqz-KE-bpKQ",
            "https://youtu.be/aqz-KE-bpKQ?t=5",
        ] {
            assert_eq!(link(&format!(" {url}\r\n")), Some(url));
        }
    }

    #[test]
    fn rejects_everything_else_on_the_clipboard() {
        for text in [
            "",
            "some text",
            "www.youtube.com/watch?v=1",
            "http://www.youtube.com/watch?v=1",
            "https://example.com/?u=https://www.youtube.com/watch",
            "https://www.youtube.com@example.com/watch",
            "https://www.youtube.com.example.com/watch",
            "https://youtu.be/1 --load-extension=C:/x",
            "https://youtu.be/1\nhttps://youtu.be/2",
        ] {
            assert_eq!(link(text), None, "{text}");
        }
    }

    #[test]
    fn leaves_out_the_start_of_a_video() {
        assert_eq!(link_at("a", 0.4), "https://www.youtube.com/watch?v=a");
        assert_eq!(link_at("a", 5.9), "https://www.youtube.com/watch?v=a&t=5s");
    }

    #[test]
    fn finds_the_video_in_an_address() {
        for address in [
            "https://www.youtube.com/watch?v=aqz-KE-bpKQ",
            "youtube.com/watch?list=PL1&v=aqz-KE-bpKQ&t=5s",
            "https://youtu.be/aqz-KE-bpKQ?t=5",
            "https://www.youtube.com/shorts/aqz-KE-bpKQ#x",
        ] {
            assert_eq!(video_id(address), Some("aqz-KE-bpKQ"), "{address}");
        }
        for address in [
            "https://www.youtube.com/",
            "https://www.youtube.com/watch?list=PL1",
            "https://www.youtube.com/watch?v=a%22b",
            "https://example.com/watch?v=aqz-KE-bpKQ",
        ] {
            assert_eq!(video_id(address), None, "{address}");
        }
    }
}
