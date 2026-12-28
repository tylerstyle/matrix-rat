//! The page's own words and checks, apart from the DOM so they are tested natively: the
//! top bar, the address's `?demo`, which links may be opened, where the page may go,
//! where a panic happened.

use matrix_rat_engine::engine::crash::{self, CrashPart};
use matrix_rat_engine::engine::{
    ColorScheme, HeldEvents, MatrixEvent, NotificationPermission, PageColors, Platform, ReloadLoses,
};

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
     app, which may be asleep in the background. Switch to it once, or close it.";
/// Shown when waiting for the other tab's worker hits the bounded timeout (`A1-8`).
pub const WAITING_TIMED_OUT: &str = "The other tab or window did not release the session in \
     time. Close it or switch to it, then try again.";
pub const RETRY: &str = "Retry";
pub const CANCEL: &str = "Cancel";
/// Shown when the user cancels a timed-out takeover (`L2`): plain stopped state with Reload.
pub const TAKEOVER_CANCELLED: &str = "Takeover cancelled; this page stopped. Reload to try again.";
/// Said by the page that was taken over from, which runs nothing more.
pub const TAKEN_OVER: &str = "matrix-rat was opened in another tab or window; this page \
     stopped. Reload to use it here.";
/// Said by a frozen tab when it resumes after another tab took over the session (`H1`).
pub const MOVED_TO_ANOTHER_TAB: &str =
    "This session moved to another tab; this page stopped. Reload to use it here.";
/// Whether a stopped page that says `text` had its session taken by another tab: then the tap
/// on its Reload takes it back, and the start asks nothing ([`OPEN_ELSEWHERE`]).
pub fn reload_takes_back(text: &str) -> bool {
    // What is lost may follow ([`with_what_is_lost`]).
    [TAKEN_OVER, MOVED_TO_ANOTHER_TAB]
        .iter()
        .any(|said| text.starts_with(said))
}
/// Said by a page that was frozen in the middle of its work and still has the session, for
/// the moment until it loads again: what it was about to store was refused, so it does not
/// run on.
pub const LOADING_AGAIN: &str = "The browser put this page to sleep in the middle of its \
     work. Loading it again…";
/// And where it does not load again by itself: it just did, more than once, or something
/// would be lost ([`reload_to_continue`]).
pub const RELOAD_TO_CONTINUE: &str = "The browser put this page to sleep in the middle of its \
     work. Reload to continue.";

/// [`RELOAD_TO_CONTINUE`], with what is lost then ([`with_what_is_lost`]).
pub fn reload_to_continue(loses: ReloadLoses) -> String {
    with_what_is_lost(RELOAD_TO_CONTINUE, loses)
}

/// What a stopped page `said`, and what is to be done before its Reload or again after it,
/// for what is lost then.
pub fn with_what_is_lost(said: &str, loses: ReloadLoses) -> String {
    let ReloadLoses {
        files,
        recovery_key,
        message,
        begun_chat,
        kept_chat,
        archive,
        edit,
    } = loses;
    let again = [
        // The one thing that can still be saved, and by the button beside this.
        (
            begun_chat,
            "The message you began for a new chat is stored nowhere: take it along with \
             “Copy unsent draft”, or write it again.",
        ),
        // (The button has one text, and that of a new chat goes first.)
        (
            edit && !begun_chat,
            "The message you were editing is not changed yet: take your text along with \
             “Copy unsent draft”, or edit it again.",
        ),
        (
            edit && begun_chat,
            "The message you were editing has to be edited again.",
        ),
        (
            kept_chat,
            "The message you began for a new chat has to be written again.",
        ),
        (
            files,
            "Files or a recording that were not sent have to be added again.",
        ),
        (
            recovery_key,
            "If you did not save your new recovery key, make a new one: open Settings, then \
             Key backup.",
        ),
        (
            message,
            "Then look in the chat whether your last message was sent.",
        ),
        (archive, "The room's archive has to be made again."),
    ];
    let lost = again.into_iter().filter(|(lost, _)| *lost);
    std::iter::once(said)
        .chain(lost.map(|(_, sentence)| sentence))
        .collect::<Vec<_>>()
        .join(" ")
}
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
/// (docs/developers/WEB-PHASE-2.md §2). Anything else (`javascript:`, `data:`, a file's
/// path) is not.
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

/// The file a panic happened in, without the directories before it: delegates to the
/// engine's centralized sanitizer (`crash::place`, `A7-4`) so terminal and browser share
/// identical stripping of registry, git checkouts, `/build/source/`, `/nix/store/<hash>-`,
/// and home directories.
pub fn place(file: &str) -> &str {
    crash::place(file)
}

