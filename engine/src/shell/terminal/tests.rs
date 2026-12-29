use crossterm::Command;
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use ratatui::widgets::Paragraph;

use super::{
    EnableMouseButtons, FrameWriter, KITTY_DELETE_ALL, POP_TITLE, PUSH_TITLE, base64,
    restore_modes_to,
};

/// A6-8: what opened a link is waited for once it ends, in a process group of its
/// own. Before, it was started and forgotten: each link opened left a zombie behind
/// for as long as the app ran (`becomes` below then waits in vain), and it shared
/// the app's group.
#[tokio::test]
async fn what_opened_a_link_is_waited_for_and_has_a_group_of_its_own() {
    let pid = super::open_with("sleep", "1").expect("it started");
    let pid = libc::pid_t::try_from(pid).unwrap();
    // SAFETY: a plain system call; the program runs for a second.
    assert_eq!(unsafe { libc::getpgid(pid) }, pid);
    assert!(
        crate::child::testing::becomes(pid, |state| state.is_none()).await,
        "it was waited for"
    );
    assert_eq!(super::open_with("/nonexistent/opener", "x"), None);
}

/// A terminal that cannot say where its cursor is, as while the event stream's reader
/// thread waits: asking returns an error instead of the two-second wait.
struct NoCursorAnswer(TestBackend);

impl Backend for NoCursorAnswer {
    type Error = std::io::Error;

    fn draw<'a, I>(&mut self, content: I) -> std::io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.0.draw(content).map_err(|never| match never {})
    }
    fn hide_cursor(&mut self) -> std::io::Result<()> {
        self.0.hide_cursor().map_err(|never| match never {})
    }
    fn show_cursor(&mut self) -> std::io::Result<()> {
        self.0.show_cursor().map_err(|never| match never {})
    }
    fn get_cursor_position(&mut self) -> std::io::Result<Position> {
        Err(std::io::Error::other("not read within a normal duration"))
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> std::io::Result<()> {
        self.0
            .set_cursor_position(position)
            .map_err(|never| match never {})
    }
    fn clear(&mut self) -> std::io::Result<()> {
        self.0.clear().map_err(|never| match never {})
    }
    fn clear_region(&mut self, clear_type: ClearType) -> std::io::Result<()> {
        self.0
            .clear_region(clear_type)
            .map_err(|never| match never {})
    }
    fn size(&self) -> std::io::Result<Size> {
        self.0.size().map_err(|never| match never {})
    }
    fn window_size(&mut self) -> std::io::Result<WindowSize> {
        self.0.window_size().map_err(|never| match never {})
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush().map_err(|never| match never {})
    }
}

fn screen(terminal: &Terminal<NoCursorAnswer>) -> String {
    let buffer = terminal.backend().0.buffer();
    buffer.content().iter().map(Cell::symbol).collect()
}

#[test]
fn clearing_asks_the_terminal_nothing_and_the_next_draw_writes_every_cell() {
    let mut terminal = Terminal::new(NoCursorAnswer(TestBackend::new(12, 2))).unwrap();
    let draw = |terminal: &mut Terminal<NoCursorAnswer>| {
        terminal
            .draw(|frame| frame.render_widget(Paragraph::new("hello"), frame.area()))
            .unwrap();
    };
    draw(&mut terminal);
    assert!(screen(&terminal).starts_with("hello"));
    // ratatui's own clear would fail here: it asks where the cursor is first.
    super::clear(&mut terminal).expect("clearing must not ask for the cursor");
    assert_eq!(screen(&terminal).trim(), "", "the screen is cleared");
    // The same frame again: written in full, not left out as unchanged.
    draw(&mut terminal);
    assert!(screen(&terminal).starts_with("hello"));
}

#[test]
fn mouse_capture_enables_buttons_and_drag_without_any_motion() {
    let mut ansi = String::new();
    EnableMouseButtons.write_ansi(&mut ansi).unwrap();
    assert!(ansi.contains("\x1b[?1000h"));
    assert!(ansi.contains("\x1b[?1002h"));
    assert!(ansi.contains("\x1b[?1015h"));
    assert!(ansi.contains("\x1b[?1006h"));
    assert!(!ansi.contains("1003"));
}

#[test]
fn the_title_is_saved_and_put_back_on_the_terminals_title_stack() {
    // xterm's window manipulation: 22 saves, 23 restores; 0 is both the window
    // and the icon title, which the title we set (OSC 0) changes together.
    assert_eq!(PUSH_TITLE, "\x1b[22;0t");
    assert_eq!(POP_TITLE, "\x1b[23;0t");
}

/// A7-1 (Finding #1): a panic inside `terminal.draw(...)` after queuing
/// `BeginSynchronizedUpdate` when the cursor is hidden MUST NOT flush `\x1b[?2026h` or
/// `\x1b[?25h` during `ratatui::Terminal::drop` (`show_cursor()` -> `execute!`).
#[test]
fn frame_writer_discards_buffered_begin_sync_update_on_panic_after_restore() {
    use std::io::{self, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use ratatui::TerminalOptions;
    use ratatui::Viewport;

    #[derive(Clone, Default)]
    struct SharedSink(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    // Exercise a real `Terminal<TermBackend<FrameWriter<_>>>`:
    // 1. Render one frame without setting a cursor (so ratatui marks `hidden_cursor = true`
    //    and its `Drop` will call `backend.show_cursor()` -> `execute!` -> `flush()`).
    // 2. Queue `BeginSynchronizedUpdate` + `SetTitle("stale")` for the next frame.
    // 3. Simulate the panic hook calling `restore()` (clearing `active`) right before
    //    panicking inside `terminal.draw(...)` with `terminal` moved into `catch_unwind`.
    let sink = SharedSink::default();
    let active = Arc::new(AtomicBool::new(true));
    let restore_sink = sink.clone();
    let restore_active = Arc::clone(&active);
    let inspect_sink = sink.clone();

    let out = FrameWriter::with_active_flag(64 * 1024, sink, Arc::clone(&active));
    let mut terminal = Terminal::with_options(
        super::TermBackend::new(out),
        TerminalOptions {
            viewport: Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 20, 4)),
        },
    )
    .unwrap();
    // Frame 1: no cursor position -> ratatui hides cursor so `Terminal::drop` will try
    // to emit `Show` (`\x1b[?25h`) and flush `FrameWriter` when dropped.
    terminal
        .draw(|f| f.render_widget(Paragraph::new("frame 1"), f.area()))
        .unwrap();
    inspect_sink.0.lock().unwrap().clear();

    let restore_end = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let record_restore_end = Arc::clone(&restore_end);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        crossterm::queue!(
            terminal.backend_mut(),
            crossterm::terminal::BeginSynchronizedUpdate,
            crossterm::terminal::SetTitle("stale")
        )
        .unwrap();
        let _ = terminal.draw(|_frame| {
            // Panic hook runs *before* stack unwinding drops `terminal`.
            restore_active.store(false, Ordering::SeqCst);
            let mut hook_out = restore_sink.clone();
            restore_modes_to(&mut hook_out, false, false, "");
            record_restore_end.store(restore_sink.0.lock().unwrap().len(), Ordering::SeqCst);
            panic!("simulated ui::draw panic");
        });
    }));
    assert!(caught.is_err());

    let emitted = String::from_utf8(inspect_sink.0.lock().unwrap().clone()).unwrap();
    let after_restore = restore_end.load(Ordering::SeqCst);
    let end_sync = emitted
        .find("\x1b[?2026l")
        .expect("restore emitted EndSynchronizedUpdate");
    assert!(
        emitted.contains("\x1b[?1049l"),
        "restore emitted LeaveAlternateScreen"
    );
    assert_eq!(
        &emitted[after_restore..],
        "",
        "Terminal::drop leaked bytes after restore(): {:?}",
        &emitted[after_restore..]
    );
    assert!(
        !emitted[end_sync..].contains("\x1b[?2026h"),
        "BeginSynchronizedUpdate flushed after EndSynchronizedUpdate: {emitted:?}"
    );
    assert!(
        !emitted.contains("\x1b[?2026h"),
        "unflushed BeginSynchronizedUpdate must be discarded on drop: {emitted:?}"
    );
    assert!(
        !emitted.contains("stale"),
        "unflushed SetTitle must be discarded on drop: {emitted:?}"
    );

    // Normal complete frames flush all buffered bytes cleanly when active.
    let ok_sink = SharedSink::default();
    let ok_active = Arc::new(AtomicBool::new(true));
    {
        let mut out = FrameWriter::with_active_flag(64 * 1024, ok_sink.clone(), ok_active);
        crossterm::queue!(out, crossterm::terminal::BeginSynchronizedUpdate).unwrap();
        out.write_all(b"CELLS").unwrap();
        crossterm::queue!(out, crossterm::terminal::EndSynchronizedUpdate).unwrap();
        out.flush().unwrap();
    }
    let ok_text = String::from_utf8(ok_sink.0.lock().unwrap().clone()).unwrap();
    assert!(
        ok_text.contains("\x1b[?2026hCELLS\x1b[?2026l"),
        "{ok_text:?}"
    );
}

/// A7-5: `restore()` clears Kitty graphics right before `LeaveAlternateScreen` iff
/// `KITTY_GRAPHICS` is active.
#[test]
fn restore_emits_kitty_delete_all_before_leave_alt_screen_only_when_active() {
    let mut with_kitty = Vec::new();
    let playing = "\x1b_Ga=d,d=I,q=2,i=7\x1b\\";
    restore_modes_to(&mut with_kitty, true, true, playing);
    let with_kitty = String::from_utf8(with_kitty).unwrap();
    let end_sync = with_kitty
        .find("\x1b[?2026l")
        .expect("EndSynchronizedUpdate");
    let kitty_del = with_kitty
        .find(KITTY_DELETE_ALL)
        .expect("KITTY_DELETE_ALL when kitty graphics active");
    let leave_alt = with_kitty
        .find("\x1b[?1049l")
        .expect("LeaveAlternateScreen");
    assert!(
        end_sync < kitty_del && kitty_del < leave_alt,
        "expected EndSync < KittyDeleteAll < LeaveAlt: {with_kitty:?}"
    );
    // On the screen they are on, too: the main screen has pictures of its own.
    let animation = with_kitty.find(playing).expect("the picture that plays");
    assert!(end_sync < animation && animation < kitty_del);

    let mut without_kitty = Vec::new();
    restore_modes_to(&mut without_kitty, false, false, "");
    let without_kitty = String::from_utf8(without_kitty).unwrap();
    assert!(
        !without_kitty.contains(KITTY_DELETE_ALL),
        "must not emit Kitty graphics delete when inactive: {without_kitty:?}"
    );
    assert!(without_kitty.contains("\x1b[?1049l"));
}

