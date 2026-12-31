//! What an action needs before it does anything: nothing, an open chat, or a message that is
//! selected in it. Its row in [`crate::action::table`] says so ([`About`]), and here it is found
//! out without asking the table: every action is carried out in the same situations with no chat
//! open, with a chat and no message selected, and with one selected. Where it first does something
//! is what it is about.
//!
//! To do something is to change what is on the screen, or to ask something of the worker or of the
//! shell around the app. Words that only say why nothing happened do not count.

use std::path::PathBuf;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use tokio::sync::mpsc::UnboundedReceiver;

use super::samples::{ME, ROOM};
use super::voice::VoiceNote;
use super::{App, ComposeMode, samples};
use crate::action::table::{ACTIONS, About};
use crate::action::{Action, Pane};
use crate::audio::recorder::Tool;
use crate::audio::{NoPlayer, Player, recorder};
use crate::matrix::{
    HeldUp, MatrixCmd, MatrixEvent, MatrixHandle, NotSent, RingingCall, RoomCategory, SpaceSummary,
    SyncStatus,
};
use crate::modal::Setting;
use crate::model::{ItemRef, Message, RoomKind, UtdWhy};
use crate::notes::{NoTranscriber, NoTranslator, NoteKind, NoteState, Transcriber, Translator};
use crate::probes::{NothingHere, Probes};
use crate::time::given::GivenClock;
use crate::ui::hit::HitId;
use crate::{catchup, clipboard, doctor, editor, notify};

/// Actions that are about something else than what they do in these situations says.
const OTHERWISE: &[(Action, About, &str)] = &[
    (
        Action::Focus(Pane::Sidebar),
        About::App,
        "with no chat open the room list has the focus already",
    ),
    (
        Action::FocusDir(crate::action::Dir::Left),
        About::App,
        "with no chat open the room list has the focus already",
    ),
    (
        Action::OpenEmoji,
        About::Chat,
        "the picker opens anywhere, but what is picked goes into the message box",
    ),
    (
        Action::PlayAudio,
        About::Message,
        "it stops what plays, whatever is selected",
    ),
];

/// Actions no key can be bound to, with what they need. Those that are left out are buttons of
/// windows: they do something only there.
const WITHOUT_A_KEY: &[Action] = &[
    Action::OpenRoom(0),
    Action::SelectTheme(1),
    Action::Setting(Setting::TypingNotices),
    Action::ShowCrashNote,
    Action::RestartWorker,
];

/// A machine with an editor, a clipboard and a command for summaries. None of them is started:
/// that is the shell's to do, and there is none here.
struct Machine;

impl Probes for Machine {
    fn summary(&self, _setting: &str) -> Result<catchup::Command, catchup::NoCommand> {
        let program = PathBuf::from("/nonexistent/summary");
        Ok(catchup::Command::for_test(program, Vec::new()))
    }

    fn editor(&self) -> Result<Vec<String>, editor::Failure> {
        Ok(vec!["/nonexistent/editor".to_owned()])
    }

    fn clipboard_tools(&self) -> Vec<clipboard::Tool> {
        vec![clipboard::Tool::WlPaste]
    }

    fn truecolor(&self) -> bool {
        NothingHere.truecolor()
    }

    fn no_color(&self) -> bool {
        NothingHere.no_color()
    }

    fn ssh(&self) -> bool {
        NothingHere.ssh()
    }

    fn notify_auto(&self) -> notify::NotifyMode {
        NothingHere.notify_auto()
    }

    fn player(&self, setting: &str) -> Result<Player, NoPlayer> {
        NothingHere.player(setting)
    }

    fn recorder(
        &self,
        setting: &str,
        ssh: bool,
    ) -> Result<recorder::Recorder, recorder::NoRecorder> {
        NothingHere.recorder(setting, ssh)
    }

    fn transcriber(&self, command: &str, model: &str) -> Result<Transcriber, NoTranscriber> {
        NothingHere.transcriber(command, model)
    }

    fn translator(&self, command: &str) -> Result<Translator, NoTranslator> {
        NothingHere.translator(command)
    }

