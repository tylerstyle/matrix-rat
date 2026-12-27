//! Whether something still waits to be sent, for the question before a logout, which deletes the
//! send queue with the rest. The app sees the open room; what waits in the others, also since
//! before the start, the worker has to say.

use std::time::Duration;

use super::App;
use super::question::About;
use crate::matrix::{MatrixCmd, Queued};
use crate::model::{Message, Room, SendState};
use crate::time::Instant;

/// While the question stands it is asked again this long after the last time: what waited may be
/// sent meanwhile.
const AGAIN: Duration = Duration::from_secs(1);
/// And so long after one that got no answer: a worker that starts its session anew gives none.
const UNANSWERED: Duration = Duration::from_secs(5);

/// What the worker said last, and what it was asked since.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Seen {
    said: Queued,
    /// Not answered yet.
    request: Option<u64>,
    asked_at: Option<Instant>,
}

#[cfg(test)]
impl Seen {
    pub(crate) fn is_answered(&self) -> bool {
        self.said != Queued::Unknown
    }
}

impl App {
    /// Until the answer is there, the one before it holds.
    pub(super) fn ask_queued(&mut self) {
        if self.is_demo() || !self.worker_live() {
            return;
        }
        let request = self.devices.next_request + 1;
        self.devices.next_request = request;
        self.queued.request = Some(request);
        self.queued.asked_at = Some(Instant::now());
        self.send_matrix(MatrixCmd::AskQueued { request });
    }

    /// Without a request it is of the session that waits for a login again.
    pub(super) fn on_queued(&mut self, request: Option<u64>, queued: Queued) {
        if request.is_none() || request == self.queued.request {
            self.queued.said = queued;
            self.queued.request = None;
        }
    }

    pub(super) fn queued_tick(&mut self) {
        let pause = match self.queued.request {
            Some(_) => UNANSWERED,
            None => AGAIN,
        };
        let long_ago = |at: Instant| at.elapsed() >= pause;
        if self.question() == Some(&About::Logout) && self.queued.asked_at.is_none_or(long_ago) {
            self.ask_queued();
        }
    }