#[test]
fn base64_pads_correctly() {
    for (plain, encoded) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("ünï", "w7xuw68="),
    ] {
        assert_eq!(base64(plain.as_bytes()), encoded);
    }
}

#[tokio::test]
async fn drain_or_abort_waits_for_quick_tasks_and_aborts_hung_ones() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct OnDrop(Arc<AtomicBool>);
    impl Drop for OnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let mut quick = tokio::task::JoinSet::new();
    let finished = Arc::new(AtomicBool::new(false));
    let mark = Arc::clone(&finished);
    quick.spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        mark.store(true, Ordering::SeqCst);
    });
    assert!(super::drain_or_abort(&mut quick, std::time::Duration::from_secs(1)).await);
    assert!(finished.load(Ordering::SeqCst));

    let mut hung = tokio::task::JoinSet::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let guard = OnDrop(Arc::clone(&dropped));
    hung.spawn(async move {
        let _guard = guard;
        std::future::pending::<()>().await;
    });
    // Let the spawned task start so the drop guard lives inside its future.
    tokio::task::yield_now().await;
    assert!(!super::drain_or_abort(&mut hung, std::time::Duration::from_millis(30)).await);
    assert!(dropped.load(Ordering::SeqCst));
    assert!(hung.is_empty());
}

/// When a session ends the app asks for the icon files of its desktop
/// notifications to go: the folder goes, and a file still waiting to be written
/// for that session is not written any more.
#[test]
fn the_end_of_a_session_clears_the_icon_files_of_notifications() {
    use crate::notify::NotifyIcon;
    let root = crate::notify::tests::TempDir::new("shell-notice-icons");
    let dir = root.0.join("icons");
    let cache = std::sync::Arc::new(super::icon_cache::IconCache::new(dir.clone()));
    let tile = NotifyIcon::Tile {
        ch: 'A',
        bg: [10, 20, 30],
        fg: [240, 240, 240],
    };
    let epoch = cache.epoch();
    assert!(cache.ensure_file(&tile, epoch).is_some());
    let crash_file = root.0.join("last-crash.txt");
    std::fs::write(&crash_file, "note").unwrap();
    let cleared = super::carry_out(
        vec![
            crate::app::OsRequest::ClearNoticeIcons,
            crate::app::OsRequest::ClearCrashNote,
        ],
        &cache,
        &crash_file,
    );
    assert_eq!(cleared, Some(true));
    assert!(!dir.exists());
    assert!(!crash_file.exists());
    // Failed clear (e.g. path is a directory) reports `Some(false)`.
    let bogus_dir = root.0.join("crash-is-dir");
    std::fs::create_dir_all(&bogus_dir).unwrap();
    assert_eq!(
        super::carry_out(
            vec![crate::app::OsRequest::ClearCrashNote],
            &cache,
            &bogus_dir,
        ),
        Some(false)
    );
    assert_eq!(cache.ensure_file(&tile, epoch), None);
    assert!(!dir.exists());
}

/// mpv gets a control socket in the private folder of sounds, where a path that
/// long can be a socket's address (the test's folder may be too deep for one);
/// other players get none.
#[test]
fn mpv_gets_its_socket_named_by_the_shell() {
    use crate::audio::{Kind, Player, Request, TempAudio};
    let root = crate::notify::tests::TempDir::new("shell-socket");
    let request = |kind| {
        let file = TempAudio::create(&root.0, Some("audio/ogg"), b"OggS").unwrap();
        let (_control, receiver) = tokio::sync::mpsc::unbounded_channel();
        Request {
            id: 1,
            player: Player::for_test("/bin/true".into(), kind),
            file: std::sync::Arc::new(file),
            socket: None,
            speed: crate::audio::PlaybackSpeed::X1,
            control: receiver,
        }
    };
    let mut mpv = request(Kind::Mpv);
    super::name_socket(&mut mpv, &root.0);
    assert_eq!(
        mpv.socket.is_some(),
        crate::audio::socket_path(&root.0).is_some()
    );
    assert!(
        mpv.socket
            .as_ref()
            .is_none_or(|socket| socket.starts_with(&root.0))
    );
    let mut other = request(Kind::PwPlay);
    super::name_socket(&mut other, &root.0);
    assert!(other.socket.is_none());
}

#[test]
fn synchronized_frame_tail_brackets_cleanup_and_title_before_end_marker() {
    let mut buf: Vec<u8> = Vec::new();
    crossterm::queue!(&mut buf, crossterm::terminal::BeginSynchronizedUpdate).unwrap();
    buf.extend_from_slice(b"FRAME");
    super::write_frame_tail(
        &mut super::TermBackend::new(&mut buf),
        "\x1b_Ga=d,d=I,i=7\x1b\\",
        Some("matrix-rat (2)"),
        true,
    )
    .unwrap();
    let text = String::from_utf8(buf).unwrap();
    let begin = text.find("\x1b[?2026h").expect("BeginSynchronizedUpdate");
    let frame = text.find("FRAME").expect("frame");
    let cleanup = text.find("\x1b_Ga=d,d=I,i=7\x1b\\").expect("kitty cleanup");
    let title = text.find("matrix-rat (2)").expect("window title");
    let end = text.find("\x1b[?2026l").expect("EndSynchronizedUpdate");
    assert!(begin < frame && frame < cleanup && cleanup < title && title < end);

    // With title inactive, title is omitted while EndSynchronizedUpdate still lands.
    let mut no_title: Vec<u8> = Vec::new();
    super::write_frame_tail(
        &mut super::TermBackend::new(&mut no_title),
        "",
        Some("matrix-rat (2)"),
        false,
    )
    .unwrap();
    let no_title = String::from_utf8(no_title).unwrap();
    assert!(!no_title.contains("matrix-rat (2)"));
    assert!(no_title.contains("\x1b[?2026l"));
}

#[test]
fn coalesce_terminal_events_collapses_resizes_and_drags_only() {
    use crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    let drag = |col| {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: col,
            row: 5,
            modifiers: KeyModifiers::NONE,
        })
    };
    let scroll = Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 10,
        row: 5,
        modifiers: KeyModifiers::NONE,
    });
    let key = Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    let coalesced = super::coalesce_terminal_events(vec![
        Event::Resize(80, 24),
        Event::Resize(90, 24),
        Event::Resize(100, 30),
        scroll.clone(),
        scroll.clone(),
        drag(20),
        drag(25),
        drag(30),
        key.clone(),
        Event::Resize(120, 40),
    ]);
    assert_eq!(
        coalesced,
        vec![
            Event::Resize(100, 30),
            scroll.clone(),
            scroll,
            drag(30),
            key,
            Event::Resize(120, 40),
        ]
    );
}

/// A stand-in for crossterm's `EventStream`: what is pushed is read in order and, as
/// there, only the first poll that finds nothing has its waker kept, until the next
/// event wakes it; the wakers of the polls after it are not looked at.
#[derive(Default)]
struct ArmOnce {
    queued: std::collections::VecDeque<std::io::Result<crossterm::event::Event>>,
    armed: Option<std::task::Waker>,
    closed: bool,
}

impl ArmOnce {
    fn push(&mut self, event: std::io::Result<crossterm::event::Event>) {
        self.queued.push_back(event);
        if let Some(waker) = self.armed.take() {
            waker.wake();
        }
    }
}

impl futures::Stream for ArmOnce {
    type Item = std::io::Result<crossterm::event::Event>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        if let Some(event) = self.queued.pop_front() {
            return std::task::Poll::Ready(Some(event));
        }
        if self.closed {
            return std::task::Poll::Ready(None);
        }
        if self.armed.is_none() {
            self.armed = Some(cx.waker().clone());
        }
        std::task::Poll::Pending
    }
}

/// A waker that counts how often the loop's task was woken.
struct Woken(std::sync::atomic::AtomicUsize);

