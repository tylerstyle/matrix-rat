//! The page's own words and checks, apart from the DOM so they are tested natively: the
//! top bar, the address's `?demo`, which links may be opened, where the page may go,
//! where a panic happened.

use matrix_rat_engine::engine::NotificationPermission;

/// The tab's title while the `window_title` setting is off (and before the app's first
/// one): `index.html`'s.
pub const TITLE: &str = "matrix-rat";

/// One page runs the session on an origin (the shell's `lock`): what the others say.
pub const OPEN_ELSEWHERE: &str = "matrix-rat is open in another tab or window. One page \
     at a time runs your session.";
/// The button that takes the session over to this page.
pub const USE_HERE: &str = "Use here";
pub const TAKING_OVER: &str = "Taking over from the other tab or window…";
pub const WAITING: &str = "Waiting for matrix-rat in the other tab or window to stop…";
/// Shown after a few seconds of waiting when the other page may have been frozen in the
/// background (e.g. an installed app on Android).
pub const WAITING_LONG: &str = "matrix-rat is still open in another tab or in the installed \
     app, which may be asleep in the background. Switch to it once, or close it, and this \
     page goes on.";
/// Said by the page that was taken over from, which runs nothing more.
pub const TAKEN_OVER: &str = "matrix-rat was opened in another tab or window; this page \
     stopped.";
pub const NOT_TAKEN_OVER: &str = "The session could not be taken over from the other tab \
     or window.";
/// The browser has Web Locks, but a request failed: the page cannot tell that it is the
/// one page that runs the session, so it does not.
pub const NO_LOCK: &str = "matrix-rat could not make sure that it runs in one tab or window \
     only; this page stopped.";
/// In the bar, where the browser cannot tell the pages apart (no Web Locks).
pub const ONE_TAB: &str = "Open matrix-rat in one tab only";

/// The top bar's text: the name and the version, and for a preview build its commit
/// (`<meta name="preview">`, written by the build: "matrix-rat 1.2.0 · preview 1a2b3c4").
pub fn bar_text(version: &str, preview: Option<&str>) -> String {
    match preview.map(str::trim).filter(|commit| !commit.is_empty()) {
        Some(commit) => format!("matrix-rat {version} · preview {commit}"),
        None => format!("matrix-rat {version}"),
    }
}

/// Whether the address asks for the demo: `?demo` among its parameters (`location.search`,
/// with its `?`).
pub fn wants_demo(search: &str) -> bool {
    search
        .strip_prefix('?')
        .unwrap_or(search)
        .split('&')
        .any(|parameter| parameter == "demo" || parameter.starts_with("demo="))
}

/// Whether a link may be opened in a new tab: only `https:`, `http:` and `mailto:`
/// (§2's table). Anything else (`javascript:`, `data:`, a file's path) is not.
pub fn openable(url: &str) -> bool {
    let Some((scheme, _)) = url.trim_start().split_once(':') else {
        return false;
    };
    ["https", "http", "mailto"]
        .iter()
        .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
}

/// Whether the page itself may go to an address (`OsRequest::Navigate`: a login by the
/// browser, to the account service): only `https:`. The engine has checked that the
/// account service's endpoints are on https; this is the page's own guard.
pub fn navigable(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, rest)| {
        scheme.eq_ignore_ascii_case("https") && rest.starts_with("//")
    })
}

/// What the browser said about notifications: `Notification.permission`, or the answer of
/// `Notification.requestPermission()` (`"granted"`, `"denied"` or `"default"`). Anything
/// else, or nothing, is not an answer: it counts as not asked yet.
pub fn notification_permission(answer: Option<&str>) -> NotificationPermission {
    match answer {
        Some("granted") => NotificationPermission::Granted,
        Some("denied") => NotificationPermission::Denied,
        _ => NotificationPermission::Default,
    }
}