    fn environment(&self) -> doctor::Facts {
        NothingHere.environment()
    }
}

/// An app with an account, its rooms and its worker, and what it asked of that.
pub(super) struct Seat {
    pub(super) app: App,
    terminal: Terminal<TestBackend>,
    pub(super) commands: UnboundedReceiver<MatrixCmd>,
    pub(super) clock: GivenClock,
}

const BESIDE: &str = "!beside:example.org";

/// The messages of the open room: one of each kind that an action asks for.
pub(super) fn messages() -> Vec<Message> {
    let mut messages = samples::messages();
    let mut code = messages[1].clone();
    code.id = "$code:example.org".into();
    code.item = Some(crate::model::ItemRef::Event(code.id.clone()));
    code.html = Some("<pre><code>cargo test</code></pre>".into());
    code.reply_event = Some(messages[0].id.clone());
    code.edited = true;
    for message in &mut messages {
        if message.kind == crate::model::MsgKind::Undecryptable {
            message.utd = Some(UtdWhy::NoKey);
        }
    }
    messages.push(code);
    // The one that `App::play_test_sound_in_browser` plays.
    let mut sound = messages[4].clone();
    sound.id = "test-sound".into();
    if let Some(file) = &mut sound.file {
        file.key = "mxc://example.org/test-sound".into();
    }
    messages.push(sound);
    messages
}

/// The rooms, as the worker tells them.
pub(super) fn rooms() -> MatrixEvent {
    MatrixEvent::Rooms(vec![
        samples::room("!above:example.org", "Above", RoomCategory::Room),
        samples::room(ROOM, "Lunch", RoomCategory::Room),
        samples::room(BESIDE, "Beside", RoomCategory::Room),
    ])
}

impl Seat {
    pub(super) fn new() -> Self {
        Self::of_size(100, 30)
    }

    /// The second of three rooms is open, with messages in it, and none is selected.
    pub(super) fn of_size(width: u16, height: u16) -> Self {
        let clock = GivenClock::start();
        let (handle, commands) = MatrixHandle::for_test();
        let mut app = super::random::demo();
        app.set_async_fs_queries(true);
        app.probes = Box::new(Machine);
        let folder = PathBuf::from("/nonexistent");
        app.set_test_player(crate::audio::Kind::Mpv, folder.clone());
        app.set_test_notes(folder.clone(), true);
        let tool = |name| Tool::new(folder.join(name), Vec::new());
        app.set_test_recorder(tool("capture"), tool("encoder"));
        app.is_demo = false;
        app.matrix = Some(handle);
        app.sync = Some(SyncStatus::Synced);
        app.user_id = Some(ME.to_owned());
        app.rooms.clear();
        app.on_matrix(rooms());
        for room in &mut app.rooms {
            room.power.can_pin = true;
        }
        let at = app.rooms.iter().position(|room| room.id == ROOM);
        app.open_room(at.expect("the room is in the list"));
        let mut seat = Self {
            app,
            terminal: Terminal::new(TestBackend::new(width, height)).unwrap(),
            commands,
            clock,
        };
        seat.say(messages());
        seat.app.set_focus(Pane::Composer);
        seat
    }

    /// The worker tells what the open room holds.
    pub(super) fn say(&mut self, messages: Vec<Message>) {
        let event = MatrixEvent::Timeline {
            room_id: self.app.room_id().expect("an open room"),
            generation: self.app.generation,
            messages,
            reached_start: false,
            detached: None,
        };
        self.app.on_matrix(event);
    }

    /// The room that is open.
    fn room(&mut self) -> &mut crate::model::Room {
        &mut self.app.rooms[self.app.active]
    }

    /// What was on the screen when it was looked at last.
    pub(super) fn text(&self) -> String {
        self.terminal.backend().to_string()
    }