impl futures::task::ArcWake for Woken {
    fn wake_by_ref(arc_self: &std::sync::Arc<Self>) {
        arc_self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn typed(letter: char) -> std::io::Result<crossterm::event::Event> {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    Ok(Event::Key(KeyEvent::new(
        KeyCode::Char(letter),
        KeyModifiers::NONE,
    )))
}

/// One turn of the loop: `next_input_batch` polled once with the loop's waker.
fn turn(input: &mut ArmOnce, cx: &mut std::task::Context<'_>) -> Option<super::InputBatch> {
    let mut next = std::pin::pin!(super::next_input_batch(input));
    match std::future::Future::poll(next.as_mut(), cx) {
        std::task::Poll::Ready(batch) => Some(batch),
        std::task::Poll::Pending => None,
    }
}

#[test]
fn the_next_key_wakes_the_loop_that_read_the_last_one() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let woken = Arc::new(Woken(AtomicUsize::new(0)));
    let waker = futures::task::waker(Arc::clone(&woken));
    let mut cx = std::task::Context::from_waker(&waker);
    let mut input = ArmOnce::default();

    // Nothing typed yet: the loop waits, and the first key wakes it.
    assert!(turn(&mut input, &mut cx).is_none());
    input.push(typed('a'));
    assert_eq!(woken.0.load(Ordering::SeqCst), 1);

    // The key is read, and the poll behind it that finds nothing more arms the
    // stream: with the loop's waker, so the next key, typed while the loop waits in
    // `select!` (whose own poll is not looked at), wakes it again. Armed with a waker
    // of no task (`now_or_never`), nothing woke the loop until its next tick.
    for (n, letter) in "bcd".chars().enumerate() {
        let batch = turn(&mut input, &mut cx).expect("the key typed");
        assert_eq!(batch.events.len(), 1);
        assert!(batch.end.is_none());
        assert!(
            turn(&mut input, &mut cx).is_none(),
            "nothing more was typed"
        );
        input.push(typed(letter));
        assert_eq!(
            woken.0.load(Ordering::SeqCst),
            n + 2,
            "{letter} woke the loop"
        );
    }
}

#[test]
fn a_burst_is_read_in_one_turn_up_to_its_cap_and_the_end_of_the_input_with_it() {
    let waker = futures::task::noop_waker();
    let mut cx = std::task::Context::from_waker(&waker);
    let mut input = ArmOnce::default();
    for _ in 0..super::DRAIN_MAX_INPUT + 6 {
        input.push(typed('x'));
    }
    let first = turn(&mut input, &mut cx).unwrap();
    assert_eq!(first.events.len(), super::DRAIN_MAX_INPUT);
    assert_eq!(turn(&mut input, &mut cx).unwrap().events.len(), 6);
    assert!(turn(&mut input, &mut cx).is_none());

    // What was read before an error or the end is handed on with it.
    input.push(typed('y'));
    input.push(Err(std::io::Error::other("gone")));
    input.push(typed('z'));
    let failed = turn(&mut input, &mut cx).unwrap();
    assert_eq!(failed.events.len(), 1);
    assert!(matches!(failed.end, Some(super::InputEnd::Failed(_))));
    input.closed = true;
    let closed = turn(&mut input, &mut cx).unwrap();
    assert_eq!(closed.events, vec![typed('z').unwrap()]);
    assert!(matches!(closed.end, Some(super::InputEnd::Closed)));
}

#[test]
fn input_batch_stops_for_editor_and_queues_remainder_for_single_slot_handoffs() {
    use std::collections::VecDeque;

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    use crate::action::{Action, Pane};
    use crate::app::App;
    use crate::config::Config;
    use crate::matrix::MatrixHandle;
    use crate::model::{Room, RoomKind};
    use crate::probes::{Probes, TestProbes};
    use crate::theme::ColorScheme;

    struct FakeEditorProbes(TestProbes);

    impl Probes for FakeEditorProbes {
        fn truecolor(&self) -> bool {
            self.0.truecolor()
        }
        fn no_color(&self) -> bool {
            self.0.no_color()
        }
        fn ssh(&self) -> bool {
            self.0.ssh()
        }
        fn notify_auto(&self) -> crate::notify::NotifyMode {
            self.0.notify_auto()
        }
        fn player(&self, s: &str) -> Result<crate::audio::Player, crate::audio::NoPlayer> {
            self.0.player(s)
        }
        fn recorder(
            &self,
            s: &str,
            ssh: bool,
        ) -> Result<crate::audio::recorder::Recorder, crate::audio::recorder::NoRecorder> {
            self.0.recorder(s, ssh)
        }
        fn transcriber(
            &self,
            c: &str,
            m: &str,
        ) -> Result<crate::notes::Transcriber, crate::notes::NoTranscriber> {
            self.0.transcriber(c, m)
        }
        fn translator(
            &self,
            c: &str,
        ) -> Result<crate::notes::Translator, crate::notes::NoTranslator> {
            self.0.translator(c)
        }
        fn summary(&self, s: &str) -> Result<crate::catchup::Command, crate::catchup::NoCommand> {
            self.0.summary(s)
        }
        fn editor(&self) -> Result<Vec<String>, crate::editor::Failure> {
            Ok(vec!["fake-editor".to_owned()])
        }
        fn clipboard_tools(&self) -> Vec<crate::clipboard::Tool> {
            self.0.clipboard_tools()
        }
        fn environment(&self) -> crate::doctor::Facts {
            self.0.environment()
        }
    }

    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::FsStorage::default()),
        Box::new(FakeEditorProbes(TestProbes::default())),
        Some(handle),
        ColorScheme::Dark,
    );
    app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
    app.active = 0;
    app.perform(Action::Focus(Pane::Composer));
    app.composer.insert("draft");
    while commands.try_recv().is_ok() {}

    let key = |code, mods| Event::Key(KeyEvent::new(code, mods));
    let mut pending = VecDeque::new();
    // Alt-V requests `$EDITOR`; trailing keys meant for the editor must be dropped,
    // leaving the draft untouched and sending nothing to the room.
    super::apply_input_batch(
        vec![
            key(KeyCode::Char('v'), KeyModifiers::ALT),
            key(KeyCode::Char('x'), KeyModifiers::NONE),
            key(KeyCode::Enter, KeyModifiers::NONE),
        ],
        &mut pending,
        &mut app,
    );
    assert!(app.editor_requested());
    assert!(pending.is_empty());
    assert_eq!(app.composer.text(), "draft");
    while let Ok(command) = commands.try_recv() {
        assert!(!format!("{command:?}").starts_with("Send"), "{command:?}");
    }
    assert!(app.take_editor_request().is_some());

    // Single-slot shell hand-offs (such as Ctrl-Z suspend) pause the batch so the
    // shell loop serves the hand-off first, preserving trailing keys for next turn.
    super::apply_input_batch(
        vec![
            key(KeyCode::Char('z'), KeyModifiers::CONTROL),
            key(KeyCode::Char('a'), KeyModifiers::NONE),
            key(KeyCode::Char('b'), KeyModifiers::NONE),
        ],
        &mut pending,
        &mut app,
    );
    assert!(app.suspend_requested);
    assert_eq!(app.composer.text(), "draft");
    assert_eq!(pending.len(), 2);

    app.suspend_requested = false;
    super::apply_input_queue(&mut pending, &mut app);
    assert!(pending.is_empty());
    assert_eq!(app.composer.text(), "draftab");
}

/// A panic in the interface's loop is caught long enough to send what was
/// being written to the worker, then the order to stop. Before, the panic ended the
/// app with only what the last pause in typing had saved.
#[tokio::test]
async fn a_panic_in_the_loop_still_saves_the_draft() {
    use std::time::Duration;

    use crate::action::{Action, Pane};
    use crate::app::App;
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixHandle};
    use crate::model::{Room, RoomKind};
    use crate::probes::TestProbes;
    use crate::theme::ColorScheme;

    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(TestProbes::default()),
        Some(handle.clone()),
        ColorScheme::Dark,
    );
    app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
    app.active = 0;
    app.perform(Action::Focus(Pane::Composer));
    app.composer.insert("typed a moment ago");
    let caught = super::catching_panic(async {
        if app.composer.text().starts_with("typed") {
            panic!("the interface broke");
        }
    })
    .await;
    assert!(caught.is_err());
    super::save_draft_after_panic(&mut app, Some(&handle), Duration::from_millis(20)).await;
    let mut said = Vec::new();
    while let Ok(command) = commands.try_recv() {
        match command {
            MatrixCmd::SaveDraft { text, .. } => said.push(text),
            MatrixCmd::Shutdown => said.push("shutdown".to_owned()),
            _ => {}
        }
    }
    assert_eq!(said, ["typed a moment ago", "shutdown"]);
}

/// The same for files sent with a caption a moment before quitting: the caption is
/// the stored draft until the send queue holds them, and their answer is waited for.
/// Before, only a message's was: the caption of files sent just before quitting came
/// back at the next start, although it was sent.
#[tokio::test]
async fn quitting_waits_briefly_for_the_answer_to_files_just_sent() {
    use std::time::Duration;

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    use crate::action::{Action, Pane};
    use crate::app::App;
    use crate::config::Config;
    use crate::files::{Picked, Source};
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
    use crate::model::{Room, RoomKind};
    use crate::probes::TestProbes;
    use crate::theme::ColorScheme;

    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(TestProbes::default()),
        Some(handle),
        ColorScheme::Dark,
    );
    app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
    app.active = 0;
    app.perform(Action::Focus(Pane::Composer));
    app.on_files(vec![Picked::Read(Source::Bytes {
        name: "notes.txt".to_owned(),
        mime: String::new(),
        data: b"notes".as_slice().into(),
        video: None,
        small: None,
    })]);
    app.composer.insert("the notes");
    super::apply_input_batch(
        vec![Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        ))],
        &mut std::collections::VecDeque::new(),
        &mut app,
    );
    let mut send = None;
    let mut saved = Vec::new();
    while let Ok(command) = commands.try_recv() {
        match command {
            MatrixCmd::SendFiles { send: number, .. } => send = Some(number),
            MatrixCmd::SaveDraft { text, .. } => saved.push(text),
            _ => {}
        }
    }
    assert_eq!(saved, ["the notes"]);
    assert!(app.texts_out());
    let (worker, mut events) = crate::matrix::matrix_event_channel();
    worker
        .send(MatrixEvent::FilesSent(send.expect("the files")))
        .unwrap();
    let mut held = super::external_editor::HeldEvents::default();
    super::wait_for_text_answers(&mut app, &mut held, &mut events, Duration::from_secs(5)).await;
    assert!(!app.texts_out());
    let cleared: Vec<String> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MatrixCmd::SaveDraft { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(cleared, [String::new()]);
}

/// At quit: the answer to a message sent a moment ago is waited for, so that
/// the draft it emptied is removed once the send queue holds it (it would come back
/// at the next start); with no answer, quitting goes on after the wait, and the
/// draft stays stored.
#[tokio::test]
async fn quitting_waits_briefly_for_the_answer_to_a_message_just_sent() {
    use std::collections::VecDeque;
    use std::time::Duration;

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    use crate::action::{Action, Pane};
    use crate::app::App;
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
    use crate::model::{Room, RoomKind};
    use crate::probes::TestProbes;
    use crate::theme::ColorScheme;

    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(TestProbes::default()),
        Some(handle),
        ColorScheme::Dark,
    );
    app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
    app.active = 0;
    app.perform(Action::Focus(Pane::Composer));
    let mut pending = VecDeque::new();
    let mut send_text = |app: &mut App, text: &str| {
        app.composer.insert(text);
        super::apply_input_batch(
            vec![Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))],
            &mut pending,
            app,
        );
    };
    let drafts_saved = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        let mut sent = None;
        let mut saved = Vec::new();
        while let Ok(command) = commands.try_recv() {
            match command {
                MatrixCmd::Send { send, .. } => sent = Some(send),
                MatrixCmd::SaveDraft { text, .. } => saved.push(text),
                _ => {}
            }
        }
        (sent, saved)
    };

    // Stored before it goes (it was typed a moment ago).
    send_text(&mut app, "hello");
    let (sent, saved) = drafts_saved(&mut commands);
    assert_eq!(saved, ["hello"]);
    assert!(app.texts_out());
    let (worker, mut events) = crate::matrix::matrix_event_channel();
    worker
        .send(MatrixEvent::TextQueued(sent.expect("the message")))
        .unwrap();
    let mut held = super::external_editor::HeldEvents::default();
    super::wait_for_text_answers(&mut app, &mut held, &mut events, Duration::from_secs(5)).await;
    assert!(!app.texts_out());
    assert_eq!(drafts_saved(&mut commands).1, [String::new()]);

    // No answer: the wait ends, and nothing is cleared.
    send_text(&mut app, "again");
    let (again, _) = drafts_saved(&mut commands);
    super::wait_for_text_answers(&mut app, &mut held, &mut events, Duration::from_millis(50)).await;
    assert!(app.texts_out());
    assert!(drafts_saved(&mut commands).1.is_empty());

    // The answer was held already (it came while the external editor had the
    // terminal): taken from there at once. Before, it was waited for in vain.
    held.push(MatrixEvent::TextQueued(again.expect("the message")));
    super::wait_for_text_answers(&mut app, &mut held, &mut events, Duration::from_secs(1)).await;
    assert!(!app.texts_out());
    // Taken from the held events, and the draft emptied.
    assert!(held.is_empty());
    assert_eq!(drafts_saved(&mut commands).1, [String::new()]);
}

