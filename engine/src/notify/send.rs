//! Sending notifications: to the desktop's notification service over D-Bus, from a
//! thread of its own that also hears of clicks, or as escape sequences to the
//! terminal. Which icon the desktop is told is the program's own is settled here too,
//! from where icons are installed.
//!
//! Every call to the service, connecting included, has a time limit: a service that
//! does not answer costs a notification, never the thread. The notifications waiting
//! for the thread are few (the newest), and a thread that died is started again.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use super::{
    AppIcon, Click, Clicks, DueReminder, NotifyIcon, NotifyMode, escape_markup,
    reminder_title_and_text, terminal_sequence, title_and_text,
};
use crate::matrix::Notice;
use crate::shell::terminal::icon_cache::IconCache;
use crate::time::Instant;

/// The desktop's own icon for a new message: every icon theme has it.
const GENERIC_ICON: &str = "mail-message-new";

/// The icon name notifications use, settled once at start.
static APP_ICON: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// Settles which icon notifications name. matrix-rat's own icons are only named when
/// they are installed where the desktop looks for icons (the Nix package does that): a
/// name the desktop cannot find would leave notifications without any icon.
pub fn set_app_icon(choice: AppIcon) {
    let _ = APP_ICON.set(pick_app_icon(choice, &icon_data_dirs()));
}

/// The directories whose `icons/` the desktop searches, most important first.
fn icon_data_dirs() -> Vec<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let mut dirs = Vec::new();
    match var("XDG_DATA_HOME") {
        Some(home) => dirs.push(PathBuf::from(home)),
        None => {
            if let Some(home) = var("HOME") {
                dirs.push(Path::new(&home).join(".local/share"));
            }
        }
    }
    match var("XDG_DATA_DIRS") {
        Some(list) => dirs.extend(std::env::split_paths(&list)),
        None => dirs.extend(["/usr/local/share", "/usr/share"].map(PathBuf::from)),
    }
    dirs
}

fn pick_app_icon(choice: AppIcon, data_dirs: &[PathBuf]) -> &'static str {
    let (name, file) = match choice {
        AppIcon::Color => ("matrix-rat", "icons/hicolor/scalable/apps/matrix-rat.svg"),
        AppIcon::Outline => (
            "matrix-rat-symbolic",
            "icons/hicolor/symbolic/apps/matrix-rat-symbolic.svg",
        ),
        AppIcon::Generic => return GENERIC_ICON,
    };
    if data_dirs.iter().any(|dir| dir.join(file).is_file()) {
        name
    } else {
        GENERIC_ICON
    }
}

impl NotifyMode {
    /// What `Auto` means on this machine.
    pub fn resolved(self) -> NotifyMode {
        if self != NotifyMode::Auto {
            return self;
        }
        let remote = crate::portal::in_ssh_session();
        if session_bus() && !remote {
            NotifyMode::Desktop
        } else {
            NotifyMode::Terminal
        }
    }
}

/// Whether a session bus is announced (`DBUS_SESSION_BUS_ADDRESS`): what `Auto` goes
/// by to use the desktop's notification service (see [`NotifyMode::resolved`]).
pub fn session_bus() -> bool {
    std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
}

struct DesktopJob {
    title: String,
    text: String,
    urgent: bool,
    preview: bool,
    icon: NotifyIcon,
    cache: Option<(Arc<IconCache>, u64)>,
    /// Where to go when the notification is clicked, and whom to tell.
    click: Option<(Click, Clicks)>,
}

#[derive(Clone, PartialEq, Eq)]
struct PreparedDesktop {
    summary: String,
    body: String,
    urgent: bool,
    icon_path: Option<PathBuf>,
}

/// Hand-written: who wrote, what, and where the icon is stay out of logs.
impl std::fmt::Debug for PreparedDesktop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedDesktop")
            .field("body_bytes", &self.body.len())
            .field("urgent", &self.urgent)
            .field("icon", &self.icon_path.is_some())
            .finish_non_exhaustive()
    }
}

fn prepare_desktop(job: &DesktopJob) -> PreparedDesktop {
    let icon_path = if job.preview {
        job.cache
            .as_ref()
            .and_then(|(cache, epoch)| cache.ensure_file(&job.icon, *epoch))
    } else {
        None
    };
    PreparedDesktop {
        summary: escape_markup(&job.title),
        body: escape_markup(&job.text),
        urgent: job.urgent,
        icon_path,
    }
}

/// Shows a notification. Never blocks and never fails loudly: a notification that
/// cannot be shown is only logged. For desktop notifications, attaches an optional room
/// picture or generated letter tile (`preview = false` and terminal modes ignore `icon`
/// and never touch `cache`). With `clicks`, a click on a desktop notification sends
/// the id of the notice's room there, where the notification service can do that.
pub fn show(
    mode: NotifyMode,
    notice: &Notice,
    preview: bool,
    icon: &NotifyIcon,
    cache: Option<(Arc<IconCache>, u64)>,
    clicks: Option<&Clicks>,
) {
    let (title, text) = title_and_text(notice, preview);
    let click = Click {
        room_id: notice.room_id.clone(),
        event: None,
    };
    show_as(
        mode,
        (title, text),
        (notice, click),
        preview,
        icon,
        cache,
        clicks,
    );
}

/// Shows the notification of a reminder that came due: as [`show`] does a message's,
/// under a title and text of its own. A click on it tells which message it is for.
pub fn show_reminder(
    mode: NotifyMode,
    due: &DueReminder,
    preview: bool,
    icon: &NotifyIcon,
    cache: Option<(Arc<IconCache>, u64)>,
    clicks: Option<&Clicks>,
) {
    let shown = reminder_title_and_text(due, preview);
    let click = Click {
        room_id: due.notice.room_id.clone(),
        event: due.event.clone(),
    };
    show_as(
        mode,
        shown,
        (&due.notice, click),
        preview,
        icon,
        cache,
        clicks,
    );
}