    /// What the open window shows, its lines one after another: nothing of its frame, and nothing
    /// that stands around it.
    pub(super) fn window_text(&self) -> String {
        let buffer = self.terminal.backend().buffer();
        let window = self.app.hits.last_rect_of(HitId::Overlay);
        let window = window.unwrap_or_default().intersection(buffer.area);
        let mut shown = String::new();
        for y in window.top()..window.bottom() {
            for x in window.left()..window.right() {
                shown.push_str(buffer[(x, y)].symbol());
            }
            shown.push(' ');
        }
        let is_frame = |c: char| ('\u{2500}'..='\u{257f}').contains(&c);
        let words = shown.split(|c: char| c.is_whitespace() || is_frame(c));
        let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
        words.join(" ")
    }

    /// What is on the screen, without the words of a toast, and what the settings say.
    pub(super) fn seen(&mut self) -> (Buffer, Vec<String>) {
        self.app.toast = None;
        self.terminal
            .draw(|frame| crate::ui::draw(frame, &mut self.app))
            .unwrap();
        self.app.after_draw();
        let settings = Setting::ALL.map(|setting| self.app.setting_value(setting));
        (self.terminal.backend().buffer().clone(), settings.to_vec())
    }

    /// Whether anything was asked of the worker or the shell since the last call.
    fn asked(&mut self) -> bool {
        let app = &mut self.app;
        let shell = [
            !app.take_os_requests().is_empty(),
            app.take_editor_request().is_some(),
            app.take_paste_request().is_some(),
            app.take_pending_copy().is_some(),
            !app.take_fs_queries().is_empty(),
            app.take_audio_start().is_some(),
            app.take_record_start().is_some(),
            !app.take_note_starts().is_empty(),
            app.take_worker_restart_request(),
            std::mem::take(&mut app.suspend_requested),
            std::mem::take(&mut app.should_quit),
        ];
        let mut told = false;
        while self.commands.try_recv().is_ok() {
            told = true;
        }
        told || shell.contains(&true)
    }

    /// Whether the action does something here.
    fn does(&mut self, action: Action) -> bool {
        self.seen();
        let before = self.seen();
        self.asked();
        self.app.carry_out(action);
        self.asked() || self.seen() != before
    }
}