/// A logout held when the app closes (it came while the external editor had the
/// terminal) is still carried out, after which what the worker says is read on.
/// Before, only the channel was read, and the held logout was lost.
#[tokio::test]
async fn a_held_logout_is_carried_out_at_close() {
    use crate::app::App;
    use crate::matrix::MatrixEvent;

    let mut app = App::demo();
    // A selection in the composer is one of the things a logout lets go of.
    app.composer.insert("words");
    app.composer.set_selection(Some((0, 5)));
    let mut held = super::external_editor::HeldEvents::default();
    held.push(MatrixEvent::LoggedOut);
    let (worker, mut events) = crate::matrix::matrix_event_channel();
    drop(worker);
    super::drain_at_close(&mut app, &mut held, &mut events).await;
    assert_eq!(app.composer.selection(), None);
    assert!(held.is_empty());
}

#[test]
fn drain_matrix_events_coalesces_snapshots_respects_held_order_and_caps_budget() {
    use std::time::Duration;

    use crate::app::App;
    use crate::matrix::{MatrixEvent, SyncStatus};
    use crate::model::{ItemRef, Message};

    let mut app = App::demo();
    let room_id = app.rooms[0].id.clone();
    let msg = |id: &str, body: &str| Message {
        id: id.to_owned(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "ann".to_owned(),
        body: body.to_owned(),
        ..Message::default()
    };
    let timeline = |id: &str, body: &str| MatrixEvent::Timeline {
        room_id: room_id.clone(),
        generation: 0,
        messages: vec![msg(id, body)],
        reached_start: true,
        detached: None,
    };

    let limits = |most| super::BatchLimits {
        taken: most,
        given: most,
        time: Duration::from_secs(1),
        ..super::MATRIX_BATCH
    };

    // 1. With no older held events, `first` is coalesced with a newer snapshot of the
    //    same generation already waiting in the channel before `on_matrix` runs.
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let mut held = super::external_editor::HeldEvents::default();
    let rev_before = app.timeline_rev;
    tx.send(timeline("2", "fresh")).unwrap();
    tx.send(MatrixEvent::Typing {
        generation: 0,
        names: vec!["ann".into()],
    })
    .unwrap();
    super::drain_matrix_events(
        timeline("1", "stale"),
        &mut held,
        Some(&mut rx),
        &mut app,
        limits(8),
    );
    assert_eq!(app.rooms[0].messages.len(), 1);
    assert_eq!(app.rooms[0].messages[0].body, "fresh");
    assert_eq!(app.timeline_rev, rev_before + 1);
    assert_eq!(app.rooms[0].typing.as_deref(), Some("ann"));
    assert!(held.is_empty());

    // 2. With older held events present, held events apply first, a newer channel
    //    snapshot replaces the queued held one, and a 1-event cap leaves the rest
    //    safely held for the next turn without losing any.
    held.push(MatrixEvent::Sync(SyncStatus::Offline));
    held.push(timeline("3", "old-held"));
    held.push(MatrixEvent::Typing {
        generation: 0,
        names: vec!["bob".into()],
    });
    tx.send(timeline("4", "newer-chan")).unwrap();

    let rev_mid = app.timeline_rev;
    let first = held.pop().unwrap();
    super::drain_matrix_events(first, &mut held, Some(&mut rx), &mut app, limits(1));
    assert_eq!(app.sync, Some(SyncStatus::Offline));
    assert_eq!(app.rooms[0].messages[0].body, "fresh");
    assert_eq!(app.timeline_rev, rev_mid);
    assert!(!held.is_empty());

    let second = held.pop().unwrap();
    super::drain_matrix_events(second, &mut held, Some(&mut rx), &mut app, limits(8));
    assert_eq!(app.rooms[0].messages[0].body, "newer-chan");
    assert_eq!(app.timeline_rev, rev_mid + 1);
    assert_eq!(app.rooms[0].typing.as_deref(), Some("bob"));
    assert!(held.is_empty());
}

/// A4-6: A panic inside any shell child runner (`players`, `recorders`, `note_programs`,
/// `summaries`, `conversions`) delivers its fallback failure update instead of silently
/// leaving `App` guards (like `conversion_refuses_send`) wedged forever.
#[tokio::test]
async fn shell_child_join_set_panics_deliver_failure_updates() {
    let mut set = crate::rt::JoinSet::new();

    let (player_tx, mut player_rx) = tokio::sync::mpsc::unbounded_channel();
    set.spawn(super::spawn_guarded_shell_child(
        "shell::player",
        async { panic!("synthetic player panic") },
        player_tx,
        || crate::audio::PlayerUpdate {
            id: 1,
            event: crate::audio::PlayerEvent::Ended(crate::audio::End::Failed),
        },
    ));

    let (record_tx, mut record_rx) = tokio::sync::mpsc::unbounded_channel();
    set.spawn(super::spawn_guarded_shell_child(
        "shell::recorder",
        async { panic!("synthetic recorder panic") },
        record_tx,
        || crate::audio::record::RecordUpdate {
            id: 2,
            event: crate::audio::record::RecordEvent::Failed(
                crate::audio::record::Failure::Capture,
            ),
        },
    ));

    let (note_tx, mut note_rx) = tokio::sync::mpsc::unbounded_channel();
    set.spawn(super::spawn_guarded_shell_child(
        "shell::note",
        async { panic!("synthetic note panic") },
        note_tx,
        || crate::textcmd::Done {
            id: 3,
            result: Err(crate::textcmd::Failure::Exit(None)),
        },
    ));

    let (summary_tx, mut summary_rx) = tokio::sync::mpsc::unbounded_channel();
    set.spawn(super::spawn_guarded_shell_child(
        "shell::summary",
        async { panic!("synthetic summary panic") },
        summary_tx,
        || crate::catchup::Done {
            id: 4,
            outcome: crate::catchup::Outcome::Failed(crate::catchup::Failure::Exit),
        },
    ));

    let (video_tx, mut video_rx) = tokio::sync::mpsc::unbounded_channel();
    set.spawn(super::spawn_guarded_shell_child(
        "shell::transcode",
        async { panic!("synthetic transcode panic") },
        video_tx,
        || crate::transcode::Update {
            id: 5,
            event: crate::transcode::Event::Failed,
        },
    ));

    while set.join_next().await.is_some() {}

    assert!(matches!(
        player_rx.try_recv().unwrap(),
        crate::audio::PlayerUpdate {
            id: 1,
            event: crate::audio::PlayerEvent::Ended(crate::audio::End::Failed)
        }
    ));
    assert!(matches!(
        record_rx.try_recv().unwrap(),
        crate::audio::record::RecordUpdate {
            id: 2,
            event: crate::audio::record::RecordEvent::Failed(_)
        }
    ));
    assert!(matches!(
        note_rx.try_recv().unwrap(),
        crate::textcmd::Done {
            id: 3,
            result: Err(_)
        }
    ));
    assert!(matches!(
        summary_rx.try_recv().unwrap(),
        crate::catchup::Done {
            id: 4,
            outcome: crate::catchup::Outcome::Failed(_)
        }
    ));
    assert!(matches!(
        video_rx.try_recv().unwrap(),
        crate::transcode::Update {
            id: 5,
            event: crate::transcode::Event::Failed
        }
    ));
}

#[test]
fn worker_restart_budget_enforces_three_per_five_minutes_backoff_and_reset() {
    use super::{Duration, Instant};
    let mut budget = super::WorkerRestartBudget::default();
    let t0 = Instant::now();
    assert_eq!(budget.record_crash(t0), Some(Duration::from_secs(2)));
    assert_eq!(
        budget.record_crash(t0 + Duration::from_secs(10)),
        Some(Duration::from_secs(5))
    );
    assert_eq!(
        budget.record_crash(t0 + Duration::from_secs(20)),
        Some(Duration::from_secs(15))
    );
    // 4th crash inside 5 minutes exhausts the budget.
    assert_eq!(budget.record_crash(t0 + Duration::from_secs(30)), None);
    // Still exhausted at 299s from t0.
    assert_eq!(budget.record_crash(t0 + Duration::from_secs(299)), None);
    // At 300s from t0, the t0 entry ages out so one restart slot reopens (3rd-level 15s backoff).
    assert_eq!(
        budget.record_crash(t0 + Duration::from_secs(300)),
        Some(Duration::from_secs(15))
    );
    // Once all entries age past 5 minutes, backoff resets back to 2s.
    assert_eq!(
        budget.record_crash(t0 + Duration::from_secs(601)),
        Some(Duration::from_secs(2))
    );
    // Explicit manual reset clears the window immediately.
    budget.reset();
    assert_eq!(
        budget.record_crash(t0 + Duration::from_secs(602)),
        Some(Duration::from_secs(2))
    );
}

#[test]
fn drain_matrix_events_stops_and_reports_worker_crashed() {
    use super::{App, Config, MatrixEvent};
    let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    let mut held = super::external_editor::HeldEvents::default();
    let (tx, mut rx) = crate::matrix::matrix_event_channel();

    // Direct WorkerCrashed returns Crashed immediately.
    assert_eq!(
        super::drain_matrix_events(
            MatrixEvent::WorkerCrashed,
            &mut held,
            Some(&mut rx),
            &mut app,
            super::MATRIX_BATCH,
        ),
        Some(super::WorkerStop::Crashed)
    );

    // Direct WorkerNeedsRestart returns NeedsRestart immediately.
    assert_eq!(
        super::drain_matrix_events(
            MatrixEvent::WorkerNeedsRestart,
            &mut held,
            Some(&mut rx),
            &mut app,
            super::MATRIX_BATCH,
        ),
        Some(super::WorkerStop::NeedsRestart)
    );

    // Queued WorkerCrashed behind another event applies earlier events then returns Crashed.
    tx.send(MatrixEvent::WorkerCrashed).unwrap();
    assert_eq!(
        super::drain_matrix_events(
            MatrixEvent::Sync(crate::matrix::SyncStatus::Offline),
            &mut held,
            Some(&mut rx),
            &mut app,
            super::MATRIX_BATCH,
        ),
        Some(super::WorkerStop::Crashed)
    );
    assert_eq!(app.sync, Some(crate::matrix::SyncStatus::Offline));
}

/// `WorkerLoopState::on_crash` / `try_respawn_with` enforces
/// the `dying_client` drop fence (refusing respawn while the old `Client` stays alive
/// and transitioning to `Stopped` once the fence expires, then respawning cleanly once
/// the old `Client` actually drops), and enforces the 3-in-5-min restart budget.
#[tokio::test]
async fn worker_loop_state_fences_respawn_on_live_client_and_enforces_budget() {
    use super::{App, Config, Duration, Instant, Paths, WORKER_CLIENT_DROP_FENCE};

    let nowhere = std::env::temp_dir().join("matrix-rat-worker-loop-fence");
    let paths = Paths {
        config_dir: nowhere.join("config"),
        data_dir: nowhere.join("data"),
        log_dir: nowhere.join("log"),
        runtime_dir: nowhere.join("run"),
        profile: "test-worker-loop-fence".into(),
    };
    let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
    let client = matrix_sdk::Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    handle.client_slot().set_for_test(&client);
    let (_tx, rx) = crate::matrix::matrix_event_channel();

    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle.clone()),
        crate::theme::ColorScheme::Dark,
    );
    let mut worker = super::WorkerLoopState {
        matrix: Some(handle),
        events: Some(rx),
        alive: true,
        held: super::external_editor::HeldEvents::default(),
        budget: super::WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: None,
        fence_deadline: None,
    };

    let t0 = Instant::now();
    worker.on_crash(&paths, &mut app, t0);
    assert!(!worker.alive);
    assert!(app.worker_restarting());
    assert_eq!(worker.restart_at, Some(t0 + Duration::from_secs(2)));

    // While the previous Client is still strongly referenced, respawn MUST NOT run!
    let mut spawns = 0usize;
    let t_backoff = t0 + Duration::from_secs(2);
    let spawned = worker.try_respawn_with(&paths, &mut app, t_backoff, || {
        spawns += 1;
        let (h, _c) = crate::matrix::MatrixHandle::for_test();
        let (_tx, r) = crate::matrix::matrix_event_channel();
        (h, r)
    });
    assert!(!spawned, "must not respawn while old Client is still alive");
    assert_eq!(spawns, 0);
    assert!(
        worker.restart_at.is_some(),
        "should schedule brief fence poll"
    );
    assert!(app.worker_restarting());

    // Past the 4 s fence deadline with Client still alive -> refuse auto-respawn and
    // transition directly to Stopped with a truthful manual-restart message.
    let t_expired = t_backoff + WORKER_CLIENT_DROP_FENCE;
    let spawned = worker.try_respawn_with(&paths, &mut app, t_expired, || {
        spawns += 1;
        let (h, _c) = crate::matrix::MatrixHandle::for_test();
        let (_tx, r) = crate::matrix::matrix_event_channel();
        (h, r)
    });
    assert!(!spawned);
    assert_eq!(spawns, 0);
    assert!(app.worker_stopped());
    assert!(worker.restart_at.is_none());

    // Once the old Client finally drops, a manual restart succeeds immediately.
    drop(client);
    let spawned =
        worker.try_respawn_with(&paths, &mut app, t_expired + Duration::from_secs(1), || {
            spawns += 1;
            let (h, _c) = crate::matrix::MatrixHandle::for_test();
            let (_tx, r) = crate::matrix::matrix_event_channel();
            (h, r)
        });
    assert!(spawned, "respawn must succeed once previous Client drops");
    assert_eq!(spawns, 1);
    assert!(worker.alive);
    // Finding B: worker counts as Restarting (not live) until LoggedIn arrives!
    assert!(app.worker_restarting());
    assert!(!app.worker_live());
    app.on_matrix(crate::matrix::MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    assert!(app.worker_live());

    // Crash 3 more times inside 5 minutes (4 total) -> budget exhausts into Stopped.
    worker.on_crash(&paths, &mut app, t0 + Duration::from_secs(10));
    assert!(app.worker_restarting());
    worker.on_crash(&paths, &mut app, t0 + Duration::from_secs(20));
    assert!(app.worker_restarting());
    worker.on_crash(&paths, &mut app, t0 + Duration::from_secs(30));
    assert!(app.worker_stopped());
    assert!(worker.restart_at.is_none());
}

