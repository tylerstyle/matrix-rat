use anyhow::Result;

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
    let coalesced = crate::shell::terminal::coalesce_terminal_events(vec![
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
fn turn(
    input: &mut ArmOnce,
    cx: &mut std::task::Context<'_>,
) -> Option<crate::shell::terminal::InputBatch> {
    let mut next = std::pin::pin!(crate::shell::terminal::next_input_batch(input));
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
    for _ in 0..crate::shell::terminal::DRAIN_MAX_INPUT + 6 {
        input.push(typed('x'));
    }
    let first = turn(&mut input, &mut cx).unwrap();
    assert_eq!(first.events.len(), crate::shell::terminal::DRAIN_MAX_INPUT);
    assert_eq!(turn(&mut input, &mut cx).unwrap().events.len(), 6);
    assert!(turn(&mut input, &mut cx).is_none());

    // What was read before an error or the end is handed on with it.
    input.push(typed('y'));
    input.push(Err(std::io::Error::other("gone")));
    input.push(typed('z'));
    let failed = turn(&mut input, &mut cx).unwrap();
    assert_eq!(failed.events.len(), 1);
    assert!(matches!(
        failed.end,
        Some(crate::shell::terminal::InputEnd::Failed(_))
    ));
    input.closed = true;
    let closed = turn(&mut input, &mut cx).unwrap();
    assert_eq!(closed.events, vec![typed('z').unwrap()]);
    assert!(matches!(
        closed.end,
        Some(crate::shell::terminal::InputEnd::Closed)
    ));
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
    crate::shell::terminal::apply_input_batch(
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
    crate::shell::terminal::apply_input_batch(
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
    crate::shell::terminal::apply_input_queue(&mut pending, &mut app);
    assert!(pending.is_empty());
    assert_eq!(app.composer.text(), "draftab");
}