/// What it is called, and what makes it so while the room is open.
pub(super) type Situation = (&'static str, fn(&mut Seat));

/// What can be the case when an action is carried out.
pub(super) const SITUATIONS: &[Situation] = &[
    ("nothing special", |_| {}),
    ("the room list has the focus", |seat| {
        seat.app.set_focus(Pane::Sidebar);
    }),
    ("a filter is typed", |seat| {
        seat.app.carry_out(Action::FocusRoomFilter);
        super::tests::type_text(&mut seat.app, "be");
    }),
    ("a room was open before", |seat| {
        seat.app.record_room_history(BESIDE.to_owned());
    }),
    ("a space", |seat| {
        seat.app.on_matrix(MatrixEvent::Spaces(vec![SpaceSummary {
            id: "!space:example.org".into(),
            name: "Work".into(),
            level: 0,
            rooms: vec![ROOM.to_owned()],
            children: Vec::new(),
            can_edit: true,
        }]));
        seat.app.carry_out(Action::SpaceNext);
    }),
    ("a call rings elsewhere", |seat| {
        seat.app.ringing_call = Some(RingingCall {
            room_id: BESIDE.to_owned(),
            room_name: "Beside".into(),
            caller: "Bob".into(),
            event_id: "$ring:example.org".into(),
        });
    }),
    ("something is written", |seat| {
        super::tests::type_text(&mut seat.app, "Lunch?");
    }),
    ("an answer is written", |seat| {
        seat.app.compose_mode = ComposeMode::Reply(0);
    }),
    ("scrolled up in many messages", |seat| {
        let one = &samples::messages()[1];
        let many = (0..60).map(|at| Message {
            id: format!("${at}:example.org"),
            item: None,
            ..one.clone()
        });
        seat.say(many.collect());
        seat.seen();
        seat.app.timeline.scroll = 40;
    }),
    ("a thread is open", |seat| {
        seat.app.open_thread(0);
        seat.app.set_focus(Pane::Composer);
    }),
    ("an invitation", |seat| {
        seat.room().kind = RoomKind::Invite;
    }),
    ("a join request", |seat| {
        seat.room().kind = RoomKind::Knock;
    }),
    ("the room was replaced, and replaced another", |seat| {
        let lineage = &mut seat.room().lineage;
        lineage.tombstoned = true;
        lineage.successor = Some("!newer:example.org".into());
        lineage.predecessor = Some("!older:example.org".into());
    }),
    ("something was not sent", |seat| {
        seat.app.on_matrix(MatrixEvent::QueueWaits {
            room_id: ROOM.to_owned(),
            held_up: Some(HeldUp::NotSent(Some(NotSent {
                thread: None,
                item: ItemRef::Event(samples::messages()[1].id.clone()),
            }))),
        });
    }),
    ("the identity of people changed", |seat| {
        let watch = seat.app.identities.watch(ROOM.to_owned());
        let people = super::inventory::changed_people();
        seat.app.identities.listed(watch, people, 2);
    }),
    ("a sound plays", |seat| {
        let whole = std::time::Duration::from_secs(60);
        seat.app.play_test_sound_in_browser(true, whole / 4, whole);
    }),
    ("a voice message waits to be sent", |seat| {
        let scope = seat.app.attach_scope().expect("an open room");
        seat.app.set_audio_formats(crate::audio::Formats::ALL);
        let long = std::time::Duration::from_secs(3);
        let voice = VoiceNote::from_bytes(b"OggS".to_vec(), long, vec![100, 1024]);
        seat.app.attach.add_voice(scope, voice, 4);
    }),
    ("messages with notes", |seat| {
        for (event, kind) in [
            ("$sound:example.org", NoteKind::Transcript),
            ("$long:example.org", NoteKind::Translation),
        ] {
            let done = NoteState::Done("Lunch at one?".into());
            seat.app.notes.notes.set_from(event, kind, done, 0);
        }
    }),
    ("a message is saved", |seat| {
        let saved = crate::saved::SavedItem {
            room_id: ROOM.to_owned(),
            event_id: samples::messages()[0].id.clone(),
            thread: None,
            saved_at: 1,
            remind_at: None,
            done: false,
        };
        seat.app.bookmarks.store.add(saved).unwrap();
    }),
    ("the app crashed, and its worker", |seat| {
        let note = crate::crash::format_note(
            seat.app.platform,
            crate::crash::CrashPart::Worker,
            None,
            None,
            None,
            None,
            None,
        );
        seat.app.set_crash_note(Some(note));
        seat.app.on_worker_crashed(false);
    }),
];

/// More messages than [`Seat::new`] has, the line "new" and the day among them.
pub(super) const SELECTED: usize = 14;

/// What the action is about: where it first does something, and in which situation.
fn found_out(action: Action) -> Option<(About, &'static str)> {
    for about in [About::App, About::Chat, About::Message] {
        let selected: Vec<Option<usize>> = match about {
            About::App | About::Chat => vec![None],
            About::Message => (0..SELECTED).map(Some).collect(),
        };
        for (situation, set_up) in SITUATIONS {
            for selected in &selected {
                let mut seat = Seat::new();
                set_up(&mut seat);
                match about {
                    About::App => seat.app.close_chat(),
                    About::Chat => {}
                    About::Message => seat.app.set_focus(Pane::Timeline),
                }
                seat.app.timeline.selected = *selected;
                if seat.does(action) {
                    return Some((about, situation));
                }
            }
        }
    }
    None
}

#[test]
fn an_action_is_about_what_its_row_says() {
    let mut wrong = Vec::new();
    for action in ACTIONS
        .iter()
        .map(|spec| spec.action)
        .chain(WITHOUT_A_KEY.iter().copied())
    {
        let row = action.facts().about;
        let found = found_out(action);
        let named = OTHERWISE.iter().find(|(other, ..)| *other == action);
        let right = match named {
            Some((_, about, _)) => row == *about && found.is_none_or(|(at, _)| at != row),
            None => found.is_some_and(|(at, _)| at == row),
        };
        if !right {
            wrong.push(format!(
                "{action:?}: its row says {row:?}, found out: {found:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