/// Production `spawn_wav_temp_file` (called by `terminal::run`) executes
/// `TempAudio::create` off the async UI thread (different `ThreadId` on a
/// `current_thread` runtime) and delivers the created file on the reply channel.
#[tokio::test(flavor = "current_thread")]
async fn spawn_wav_temp_file_runs_off_async_ui_thread() {
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-wav-prod-offload-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    *crate::locks::lock_or_recover(&super::LAST_WAV_THREAD) = None;
    let ui_thread = std::thread::current().id();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut tasks = crate::rt::JoinSet::new();

    super::spawn_wav_temp_file(
        crate::app::WavRequest {
            id: 55,
            dir: dir.clone(),
        },
        tx,
        &mut tasks,
    );
    let (req, created) = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .expect("spawn_wav_temp_file must reply")
        .expect("channel open");
    assert_eq!(req.id, 55);
    let temp = created.expect("TempAudio::create succeeds");
    assert!(temp.path().exists());

    let worker_thread = crate::locks::lock_or_recover(&super::LAST_WAV_THREAD)
        .take()
        .expect("create_wav_temp_file_sync must record its worker thread");
    assert_ne!(
        worker_thread, ui_thread,
        "production spawn_wav_temp_file must run off the async UI thread"
    );
    drop(temp);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn manual_restart_during_restarting_window_never_spawns_second_worker() {
    use super::{App, Config, Duration, Instant, Paths};
    use crate::action::Action;

    let nowhere = std::env::temp_dir().join("matrix-rat-single-respawn-fence");
    let paths = Paths {
        config_dir: nowhere.join("config"),
        data_dir: nowhere.join("data"),
        log_dir: nowhere.join("log"),
        runtime_dir: nowhere.join("run"),
        profile: "test-single-respawn-fence".into(),
    };
    let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
    let (_tx, rx) = crate::matrix::matrix_event_channel();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle.clone()),
        crate::theme::ColorScheme::Dark,
    );
    let mut worker = super::WorkerLoopState {
        matrix: Some(handle),
        events: Some(rx),
        alive: true,
        held: super::external_editor::HeldEvents::default(),
        budget: super::WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: None,
        fence_deadline: None,
    };

    let t0 = Instant::now();
    worker.on_crash(&paths, &mut app, t0);
    assert!(app.worker_restarting());
    assert!(
        !app.worker_can_restart(),
        "manual restart must not be offered during automatic restart backoff"
    );

    let mut spawns = 0usize;
    let spawned = worker.try_respawn_with(&paths, &mut app, t0 + Duration::from_secs(2), || {
        spawns += 1;
        let (h, _c) = crate::matrix::MatrixHandle::for_test();
        let (_tx, r) = crate::matrix::matrix_event_channel();
        (h, r)
    });
    assert!(spawned);
    assert_eq!(spawns, 1);
    assert!(worker.alive);
    assert!(app.worker_restarting());

    // While the respawned worker is still starting (before LoggedIn), requesting a
    // restart via Action OR calling try_respawn_with directly must spawn NO second worker.
    assert!(
        !app.worker_can_restart(),
        "manual restart must stay disabled while respawned worker awaits LoggedIn"
    );
    app.perform(Action::RestartWorker);
    assert!(!app.take_worker_restart_request());
    let second = worker.try_respawn_with(&paths, &mut app, t0 + Duration::from_secs(3), || {
        spawns += 1;
        let (h, _c) = crate::matrix::MatrixHandle::for_test();
        let (_tx, r) = crate::matrix::matrix_event_channel();
        (h, r)
    });
    assert!(
        !second,
        "try_respawn_with must refuse while worker is alive"
    );
    assert_eq!(spawns, 1, "exactly one worker must have been spawned");
}

/// What the loop does with `pending-drafts.json` after a `LoggedIn`, to its end: the
/// load started, its answer taken, the removal that follows waited for.
async fn reconcile_pending_drafts_on_login(app: &mut super::App, path: &std::path::Path) {
    let mut io = super::PendingDraftsIo::new(path.to_path_buf());
    io.start_requested(app);
    if io.in_flight {
        let loaded = io.loaded.recv().await.expect("the load answers");
        io.on_loaded(app, loaded);
    }
    while io.tasks.join_next().await.is_some() {}
    while io.changed().await.is_some() {}
}