/// The page's custom properties (style.css) for a theme's colours, each as CSS writes it;
/// `None` for one the theme leaves to the page.
pub fn color_properties(colors: PageColors) -> [(&'static str, Option<String>); 9] {
    [
        ("--mr-bg", colors.bg),
        ("--mr-surface", colors.surface),
        ("--mr-surface-high", colors.surface_high),
        ("--mr-fg", colors.fg),
        ("--mr-muted", colors.muted),
        ("--mr-outline", colors.outline),
        ("--mr-primary", colors.primary),
        ("--mr-on-primary", colors.on_primary),
        ("--mr-accent", colors.accent),
    ]
    .map(|(name, rgb)| (name, rgb.map(css_color)))
}

/// A colour as CSS and `early.js` read it.
pub fn css_color([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Where the page keeps the colours it starts with next time while the system is in
/// `scheme` ([`kept_colors`]).
pub fn kept_colors_key(scheme: ColorScheme) -> &'static str {
    match scheme {
        ColorScheme::Dark => "mr.page_colors.dark",
        ColorScheme::Light => "mr.page_colors.light",
    }
}

/// A theme's colours for the page's next start, which `early.js` reads before anything is
/// painted: whether it is `dark` or `light`, then its [`color_properties`] in their order,
/// with `-` for what it leaves to the page.
pub fn kept_colors(colors: PageColors) -> String {
    let look = match colors.is_light() {
        Some(true) => "light",
        Some(false) => "dark",
        None => "-",
    };
    color_properties(colors)
        .into_iter()
        .fold(look.to_owned(), |kept, (_, color)| {
            kept + " " + color.as_deref().unwrap_or("-")
        })
}

/// Formats the sanitized local crash note saved to `localStorage` (`mr.crash_note`) and
/// shown on `#overlay` when Rust panics in the browser Wasm module.
pub fn format_crash_note(
    build_meta: Option<&str>,
    file: Option<&str>,
    line: Option<u32>,
    unix_secs: Option<u64>,
) -> String {
    crash::format_note(
        Platform::Browser,
        CrashPart::WebShell,
        build_meta,
        Some("wasm32-unknown-unknown"),
        file,
        line,
        unix_secs,
    )
}

/// Claims the first-panic latch on `flag`, returning `true` only on the first panic of a
/// run so secondary/re-entrant panics never overwrite the original crash note, while
/// keeping the latch separate from `STOPPED` (a failed start sets `STOPPED` before a
/// worker-shutdown panic can happen, Browser N1).
pub fn claim_first_panic(flag: &std::sync::atomic::AtomicBool) -> bool {
    !flag.swap(true, std::sync::atomic::Ordering::SeqCst)
}

/// What the Rust panic hook does with a panic, once the safe teardown and the release of the
/// Web Locks have run: those always do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanicReport {
    /// The first crash of this page: a crash note, a count towards `mr.crash_loop`, a line.
    Record,
    /// A task left over in a page that had stopped as it should (the session went to another
    /// tab, or the app was closed): one line, and nothing is recorded.
    LeftOver,
    /// The page was refused a write while it was frozen, and the SDK did not get over it:
    /// no crash of the app's. The page loads again, as it does without a panic: one line,
    /// and nothing is recorded.
    LoadAgain,
    /// Not the first one: nothing more is said.
    Ignore,
}

/// Decides what is done with a panic (symmetric first-note-wins across Rust and JS, Browser
/// N4): only the first of a page is told of, whichever way, and none after a JS trap that
/// already marked `#overlay[data-crash-recorded="1"]`. `flag` is the latch of the first one,
/// `refused` whether the gate before the stores refused the frozen page something.
pub fn panic_report(
    flag: &std::sync::atomic::AtomicBool,
    already_recorded_in_dom: bool,
    ended_well: bool,
    refused: bool,
) -> PanicReport {
    let first = claim_first_panic(flag);
    if !first || already_recorded_in_dom {
        PanicReport::Ignore
    } else if ended_well {
        PanicReport::LeftOver
    } else if refused {
        PanicReport::LoadAgain
    } else {
        PanicReport::Record
    }
}

/// The console's line for a panic at `file` and `line`, where the panic says where it was.
pub fn panic_line(report: PanicReport, file: Option<&str>, line: Option<u32>) -> Option<String> {
    let what = match report {
        PanicReport::Record => "stopped by a panic",
        PanicReport::LeftOver => "this page had stopped before; a task left over panicked",
        PanicReport::LoadAgain => {
            "a write was refused while the page was frozen, and a task panicked over it"
        }
        PanicReport::Ignore => return None,
    };
    Some(match (file, line) {
        (Some(file), Some(line)) => format!("{what} at {}:{line}", place(file)),
        _ => what.to_owned(),
    })
}

/// Whether `#overlay-reset-cache` should be offered for a runtime crash (`L5`): only for
/// non-demo runs that actually have a saved session and writable `sessionStorage`.
pub const fn can_offer_cache_reset(
    demo: bool,
    has_saved_session: bool,
    session_storage_writable: bool,
) -> bool {
    !demo && has_saved_session && session_storage_writable
}

/// Validates a raw `mr.crash_note` string read from `localStorage` at startup.
/// Returns `(valid_note, should_remove)`: when a value was present in `localStorage` but
/// failed [`crash::CrashNote::parse`], `should_remove` is `true` so corrupt or tampered
/// notes are cleaned up rather than lingering forever (`#19`).
pub fn classify_stored_crash_note(raw: Option<String>) -> (Option<String>, bool) {
    match raw {
        None => (None, false),
        Some(text) if crash::CrashNote::parse(&text).is_some() => (Some(text), false),
        Some(_) => (None, true),
    }
}

/// Minimum interval between sync nudges on return from background (`visibilitychange`,
/// `online`, non-persisted `pageshow`), in milliseconds.
pub const MIN_SYNC_NUDGE_INTERVAL_MS: f64 = 2000.0;

/// Rate-limiter for sync nudges so rapid visibility/online bursts trigger at most one
/// worker nudge every [`MIN_SYNC_NUDGE_INTERVAL_MS`] ms.
#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub struct SyncNudgeGate {
    last_ms: Option<f64>,
}

impl SyncNudgeGate {
    /// Returns `true` on the first return or once at least [`MIN_SYNC_NUDGE_INTERVAL_MS`]
    /// has elapsed since the previous nudge, updating `last_ms`. Non-finite, negative, or
    /// backwards timestamps return `false`.
    pub fn should_nudge(&mut self, now_ms: f64) -> bool {
        if !now_ms.is_finite() || now_ms < 0.0 {
            return false;
        }
        match self.last_ms {
            None => {
                self.last_ms = Some(now_ms);
                true
            }
            Some(last) if now_ms >= last && (now_ms - last) >= MIN_SYNC_NUDGE_INTERVAL_MS => {
                self.last_ms = Some(now_ms);
                true
            }
            Some(_) => false,
        }
    }
}

/// Computes the target Badging API count (`0` means `clearAppBadge()`, `> 0` means
/// `setAppBadge(count)`), matching the tab title's unread count when `window_title_on`
/// is enabled and clearing whenever `logged_out` or `!window_title_on`.
pub const fn badge_count(window_title_on: bool, unread_count: u32, logged_out: bool) -> u32 {
    if logged_out || !window_title_on {
        0
    } else {
        unread_count
    }
}

/// Tracks the last count sent to `navigator.setAppBadge` / `navigator.clearAppBadge` so
/// steady frames make zero JS/DOM calls.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadgeSync {
    last_sent: Option<u32>,
}

impl BadgeSync {
    /// Returns `Some(count)` only when the target badge count changed (`Some(0)` ->
    /// `clearAppBadge()`, `Some(n)` -> `setAppBadge(n)`).
    pub fn update(
        &mut self,
        window_title_on: bool,
        unread_count: u32,
        logged_out: bool,
    ) -> Option<u32> {
        let next = badge_count(window_title_on, unread_count, logged_out);
        if self.last_sent == Some(next) {
            None
        } else {
            self.last_sent = Some(next);
            Some(next)
        }
    }

    /// Marks the badge cleared (`0`) and returns `true` if `clearAppBadge()` needs to run.
    pub fn clear(&mut self) -> bool {
        if self.last_sent == Some(0) {
            false
        } else {
            self.last_sent = Some(0);
            true
        }
    }

