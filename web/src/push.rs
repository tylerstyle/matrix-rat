//! Notifications while the app is closed (Web Push): the pure half of the page's part
//! (`push_dom` subscribes, the service worker `sw.js` shows what comes).
//!
//! What this browser can do ([`support`]): Chrome, Edge, Firefox and Safari on the
//! desktop and Android have the Push API in the page; iOS and iPadOS have it from 16.4,
//! and only in an app added to the Home Screen, so there the setting says how to get it.
//!
//! A tap on a notification of a push while no page of the app runs opens the app with
//! the notification's tag in the address ([`notice_in_hash`]): the keyed, opaque tag of
//! its room (`notify::room_tag`), never the room itself. The page finds the room whose tag
//! it is with its own key.

use matrix_rat_engine::engine::PushSupport;

/// The address's fragment that names a tapped notification's room by its tag.
pub const NOTICE_HASH: &str = "#notice=";
/// The tag's hex digits (`notify::room_tag`: the first 16 bytes of the HMAC).
const TAG_HEX: usize = 32;
/// The tag's prefix, as `notify::room_tag` writes it.
const ROOM_TAG: &str = "mr-room-";
/// The message type the page sends the service worker with the tag key (or `null`).
pub const KEY_MESSAGE_TYPE: &str = "push-key";
/// The message type of the service worker's word that the browser changed the
/// subscription.
pub const CHANGED_MESSAGE_TYPE: &str = "push-changed";
/// The message type of the service worker's word that it showed a push's notification.
pub const SHOWN_MESSAGE_TYPE: &str = "push-shown";

/// What the page found out about the browser, for [`support`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Browser<'a> {
    /// `navigator.userAgent`.
    pub user_agent: &'a str,
    /// `navigator.maxTouchPoints` (iPadOS says it is a Mac, but has a touch screen).
    pub touch_points: u32,
    /// The page runs as an installed app (`display-mode: standalone`, or
    /// `navigator.standalone` on iOS).
    pub standalone: bool,
    /// The page has everything a push needs: a service worker, `PushManager` and
    /// notifications, in a secure context.
    pub push_api: bool,
}

/// Whether this browser can get pushes while the app is closed, and if not, which
/// reason the setting gives.
pub fn support(browser: &Browser<'_>) -> PushSupport {
    if browser.push_api {
        return PushSupport::Supported;
    }
    if !is_ios(browser.user_agent, browser.touch_points) {
        return PushSupport::Missing;
    }
    match ios_version(browser.user_agent) {
        Some(version) if version < (16, 4) => PushSupport::IosTooOld,
        // On the Home Screen already, and still none: as any other browser without.
        Some(_) | None if browser.standalone => PushSupport::Missing,
        Some(_) | None => PushSupport::IosNotInstalled,
    }
}

/// iPhone, iPod or iPad, also an iPad that says it is a Mac.
pub fn is_ios(user_agent: &str, touch_points: u32) -> bool {
    ["iPhone", "iPad", "iPod"]
        .iter()
        .any(|name| user_agent.contains(name))
        || (user_agent.contains("Macintosh") && touch_points > 1)
}

/// The iOS version in a user agent: `CPU iPhone OS 16_4 like Mac OS X`, or for an iPad
/// that says it is a Mac, Safari's `Version/16.4`.
fn ios_version(user_agent: &str) -> Option<(u32, u32)> {
    let numbers = |text: &str, separator: char| -> Option<(u32, u32)> {
        let mut parts = text.split(separator);
        let major = parts.next()?.parse().ok()?;
        let minor = parts
            .next()
            .and_then(|minor| {
                let digits: String = minor.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().ok()
            })
            .unwrap_or(0);
        Some((major, minor))
    };
    fn digits_at(text: &str) -> &str {
        let end = text
            .find(|c: char| !c.is_ascii_digit() && c != '_' && c != '.')
            .unwrap_or(text.len());
        &text[..end]
    }
    user_agent
        .match_indices(" OS ")
        .find_map(|(at, found)| numbers(digits_at(&user_agent[at + found.len()..]), '_'))
        .or_else(|| {
            let at = user_agent.find("Version/")? + "Version/".len();
            numbers(digits_at(&user_agent[at..]), '.')
        })
}