/// A quit while the worker is down, after a `LoggedIn` whose load of
/// `pending-drafts.json` never started (a crash came in the same batch): the quit
/// reads the file first and writes back what it held with this run's edit.
#[tokio::test]
async fn quitting_while_down_keeps_an_unread_drafts_file_with_this_runs_edits() {
    use super::{App, Config};
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-unread-quit-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    let room = |id: &str, name: &str| RoomSummary {
        id: id.to_owned(),
        name: name.to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    };
    let app = |rooms: Vec<RoomSummary>| {
        let (handle, _commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(rooms));
        app
    };

    // Run 1 quits while down with a draft for B.
    let mut run1 = app(vec![room("!b:x", "Room B")]);
    run1.on_worker_crashed(false);
    run1.composer.set_text("text for B");
    super::persist_pending_drafts_on_quit(&mut run1, &file).await;
    assert!(file.exists());

    // Run 2: the crash comes with the `LoggedIn`, so no load starts; an edit in A,
    // then a quit while still down.
    let mut run2 = app(vec![room("!a:x", "Room A"), room("!b:x", "Room B")]);
    run2.on_worker_crashed(false);
    let mut io = super::PendingDraftsIo::new(file.clone());
    io.start_requested(&mut run2);
    assert!(!io.in_flight, "no load while the worker is down");
    run2.composer.set_text("text for A");
    io.finish_at_quit(&mut run2).await;
    super::persist_pending_drafts_on_quit(&mut run2, &file).await;

    let loaded = crate::app::load_pending_drafts_for_user(&file, "@alice:x");
    let crate::app::PendingDraftsLoad::Ready(mut drafts) = loaded else {
        panic!("the file must still be Alice's and readable");
    };
    drafts.sort_by(|a, b| a.room_id.cmp(&b.room_id));
    let texts: Vec<(&str, &str)> = drafts
        .iter()
        .map(|d| (d.room_id.as_str(), d.text.as_str()))
        .collect();
    assert_eq!(texts, vec![("!a:x", "text for A"), ("!b:x", "text for B")]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A load of `pending-drafts.json` that has not come back when the quit is due (a
/// slow disk) does not keep this run's drafts from the file: the quit reads it again,
/// bounded, and writes it back with this run's edit.
#[tokio::test]
async fn a_quit_while_the_drafts_file_is_still_loading_reads_it_again() {
    use super::{App, Config};
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-slow-load-quit-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    let room = |id: &str, name: &str| RoomSummary {
        id: id.to_owned(),
        name: name.to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    };
    let app = |rooms: Vec<RoomSummary>| {
        let (handle, _commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(rooms));
        app
    };

    // Run 1 quits while down with a draft for B.
    let mut run1 = app(vec![room("!b:x", "Room B")]);
    run1.on_worker_crashed(false);
    run1.composer.set_text("text for B");
    super::persist_pending_drafts_on_quit(&mut run1, &file).await;
    assert!(file.exists());

    // Run 2 starts its load, which does not come back; it crashes, A is edited, and
    // the quit comes.
    let mut run2 = app(vec![room("!a:x", "Room A"), room("!b:x", "Room B")]);
    let mut io = super::PendingDraftsIo::new(file.clone());
    assert_eq!(
        run2.take_pending_drafts_load_user().as_deref(),
        Some("@alice:x")
    );
    io.in_flight = true;
    run2.on_worker_crashed(false);
    run2.composer.set_text("text for A");
    io.finish_at_quit(&mut run2).await;
    super::persist_pending_drafts_on_quit(&mut run2, &file).await;

    let crate::app::PendingDraftsLoad::Ready(mut drafts) =
        crate::app::load_pending_drafts_for_user(&file, "@alice:x")
    else {
        panic!("the file must still be Alice's and readable");
    };
    drafts.sort_by(|a, b| a.room_id.cmp(&b.room_id));
    let texts: Vec<(&str, &str)> = drafts
        .iter()
        .map(|d| (d.room_id.as_str(), d.text.as_str()))
        .collect();
    assert_eq!(texts, vec![("!a:x", "text for A"), ("!b:x", "text for B")]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Messages out when the worker crashes come back as the crash's rescue gives them,
/// not one by one as the stopped work answers: the oldest on top, with one toast that
/// says they were kept. The answers come between the worker's word that it crashes
/// and `WorkerCrashed`, and go through the loop's drain like any.
#[tokio::test]
async fn messages_out_at_a_crash_come_back_oldest_on_top_with_one_toast() {
    use super::{App, Config, Duration, Instant, Paths};
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let nowhere = std::env::temp_dir().join("matrix-rat-crash-answers-oldest-first");
    let paths = Paths {
        config_dir: nowhere.join("config"),
        data_dir: nowhere.join("data"),
        log_dir: nowhere.join("log"),
        runtime_dir: nowhere.join("run"),
        profile: "test-crash-answers".into(),
    };
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle.clone()),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        id: "!a:x".to_owned(),
        name: "Room A".to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }]));
    let mut sent = Vec::new();
    for message in ["first", "second"] {
        app.composer.set_text(message);
        app.perform(crate::action::Action::Send);
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::Send { send, .. } = command {
                sent.push(send);
            }
        }
    }
    assert_eq!(sent.len(), 2);
    assert!(app.composer.is_empty());

    // The stopped work answers oldest first, as the timelines' queued work is dropped.
    let (events_tx, events) = crate::matrix::matrix_event_channel();
    for event in [
        MatrixEvent::WorkerCrashing,
        MatrixEvent::TextNotSent {
            send: sent[0],
            reason: "The connection stopped before it was sent".to_owned(),
        },
        MatrixEvent::TextNotSent {
            send: sent[1],
            reason: "The connection stopped before it was sent".to_owned(),
        },
        MatrixEvent::WorkerCrashed,
    ] {
        events_tx.send(event).unwrap();
    }
    let mut worker = super::WorkerLoopState {
        matrix: Some(handle),
        events: Some(events),
        alive: true,
        held: super::external_editor::HeldEvents::default(),
        budget: super::WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: None,
        fence_deadline: None,
    };
    let first = worker
        .events
        .as_mut()
        .unwrap()
        .try_recv()
        .expect("the first event");
    let stop = super::drain_matrix_events(
        first,
        &mut worker.held,
        worker.events.as_mut(),
        &mut app,
        super::BatchLimits {
            time: Duration::from_secs(5),
            ..super::MATRIX_BATCH
        },
    );
    assert_eq!(stop, Some(super::WorkerStop::Crashed));
    worker.on_crash(&paths, &mut app, Instant::now());

    assert_eq!(app.composer.text(), "first\n\nsecond");
    assert_eq!(
        app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some("Connection stopped unexpectedly; restarting (unsent message kept)")
    );
}

/// A quit after a crash whose `WorkerCrashed` has not come yet (it waits until the
/// stores' files close, up to seconds) writes the open draft to
/// `pending-drafts.json`: the worker's command channel is closed, so the save the
/// quit would send there is lost. The messages the worker said the send queue holds,
/// held or still in the channel, are not written with it.
#[tokio::test]
async fn a_quit_before_a_crash_is_told_keeps_the_open_draft() {
    use super::{App, Config};
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-untold-crash-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    let (handle, commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle.clone()),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        id: "!a:x".to_owned(),
        name: "Room A".to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }]));
    // Two messages went before the crash, as the worker said: one answer held, one
    // still in the channel.
    let mut commands = commands;
    let mut sent = Vec::new();
    for message in ["see you at eight", "bring the keys"] {
        app.composer.set_text(message);
        app.perform(crate::action::Action::Send);
        while let Ok(command) = commands.try_recv() {
            if let crate::matrix::MatrixCmd::Send { send, .. } = command {
                sent.push(send);
            }
        }
    }
    assert_eq!(sent.len(), 2);
    app.composer.set_text("half-written reply");
    // The worker crashed: its command receiver went with the unwind, and the event
    // that tells it has not come.
    drop(commands);
    let (events_tx, events) = crate::matrix::matrix_event_channel();
    let mut held = super::external_editor::HeldEvents::default();
    held.push(MatrixEvent::TextQueued(sent[0]));
    let _ = events_tx.send(MatrixEvent::TextQueued(sent[1]));
    drop(events_tx);
    let worker = super::WorkerLoopState {
        matrix: Some(handle),
        events: Some(events),
        alive: true,
        held,
        budget: super::WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: None,
        fence_deadline: None,
    };
    let io = super::PendingDraftsIo::new(file.clone());
    super::finish_drafts_and_worker_at_quit(&mut app, worker, io, &file, false).await;

    let crate::app::PendingDraftsLoad::Ready(drafts) =
        crate::app::load_pending_drafts_for_user(&file, "@alice:x")
    else {
        panic!("the open draft must be written at quit");
    };
    let texts: Vec<(&str, &str)> = drafts
        .iter()
        .map(|d| (d.room_id.as_str(), d.text.as_str()))
        .collect();
    assert_eq!(texts, vec![("!a:x", "half-written reply")]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A login that is being saved when the app closes is finished by the worker
/// (`matrix::saving`), within a limit of its own that is longer than the three seconds
/// a worker with nothing to do gets here.
#[tokio::test(start_paused = true)]
async fn quitting_waits_longer_for_the_worker_while_the_login_screen_is_up() {
    use std::time::Duration;

    use super::{App, Config};
    use crate::matrix::{MatrixEvent, MatrixHandle};

    for (login, waited) in [(true, 6), (false, 3)] {
        let (handle, _commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle.clone()),
            crate::theme::ColorScheme::Dark,
        );
        if login {
            app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        }
        let (events_tx, events) = crate::matrix::matrix_event_channel();
        // The worker is done after six seconds.
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(6)).await;
            drop(events_tx);
        });
        let worker = super::WorkerLoopState {
            matrix: Some(handle),
            events: Some(events),
            alive: true,
            held: super::external_editor::HeldEvents::default(),
            budget: super::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };
        let nowhere = std::path::PathBuf::new();
        let io = super::PendingDraftsIo::new(nowhere.clone());
        let started = tokio::time::Instant::now();
        super::finish_drafts_and_worker_at_quit(&mut app, worker, io, &nowhere, true).await;
        assert_eq!(started.elapsed().as_secs(), waited, "{login}");
    }
}

#[tokio::test]
async fn pending_drafts_shell_lifecycle_survives_blocked_reauth_early_quit_and_flushes_on_login() {
    use super::{App, Config};
    use crate::matrix::{Hold, MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-shell-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");

    let make_rooms = || {
        vec![RoomSummary {
            id: "!a:x".to_owned(),
            name: "Room A".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        }]
    };

    // Run 1: crash, type offline draft, quit -> persisted with @alice:x owner.
    let (h1, _c1) = MatrixHandle::for_test();
    let mut app1 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h1),
        crate::theme::ColorScheme::Dark,
    );
    app1.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app1.on_matrix(MatrixEvent::Rooms(make_rooms()));
    app1.on_worker_crashed(false);
    app1.composer.set_text("unsent draft text");
    super::persist_pending_drafts_on_quit(&mut app1, &file).await;
    let saved_bytes = std::fs::read(&file).expect("file written at quit");

    // Run 2a: Blocked { Newer } + quit -> file untouched byte-for-byte.
    let (h2, _c2) = MatrixHandle::for_test();
    let mut app2 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h2),
        crate::theme::ColorScheme::Dark,
    );
    app2.on_matrix(MatrixEvent::Blocked {
        hold: Hold::Newer,
        reason: "newer version".to_owned(),
    });
    reconcile_pending_drafts_on_login(&mut app2, &file).await;
    super::persist_pending_drafts_on_quit(&mut app2, &file).await;
    assert_eq!(
        std::fs::read(&file).unwrap(),
        saved_bytes,
        "Blocked{{Newer}} must leave pending-drafts.json untouched"
    );

    // Run 2b: Quit before LoggedIn -> file untouched.
    let (h3, _c3) = MatrixHandle::for_test();
    let mut app3 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h3),
        crate::theme::ColorScheme::Dark,
    );
    reconcile_pending_drafts_on_login(&mut app3, &file).await;
    super::persist_pending_drafts_on_quit(&mut app3, &file).await;
    assert_eq!(
        std::fs::read(&file).unwrap(),
        saved_bytes,
        "quitting before LoggedIn must leave pending-drafts.json untouched"
    );

    // Run 2c: Different account (@bob:x) logs in -> does NOT flush Alice's drafts and
    // does NOT delete Alice's file.
    let (h4, mut c4) = MatrixHandle::for_test();
    let mut app4 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h4),
        crate::theme::ColorScheme::Dark,
    );
    app4.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@bob:x".to_owned(),
    });
    reconcile_pending_drafts_on_login(&mut app4, &file).await;
    let mut bob_drafts = Vec::new();
    while let Ok(cmd) = c4.try_recv() {
        if let MatrixCmd::SaveDraft { text, .. } = cmd {
            bob_drafts.push(text);
        }
    }
    assert!(
        bob_drafts.is_empty(),
        "different account must never receive Alice's drafts: {bob_drafts:?}"
    );
    assert!(file.exists(), "Alice's file must stay on disk for @alice:x");

    // Run 2d: @alice:x logs in -> flushed to live worker, applied to composer, then deleted
    // once the store has said that it holds the draft.
    let (h5, mut c5) = MatrixHandle::for_test();
    let mut app5 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h5),
        crate::theme::ColorScheme::Dark,
    );
    app5.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app5.on_matrix(MatrixEvent::Rooms(make_rooms()));
    reconcile_pending_drafts_on_login(&mut app5, &file).await;
    assert_eq!(
        std::fs::read(&file).unwrap(),
        saved_bytes,
        "pending-drafts.json must stay until the store holds what is in it"
    );
    let mut alice_drafts = Vec::new();
    while let Ok(cmd) = c5.try_recv() {
        if let MatrixCmd::SaveDraft {
            room_id,
            text,
            tell,
            ..
        } = cmd
        {
            assert!(tell, "the worker is to say so");
            app5.on_matrix(MatrixEvent::DraftSaved {
                room_id: room_id.clone(),
                thread: None,
            });
            alice_drafts.push((room_id, text));
        }
    }
    reconcile_pending_drafts_on_login(&mut app5, &file).await;
    assert!(
        !file.exists(),
        "pending-drafts.json must be removed once stored for @alice:x"
    );
    assert_eq!(
        alice_drafts,
        vec![("!a:x".to_owned(), "unsent draft text".to_owned())]
    );
    assert_eq!(app5.composer.text(), "unsent draft text");

    let _ = std::fs::remove_dir_all(&dir);
}