    /// The badge was set by someone else (the service worker, for a push): the next
    /// [`Self::update`] writes the page's own count again, also a 0, which clears it.
    pub fn forget(&mut self) {
        self.last_sent = None;
    }
}

/// Maximum ready channel events pulled into [`HeldEvents`] per browser turn before applying.
pub const MATRIX_DRAIN_MAX: usize = 256;
/// Maximum coalesced [`MatrixEvent`]s applied in a single synchronous browser batch.
pub const MATRIX_BATCH_MAX: usize = 32;
/// Time budget (ms) for a synchronous browser [`MatrixEvent`] batch before yielding to rAF.
pub const MATRIX_BATCH_BUDGET_MS: f64 = 5.0;

/// Whether `event` ends the active session and requires tearing down session-owned DOM
/// state (audio, video, recording, avatars, pictures, bitmaps, badge) before applying.
pub fn is_session_ended(event: &MatrixEvent) -> bool {
    matches!(
        event,
        MatrixEvent::LoggedOut
            | MatrixEvent::NeedLogin { .. }
            | MatrixEvent::Blocked { .. }
            | MatrixEvent::NeedReauth { .. }
            | MatrixEvent::WorkerCrashed
            | MatrixEvent::WorkerNeedsRestart
    )
}

/// Whether `event` says that nobody is logged in here any more: a logout, and a start
/// that finds no session (or one the server ended, which counts as none). What the login
/// left outside the page goes then: its notifications, and the room that a reload opens
/// again. Not at the other ends of a session ([`is_session_ended`]): the same login goes on
/// after them.
pub fn nobody_logged_in(event: &MatrixEvent) -> bool {
    matches!(
        event,
        MatrixEvent::LoggedOut | MatrixEvent::NeedLogin { .. }
    )
}

/// Whether the session's end at `event` also forgets what was being written (the copy
/// the stopped page offers with "Copy unsent draft"). Not when the worker crashed or
/// must start again: the page stops right after, and what was being written is then all
/// the user can take from it.
pub fn session_end_clears_unsent_draft(event: &MatrixEvent) -> bool {
    is_session_ended(event)
        && !matches!(
            event,
            MatrixEvent::WorkerCrashed | MatrixEvent::WorkerNeedsRestart
        )
}

/// Applies up to [`MATRIX_BATCH_MAX`] coalesced events from `held` within `budget_ms`
/// (always at least one when non-empty), keeping session boundaries isolated as single-event
/// batches. `apply` returns `true` to stop the batch early (e.g. `app.should_quit()`).
pub fn apply_matrix_batch(
    held: &mut HeldEvents,
    now_ms: impl Fn() -> f64,
    budget_ms: f64,
    mut apply: impl FnMut(MatrixEvent) -> bool,
) -> usize {
    let Some(first) = held.pop() else {
        return 0;
    };
    let isolated = HeldEvents::is_session_boundary(&first);
    let started = now_ms();
    let stop = apply(first);
    let mut applied = 1;
    if isolated || stop {
        return applied;
    }
    while applied < MATRIX_BATCH_MAX {
        if now_ms() - started >= budget_ms {
            break;
        }
        if held.peek().is_none_or(HeldEvents::is_session_boundary) {
            break;
        }
        let Some(event) = held.pop() else {
            break;
        };
        let stop = apply(event);
        applied += 1;
        if stop {
            break;
        }
    }
    applied
}

/// Parses `<meta name="syntaxes" content="syntaxes-<16hex>.packdump sha384-..." />`
/// into `(relative_path, sri_integrity)`, rejecting anything outside the expected shape.
pub fn parse_syntaxes_meta(raw: &str) -> Option<(&str, &str)> {
    let mut parts = raw.split_ascii_whitespace();
    let path = parts.next()?;
    let integrity = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let hex = path.strip_prefix("syntaxes-")?.strip_suffix(".packdump")?;
    if hex.len() != 16 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let digest = integrity.strip_prefix("sha384-")?;
    if digest.is_empty()
        || digest.len() > 128
        || !digest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    {
        return None;
    }
    Some((path, integrity))
}

/// Lifecycle state for lazily fetching `syntaxes-<hash>.packdump` in the browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntaxFetchState {
    Idle,
    Loading,
    /// Fetch rejected (network / offline / transient SRI failure): retry once on reconnect.
    FailedOffline,
    /// HTTP non-ok status, redirect, invalid size, or corrupt packdump: stop for the page.
    FailedPermanent,
    Loaded,
}

/// Outcome of a single lazy syntax-pack fetch + install attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntaxFetchOutcome {
    Installed,
    NetworkError,
    InvalidResponse,
}

/// Maps a fetch outcome to the next [`SyntaxFetchState`]: only network/offline errors
/// transition to [`SyntaxFetchState::FailedOffline`] so permanent errors never re-fetch
/// 334 KiB on every reconnect.
pub fn syntax_state_after_fetch(outcome: SyntaxFetchOutcome) -> SyntaxFetchState {
    match outcome {
        SyntaxFetchOutcome::Installed => SyntaxFetchState::Loaded,
        SyntaxFetchOutcome::NetworkError => SyntaxFetchState::FailedOffline,
        SyntaxFetchOutcome::InvalidResponse => SyntaxFetchState::FailedPermanent,
    }
}

/// Whether a sync reconnect should retry fetching the lazy syntax pack.
pub fn syntax_should_retry_on_reconnect(state: SyntaxFetchState) -> bool {
    state == SyntaxFetchState::FailedOffline
}

/// Desired browser `history` / overlay action emitted by [`OverlayHistory`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryAction {
    None,
    /// Push the single overlay sentinel entry (`history.pushState({ mrOverlay: 1 }, "")`).
    PushSentinel,
    /// Pop the sentinel we previously pushed (`history.back()`).
    PopSentinel,
    /// Dismiss the topmost overlay via the same `Esc` path.
    DismissOverlay,
}

/// Single-sentinel state machine bridging dismissible overlays and Android Back
/// (`history.pushState` / `popstate`). Keeps sentinel depth strictly `<= 1` and ignores
/// synthetic `popstate` events emitted by our own [`HistoryAction::PopSentinel`] cleanup.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayHistory {
    sentinel_pushed: bool,
    pending_backs: u32,
    deferred_push: bool,
    push_failed: bool,
    disabled: bool,
}

