//! The stocks the user wants to see, and the window to enter them.

use std::sync::atomic::AtomicBool;

use crate::input::{self, Form};
use crate::platform;

const SETTING: &str = "Watchlist";
/// The free plan of Fugle allows five subscriptions, and the index needs one.
const MAXIMUM_STOCKS: usize = 4;

/// The codes in the order of the user.
pub fn load() -> Vec<String> {
    // The user can change the settings without this program.
    platform::read_setting(SETTING)
        .and_then(|text| parse(&text).ok())
        .unwrap_or_default()
}

/// Codes like `2330`, `00631L` or `2881A`. Nothing else may get into an address or into JSON.
fn parse(text: &str) -> Result<Vec<String>, String> {
    let mut codes = Vec::new();
    let words = text.split(|letter: char| letter.is_whitespace() || ",，、;；".contains(letter));
    for word in words.filter(|word| !word.is_empty()) {
        let code = word.to_ascii_uppercase();
        if !(4..=6).contains(&code.len())
            || !code.starts_with(|letter: char| letter.is_ascii_digit())
            || !code.bytes().all(|letter| letter.is_ascii_alphanumeric())
        {
            return Err(format!("「{word}」不是股票代號。"));
        }
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    if codes.len() > MAXIMUM_STOCKS {
        return Err(format!("最多只能輸入 {MAXIMUM_STOCKS} 檔股票。"));
    }
    Ok(codes)
}

fn submit(text: Option<&str>) -> Result<(), String> {
    let codes = parse(text.unwrap_or_default())?;
    platform::write_setting(SETTING, &codes.join(" "))
        .map_err(|error| format!("無法儲存自選股票：{error}"))
}

pub fn show_window(on_change: impl FnOnce() + Send + 'static) {
    static IS_OPEN: AtomicBool = AtomicBool::new(false);
    let form = || Form {
        title: "自選股票",
        hint: "輸入股票代號，以空格分隔，最多 4 檔，例如 2330 0050。需要先設定 Fugle 金鑰才會顯示。",
        text: load().join(" "),
        is_secret: false,
        removal: None,
        submit,
    };
    input::show(&IS_OPEN, form, on_change);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_codes_in_the_order_of_the_user() {
        let codes = |text| parse(text).unwrap();
        assert_eq!(
            codes(" 2330  0050\t00631l、2881A "),
            ["2330", "0050", "00631L", "2881A"]
        );
        assert_eq!(codes("2330,2330，0050"), ["2330", "0050"]);
        assert!(codes("  ").is_empty());
    }

    #[test]
    fn rejects_everything_else() {
        for text in [
            "台積電",
            "233",
            "2330123",
            "IX0001",
            "23/0",
            "2330\"",
            "1111 2222 3333 4444 5555",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }
}