/// The room tag a tapped notification put into the address (`#notice=<32 hex digits>`),
/// as `notify::room_tag` writes it; `None` for any other fragment.
pub fn notice_in_hash(hash: &str) -> Option<String> {
    let hex = hash.strip_prefix(NOTICE_HASH)?;
    (hex.len() == TAG_HEX && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| format!("{ROOM_TAG}{hex}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::{NOTICE_KEY_BYTES, room_tag};

    const IPHONE_17: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_2_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Mobile/15E148 Safari/604.1";
    const IPHONE_16_3: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 16_3 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.3 Mobile/15E148 Safari/604.1";
    const IPAD_15: &str = "Mozilla/5.0 (iPad; CPU OS 15_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.6 Mobile/15E148 Safari/604.1";
    const IPAD_AS_MAC: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.1 Safari/605.1.15";
    const IPAD_AS_OLD_MAC: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.2 Safari/605.1.15";
    const ANDROID: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Mobile Safari/537.36";

    fn browser(
        user_agent: &str,
        touch_points: u32,
        standalone: bool,
        push_api: bool,
    ) -> Browser<'_> {
        Browser {
            user_agent,
            touch_points,
            standalone,
            push_api,
        }
    }

    #[test]
    fn a_browser_with_the_push_api_is_supported_wherever_it_runs() {
        for user_agent in [ANDROID, IPHONE_17, IPAD_AS_MAC] {
            assert_eq!(
                support(&browser(user_agent, 5, true, true)),
                PushSupport::Supported
            );
        }
    }

    #[test]
    fn ios_without_the_push_api_says_to_add_the_app_to_the_home_screen_or_that_it_is_too_old() {
        // Safari, a tab: 16.4 and later get it on the Home Screen.
        assert_eq!(
            support(&browser(IPHONE_17, 5, false, false)),
            PushSupport::IosNotInstalled
        );
        assert_eq!(
            support(&browser(IPAD_AS_MAC, 5, false, false)),
            PushSupport::IosNotInstalled
        );
        // Before 16.4: none at all, on the Home Screen or not.
        for (user_agent, standalone) in [
            (IPHONE_16_3, false),
            (IPHONE_16_3, true),
            (IPAD_15, false),
            (IPAD_AS_OLD_MAC, false),
        ] {
            assert_eq!(
                support(&browser(user_agent, 5, standalone, false)),
                PushSupport::IosTooOld,
                "{user_agent}"
            );
        }
        // On the Home Screen and still without: nothing more to tell.
        assert_eq!(
            support(&browser(IPHONE_17, 5, true, false)),
            PushSupport::Missing
        );
        // A Mac without a touch screen is a Mac; Android without the API has none.
        assert_eq!(
            support(&browser(IPAD_AS_MAC, 0, false, false)),
            PushSupport::Missing
        );
        assert_eq!(
            support(&browser(ANDROID, 5, false, false)),
            PushSupport::Missing
        );
    }

    #[test]
    fn the_ios_version_is_read_from_the_system_or_from_safaris_version() {
        assert_eq!(ios_version(IPHONE_17), Some((17, 2)));
        assert_eq!(ios_version(IPHONE_16_3), Some((16, 3)));
        assert_eq!(ios_version(IPAD_15), Some((15, 7)));
        assert_eq!(ios_version(IPAD_AS_MAC), Some((17, 1)));
        assert_eq!(
            ios_version("Mozilla/5.0 (iPhone; CPU iPhone OS 16_4 like Mac OS X)"),
            Some((16, 4))
        );
        assert_eq!(
            ios_version("Mozilla/5.0 (iPhone; CPU iPhone OS 18 like Mac OS X)"),
            Some((18, 0))
        );
        assert_eq!(ios_version("no version here"), None);
    }

    #[test]
    fn only_a_room_tag_of_the_right_shape_is_read_from_the_address() {
        let key = [0x42; NOTICE_KEY_BYTES];
        let tag = room_tag(&key, "!room:example.org");
        let hex = tag.strip_prefix(ROOM_TAG).unwrap();
        assert_eq!(notice_in_hash(&format!("#notice={hex}")), Some(tag.clone()));
        for wrong in [
            String::new(),
            "#notice=".to_owned(),
            format!("#notice={}", &hex[1..]),
            format!("#notice={hex}0"),
            format!("#notice={}", hex.to_uppercase()),
            format!("#notice=!room:example.org{}", &hex[17..]),
            format!("#other={hex}"),
            format!("notice={hex}"),
            format!("#notice={hex}&x"),
        ] {
            assert_eq!(notice_in_hash(&wrong), None, "{wrong}");
        }
    }
}