impl OverlayHistory {
    /// Current sentinel depth (`0` or `1`; strictly `<= 1`).
    pub const fn depth(&self) -> u8 {
        if self.sentinel_pushed { 1 } else { 0 }
    }

    /// Whether overlay Back handling has been disabled (on shell stop or page reload).
    pub const fn is_disabled(&self) -> bool {
        self.disabled
    }

    /// Synchronizes sentinel state with whether any dismissible overlay is currently open.
    pub fn sync(&mut self, overlay_open: bool) -> HistoryAction {
        if self.disabled {
            return HistoryAction::None;
        }
        if overlay_open {
            if self.sentinel_pushed || self.push_failed {
                return HistoryAction::None;
            }
            if self.pending_backs > 0 {
                // Wait for the in-flight `history.back()` popstate before pushing again so
                // it cannot pop the newly pushed sentinel.
                self.deferred_push = true;
                return HistoryAction::None;
            }
            self.sentinel_pushed = true;
            return HistoryAction::PushSentinel;
        }
        self.push_failed = false;
        self.deferred_push = false;
        if self.sentinel_pushed {
            self.sentinel_pushed = false;
            self.pending_backs = self.pending_backs.saturating_add(1);
            return HistoryAction::PopSentinel;
        }
        HistoryAction::None
    }

    /// Handles a browser `popstate` event (`is_sentinel_state` is `true` when
    /// `event.state.mrOverlay === 1`).
    pub fn on_popstate(&mut self, is_sentinel_state: bool) -> HistoryAction {
        if self.disabled {
            return HistoryAction::None;
        }
        if self.pending_backs > 0 {
            self.pending_backs -= 1;
            if self.pending_backs == 0 && self.deferred_push {
                self.deferred_push = false;
                if !self.push_failed {
                    self.sentinel_pushed = true;
                    return HistoryAction::PushSentinel;
                }
            }
            return HistoryAction::None;
        }
        if self.sentinel_pushed && !is_sentinel_state {
            self.sentinel_pushed = false;
            return HistoryAction::DismissOverlay;
        }
        if !self.sentinel_pushed && is_sentinel_state {
            // Forward onto a previously popped sentinel: step back off it so a later
            // overlay never stacks a second sentinel on top.
            self.pending_backs = self.pending_backs.saturating_add(1);
            return HistoryAction::PopSentinel;
        }
        HistoryAction::None
    }

    /// Records that `history.pushState` threw or was unavailable so we stop retrying
    /// until all overlays close.
    pub fn on_push_failed(&mut self) {
        self.sentinel_pushed = false;
        self.push_failed = true;
    }

    /// Records that `history.back()` threw synchronously so `pending_backs` does not
    /// swallow a future real Back press.
    pub fn on_back_failed(&mut self) {
        self.pending_backs = self.pending_backs.saturating_sub(1);
        if self.pending_backs == 0 {
            self.deferred_push = false;
        }
    }