/// A quit right after the start: the drafts file goes only if the store has said that it
/// holds its drafts, be it as the app closes. Else it stays, with what they are now.
#[tokio::test]
async fn a_quit_leaves_the_drafts_file_until_the_store_holds_its_drafts() {
    use super::{App, Config};
    use crate::app::PendingDraftsLoad::{Missing, Ready};
    use crate::matrix::{MatrixEvent, MatrixHandle, matrix_event_channel};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-stored-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    for stored in [false, true] {
        std::fs::write(
            &file,
            br#"{"version":1,"owner":"@alice:x","drafts":[{"room_id":"!a:x","thread":null,"text":"kept"}]}"#,
        )
        .unwrap();
        let (matrix, _commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(matrix.clone()),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        let mut io = super::PendingDraftsIo::new(file.clone());
        io.start_requested(&mut app);
        let loaded = io.loaded.recv().await.expect("the load answers");
        io.on_loaded(&mut app, loaded);

        let (events, received) = matrix_event_channel();
        if stored {
            let _ = events.send(MatrixEvent::DraftSaved {
                room_id: "!a:x".to_owned(),
                thread: None,
            });
        }
        drop(events);
        let worker = super::WorkerLoopState {
            matrix: Some(matrix),
            events: Some(received),
            alive: true,
            held: super::external_editor::HeldEvents::default(),
            budget: super::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };
        super::finish_drafts_and_worker_at_quit(&mut app, worker, io, &file, false).await;
        match crate::app::load_pending_drafts_for_user(&file, "@alice:x") {
            Ready(drafts) => {
                assert!(!stored);
                assert_eq!(drafts.len(), 1);
                assert_eq!(drafts[0].text, "kept");
            }
            Missing => assert!(stored),
            _ => panic!("the file is gone, or readable"),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The next start with the account tells of drafts that did not fit into the drafts file, once.
/// A run in between that only reads the file as it closes says nothing, and leaves that to
/// the next. Of a file that cannot be read the user is told as well.
#[tokio::test]
async fn a_start_tells_of_drafts_that_are_not_back() {
    use super::{App, Config, PendingDraftsIo};
    use crate::matrix::{MatrixEvent, MatrixHandle};
    use crate::modal::Modal;

    let dir = crate::notify::tests::TempDir::new("pending-drafts-not-back");
    let file = dir.0.join("pending-drafts.json");
    let app = || {
        let (matrix, _commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(matrix),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app
    };
    // What a start says once it has read the file.
    let starts = async || {
        let (mut app, mut io) = (app(), PendingDraftsIo::new(file.clone()));
        io.start_requested(&mut app);
        let loaded = io.loaded.recv().await.expect("the load answers");
        io.on_loaded(&mut app, loaded);
        match app.modal.take() {
            Some(Modal::Toast(note)) => note.text.clone(),
            _ => String::new(),
        }
    };
    // As 1.9.4 wrote it, which knew no limit.
    let draft = |n| format!(r#"{{"room_id":"!{n}:x","thread":null,"text":"draft {n}"}}"#);
    let drafts: Vec<String> = (0..501).map(draft).collect();
    let drafts = drafts.join(",");
    let written = format!(r#"{{"version":1,"owner":"@alice:x","drafts":[{drafts}]}}"#);
    std::fs::write(&file, written).unwrap();

    // Without a worker the file is read at the quit alone.
    let mut down = app();
    down.on_worker_crashed(false);
    let mut io = PendingDraftsIo::new(file.clone());
    io.start_requested(&mut down);
    assert!(!io.in_flight);
    io.finish_at_quit(&mut down).await;
    super::persist_pending_drafts_on_quit(&mut down, &file).await;
    let there = |end: &str| dir.0.join(format!("pending-drafts.json{end}")).exists();
    assert!(there("") && there(".left-out") && !there(".kept"));

    let said = starts().await;
    assert!(said.contains("pending-drafts.json.kept"), "{said}");
    assert!(there(".kept") && !there(".left-out"));
    assert_eq!(starts().await, "", "it was told already");

    std::fs::write(&file, "{").unwrap();
    let said = starts().await;
    assert!(said.contains("pending-drafts.json.damaged"), "{said}");
    assert_eq!(starts().await, "");

    // The folder takes its time, and the session is over before it has answered: neither the
    // login form nor the next account hears of these files.
    for another in [false, true] {
        std::fs::write(&file, "{").unwrap();
        std::fs::write(dir.0.join("pending-drafts.json.left-out"), "texts").unwrap();
        let (mut app, mut io) = (app(), PendingDraftsIo::new(file.clone()));
        io.start_requested(&mut app);
        let loaded = io.loaded.recv().await.expect("the load answers");
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let bob_comes = |app: &mut App| {
            app.on_matrix(MatrixEvent::LoggedIn {
                user_id: "@bob:x".to_owned(),
            });
        };
        if another {
            bob_comes(&mut app);
        }
        io.on_loaded(&mut app, loaded);
        if !another {
            assert!(matches!(app.modal, Some(Modal::Login(_))));
            bob_comes(&mut app);
        }
        app.on_tick();
        assert!(app.modal.is_none(), "{another}");
    }
}

/// The session of one account ends, another one logs in, and both quit with a draft that could
/// not be stored. Each has their own back, as often as they come, and only that.
#[tokio::test]
async fn the_drafts_of_two_accounts_come_back_to_each() {
    use super::{App, Config};
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = crate::notify::tests::TempDir::new("pending-drafts-two-accounts");
    let file = dir.0.join("pending-drafts.json");
    let room = RoomSummary {
        id: "!a:x".to_owned(),
        name: "Room A".to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    };
    // What is put back for `user`, who then quits without a worker.
    let runs = async |user: &str, writes: Option<&str>| {
        let (matrix, mut commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(matrix),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: user.to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![room.clone()]));
        reconcile_pending_drafts_on_login(&mut app, &file).await;
        let mut back = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::SaveDraft { text, .. } = command {
                back.push(text);
            }
        }
        app.on_worker_crashed(false);
        if let Some(text) = writes {
            app.composer.set_text(text);
        }
        super::persist_pending_drafts_on_quit(&mut app, &file).await;
        back
    };
    let nothing: [&str; 0] = [];
    assert_eq!(runs("@alice:x", Some("of alice")).await, nothing);
    assert_eq!(runs("@bob:x", Some("of bob")).await, nothing);
    for _ in 0..2 {
        assert_eq!(runs("@alice:x", None).await, ["of alice"]);
        assert_eq!(runs("@bob:x", None).await, ["of bob"]);
    }
}

/// The store has the drafts of one account, and by then the file of another has taken the
/// place of theirs: theirs goes, and that one is still there. So it is if they have none.
#[tokio::test]
async fn only_the_file_of_the_account_itself_goes_once_its_drafts_are_stored() {
    let of = |owner: &str| {
        format!(
            r#"{{"version":1,"owner":"{owner}","drafts":[{{"room_id":"!a:x","thread":null,"text":"text"}}]}}"#
        )
    };
    for has_one in [true, false] {
        let dir = crate::notify::tests::TempDir::new("pending-drafts-whose");
        let file = dir.0.join("pending-drafts.json");
        std::fs::write(&file, of("@bob:x")).unwrap();
        if has_one {
            let beside = dir.0.join("pending-drafts.json.other-account");
            std::fs::write(beside, of("@alice:x")).unwrap();
        }
        let mut left: crate::app::PendingDraftsFile =
            serde_json::from_str(&of("@alice:x")).unwrap();
        left.drafts.clear();
        super::leave_pending_drafts_bounded(file, left).await;
        let there = std::fs::read_dir(&dir.0).unwrap();
        let there = there.map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap());
        assert_eq!(there.collect::<Vec<_>>(), [of("@bob:x")]);
    }
}

/// A read may put another file in the place of `pending-drafts.json`, and a change is made
/// for the one that was there: never both at once.
#[tokio::test]
async fn the_drafts_file_is_never_read_and_changed_at_once() {
    use super::{App, Config, PendingDraftsIo};
    use crate::matrix::{MatrixEvent, MatrixHandle};

    let dir = crate::notify::tests::TempDir::new("pending-drafts-in-turn");
    let (matrix, _commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(matrix),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    let mut io = PendingDraftsIo::new(dir.0.join("pending-drafts.json"));
    let (ends, ended) = tokio::sync::oneshot::channel::<()>();
    io.change.spawn(async move {
        let _ = ended.await;
    });
    io.start_requested(&mut app);
    assert!(!io.in_flight, "the change comes first");
    drop(ends);
    io.changed().await;
    io.start_requested(&mut app);
    assert!(io.in_flight);

    // The file is to go as the read is under way.
    app.on_matrix(MatrixEvent::LoggedOut);
    io.start_requested(&mut app);
    assert!(io.change.is_empty(), "the read comes first");
    let loaded = io.loaded.recv().await.expect("the load answers");
    io.on_loaded(&mut app, loaded);
    io.start_requested(&mut app);
    assert!(!io.change.is_empty());
}

/// The session has ended, and the app is closed at the login screen before the worker has
/// said what the store has. It says so as the app closes: then no text is left in a file that
/// anybody can read. If it does not, the file has it.
#[tokio::test]
async fn a_quit_at_the_login_screen_leaves_only_drafts_the_store_does_not_have() {
    use super::{App, Config};
    use crate::app::PendingDraftsLoad::{Missing, Ready};
    use crate::matrix::{
        MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary, matrix_event_channel,
    };

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-login-quit-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    for kept in [false, true] {
        let (matrix, mut commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(matrix.clone()),
            crate::theme::ColorScheme::Dark,
        );
        let me = "@alice:x".to_owned();
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: me.clone(),
        });
        app.no_pending_drafts_file(&me);
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            id: "!a:x".to_owned(),
            name: "Ann".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        }]));
        app.perform(crate::action::Action::OpenRoom(0));
        app.perform(crate::action::Action::Focus(crate::action::Pane::Composer));
        app.on_event(crate::input::InputEvent::Paste("begun".to_owned()));
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let (events, received) = matrix_event_channel();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::KeepDrafts { user_id, drafts } = command {
                assert_eq!(drafts.len(), 1);
                let places = drafts.into_iter().map(|it| (it.room_id, it.thread));
                let places = places.collect();
                if kept {
                    let _ = events.send(MatrixEvent::DraftsKept { user_id, places });
                }
            }
        }
        drop(events);
        let worker = super::WorkerLoopState {
            matrix: Some(matrix),
            events: Some(received),
            alive: true,
            held: super::external_editor::HeldEvents::default(),
            budget: super::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };
        let io = super::PendingDraftsIo::new(file.clone());
        super::finish_drafts_and_worker_at_quit(&mut app, worker, io, &file, false).await;
        match crate::app::load_pending_drafts_for_user(&file, &me) {
            Ready(drafts) => {
                assert!(!kept);
                assert_eq!((drafts.len(), &*drafts[0].text), (1, "begun"));
            }
            Missing => assert!(kept),
            _ => panic!("the file can be read"),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The app is quit while the worker is down. The store holds this run's newer draft, so
/// there is nothing to write: the older drafts file, which was read for that, goes, or the
/// next start would put its text over the newer one. A file of another account, or of a
/// newer version, stays as it is.
#[tokio::test]
async fn a_quit_with_nothing_to_write_removes_the_drafts_file_it_has_read_and_no_other() {
    use super::{App, Config};
    use crate::action::Action;
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
    use std::time::Duration;

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-read-quit-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    let room = |id: &str| RoomSummary {
        id: id.to_owned(),
        name: id.to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    };
    let one_of = |version: u32, owner: &str| {
        format!(
            r#"{{"version":{version},"owner":"{owner}","drafts":[{{"room_id":"!a:x","thread":null,"text":"old"}}]}}"#
        )
    };
    for (written, goes) in [
        (one_of(1, "@alice:x"), true),
        (one_of(1, "@bob:x"), false),
        (one_of(999, "@alice:x"), false),
    ] {
        std::fs::write(&file, &written).unwrap();
        let (handle, _commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![room("!a:x"), room("!b:x")]));
        app.on_matrix(MatrixEvent::Draft {
            room_id: "!a:x".to_owned(),
            thread: None,
            text: "old".to_owned(),
        });
        app.composer.set_text("a newer one");
        app.perform(Action::OpenRoom(1));
        app.age_sent_draft_for_test("!a:x", Duration::from_secs(60));
        app.on_worker_crashed(false);

        let mut io = super::PendingDraftsIo::new(file.clone());
        io.start_requested(&mut app);
        assert!(!io.in_flight, "no load while the worker is down");
        let worker = super::WorkerLoopState {
            matrix: None,
            events: None,
            alive: false,
            held: super::external_editor::HeldEvents::default(),
            budget: super::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };
        super::finish_drafts_and_worker_at_quit(&mut app, worker, io, &file, false).await;
        let left = std::fs::read_to_string(&file).ok();
        assert_eq!(left, (!goes).then_some(written));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The drafts file is being changed as the app is quit, on a slow disk: that ends before
/// the quit writes the file, or it could go over that. If nothing is under way the quit
/// does not wait.
#[tokio::test(start_paused = true)]
async fn a_quit_waits_for_a_slow_change_of_the_drafts_file() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::time::Duration;

    use super::{App, Config};

    for slow in [Some(Duration::from_millis(1500)), None] {
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            None,
            crate::theme::ColorScheme::Dark,
        );
        let mut io = super::PendingDraftsIo::new("nowhere/pending-drafts.json".into());
        let changed = Arc::new(AtomicBool::new(false));
        if let Some(slow) = slow {
            let changed = changed.clone();
            io.change.spawn(async move {
                tokio::time::sleep(slow).await;
                changed.store(true, Relaxed);
            });
        }
        let begun = tokio::time::Instant::now();
        io.finish_at_quit(&mut app).await;
        assert_eq!(changed.load(Relaxed), slow.is_some());
        assert_eq!(begun.elapsed(), slow.unwrap_or_default());
    }
}