fn show_as(
    mode: NotifyMode,
    (title, text): (String, String),
    (notice, click): (&Notice, Click),
    preview: bool,
    icon: &NotifyIcon,
    cache: Option<(Arc<IconCache>, u64)>,
    clicks: Option<&Clicks>,
) {
    match mode.resolved() {
        NotifyMode::Desktop => {
            DESKTOP.push(DesktopJob {
                title,
                text,
                urgent: notice.highlight,
                preview,
                icon: if preview {
                    icon.clone()
                } else {
                    NotifyIcon::Generic
                },
                cache: if preview { cache } else { None },
                click: clicks.map(|clicks| (click, clicks.clone())),
            });
        }
        NotifyMode::Terminal => {
            let mut out = std::io::stdout();
            let id = SERIAL.fetch_add(1, Ordering::Relaxed);
            let _ = out
                .write_all(terminal_sequence(&title, &text, kitty(), id).as_bytes())
                .and_then(|()| out.flush());
        }
        NotifyMode::Auto | NotifyMode::Off => {}
    }
}

static SERIAL: AtomicU32 = AtomicU32::new(1);

const SERVICE: &str = "org.freedesktop.Notifications";
const SERVICE_PATH: &str = "/org/freedesktop/Notifications";
/// Notifications whose click is still listened for. Older ones stay on screen, but a
/// click on them does nothing any more.
const CLICKABLE_MOST: usize = 64;
/// Signals of the notification service that may wait to be looked at.
const SIGNALS_MOST: std::num::NonZeroUsize = std::num::NonZeroUsize::new(1024).unwrap();
/// After the notification service did not answer in time, nothing is sent to it for
/// this long; after it could not be reached at all (no service on the bus), it is
/// not tried again for this long either.
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// Notifications that may wait for the thread at a time. More come only in a burst the
/// service does not keep up with: the oldest are dropped then, each with its picture.
const WAITING_MOST: usize = 32;

/// The desktop notifications waiting to be shown, and the thread that shows them.
static DESKTOP: Desktop = Desktop::new(on_session_bus);

/// One thread shows all desktop notifications, one after the other: the service may be
/// slow or absent, which must not hold up the interface, and a burst must not start a
/// thread and a bus connection each. The same thread hears of clicks on them.
struct Desktop {
    state: Mutex<Waiting>,
    /// Told when something was added (it keeps the news if the thread is busy).
    added: tokio::sync::Notify,
    /// What the thread does ([`show_all`], on a bus).
    work: fn(&'static Desktop),
}

struct Waiting {
    jobs: VecDeque<DesktopJob>,
    /// Whether the thread runs. Under the same lock as `jobs`: a notification added
    /// while the thread ends (a panic) is never left without one.
    running: bool,
}

impl Desktop {
    const fn new(work: fn(&'static Desktop)) -> Self {
        Self {
            state: Mutex::new(Waiting {
                jobs: VecDeque::new(),
                running: false,
            }),
            added: tokio::sync::Notify::const_new(),
            work,
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Waiting> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a notification to be shown, dropping the oldest waiting beyond
    /// [`WAITING_MOST`], and starts the thread if none runs (any more).
    fn push(&'static self, job: DesktopJob) {
        if self.add(job) {
            self.start();
        }
    }

    /// Adds a notification; true if the thread is to be started (it is taken for
    /// running from now on).
    fn add(&self, job: DesktopJob) -> bool {
        let mut state = self.state();
        state.jobs.push_back(job);
        while state.jobs.len() > WAITING_MOST {
            state.jobs.pop_front();
        }
        let start = !std::mem::replace(&mut state.running, true);
        drop(state);
        self.added.notify_one();
        start
    }

    fn take(&self) -> Option<DesktopJob> {
        self.state().jobs.pop_front()
    }

    /// Ends when something waits to be shown.
    async fn ready(&self) {
        // A notification added after the look is not missed: `notify_one` keeps it.
        if self.state().jobs.is_empty() {
            self.added.notified().await;
        }
    }

    /// Starts the thread (taken for running already).
    fn start(&'static self) {
        let started = std::thread::Builder::new()
            .name("notifications".into())
            .spawn(move || {
                let _running = Running(self);
                (self.work)(self);
            });
        if started.is_err() {
            tracing::debug!("could not start the thread for desktop notifications");
            let mut state = self.state();
            state.running = false;
            // Not kept for a thread that may never come.
            state.jobs.clear();
        }
    }
}

/// While this lives, the thread runs. Whichever way it ends, a panic too, it is
/// started again if notifications are waiting, also one added meanwhile; else the next
/// notification starts it.
struct Running(&'static Desktop);

impl Drop for Running {
    fn drop(&mut self) {
        let mut state = self.0.state();
        let again = !state.jobs.is_empty();
        state.running = again;
        drop(state);
        if again {
            self.0.start();
        }
    }
}

/// The app's thread: notifications go to the session's bus.
fn on_session_bus(desktop: &'static Desktop) {
    show_all(desktop, None);
}

/// The thread's work: what is added is shown, and what the service says about what was
/// shown is heard, whichever comes first. On a runtime of its own, for the time limits.
/// `address`: the bus to use instead of the session's (tests).
fn show_all(desktop: &'static Desktop, address: Option<String>) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "no runtime for desktop notifications");
            // Dropped: a thread started again for them would fail the same way.
            desktop.state().jobs.clear();
            return;
        }
    };
    let mut clickable = Clickable::new(address);
    #[expect(
        clippy::disallowed_methods,
        reason = "the notification thread is this loop"
    )]
    runtime.block_on(async {
        loop {
            tokio::select! {
                () = desktop.ready() => {
                    if let Some(job) = desktop.take() {
                        show_desktop(job, &mut clickable).await;
                    }
                }
                signal = clickable.next_signal() => {
                    if let Some(signal) = signal {
                        clickable.on_signal(&signal).await;
                    }
                }
            }
        }
    });
}

fn desktop_notification(prepared: &PreparedDesktop) -> notify_rust::Notification {
    let mut notification = notify_rust::Notification::new();
    notification
        .appname("matrix-rat")
        .summary(&prepared.summary)
        .body(&prepared.body)
        .icon(APP_ICON.get().copied().unwrap_or(GENERIC_ICON));
    if let Some(path) = prepared.icon_path.as_deref().and_then(|p| p.to_str()) {
        notification.image_path(path);
    }
    if prepared.urgent {
        notification.urgency(notify_rust::Urgency::Critical);
    }
    notification
}

async fn show_desktop(job: DesktopJob, clickable: &mut Clickable) {
    // Before its picture is made: nothing is written for a notification not sent.
    if clickable.resting() {
        tracing::debug!("the notification service is not tried now: notification dropped");
        return;
    }
    let prepared = prepare_desktop(&job);
    let notification = desktop_notification(&prepared);
    clickable.show(&notification, job.click).await;
}

/// Our own connection to the notification service, for all desktop notifications. The
/// service tells the connection that showed a notification when it is clicked or
/// closed (some services tell nobody else), so they are sent from here and not through
/// `notify_rust`, which opens a connection per notification, would need a waiting
/// thread for each, and has no time limit. This is one connection and no thread.
struct Clickable {
    link: Link,
    /// The bus to use instead of the session's (tests).
    address: Option<String>,
    /// What was shown and can still be clicked: the service's id for it, the room,
    /// and where to report the click. Oldest first.
    shown: VecDeque<(u32, Click, Clicks)>,
    /// When the service last failed to answer in time. For a while after that
    /// nothing is sent to it at all: each notification would wait the whole time
    /// limit, and the ones behind it with it.
    stuck: Option<Instant>,
}

/// `call` within [`CALL_PATIENCE`], all of it: the connection's own limit counts only
/// the wait for an answer, not the sending, which waits as long as the bus does not
/// read. Past it, the error is one that [`timed_out`] takes.
async fn within_patience<T>(call: impl Future<Output = zbus::Result<T>>) -> zbus::Result<T> {
    tokio::time::timeout(CALL_PATIENCE, call)
        .await
        .unwrap_or_else(|_| {
            Err(zbus::Error::from(std::io::Error::from(
                std::io::ErrorKind::TimedOut,
            )))
        })
}

/// Whether a call failed because the service did not answer in time.
fn timed_out(err: &zbus::Error) -> bool {
    matches!(err, zbus::Error::InputOutput(err) if err.kind() == std::io::ErrorKind::TimedOut)
}

enum Link {
    Untried,
    Up(Box<Live>),
    /// No connection: since when it could not be had (tried again after
    /// [`RETRY_AFTER`]), or `None` if one that was up ended (tried again at once: the
    /// service may just have been restarted).
    Down(Option<Instant>),
}

struct Live {
    connection: zbus::Connection,
    /// What the service says about what was shown; `None` if it knows no actions
    /// (it shows notifications, but none can be clicked).
    signals: Option<zbus::MessageStream>,
    /// The connection the service has on the bus; signals of anyone else are not
    /// the service's.
    owner: Option<String>,
}

/// How long the notification service may take to answer a call.
const CALL_PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);