/// The file a panic happened in, without the directories before it: the path of a
/// dependency's file starts with the home directory of whoever built it (as the
/// terminal's panic hook has it, `shell::terminal::place`).
pub fn place(file: &str) -> &str {
    if !file.starts_with('/') {
        return file;
    }
    // `…/registry/src/<index>/<crate>-<version>/src/…`: from the crate on.
    if let Some((_, rest)) = file.split_once("/registry/src/") {
        return rest.split_once('/').map_or(rest, |(_, rest)| rest);
    }
    // `…/git/checkouts/<repository>-<hash>/<revision>/src/…`: from the repository on.
    if let Some((_, rest)) = file.split_once("/git/checkouts/") {
        return rest;
    }
    file.rsplit('/').next().unwrap_or(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_one_page_notes_are_plain_words() {
        for note in [
            OPEN_ELSEWHERE,
            USE_HERE,
            TAKING_OVER,
            WAITING,
            WAITING_LONG,
            TAKEN_OVER,
            NOT_TAKEN_OVER,
            NO_LOCK,
            ONE_TAB,
        ] {
            assert!(!note.is_empty());
            assert!(!note.contains("  "), "{note}");
            for detail in ["http", "@", "mr.", "{"] {
                assert!(!note.contains(detail), "{note}");
            }
        }
    }

    #[test]
    fn the_bar_names_the_version_and_a_previews_commit() {
        assert_eq!(bar_text("1.2.0", None), "matrix-rat 1.2.0");
        assert_eq!(bar_text("1.2.0", Some("")), "matrix-rat 1.2.0");
        assert_eq!(bar_text("1.2.0", Some("  ")), "matrix-rat 1.2.0");
        assert_eq!(
            bar_text("1.2.0", Some("1a2b3c4")),
            "matrix-rat 1.2.0 · preview 1a2b3c4"
        );
    }

    #[test]
    fn the_demo_is_asked_for_by_its_parameter() {
        assert!(wants_demo("?demo"));
        assert!(wants_demo("?demo=1"));
        assert!(wants_demo("?lang=en&demo"));
        assert!(!wants_demo(""));
        assert!(!wants_demo("?"));
        assert!(!wants_demo("?demonstration"));
        assert!(!wants_demo("?code=demo"));
    }

    #[test]
    fn only_web_and_mail_links_are_opened() {
        assert!(openable("https://matrix.org/"));
        assert!(openable("HTTP://example.org"));
        assert!(openable("mailto:someone@example.org"));
        assert!(!openable("javascript:alert(1)"));
        assert!(!openable("data:text/html,x"));
        assert!(!openable("file:///etc/passwd"));
        assert!(!openable("/home/someone/Downloads/a.png"));
        assert!(!openable("matrix:r/room:example.org"));
        assert!(!openable(""));
    }

    #[test]
    fn the_page_goes_only_to_https_addresses() {
        assert!(navigable(
            "https://account.example.org/authorize?client_id=x"
        ));
        assert!(navigable("HTTPS://account.example.org/"));
        assert!(!navigable("http://account.example.org/authorize"));
        assert!(!navigable("javascript:alert(1)"));
        assert!(!navigable("https:alert(1)"));
        assert!(!navigable(" https://account.example.org/"));
        assert!(!navigable("data:text/html,x"));
        assert!(!navigable("//account.example.org/"));
        assert!(!navigable(""));
    }

    #[test]
    fn the_browsers_answer_about_notifications_is_read_as_it_says() {
        assert_eq!(
            notification_permission(Some("granted")),
            NotificationPermission::Granted
        );
        assert_eq!(
            notification_permission(Some("denied")),
            NotificationPermission::Denied
        );
        // Not asked yet, and what is not an answer.
        for answer in [
            Some("default"),
            Some(""),
            Some("GRANTED"),
            Some("prompt"),
            None,
        ] {
            assert_eq!(
                notification_permission(answer),
                NotificationPermission::Default,
                "{answer:?}"
            );
        }
    }

    #[test]
    fn a_panics_place_names_no_home_directory() {
        assert_eq!(place("engine/src/app.rs"), "engine/src/app.rs");
        assert_eq!(
            place(
                "/home/someone/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/matrix-sdk-0.20.0/src/client.rs"
            ),
            "matrix-sdk-0.20.0/src/client.rs"
        );
        assert_eq!(
            place(
                "/home/someone/.cargo/git/checkouts/ratzilla-7e2b124d88432e8b/2f6f7ef/src/backend/dom.rs"
            ),
            "ratzilla-7e2b124d88432e8b/2f6f7ef/src/backend/dom.rs"
        );
        assert_eq!(place("/home/someone/elsewhere/lib.rs"), "lib.rs");
    }
}