    /// Whether something waits to be sent, or a change to it, or a file is on its way: as the
    /// worker said, and what the app knows since.
    pub(super) fn unsent(&self) -> Queued {
        let waiting = |messages: &[Message]| {
            let mut all = messages.iter();
            all.any(|one| one.state == SendState::Sending || one.failed_any())
        };
        let open = self.open_room_id();
        let mut rooms = self.rooms.iter();
        let is_open = |room: &&Room| Some(room.id.as_str()) == open;
        // A room whose thread is open keeps its own messages beside the thread's.
        let in_room = self.threads.open.as_ref();
        let here = self.sends_out()
            || in_room.is_some_and(|view| waiting(view.room_messages()))
            || rooms
                .find(is_open)
                .is_some_and(|room| waiting(&room.messages));
        let said = match self.is_demo() {
            true => Queued::Nothing,
            false => self.queued.said,
        };
        match said {
            _ if here => Queued::Something,
            // Of a room that is not open the app has what it saw there last.
            Queued::Unknown if self.rooms.iter().any(|room| waiting(&room.messages)) => {
                Queued::Something
            }
            Queued::Unknown | Queued::Nothing | Queued::Something => said,
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::Action;
    use crate::matrix::{
        BackupStatus, MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget, RecoveryStatus, Security,
    };
    use crate::modal::LoginForm;
    use crate::time::given::GivenClock;

    /// An app with an account whose keys are backed up, in which everything it knows of is sent.
    fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
        let (handle, commands) = MatrixHandle::for_test();
        let mut app = App::demo();
        app.is_demo = false;
        app.matrix = Some(handle);
        app.on_matrix(MatrixEvent::Security(Security {
            backup: BackupStatus::Enabled,
            recovery: RecoveryStatus::Ready,
            ..Security::default()
        }));
        (app, commands)
    }

    /// The numbers the worker was asked with since the last time.
    fn asked(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<u64> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::AskQueued { request } => Some(request),
                _ => None,
            })
            .collect()
    }

    fn answer(app: &mut App, request: u64, queued: Queued) {
        let request = Some(request);
        app.on_matrix(MatrixEvent::Queued { request, queued });
    }

    fn warns(app: &App) -> bool {
        let losses = app.logout_losses();
        losses.is_some_and(|losses| losses.contains("not sent yet"))
    }

    /// The app has nothing of a room it has not opened since the start. The settings ask when
    /// they open, so that the answer is there before "Log out" is pressed.
    #[test]
    fn a_logout_says_that_something_waits_in_a_room_nobody_opened() {
        let (mut app, mut commands) = connected();
        app.perform(Action::OpenSettings);
        let [request] = asked(&mut commands)[..] else {
            panic!("not asked once");
        };
        // (Nobody knows yet: that nothing is lost would be a guess.)
        assert!(warns(&app));
        answer(&mut app, request, Queued::Nothing);
        assert_eq!(app.logout_losses(), None);
        app.modal = None;
        app.perform(Action::OpenSettings);
        let [request] = asked(&mut commands)[..] else {
            panic!("not asked anew");
        };
        answer(&mut app, request, Queued::Something);
        assert!(warns(&app));
    }

    /// The store cannot be read: the user hears of messages that may be lost.
    #[test]
    fn where_nobody_knows_it_does_not_say_that_nothing_is_lost() {
        let (mut app, mut commands) = connected();
        app.ask_queued();
        let request = asked(&mut commands)[0];
        answer(&mut app, request, Queued::Unknown);
        assert!(warns(&app));
        // The demo has no worker, and sends nothing.
        (app.is_demo, app.matrix) = (true, None);
        assert_eq!(app.logout_losses(), None);
    }

    #[test]
    fn only_the_answer_to_the_last_question_counts() {
        let (mut app, mut commands) = connected();
        app.ask_queued();
        app.ask_queued();
        let [first, second] = asked(&mut commands)[..] else {
            panic!("not asked twice");
        };
        answer(&mut app, second, Queued::Something);
        answer(&mut app, first, Queued::Nothing);
        assert!(warns(&app));
        app.reset_session();
        answer(&mut app, second, Queued::Nothing);
        assert_eq!(app.queued, Seen::default());
    }

    /// What is in the open room the app sees itself, before any answer. A room that is not open
    /// shows what it showed last, which may be sent by now.
    #[test]
    fn a_message_counts_while_it_is_on_its_way_and_no_longer() {
        let (mut app, _commands) = connected();
        app.on_matrix(MatrixEvent::Queued {
            request: None,
            queued: Queued::Nothing,
        });
        let open = app.active;
        app.rooms[open].messages[0].state = SendState::Sending;
        assert!(warns(&app));
        app.rooms[open].messages[0].state = SendState::Sent;
        let other = (0..app.rooms.len()).find(|room| *room != open).unwrap();
        app.rooms[other].messages.push(Message {
            state: SendState::Sending,
            ..Message::default()
        });
        assert_eq!(app.logout_losses(), None);
    }

    /// The user reads the question while the connection comes back and everything goes out. A
    /// worker that starts its session anew answers nothing: it is asked again later.
    #[test]
    fn while_the_question_stands_the_worker_is_asked_again() {
        let clock = GivenClock::start();
        let (mut app, mut commands) = connected();
        app.perform(Action::OpenSettings);
        let first = asked(&mut commands);
        answer(&mut app, first[0], Queued::Something);
        clock.pass(AGAIN);
        app.on_tick();
        assert_eq!(asked(&mut commands).len(), 0, "nobody is at \"Log out\"");

        app.set_window_asks(Some(About::Logout));
        app.on_tick();
        let [request] = asked(&mut commands)[..] else {
            panic!("not asked again");
        };
        clock.pass(AGAIN);
        app.on_tick();
        assert_eq!(asked(&mut commands).len(), 0, "the answer is still to come");
        answer(&mut app, request, Queued::Nothing);
        assert!(!warns(&app));
        app.on_tick();
        assert_eq!(asked(&mut commands).len(), 1);
        clock.pass(UNANSWERED);
        app.on_tick();
        assert_eq!(asked(&mut commands).len(), 1, "that one got no answer");
    }

    /// The login form of a session that waits for a login again has "Log out", too. Of an
    /// answer that is still on its way from the session before it takes nothing.
    #[test]
    fn the_logout_of_the_login_form_says_that_something_waits() {
        let (mut app, mut commands) = connected();
        app.ask_queued();
        let late = asked(&mut commands)[0];
        app.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://matrix.example.org".to_owned(),
                user_id: "@me:example.org".to_owned(),
                device_id: "DEVICE".to_owned(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "Log in again.".to_owned(),
        });
        let warned = |app: &App| app.logout_offer().contains("not sent yet");
        answer(&mut app, late, Queued::Nothing);
        assert!(warned(&app));
        let request = None;
        for (queued, warns) in [
            (Queued::Something, true),
            (Queued::Unknown, true),
            (Queued::Nothing, false),
        ] {
            app.on_matrix(MatrixEvent::Queued { request, queued });
            assert_eq!(warned(&app), warns, "{queued:?}");
        }
        assert_eq!(app.logout_offer(), LoginForm::LOGOUT_OFFER);
    }
}