    /// Disables further history transitions (on shell stop, takeover, or page reload).
    pub fn disable(&mut self) {
        self.disabled = true;
        self.deferred_push = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page stopped by a worker that crashed or must start again still offers what was
    /// being written; a session that ended otherwise (a logout, a login needed) forgets
    /// it with the session.
    #[test]
    fn a_page_stopped_by_its_worker_keeps_the_unsent_draft() {
        for stops in [MatrixEvent::WorkerCrashed, MatrixEvent::WorkerNeedsRestart] {
            assert!(is_session_ended(&stops));
            assert!(!session_end_clears_unsent_draft(&stops), "{stops:?}");
        }
        for ends in [
            MatrixEvent::LoggedOut,
            MatrixEvent::NeedLogin { reason: None },
        ] {
            assert!(session_end_clears_unsent_draft(&ends), "{ends:?}");
        }
        assert!(!session_end_clears_unsent_draft(
            &MatrixEvent::ActionFailed(String::new())
        ));
    }

    /// A page whose worker stopped still has its login. (So have one that asks to log in
    /// again and one that could not open its session: `web/check/smoke.mjs`, the part
    /// "session-end".)
    #[test]
    fn only_a_logout_and_a_start_without_a_session_end_the_login() {
        for gone in [
            MatrixEvent::LoggedOut,
            MatrixEvent::NeedLogin { reason: None },
        ] {
            assert!(
                is_session_ended(&gone) && nobody_logged_in(&gone),
                "{gone:?}"
            );
        }
        for goes_on in [MatrixEvent::WorkerCrashed, MatrixEvent::WorkerNeedsRestart] {
            assert!(is_session_ended(&goes_on), "{goes_on:?}");
            assert!(!nobody_logged_in(&goes_on), "{goes_on:?}");
        }
    }

    /// `web/tools/test_tools.py` runs `early.js` on lines of this form.
    #[test]
    fn the_colours_for_the_next_start_are_kept_as_early_js_reads_them() {
        let colors = PageColors {
            bg: Some([0xf4, 0xf1, 0xea]),
            surface: Some([0xe9, 0xe5, 0xda]),
            surface_high: Some([0xdc, 0xd6, 0xc6]),
            fg: Some([0, 0, 0]),
            muted: Some([0x6b, 0x66, 0x5b]),
            outline: None,
            primary: Some([0x24, 0x47, 0x6b]),
            on_primary: Some([0xf4, 0xf1, 0xea]),
            accent: Some([0x7d, 0x5f, 0x0e]),
        };
        assert_eq!(
            kept_colors(colors),
            "light #f4f1ea #e9e5da #dcd6c6 #000000 #6b665b - #24476b #f4f1ea #7d5f0e"
        );
        let dark = PageColors {
            bg: Some([0x16, 0x16, 0x1d]),
            ..colors
        };
        assert!(kept_colors(dark).starts_with("dark #16161d "));
        // A theme that takes the terminal's own colours leaves all to the page.
        let none = PageColors {
            bg: None,
            surface: None,
            surface_high: None,
            fg: None,
            muted: None,
            outline: None,
            primary: None,
            on_primary: None,
            accent: None,
        };
        assert_eq!(kept_colors(none), ["-"; 10].join(" "));

        // The script reads the same names, in the same order.
        let script = include_str!("../early.js");
        let mut at = 0;
        for (name, _) in color_properties(colors) {
            let quoted = format!("\"{name}\"");
            at += script[at..].find(&quoted).expect(name) + quoted.len();
        }
        assert_eq!(script.matches("\"--mr-").count(), 9);
        for scheme in [ColorScheme::Dark, ColorScheme::Light] {
            let quoted = format!("\"{}\"", kept_colors_key(scheme));
            assert!(script.contains(&quoted), "{quoted}");
        }
    }

    #[test]
    fn the_one_page_notes_are_plain_words() {
        for note in [
            OPEN_ELSEWHERE,
            USE_HERE,
            TAKING_OVER,
            WAITING,
            WAITING_LONG,
            WAITING_TIMED_OUT,
            RETRY,
            CANCEL,
            TAKEOVER_CANCELLED,
            TAKEN_OVER,
            MOVED_TO_ANOTHER_TAB,
            LOADING_AGAIN,
            RELOAD_TO_CONTINUE,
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

    /// Only the page that another tab took the session from: any other start may find a tab
    /// that has it, and asks.
    #[test]
    fn reload_takes_the_session_back_only_where_another_tab_took_it() {
        let loses = ReloadLoses {
            files: true,
            edit: true,
            ..ReloadLoses::default()
        };
        for said in [TAKEN_OVER, MOVED_TO_ANOTHER_TAB] {
            assert!(reload_takes_back(said), "{said}");
            assert!(reload_takes_back(&with_what_is_lost(said, loses)), "{said}");
        }
        for said in [
            "",
            "matrix-rat stopped.",
            "Closed. Reload to start again.",
            LOADING_AGAIN,
            NOT_TAKEN_OVER,
            NO_LOCK,
            OPEN_ELSEWHERE,
            RELOAD_TO_CONTINUE,
            TAKEOVER_CANCELLED,
            &reload_to_continue(loses),
        ] {
            assert!(!reload_takes_back(said), "{said}");
        }
    }

    /// A page that does not load again by itself says what is to be done again after the
    /// user's own Reload, for each thing the browser would ask about, and nothing where
    /// nothing is lost.
    #[test]
    fn a_page_that_stays_stopped_says_what_is_to_be_done_again() {
        let nothing = ReloadLoses::default();
        assert_eq!(reload_to_continue(nothing), RELOAD_TO_CONTINUE);
        let files = ReloadLoses {
            files: true,
            ..nothing
        };
        let recovery_key = ReloadLoses {
            recovery_key: true,
            ..nothing
        };
        let message = ReloadLoses {
            message: true,
            ..nothing
        };
        let begun_chat = ReloadLoses {
            begun_chat: true,
            ..nothing
        };
        let kept_chat = ReloadLoses {
            kept_chat: true,
            ..nothing
        };
        let archive = ReloadLoses {
            archive: true,
            ..nothing
        };
        let edit = ReloadLoses {
            edit: true,
            ..nothing
        };
        for (loses, sentence) in [
            (
                edit,
                "The message you were editing is not changed yet: take your text along with \
                 “Copy unsent draft”, or edit it again.",
            ),
            (
                files,
                "Files or a recording that were not sent have to be added again.",
            ),
            (
                recovery_key,
                "If you did not save your new recovery key, make a new one: open Settings, \
                 then Key backup.",
            ),
            (
                message,
                "Then look in the chat whether your last message was sent.",
            ),
            (
                begun_chat,
                "The message you began for a new chat is stored nowhere: take it along with \
                 “Copy unsent draft”, or write it again.",
            ),
            (
                kept_chat,
                "The message you began for a new chat has to be written again.",
            ),
            (archive, "The room's archive has to be made again."),
        ] {
            assert_eq!(
                reload_to_continue(loses),
                format!("{RELOAD_TO_CONTINUE} {sentence}")
            );
            // The same where another tab took over.
            for said in [TAKEN_OVER, MOVED_TO_ANOTHER_TAB] {
                assert_eq!(with_what_is_lost(said, loses), format!("{said} {sentence}"));
            }
        }
        assert_eq!(with_what_is_lost(TAKEN_OVER, nothing), TAKEN_OVER);
        // The button copies one text, that of the new chat.
        let two_texts = ReloadLoses {
            begun_chat: true,
            edit: true,
            ..nothing
        };
        assert!(
            reload_to_continue(two_texts)
                .ends_with(" The message you were editing has to be edited again.")
        );
        // More than one: each, in this order.
        let both = ReloadLoses {
            files: true,
            recovery_key: true,
            ..nothing
        };
        assert_eq!(
            reload_to_continue(both),
            "The browser put this page to sleep in the middle of its work. Reload to continue. \
             Files or a recording that were not sent have to be added again. If you did not \
             save your new recovery key, make a new one: open Settings, then Key backup."
        );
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
    fn parse_syntaxes_meta_accepts_only_hashed_packdump_with_sha384_sri() {
        assert_eq!(
            parse_syntaxes_meta("syntaxes-0123456789abcdef.packdump sha384-abcDEF012+/=="),
            Some(("syntaxes-0123456789abcdef.packdump", "sha384-abcDEF012+/=="))
        );
        for bad in [
            "",
            "syntaxes-0123456789abcdef.packdump",
            "../syntaxes-0123456789abcdef.packdump sha384-abc",
            "https://evil.example/syntaxes-0123456789abcdef.packdump sha384-abc",
            "syntaxes-short.packdump sha384-abc",
            "syntaxes-0123456789ABCDEF.packdump sha384-abc",
            "syntaxes-0123456789abcdef.packdump sha256-abc",
            "syntaxes-0123456789abcdef.packdump sha384-abc extra",
        ] {
            assert_eq!(parse_syntaxes_meta(bad), None, "{bad:?}");
        }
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
        assert_eq!(place("/build/source/web/src/start.rs"), "web/src/start.rs");
        assert_eq!(
            place("/nix/store/012345-matrix-rat/engine/src/app.rs"),
            "engine/src/app.rs"
        );
        assert_eq!(place("/home/someone/elsewhere/lib.rs"), "lib.rs");
    }

    #[test]
    fn browser_crash_note_formats_strict_allowlisted_fields() {
        let text = format_crash_note(
            Some("1.7.0+717c556"),
            Some("/nix/store/012345-matrix-rat/web/src/shell.rs"),
            Some(88),
            Some(1_797_430_925),
        );
        let parsed = crash::CrashNote::parse(&text).expect("valid browser crash note");
        assert_eq!(parsed.platform, Platform::Browser);
        assert_eq!(parsed.part, CrashPart::WebShell);
        assert_eq!(parsed.build, "1.7.0+717c556");
        assert_eq!(parsed.target, "wasm32-unknown-unknown");
        assert_eq!(parsed.location, "web/src/shell.rs:88");
        assert_eq!(parsed.when, "2026-12-16T14:22:05Z");

        // Malformed `<meta name="build">` is ignored cleanly without leaking private text.
        let bad = format_crash_note(
            Some("secret@alice.org/bad"),
            Some("/home/alice/secret/foo.rs"),
            Some(7),
            None,
        );
        assert!(!bad.contains("alice"), "{bad}");
        let parsed = crash::CrashNote::parse(&bad).expect("fallback note still valid");
        assert_eq!(parsed.location, "foo.rs:7");
        assert_eq!(parsed.when, "unknown");
    }

    #[test]
    fn a_badge_a_push_set_is_written_over_with_the_pages_own_count() {
        let mut sync = BadgeSync::default();
        assert_eq!(sync.update(true, 0, false), Some(0));
        assert_eq!(sync.update(true, 0, false), None);
        // The service worker set the badge from a push; the page has read everything.
        sync.forget();
        assert_eq!(sync.update(true, 0, false), Some(0));
        assert_eq!(sync.update(true, 0, false), None);
        // Or the count is the page's to show, or not shown at all.
        assert_eq!(sync.update(true, 2, false), Some(2));
        sync.forget();
        assert_eq!(sync.update(true, 2, false), Some(2));
        sync.forget();
        assert_eq!(sync.update(false, 2, false), Some(0));
    }

    #[test]
    fn badge_count_and_sync_deduplicate_and_clear_when_off_or_logged_out() {
        assert_eq!(badge_count(true, 0, false), 0);
        assert_eq!(badge_count(true, 4, false), 4);
        assert_eq!(badge_count(false, 4, false), 0);
        assert_eq!(badge_count(true, 4, true), 0);

        let mut sync = BadgeSync::default();
        // Initial 0 clears any leftover badge once, then steady frames emit nothing.
        assert_eq!(sync.update(true, 0, false), Some(0));
        assert_eq!(sync.update(true, 0, false), None);

        // Unread count grows -> set once, steady -> None.
        assert_eq!(sync.update(true, 3, false), Some(3));
        assert_eq!(sync.update(true, 3, false), None);

        // window_title off -> clear once, then steady None; back on -> set again.
        assert_eq!(sync.update(false, 3, false), Some(0));
        assert_eq!(sync.update(false, 5, false), None);
        assert_eq!(sync.update(true, 5, false), Some(5));

        // Logout -> clear once, steady -> None, explicit clear() -> false.
        assert_eq!(sync.update(true, 5, true), Some(0));
        assert!(!sync.clear());

        // Non-zero -> explicit clear() returns true once.
        assert_eq!(sync.update(true, 2, false), Some(2));
        assert!(sync.clear());
        assert!(!sync.clear());
    }

    #[test]
    fn sync_nudge_gate_rate_limits_to_two_seconds_and_rejects_bad_timestamps() {
        let mut gate = SyncNudgeGate::default();
        assert!(!gate.should_nudge(f64::NAN));
        assert!(!gate.should_nudge(f64::INFINITY));
        assert!(!gate.should_nudge(-1.0));

        assert!(gate.should_nudge(0.0));
        assert!(!gate.should_nudge(500.0));
        assert!(!gate.should_nudge(1999.0));
        assert!(gate.should_nudge(2000.0));
        // Backwards timestamp is ignored without resetting the gate.
        assert!(!gate.should_nudge(1500.0));
        assert!(!gate.should_nudge(3999.0));
        assert!(gate.should_nudge(4000.0));
    }

    #[test]
    fn matrix_batch_caps_count_budget_and_isolates_session_boundaries() {
        use std::cell::Cell;

        let mut held = HeldEvents::default();
        for i in 0..40 {
            held.push(MatrixEvent::ActionFailed(format!("e{i}")));
        }
        // Count cap stops at MATRIX_BATCH_MAX (32), leaving 8 queued for next turn.
        let mut seen = Vec::new();
        let n = apply_matrix_batch(
            &mut held,
            || 0.0,
            MATRIX_BATCH_BUDGET_MS,
            |ev| {
                seen.push(ev);
                false
            },
        );
        assert_eq!(n, MATRIX_BATCH_MAX);
        assert_eq!(seen.len(), MATRIX_BATCH_MAX);
        assert_eq!(held.len(), 8);

        // Time budget stops after exceeding 5.0 ms (always applies at least one event).
        let now = Cell::new(0.0);
        let n = apply_matrix_batch(
            &mut held,
            || now.get(),
            MATRIX_BATCH_BUDGET_MS,
            |_| {
                now.set(now.get() + 3.0);
                false
            },
        );
        assert_eq!(n, 2);
        assert_eq!(held.len(), 6);

        // Session boundaries split batches cleanly: pre-boundary, isolated boundary, post-boundary.
        let mut held = HeldEvents::default();
        held.push(MatrixEvent::ActionFailed("before".to_owned()));
        held.push(MatrixEvent::LoggedOut);
        held.push(MatrixEvent::ActionFailed("after".to_owned()));
        let mut batch1 = Vec::new();
        assert_eq!(
            apply_matrix_batch(
                &mut held,
                || 0.0,
                MATRIX_BATCH_BUDGET_MS,
                |e| {
                    batch1.push(e);
                    false
                }
            ),
            1
        );
        assert!(matches!(batch1[0], MatrixEvent::ActionFailed(_)));
        let mut batch2 = Vec::new();
        assert_eq!(
            apply_matrix_batch(
                &mut held,
                || 0.0,
                MATRIX_BATCH_BUDGET_MS,
                |e| {
                    batch2.push(e);
                    false
                }
            ),
            1
        );
        assert!(matches!(batch2[0], MatrixEvent::LoggedOut));
        let mut batch3 = Vec::new();
        assert_eq!(
            apply_matrix_batch(
                &mut held,
                || 0.0,
                MATRIX_BATCH_BUDGET_MS,
                |e| {
                    batch3.push(e);
                    false
                }
            ),
            1
        );
        assert!(matches!(batch3[0], MatrixEvent::ActionFailed(_)));
        assert!(held.is_empty());
    }

    #[test]
    fn syntax_fetch_state_retries_only_network_errors_and_stops_on_invalid_response() {
        let loaded = syntax_state_after_fetch(SyntaxFetchOutcome::Installed);
        assert_eq!(loaded, SyntaxFetchState::Loaded);
        assert!(!syntax_should_retry_on_reconnect(loaded));

        let offline = syntax_state_after_fetch(SyntaxFetchOutcome::NetworkError);
        assert_eq!(offline, SyntaxFetchState::FailedOffline);
        assert!(syntax_should_retry_on_reconnect(offline));

        let permanent = syntax_state_after_fetch(SyntaxFetchOutcome::InvalidResponse);
        assert_eq!(permanent, SyntaxFetchState::FailedPermanent);
        assert!(!syntax_should_retry_on_reconnect(permanent));
        assert!(!syntax_should_retry_on_reconnect(SyntaxFetchState::Idle));
        assert!(!syntax_should_retry_on_reconnect(SyntaxFetchState::Loading));
    }

    #[test]
    fn classify_stored_crash_note_keeps_valid_and_marks_corrupt_for_removal() {
        assert_eq!(classify_stored_crash_note(None), (None, false));

        let valid = format_crash_note(
            Some("1.7.0+717c556"),
            Some("web/src/shell.rs"),
            Some(42),
            Some(1_797_430_925),
        );
        assert_eq!(
            classify_stored_crash_note(Some(valid.clone())),
            (Some(valid), false)
        );

        // Corrupt / tampered / oversized value must be marked for removal (`should_remove = true`).
        assert_eq!(
            classify_stored_crash_note(Some("corrupt @alice:secret.org".to_owned())),
            (None, true)
        );
        assert_eq!(
            classify_stored_crash_note(Some(String::new())),
            (None, true)
        );
    }

    #[test]
    fn claim_first_panic_allows_only_first_panic_independent_of_stopped_flag() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let stopped = AtomicBool::new(true);
        let panicked = AtomicBool::new(false);
        // Even if `STOPPED` was already set by a failed startup, the first real panic runs.
        assert!(stopped.load(Ordering::SeqCst));
        assert!(claim_first_panic(&panicked));
        // Any second panic in the same page run is ignored (first panic wins).
        assert!(!claim_first_panic(&panicked));
    }

    #[test]
    fn a_panic_is_recorded_only_if_neither_a_js_trap_nor_a_panic_was_before() {
        use std::sync::atomic::AtomicBool;
        // JS trap recorded first -> Rust panic must NOT overwrite note or claim recording.
        let panicked_after_js = AtomicBool::new(false);
        assert_eq!(
            panic_report(&panicked_after_js, true, false, false),
            PanicReport::Ignore
        );
        // Even if the DOM attribute is later cleared, the latch stays closed for this run.
        assert_eq!(
            panic_report(&panicked_after_js, false, false, false),
            PanicReport::Ignore
        );

        // Fresh run with no prior JS trap -> first Rust panic records, second does not.
        let fresh = AtomicBool::new(false);
        assert_eq!(
            panic_report(&fresh, false, false, false),
            PanicReport::Record
        );
        assert_eq!(
            panic_report(&fresh, false, false, false),
            PanicReport::Ignore
        );
    }

    #[test]
    fn a_task_left_over_in_a_page_that_ended_well_is_told_of_once_and_not_recorded() {
        use std::sync::atomic::AtomicBool;
        let left_over = AtomicBool::new(false);
        assert_eq!(
            panic_report(&left_over, false, true, false),
            PanicReport::LeftOver
        );
        // What panics after it in the same page says nothing more.
        assert_eq!(
            panic_report(&left_over, false, true, false),
            PanicReport::Ignore
        );
        assert_eq!(
            panic_report(&left_over, false, false, false),
            PanicReport::Ignore
        );
        // Nor does it after a crash that was recorded, by the page's script or by the hook.
        assert_eq!(
            panic_report(&AtomicBool::new(false), true, true, false),
            PanicReport::Ignore
        );
        assert_eq!(
            panic_report(&AtomicBool::new(true), false, true, false),
            PanicReport::Ignore
        );
    }

    #[test]
    fn a_panic_over_a_refused_write_is_no_crash_unless_one_came_before() {
        use std::sync::atomic::AtomicBool;
        let panicked = AtomicBool::new(false);
        assert_eq!(
            panic_report(&panicked, false, false, true),
            PanicReport::LoadAgain
        );
        assert_eq!(
            panic_report(&panicked, false, false, true),
            PanicReport::Ignore
        );
        // A crash that was recorded stays one, and a page that had ended loads nothing.
        assert_eq!(
            panic_report(&AtomicBool::new(false), true, false, true),
            PanicReport::Ignore
        );
        assert_eq!(
            panic_report(&AtomicBool::new(false), false, true, true),
            PanicReport::LeftOver
        );
        assert_eq!(
            panic_line(PanicReport::LoadAgain, Some("web/src/start.rs"), Some(7)).as_deref(),
            Some(
                "a write was refused while the page was frozen, and a task panicked over it at \
                 web/src/start.rs:7"
            )
        );
    }

    #[test]
    fn a_panic_without_a_place_still_says_what_happened() {
        assert_eq!(
            panic_line(PanicReport::LeftOver, None, None).as_deref(),
            Some("this page had stopped before; a task left over panicked")
        );
        assert_eq!(
            panic_line(PanicReport::Record, None, None).as_deref(),
            Some("stopped by a panic")
        );
        assert_eq!(
            panic_line(PanicReport::Record, Some("web/src/start.rs"), Some(7)).as_deref(),
            Some("stopped by a panic at web/src/start.rs:7")
        );
        assert_eq!(
            panic_line(PanicReport::Ignore, Some("web/src/start.rs"), Some(7)),
            None
        );
    }

    #[test]
    fn crash_loop_tracker_triggers_only_on_two_crashes_within_60_seconds() {
        // First crash at t = 1000 does not trigger.
        let first = crash::record_crash_loop(None, 1000);
        assert_eq!(first, "1000");
        assert!(!crash::is_rapid_crash_loop(Some(&first), 1005));

        // Second crash 61 s later prunes the first crash -> still does not trigger.
        let late = crash::record_crash_loop(Some(&first), 1061);
        assert_eq!(late, "1061");
        assert!(!crash::is_rapid_crash_loop(Some(&late), 1065));

        // Second crash within 60 s (exactly 60 s or 25 s) -> triggers rapid crash-loop reset.
        let rapid_edge = crash::record_crash_loop(Some(&first), 1060);
        assert_eq!(rapid_edge, "1000,1060");
        assert!(crash::is_rapid_crash_loop(Some(&rapid_edge), 1070));

        let rapid = crash::record_crash_loop(Some(&late), 1086);
        assert_eq!(rapid, "1061,1086");
        assert!(crash::is_rapid_crash_loop(Some(&rapid), 1100));

        // Stale loop older than 5 minutes does not trigger on a much later session.
        assert!(!crash::is_rapid_crash_loop(Some(&rapid), 1500));

        // Corrupt or oversized inputs are safely rejected.
        assert!(!crash::is_rapid_crash_loop(Some("not,numbers"), 1100));
        assert!(!crash::is_rapid_crash_loop(
            Some("1000,@alice:evil.org"),
            1100
        ));
        assert!(!crash::is_rapid_crash_loop(Some(&"1,".repeat(100)), 1100));
    }

    #[test]
    fn can_offer_cache_reset_requires_non_demo_saved_session_and_writable_session_storage() {
        assert!(can_offer_cache_reset(false, true, true));
        assert!(!can_offer_cache_reset(true, true, true));
        assert!(!can_offer_cache_reset(false, false, true));
        assert!(!can_offer_cache_reset(false, true, false));
        assert!(!can_offer_cache_reset(true, false, false));
    }

    #[test]
    fn overlay_history_pushes_once_dismisses_on_popstate_and_cleans_up_without_loop() {
        let mut h = OverlayHistory::default();
        assert_eq!(h.depth(), 0);
        // Steady closed state never touches history.
        assert_eq!(h.sync(false), HistoryAction::None);
        // Unrelated popstate while no sentinel is pushed is ignored.
        assert_eq!(h.on_popstate(false), HistoryAction::None);

        // Opening an overlay pushes exactly one sentinel.
        assert_eq!(h.sync(true), HistoryAction::PushSentinel);
        assert_eq!(h.depth(), 1);
        // Nested overlay (or repeated draws) never pushes a second sentinel.
        assert_eq!(h.sync(true), HistoryAction::None);
        assert_eq!(h.depth(), 1);

        // Pressing Back onto sentinel state itself does not dismiss.
        assert_eq!(h.on_popstate(true), HistoryAction::None);
        assert_eq!(h.depth(), 1);

        // Pressing Back pops the sentinel and dismisses the topmost overlay.
        assert_eq!(h.on_popstate(false), HistoryAction::DismissOverlay);
        assert_eq!(h.depth(), 0);
        // Closed after Back: no extra history.back() is issued.
        assert_eq!(h.sync(false), HistoryAction::None);
        assert_eq!(h.depth(), 0);

        // Nested overlay Back: overlay remains open after popstate, so one fresh sentinel
        // is pushed again (depth returns to 1, never > 1).
        assert_eq!(h.sync(true), HistoryAction::PushSentinel);
        assert_eq!(h.on_popstate(false), HistoryAction::DismissOverlay);
        assert_eq!(h.depth(), 0);
        assert_eq!(h.sync(true), HistoryAction::PushSentinel);
        assert_eq!(h.depth(), 1);

        // Programmatic close (Esc / click / backdrop tap) pops the sentinel and ignores
        // the resulting synthetic popstate without looping.
        assert_eq!(h.sync(false), HistoryAction::PopSentinel);
        assert_eq!(h.depth(), 0);
        assert_eq!(h.on_popstate(false), HistoryAction::None);
        assert_eq!(h.sync(false), HistoryAction::None);
        assert_eq!(h.depth(), 0);
    }

    #[test]
    fn overlay_history_handles_fast_reopen_failures_and_disable() {
        let mut h = OverlayHistory::default();
        assert_eq!(h.sync(true), HistoryAction::PushSentinel);
        assert_eq!(h.sync(false), HistoryAction::PopSentinel);
        // Re-opening before the synthetic popstate arrives defers the push until popstate.
        assert_eq!(h.sync(true), HistoryAction::None);
        assert_eq!(h.depth(), 0);
        assert_eq!(h.on_popstate(false), HistoryAction::PushSentinel);
        assert_eq!(h.depth(), 1);

        // Closing again before popstate cancels the deferred push.
        assert_eq!(h.sync(false), HistoryAction::PopSentinel);
        assert_eq!(h.sync(true), HistoryAction::None);
        assert_eq!(h.sync(false), HistoryAction::None);
        assert_eq!(h.on_popstate(false), HistoryAction::None);
        assert_eq!(h.depth(), 0);

        // pushState failure stops retrying while open, then resets once closed.
        assert_eq!(h.sync(true), HistoryAction::PushSentinel);
        h.on_push_failed();
        assert_eq!(h.depth(), 0);
        assert_eq!(h.sync(true), HistoryAction::None);
        assert_eq!(h.sync(false), HistoryAction::None);
        assert_eq!(h.sync(true), HistoryAction::PushSentinel);
        assert_eq!(h.depth(), 1);

        // Synchronous back() failure clears pending_backs so the next Back still dismisses.
        assert_eq!(h.sync(false), HistoryAction::PopSentinel);
        h.on_back_failed();
        assert_eq!(h.sync(true), HistoryAction::PushSentinel);
        assert_eq!(h.on_popstate(false), HistoryAction::DismissOverlay);
        assert_eq!(h.depth(), 0);

        // Disabled history emits nothing on sync or popstate.
        h.disable();
        assert!(h.is_disabled());
        assert_eq!(h.sync(true), HistoryAction::None);
        assert_eq!(h.on_popstate(false), HistoryAction::None);
        assert_eq!(h.on_popstate(true), HistoryAction::None);
        assert_eq!(h.depth(), 0);
    }

    #[test]
    fn overlay_history_steps_back_off_used_sentinel_after_forward() {
        let mut h = OverlayHistory::default();
        assert_eq!(h.sync(true), HistoryAction::PushSentinel);
        assert_eq!(h.sync(false), HistoryAction::PopSentinel);
        assert_eq!(h.on_popstate(false), HistoryAction::None);
        assert_eq!(h.depth(), 0);

        // User navigates Forward onto the used { mrOverlay: 1 } sentinel: step back off.
        assert_eq!(h.on_popstate(true), HistoryAction::PopSentinel);
        assert_eq!(h.depth(), 0);
        // Resulting synthetic popstate is ignored.
        assert_eq!(h.on_popstate(false), HistoryAction::None);
        assert_eq!(h.depth(), 0);

        // Reopening an overlay pushes one fresh sentinel, and Back dismisses it.
        assert_eq!(h.sync(true), HistoryAction::PushSentinel);
        assert_eq!(h.depth(), 1);
        assert_eq!(h.on_popstate(false), HistoryAction::DismissOverlay);
        assert_eq!(h.depth(), 0);
    }
}