#[tokio::test]
async fn finish_worker_shutdown_waits_for_alive_dying_client_slot_within_bound() {
    use super::{App, Config, Duration, Instant};

    let dir =
        std::env::temp_dir().join(format!("matrix-rat-quit-slot-wait-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let drafts_path = dir.join("pending-drafts.json");

    // 1. Dying client drops after 60 ms -> shutdown waits until it actually drops.
    let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
    let client = matrix_sdk::Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let slot = handle.client_slot();
    slot.set_for_test(&client);
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        None,
        crate::theme::ColorScheme::Dark,
    );
    let worker = super::WorkerLoopState {
        matrix: None,
        events: None,
        alive: false,
        held: super::external_editor::HeldEvents::default(),
        budget: super::WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: Some(slot.clone()),
        fence_deadline: None,
    };
    let dropper = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        drop(client);
    });
    let started = Instant::now();
    super::finish_worker_shutdown(&mut app, worker, &drafts_path, true, Duration::from_secs(2))
        .await;
    dropper.await.unwrap();
    assert!(
        !slot.is_alive(),
        "quit tail must wait until the dying Client drops"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(50),
        "quit tail returned before dying Client dropped"
    );

    // 2. Stuck client never drops -> shutdown finishes within the bound.
    let (handle2, _cmds2) = crate::matrix::MatrixHandle::for_test();
    let stuck_client = matrix_sdk::Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let slot2 = handle2.client_slot();
    slot2.set_for_test(&stuck_client);
    let worker2 = super::WorkerLoopState {
        matrix: None,
        events: None,
        alive: false,
        held: super::external_editor::HeldEvents::default(),
        budget: super::WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: Some(slot2.clone()),
        fence_deadline: None,
    };
    let bounded_start = Instant::now();
    super::finish_worker_shutdown(
        &mut app,
        worker2,
        &drafts_path,
        true,
        Duration::from_millis(120),
    )
    .await;
    assert!(slot2.is_alive());
    assert!(
        bounded_start.elapsed() < Duration::from_secs(1),
        "quit wait on stuck dying Client must remain bounded"
    );
    drop(stuck_client);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The quit write sweeps cut-off write halves itself, once it has written (and also
/// when it has nothing to write): a sweep after a timed-out write could take the half
/// of a write still running.
#[tokio::test]
async fn the_quit_write_sweeps_cut_off_halves_after_writing() {
    use super::{App, Config};
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-quit-halves-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    let half = dir.join("pending-drafts.json.99999-0.new");

    // Nothing to write: the half still goes.
    std::fs::write(&half, b"half-written-secret").unwrap();
    let mut idle = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        None,
        crate::theme::ColorScheme::Dark,
    );
    super::persist_pending_drafts_on_quit(&mut idle, &file).await;
    assert!(!half.exists());
    assert!(!file.exists());

    // A draft to write: written, and the half gone.
    std::fs::write(&half, b"half-written-secret").unwrap();
    let (handle, _commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        id: "!a:x".to_owned(),
        name: "Room A".to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }]));
    app.on_worker_crashed(false);
    app.composer.set_text("offline text");
    super::persist_pending_drafts_on_quit(&mut app, &file).await;
    assert!(!half.exists());
    assert!(matches!(
        crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
        crate::app::PendingDraftsLoad::Ready(drafts) if drafts.len() == 1
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

/// An applied drafts file in a folder that takes no new names (so it can be neither
/// removed nor set aside) is emptied where it is: the next run applies nothing again.
#[test]
fn an_applied_drafts_file_that_cannot_be_removed_or_set_aside_is_emptied_in_place() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-read-only-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    std::fs::write(
        &file,
        br#"{"version":1,"owner":"@alice:x","drafts":[{"room_id":"!a:x","thread":null,"text":"already in the store"}]}"#,
    )
    .unwrap();
    assert!(matches!(
        crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
        crate::app::PendingDraftsLoad::Ready(drafts) if drafts.len() == 1
    ));
    let mode = |mode: u32| {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o500);
    // A user the folder's mode does not stop (root) can remove the file: nothing to
    // test then.
    if std::fs::write(dir.join("probe"), b"").is_ok() {
        mode(0o700);
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    super::remove_or_set_aside_pending_drafts_sync(&file, "@alice:x");
    mode(0o700);
    match crate::app::load_pending_drafts_for_user(&file, "@alice:x") {
        crate::app::PendingDraftsLoad::Ready(drafts) => assert!(drafts.is_empty()),
        _ => panic!("the file must stay Alice's, holding no draft"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pending_drafts_timeout_locks_file_and_startup_sweeps_written_halves() {
    use super::{App, Config};
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-drafts-timeout-halves-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    let half = dir.join("pending-drafts.json.99999-0.new");
    std::fs::write(&file, b"existing-unread").unwrap();
    std::fs::write(&half, b"half-written-secret").unwrap();

    // Startup sweep removes cut-off `.new` halves while leaving `pending-drafts.json` alone.
    crate::storage::remove_written_halves(&file);
    assert!(
        !half.exists(),
        "cut-off write half must be swept at startup"
    );
    assert_eq!(
        std::fs::read(&file).unwrap(),
        b"existing-unread",
        "startup sweep must leave pending-drafts.json untouched"
    );

    // Timed-out load marks the file locked so quit will NOT overwrite unread drafts.
    let (h, _c) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        id: "!a:x".to_owned(),
        name: "Room A".to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }]));
    super::apply_loaded_pending_drafts(&mut app, "@alice:x", Err(()));
    app.on_worker_crashed(false);
    app.composer.set_text("new offline text");
    assert!(
        app.take_unsaved_drafts_for_quit().is_none(),
        "timed-out read must lock file so quit never overwrites unread drafts"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