impl Clickable {
    fn new(address: Option<String>) -> Self {
        Self {
            link: Link::Untried,
            address,
            shown: VecDeque::new(),
            stuck: None,
        }
    }

    /// Connects, within [`CALL_PATIENCE`] all of it: a bus that takes the connection
    /// and then says nothing (the handshake) is no better than a service that does not
    /// answer.
    async fn connect(address: Option<&str>) -> zbus::Result<Link> {
        within_patience(Self::connect_now(address)).await
    }

    async fn connect_now(address: Option<&str>) -> zbus::Result<Link> {
        // A notification service that does not answer must not hold up everything
        // after it: a call that takes this long has failed.
        let builder = match address {
            Some(address) => zbus::connection::Builder::address(address),
            None => zbus::connection::Builder::session(),
        };
        let connection = builder.method_timeout(CALL_PATIENCE).build().await?;
        let capabilities: Vec<String> = connection
            .call_method(
                Some(SERVICE),
                SERVICE_PATH,
                Some(SERVICE),
                "GetCapabilities",
                &(),
            )
            .await?
            .body()
            .deserialize()?;
        if !capabilities
            .iter()
            .any(|capability| capability == "actions")
        {
            return Ok(Link::Up(Box::new(Live {
                connection,
                signals: None,
                owner: None,
            })));
        }
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(SERVICE)
            .interface(SERVICE)
            .path(SERVICE_PATH)
            .build()?;
        // The connection stops reading (answers to our own calls too) while this
        // queue is full, and it is only emptied between two notifications: room
        // for more signals than can arrive in that time.
        let signals =
            zbus::MessageStream::for_match_rule(rule, &connection, Some(SIGNALS_MOST)).await?;
        let owner = Self::owner(&connection).await;
        Ok(Link::Up(Box::new(Live {
            connection,
            signals: Some(signals),
            owner,
        })))
    }

    async fn owner(connection: &zbus::Connection) -> Option<String> {
        let ask = async {
            let bus = zbus::fdo::DBusProxy::new(connection).await?;
            let name = zbus::names::BusName::try_from(SERVICE)?;
            Ok::<_, zbus::Error>(bus.get_name_owner(name).await?.to_string())
        };
        within_patience(ask).await.ok()
    }

    /// The service did not answer a moment ago: better to lose a notification than
    /// to wait on it without end.
    fn service_stuck(&self) -> bool {
        self.stuck
            .is_some_and(|since| since.elapsed() < RETRY_AFTER)
    }

    /// Nothing is sent now: the service did not answer, or could not be reached, a
    /// moment ago.
    fn resting(&self) -> bool {
        let unreachable = match &self.link {
            Link::Down(Some(since)) => since.elapsed() < RETRY_AFTER,
            Link::Untried | Link::Down(None) | Link::Up(_) => false,
        };
        self.service_stuck() || unreachable
    }

    /// Shows a notification; with `click`, and a service that knows actions, as one
    /// that can be clicked (its default action), remembering whose it is. False if it
    /// was not shown.
    async fn show(
        &mut self,
        notification: &notify_rust::Notification,
        click: Option<(Click, Clicks)>,
    ) -> bool {
        let retry = match &self.link {
            Link::Untried | Link::Down(None) => true,
            Link::Down(Some(since)) => since.elapsed() >= RETRY_AFTER,
            Link::Up(_) => false,
        };
        if retry {
            self.link = match Self::connect(self.address.as_deref()).await {
                Ok(link) => link,
                Err(err) => {
                    tracing::debug!(why = %crate::logsafe::kind(&err), "no connection to the notification service");
                    if timed_out(&err) {
                        self.stuck = Some(Instant::now());
                    }
                    // Not each notification again: each try connects, and may have the
                    // bus start a service that is not there.
                    Link::Down(Some(Instant::now()))
                }
            };
        }
        let Link::Up(live) = &self.link else {
            return false;
        };
        let click = click.filter(|_| live.signals.is_some());
        let mut notification = notification.clone();
        if click.is_some() {
            // What a click on it does.
            notification.action("default", "Open");
        }
        // What `notify_rust` would send, with the same hints.
        let hints: std::collections::HashMap<&str, zbus::Variant<'_>> =
            notification.hints.iter().map(Into::into).collect();
        let call = live.connection.call_method(
            Some(SERVICE),
            SERVICE_PATH,
            Some(SERVICE),
            "Notify",
            &(
                &notification.appname,
                0u32,
                &notification.icon,
                &notification.summary,
                &notification.body,
                &notification.actions,
                hints,
                i32::from(notification.timeout),
            ),
        );
        let sent = within_patience(call)
            .await
            .and_then(|reply| reply.body().deserialize::<u32>());
        match sent {
            Ok(id) => {
                self.shown.retain(|(shown, _, _)| *shown != id);
                if let Some((click, clicks)) = click {
                    self.shown.push_back((id, click, clicks));
                    while self.shown.len() > CLICKABLE_MOST {
                        self.shown.pop_front();
                    }
                }
                true
            }
            Err(err) => {
                tracing::debug!(why = %crate::logsafe::kind(&err), "could not show a desktop notification");
                if timed_out(&err) {
                    self.stuck = Some(Instant::now());
                }
                self.lost();
                false
            }
        }
    }

    /// The connection is gone, and with it the clicks on what was shown through it.
    fn lost(&mut self) {
        self.link = Link::Down(None);
        self.shown.clear();
    }

    /// The next signal of the notification service. Never resolves while there is
    /// no connection; `None` when the connection just ended.
    async fn next_signal(&mut self) -> Option<zbus::Message> {
        use futures::StreamExt;
        let Some(signals) = (match &mut self.link {
            Link::Up(live) => live.signals.as_mut(),
            Link::Untried | Link::Down(_) => None,
        }) else {
            return std::future::pending().await;
        };
        match signals.next().await {
            Some(Ok(message)) => Some(message),
            Some(Err(_)) | None => {
                self.lost();
                None
            }
        }
    }

    /// A notification was clicked (its room goes to the event loop) or closed (it
    /// is forgotten).
    async fn on_signal(&mut self, message: &zbus::Message) {
        let Link::Up(live) = &mut self.link else {
            return;
        };
        let header = message.header();
        let sender = header.sender().map(|name| name.as_str());
        if live.owner.as_deref() != sender {
            // The service may have been restarted under another name on the bus.
            live.owner = Self::owner(&live.connection).await;
            if live.owner.as_deref() != sender {
                return;
            }
        }
        let body = message.body();
        match header.member().map(|member| member.as_str()) {
            Some("ActionInvoked") => {
                if let Ok((id, action)) = body.deserialize::<(u32, String)>()
                    && action == "default"
                    && let Some((_, click, clicks)) =
                        self.shown.iter().find(|(shown, _, _)| *shown == id)
                {
                    let _ = clicks.send(click.clone());
                }
            }
            Some("NotificationClosed") => {
                if let Ok((id, _reason)) = body.deserialize::<(u32, u32)>() {
                    self.shown.retain(|(shown, _, _)| *shown != id);
                }
            }
            _ => {}
        }
    }
}

fn kitty() -> bool {
    std::env::var_os("KITTY_WINDOW_ID").is_some()
        || std::env::var("TERM").is_ok_and(|term| term.contains("kitty"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::tests::{TempDir, notice};

    #[test]
    fn our_own_icon_is_only_named_where_it_is_installed() {
        let root = std::env::temp_dir().join(format!("matrix-rat-icons-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (empty, with) = (root.join("empty"), root.join("with"));
        std::fs::create_dir_all(&empty).unwrap();
        let apps = with.join("icons/hicolor/scalable/apps");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::write(apps.join("matrix-rat.svg"), "<svg/>").unwrap();

        let dirs = [empty.clone(), with.clone()];
        assert_eq!(pick_app_icon(AppIcon::Color, &dirs), "matrix-rat");
        // The line drawing is not there: the desktop's own icon instead of none.
        assert_eq!(pick_app_icon(AppIcon::Outline, &dirs), GENERIC_ICON);
        assert_eq!(pick_app_icon(AppIcon::Generic, &dirs), GENERIC_ICON);
        assert_eq!(pick_app_icon(AppIcon::Color, &[empty]), GENERIC_ICON);
        assert_eq!(pick_app_icon(AppIcon::Color, &[]), GENERIC_ICON);

        let symbolic = with.join("icons/hicolor/symbolic/apps");
        std::fs::create_dir_all(&symbolic).unwrap();
        std::fs::write(symbolic.join("matrix-rat-symbolic.svg"), "<svg/>").unwrap();
        assert_eq!(
            pick_app_icon(AppIcon::Outline, &[with]),
            "matrix-rat-symbolic"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn explicit_modes_are_kept() {
        assert_eq!(NotifyMode::Off.resolved(), NotifyMode::Off);
        assert_eq!(NotifyMode::Terminal.resolved(), NotifyMode::Terminal);
        assert_ne!(NotifyMode::Auto.resolved(), NotifyMode::Auto);
        let config: crate::config::Config = toml::from_str("notifications = \"terminal\"").unwrap();
        assert_eq!(config.notifications, NotifyMode::Terminal);
    }

    #[test]
    fn preview_off_terminal_and_cache_failures_do_not_break_notifications() {
        let root = TempDir::new("icon-fallback");
        let dir = root.0.join("cache");
        let cache = Arc::new(IconCache::new(dir.clone()));
        let epoch = cache.epoch();
        let tile = NotifyIcon::Tile {
            ch: 'R',
            bg: [40, 60, 120],
            fg: [250, 250, 250],
        };

        // Preview disabled hides the picture and never creates the cache dir.
        let hidden = prepare_desktop(&DesktopJob {
            title: "matrix-rat".into(),
            text: "New message".into(),
            urgent: false,
            preview: false,
            icon: tile.clone(),
            cache: Some((Arc::clone(&cache), epoch)),
            click: None,
        });
        assert_eq!(hidden.icon_path, None);
        assert!(!dir.exists());

        // Terminal mode leaves the icon cache untouched.
        show(
            NotifyMode::Terminal,
            &notice("Rust", "ann", "hi", false),
            true,
            &tile,
            Some((Arc::clone(&cache), epoch)),
            None,
        );
        assert!(!dir.exists());

        // A blocked cache path (symlink instead of directory) still yields a sendable notice.
        let target = root.0.join("outside");
        std::fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(&target, &dir).unwrap();
        let prepared = prepare_desktop(&DesktopJob {
            title: "ann in Rust".into(),
            text: "hello".into(),
            urgent: true,
            preview: true,
            icon: tile,
            cache: Some((cache, epoch)),
            click: None,
        });
        assert_eq!(prepared.summary, "ann in Rust");
        assert_eq!(prepared.body, "hello");
        assert!(prepared.urgent);
        assert_eq!(prepared.icon_path, None);
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    }

    /// A message bus of its own for a test, with a stand-in for the desktop's
    /// notification service on it. `None` where there is no `dbus-daemon` to run.
    struct TestBus {
        daemon: std::process::Child,
        address: String,
        _dir: TempDir,
    }

    impl Drop for TestBus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    /// What the stand-in service was asked to show: its id for it, who asked (the
    /// connection's name on the bus) and the actions.
    type Shown = (u32, String, Vec<String>);

    impl TestBus {
        fn start(name: &str) -> Option<Self> {
            use std::io::BufRead;
            let dir = TempDir::new(name);
            let mut daemon = std::process::Command::new("dbus-daemon")
                // Not `--session`: that could start the desktop's own services.
                .arg(crate::testbus::config_arg())
                .arg("--nofork")
                .arg("--print-address")
                .arg(format!(
                    "--address=unix:path={}",
                    dir.0.join("bus").display()
                ))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok()?;
            let mut address = String::new();
            let read = std::io::BufReader::new(daemon.stdout.take()?).read_line(&mut address);
            let bus = Self {
                daemon,
                address: address.trim().to_owned(),
                _dir: dir,
            };
            (read.is_ok() && !bus.address.is_empty()).then_some(bus)
        }

        /// Starts the service with these capabilities. Gives its connection (to send
        /// signals as the service) and what it is asked to show.
        async fn serve(
            &self,
            capabilities: &'static [&'static str],
        ) -> (
            zbus::Connection,
            tokio::sync::mpsc::UnboundedReceiver<Shown>,
        ) {
            use futures::StreamExt;
            type Notify = (
                String,
                u32,
                String,
                String,
                String,
                Vec<String>,
                std::collections::HashMap<String, zbus::OwnedVariant>,
                i32,
            );
            let service = zbus::connection::Builder::address(self.address.as_str())
                .build()
                .await
                .expect("the stand-in service");
            let (shown, asked) = tokio::sync::mpsc::unbounded_channel();
            let connection = service.clone();
            // Listening from before the first caller can know of the service (the name
            // is taken only after): a call that arrived ahead of the task below would
            // never be answered.
            let mut calls = zbus::MessageStream::from(&service);
            service
                .request_name(SERVICE)
                .await
                .expect("the stand-in service's name");
            tokio::spawn(async move {
                let mut next_id = 7u32;
                while let Some(Ok(call)) = calls.next().await {
                    let header = call.header();
                    if header.message_type() != zbus::message::Type::MethodCall {
                        continue;
                    }
                    match header.member().map(|member| member.as_str()) {
                        Some("GetCapabilities") => {
                            service.reply(&header, &capabilities).await.unwrap();
                        }
                        Some("Notify") => {
                            let body = call.body();
                            let notify: Notify = body.deserialize().unwrap();
                            next_id += 1;
                            service.reply(&header, &next_id).await.unwrap();
                            let sender = header.sender().unwrap().to_string();
                            let _ = shown.send((next_id, sender, notify.5));
                        }
                        _ => {}
                    }
                }
            });
            (connection, asked)
        }
    }

    fn clickable_notification() -> notify_rust::Notification {
        desktop_notification(&PreparedDesktop {
            summary: "ann in Rust".into(),
            body: "hello".into(),
            urgent: true,
            icon_path: None,
        })
    }

    /// A click on a notification in the room of `room`, reported to `clicks`.
    fn on_click(room: &str, clicks: &Clicks) -> Option<(Click, Clicks)> {
        Some((room.into(), clicks.clone()))
    }

    /// The next signal of the service, handled; panics if none comes.
    async fn hear(clickable: &mut Clickable) {
        let signal = tokio::time::timeout(Duration::from_secs(10), clickable.next_signal())
            .await
            .expect("no signal arrived")
            .expect("the connection ended");
        clickable.on_signal(&signal).await;
    }

    async fn signal<B>(from: &zbus::Connection, to: &str, name: &str, body: &B)
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        from.emit_signal(Some(to), SERVICE_PATH, SERVICE, name, body)
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_click_on_a_notification_reports_its_room_until_it_is_closed() {
        let Some(bus) = TestBus::start("notify-click") else {
            eprintln!("no dbus-daemon to run: not tested");
            return;
        };
        let (service, mut asked) = bus.serve(&["body", "actions"]).await;
        let (clicks, mut clicked) = tokio::sync::mpsc::unbounded_channel();
        let mut clickable = Clickable::new(Some(bus.address.clone()));

        let notification = clickable_notification();
        assert!(
            clickable
                .show(&notification, on_click("!rust:example.org", &clicks))
                .await
        );
        // A reminder's notification carries its message.
        let reminder = Click {
            room_id: "!rust:example.org".into(),
            event: Some(("$event".into(), Some("$root".into()))),
        };
        assert!(
            clickable
                .show(&notification, Some((reminder.clone(), clicks.clone())))
                .await
        );
        let (first, us, actions) = asked.recv().await.unwrap();
        let (second, _, _) = asked.recv().await.unwrap();
        assert_eq!(actions, ["default", "Open"]);

        // Clicked: what it was shown for is reported, each time; the one shown
        // later in the same room does not change what the earlier one means.
        signal(&service, &us, "ActionInvoked", &(first, "default")).await;
        hear(&mut clickable).await;
        assert_eq!(
            clicked.try_recv().unwrap(),
            Click::from("!rust:example.org")
        );
        signal(&service, &us, "ActionInvoked", &(second, "default")).await;
        hear(&mut clickable).await;
        assert_eq!(clicked.try_recv().unwrap(), reminder);
        signal(&service, &us, "ActionInvoked", &(first, "default")).await;
        hear(&mut clickable).await;
        assert_eq!(
            clicked.try_recv().unwrap(),
            Click::from("!rust:example.org")
        );
        // Another action, or a notification that is not ours: nothing.
        signal(&service, &us, "ActionInvoked", &(first, "reply")).await;
        hear(&mut clickable).await;
        signal(&service, &us, "ActionInvoked", &(first + 100, "default")).await;
        hear(&mut clickable).await;
        assert!(clicked.try_recv().is_err());
        // Someone else on the bus pretending to be the service: nothing.
        let stranger = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .unwrap();
        signal(&stranger, &us, "ActionInvoked", &(first, "default")).await;
        hear(&mut clickable).await;
        assert!(clicked.try_recv().is_err());

        // Closed (clicked away, or timed out): forgotten, a late click does nothing.
        signal(&service, &us, "NotificationClosed", &(first, 2u32)).await;
        hear(&mut clickable).await;
        assert_eq!(clickable.shown.len(), 1);
        signal(&service, &us, "ActionInvoked", &(first, "default")).await;
        hear(&mut clickable).await;
        assert!(clicked.try_recv().is_err());

        // However many are shown and never closed, only so many are remembered.
        for _ in 0..CLICKABLE_MOST + 5 {
            assert!(
                clickable
                    .show(&notification, on_click("!rust:example.org", &clicks))
                    .await
            );
        }
        assert_eq!(clickable.shown.len(), CLICKABLE_MOST);
        for _ in 0..CLICKABLE_MOST + 5 {
            asked.recv().await.unwrap();
        }
        // One without a click is shown as well, without an action, and nothing is
        // listened for.
        assert!(clickable.show(&notification, None).await);
        let (_, _, actions) = asked.recv().await.unwrap();
        assert!(actions.is_empty());
        assert_eq!(clickable.shown.len(), CLICKABLE_MOST);

        // The service goes away: what was shown cannot be clicked any more, and the
        // next notification finds no bus.
        drop(bus);
        let ended = tokio::time::timeout(Duration::from_secs(10), async {
            while clickable.next_signal().await.is_some() {}
        });
        ended.await.expect("the end of the bus went unnoticed");
        assert!(clickable.shown.is_empty());
        // Tried again at once, and not after that for a while.
        assert!(matches!(clickable.link, Link::Down(None)));
        assert!(
            !clickable
                .show(&notification, on_click("!rust:example.org", &clicks))
                .await
        );
        assert!(matches!(clickable.link, Link::Down(Some(_))));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_service_that_never_answers_is_given_up_on_and_left_alone_for_a_while() {
        let Some(bus) = TestBus::start("notify-stuck") else {
            eprintln!("no dbus-daemon to run: not tested");
            return;
        };
        // It has the name, and answers nothing.
        let _silent = zbus::connection::Builder::address(bus.address.as_str())
            .name(SERVICE)
            .build()
            .await
            .expect("the silent service");
        let (clicks, _clicked) = tokio::sync::mpsc::unbounded_channel();
        let mut clickable = Clickable::new(Some(bus.address.clone()));
        assert!(!clickable.service_stuck());
        let started = Instant::now();
        assert!(
            !clickable
                .show(
                    &clickable_notification(),
                    on_click("!rust:example.org", &clicks)
                )
                .await
        );
        assert!(started.elapsed() >= CALL_PATIENCE);
        assert!(started.elapsed() < CALL_PATIENCE + Duration::from_secs(5));
        // Nothing more is sent its way for now, by either road.
        assert!(clickable.service_stuck());
    }

    /// A6-9: a service that knows no actions is sent the notifications all the same,
    /// over the same connection with its time limit, without an action, and nothing
    /// is listened for. Before, these went through `notify_rust`, which has none.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_service_without_actions_is_sent_them_without_one() {
        let Some(bus) = TestBus::start("notify-plain") else {
            eprintln!("no dbus-daemon to run: not tested");
            return;
        };
        let (_service, mut asked) = bus.serve(&["body"]).await;
        let (clicks, _clicked) = tokio::sync::mpsc::unbounded_channel();
        let mut clickable = Clickable::new(Some(bus.address.clone()));
        let notification = clickable_notification();
        for click in [on_click("!rust:example.org", &clicks), None] {
            assert!(clickable.show(&notification, click).await);
            let (_, _, actions) = asked.recv().await.unwrap();
            assert!(actions.is_empty());
        }
        assert!(clickable.shown.is_empty());
        // Nor is there anything to wait for.
        let waiting = tokio::time::timeout(Duration::from_millis(50), clickable.next_signal());
        assert!(waiting.await.is_err());

        // No bus at all: nothing is shown.
        let mut nowhere = Clickable::new(Some("unix:path=/nonexistent/matrix-rat-bus".into()));
        assert!(!nowhere.show(&notification, None).await);
        assert!(matches!(nowhere.link, Link::Down(Some(_))));
        assert!(!nowhere.service_stuck());
    }

    /// Review M3: a bus without a notification service is not asked again for each
    /// notification (each try connects, and may have the bus start a service), but
    /// after a while; one that was up and ended is tried again at once. Before, every
    /// notification connected anew.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bus_without_the_service_is_tried_again_only_after_a_while() {
        let Some(bus) = TestBus::start("notify-none") else {
            eprintln!("no dbus-daemon to run: not tested");
            return;
        };
        let notification = clickable_notification();
        let mut clickable = Clickable::new(Some(bus.address.clone()));
        assert!(!clickable.show(&notification, None).await);
        assert!(!clickable.service_stuck());
        // The service comes now: it is not asked for a while yet.
        let (_service, mut asked) = bus.serve(&["body"]).await;
        assert!(!clickable.show(&notification, None).await);
        assert!(asked.try_recv().is_err());
        // Once the while is over, it is.
        let Link::Down(Some(since)) = &mut clickable.link else {
            panic!("down since the first try");
        };
        *since -= RETRY_AFTER;
        assert!(clickable.show(&notification, None).await);
        asked.recv().await.unwrap();
        // A connection that ends is tried again with the next notification.
        clickable.lost();
        assert!(clickable.show(&notification, None).await);
        asked.recv().await.unwrap();
    }

    /// A6-9: a service that answers what it can do and then never answers a
    /// notification is given up on after the time limit and left alone for a while.
    /// Before, with no actions to offer, the notification went the plain way, which
    /// waits without a limit.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_service_that_never_shows_is_given_up_on() {
        use futures::StreamExt;
        let Some(bus) = TestBus::start("notify-mute") else {
            eprintln!("no dbus-daemon to run: not tested");
            return;
        };
        let service = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .expect("the stand-in service");
        let mut calls = zbus::MessageStream::from(&service);
        service.request_name(SERVICE).await.expect("its name");
        let answering = service.clone();
        tokio::spawn(async move {
            while let Some(Ok(call)) = calls.next().await {
                let header = call.header();
                if header.member().map(|member| member.as_str()) == Some("GetCapabilities") {
                    let capabilities: &[&str] = &["body"];
                    let _ = answering.reply(&header, &capabilities).await;
                }
            }
        });
        let mut clickable = Clickable::new(Some(bus.address.clone()));
        let started = Instant::now();
        let shown = tokio::time::timeout(
            CALL_PATIENCE + Duration::from_secs(10),
            clickable.show(&clickable_notification(), None),
        )
        .await
        .expect("it was given up on");
        assert!(!shown);
        assert!(started.elapsed() >= CALL_PATIENCE);
        assert!(clickable.service_stuck());
    }

    /// A6-9: a bus that takes the connection and then says nothing (no handshake) is
    /// given up on within the time limit too. Before, only calls had one: connecting
    /// waited for good, and with it every notification after.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bus_that_never_answers_the_connection_is_given_up_on() {
        let dir = crate::notify::tests::TempDir::new("notify-silent-bus");
        let path = dir.0.join("bus");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let mut clickable = Clickable::new(Some(format!("unix:path={}", path.display())));
        let started = Instant::now();
        let shown = tokio::time::timeout(
            CALL_PATIENCE + Duration::from_secs(10),
            clickable.show(&clickable_notification(), None),
        )
        .await
        .expect("it was given up on");
        assert!(!shown);
        assert!(started.elapsed() < CALL_PATIENCE + Duration::from_secs(5));
        assert!(clickable.service_stuck());
    }

    /// Review L2: while the service is not tried, a notification's picture is not made
    /// either (encoded, written, and taking a place in the cache of icons). Before, it
    /// was made and then dropped with the notification.
    #[tokio::test]
    async fn no_picture_is_made_for_a_notification_not_sent() {
        let root = TempDir::new("icon-resting");
        let dir = root.0.join("cache");
        let cache = Arc::new(IconCache::new(dir.clone()));
        let epoch = cache.epoch();
        let with_picture = || DesktopJob {
            preview: true,
            icon: NotifyIcon::Tile {
                ch: 'R',
                bg: [40, 60, 120],
                fg: [250, 250, 250],
            },
            cache: Some((Arc::clone(&cache), epoch)),
            ..job("ann in Rust")
        };
        let mut stuck = Clickable::new(Some("unix:path=/nonexistent/matrix-rat-bus".into()));
        stuck.stuck = Some(Instant::now());
        show_desktop(with_picture(), &mut stuck).await;
        let mut unreachable = Clickable::new(Some("unix:path=/nonexistent/matrix-rat-bus".into()));
        unreachable.link = Link::Down(Some(Instant::now()));
        show_desktop(with_picture(), &mut unreachable).await;
        assert!(!dir.exists());
        // Tried, the picture is made (and the bus is not there).
        let mut nowhere = Clickable::new(Some("unix:path=/nonexistent/matrix-rat-bus".into()));
        show_desktop(with_picture(), &mut nowhere).await;
        assert!(dir.exists());
    }

    /// Review L6: a bus that stops reading (here: its daemon is held) is given up on
    /// within the time limit while a notification is still being sent. Before, the
    /// connection's own limit counted only the wait for the answer: the sending waited
    /// for good, and the thread with it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bus_that_stops_reading_is_given_up_on() {
        let Some(bus) = TestBus::start("notify-held") else {
            eprintln!("no dbus-daemon to run: not tested");
            return;
        };
        let (_service, mut asked) = bus.serve(&["body"]).await;
        let mut clickable = Clickable::new(Some(bus.address.clone()));
        assert!(clickable.show(&clickable_notification(), None).await);
        asked.recv().await.unwrap();
        let daemon = libc::pid_t::try_from(bus.daemon.id()).unwrap();
        // SAFETY: a plain system call, to the test's own bus daemon.
        unsafe { libc::kill(daemon, libc::SIGSTOP) };
        // More than the socket holds: the sending itself waits.
        let mut big = clickable_notification();
        big.body = "x".repeat(8 << 20);
        let started = Instant::now();
        let shown = tokio::time::timeout(
            CALL_PATIENCE + Duration::from_secs(10),
            clickable.show(&big, None),
        )
        .await;
        // SAFETY: as above.
        unsafe { libc::kill(daemon, libc::SIGCONT) };
        assert_eq!(shown, Ok(false), "given up on");
        assert!(started.elapsed() < CALL_PATIENCE + Duration::from_secs(5));
        assert!(clickable.service_stuck());
    }

    fn job(title: &str) -> DesktopJob {
        DesktopJob {
            title: title.to_owned(),
            text: String::new(),
            urgent: false,
            preview: false,
            icon: NotifyIcon::Generic,
            cache: None,
            click: None,
        }
    }

    /// A6-9: a burst the service does not keep up with keeps only the newest waiting,
    /// each with its picture. Before, the queue had no bound.
    #[test]
    fn only_the_newest_notifications_wait() {
        let desktop = Desktop::new(|_| {});
        assert!(desktop.add(job("0")), "the first starts the thread");
        for n in 1..WAITING_MOST + 8 {
            assert!(!desktop.add(job(&n.to_string())), "it runs");
        }
        let waiting: Vec<String> = std::iter::from_fn(|| desktop.take())
            .map(|job| job.title)
            .collect();
        let newest: Vec<String> = (8..WAITING_MOST + 8).map(|n| n.to_string()).collect();
        assert_eq!(waiting, newest);
    }

    /// Waits up to ten seconds for `desktop`'s thread to have ended.
    fn ended(desktop: &Desktop) {
        let started = Instant::now();
        while desktop.state().running {
            assert!(started.elapsed() < Duration::from_secs(10), "it ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A6-9: a thread that died (a panic) is started again for the next notification.
    /// Before, it was started once: after a panic nothing was shown for the rest of
    /// the run.
    #[test]
    fn a_thread_that_died_is_started_again() {
        static RUNS: AtomicU32 = AtomicU32::new(0);
        fn dies(desktop: &'static Desktop) {
            RUNS.fetch_add(1, Ordering::SeqCst);
            desktop.take();
            panic!("a notification thread that dies (this test)");
        }
        static OWN: Desktop = Desktop::new(dies);
        OWN.push(job("one"));
        ended(&OWN);
        OWN.push(job("two"));
        ended(&OWN);
        assert_eq!(RUNS.load(Ordering::SeqCst), 2);
    }

    /// Review L5: a notification added while the thread ends (it sees the thread
    /// running, so starts none) is not left without one. Before, it waited for the
    /// next notification, which may never come.
    #[test]
    fn a_notification_added_as_the_thread_dies_is_still_shown() {
        static RUNS: AtomicU32 = AtomicU32::new(0);
        fn dies_once(desktop: &'static Desktop) {
            if RUNS.fetch_add(1, Ordering::SeqCst) == 0 {
                desktop.take();
                // Comes while the thread is still taken for running.
                desktop.push(job("late"));
                panic!("a notification thread that dies (this test)");
            }
            while desktop.take().is_some() {}
        }
        static OWN: Desktop = Desktop::new(dies_once);
        OWN.push(job("first"));
        let started = Instant::now();
        while RUNS.load(Ordering::SeqCst) < 2 {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "started again for the late one"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        ended(&OWN);
        assert!(OWN.state().jobs.is_empty());
    }

    /// The thread shows what is added, one after the other, on its runtime. (It stays,
    /// waiting, until the tests end.)
    #[test]
    fn the_thread_shows_what_is_added() {
        static ADDRESS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        fn on_test_bus(desktop: &'static Desktop) {
            show_all(desktop, ADDRESS.get().cloned());
        }
        static OWN: Desktop = Desktop::new(on_test_bus);
        let Some(bus) = TestBus::start("notify-thread") else {
            eprintln!("no dbus-daemon to run: not tested");
            return;
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (_service, mut asked) = runtime.block_on(bus.serve(&["body", "actions"]));
        ADDRESS.set(bus.address.clone()).unwrap();
        OWN.push(job("one"));
        OWN.push(job("two"));
        runtime.block_on(async {
            for _ in 0..2 {
                tokio::time::timeout(Duration::from_secs(10), asked.recv())
                    .await
                    .expect("shown")
                    .unwrap();
            }
        });
        assert!(OWN.state().running);
    }
}
