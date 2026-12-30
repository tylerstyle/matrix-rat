//! Whether an action goes on while its key is held is said in its row of the table
//! ([`crate::action::table::Held`]). Here it is found out by doing each one several times: what
//! brings something else every time is a step through something long, and goes on. What comes back
//! to where it was, opens something, or changes nothing more is done once.

use std::time::Duration;

use crate::action::table::{ACTIONS, Held};
use crate::action::{Action, Pane};
use crate::app::needs::{self, Seat};
use crate::app::{App, OsRequest, samples};
use crate::audio::{Control, PlayerEvent, PlayerUpdate, Reported};
use crate::matrix::{MatrixEvent, RoomCategory, SpaceSummary};
use crate::model::Message;
use crate::ui::rows_in_view::none;

/// More than the panes, or the speeds of the audio, need to be back at the first.
const TIMES: usize = 6;

/// They bring something else every time, and still each time is for a press of its own.
const EACH_FOR_ITSELF: &[(Action, &str)] = &[
    (
        Action::CycleTheme,
        "each theme is to be looked at before the next one",
    ),
    (
        Action::RoomActive,
        "each room that it opens counts as read from then on",
    ),
];

/// How long the sound is that plays, in the middle of which it begins.
const LONG: Duration = Duration::from_secs(180);

/// A room in the middle of many, in many spaces and with a long text begun. In the middle of its
/// messages one is selected, and it plays.
fn in_the_middle(pane: Pane) -> Seat {
    let mut seat = Seat::new();
    let id = |at: usize| format!("!{at}:example.org");
    let mut rooms: Vec<_> = (0..20)
        .map(|at| samples::room(&id(at), &format!("Room {at:02}"), RoomCategory::Room))
        .collect();
    rooms.push(samples::room(samples::ROOM, "Room 10b", RoomCategory::Room));
    seat.app.on_matrix(MatrixEvent::Rooms(rooms));
    for room in &mut seat.app.rooms {
        room.unread = 1;
        room.mention = true;
        room.mentions = 1;
    }
    let spaces = (0..20).map(|at| SpaceSummary {
        id: format!("!space{at}:example.org"),
        name: format!("Space {at}"),
        level: 0,
        rooms: (0..20).map(id).chain([samples::ROOM.to_owned()]).collect(),
        children: Vec::new(),
        can_edit: true,
    });
    seat.app.on_matrix(MatrixEvent::Spaces(spaces.collect()));
    for _ in 0..10 {
        seat.app.carry_out(Action::SpaceNext);
    }

    let all = needs::messages();
    let sound = all.last().expect("the sound that plays").clone();
    let text = |at: usize| Message {
        id: format!("${at}:example.org"),
        item: None,
        body: format!("Message {at}"),
        ..all[1].clone()
    };
    let mut many: Vec<Message> = (0..200).map(text).collect();
    many.push(sound);
    many.extend((200..400).map(text));
    seat.say(many);
    seat.app.play_test_sound_in_browser(true, LONG / 2, LONG);
    seat.app.composer.set_text("Lunch at one?");
    let sound = |message: &Message| message.id == "test-sound";
    seat.app.timeline.selected = seat.app.messages().iter().position(sound);
    seat.app.set_focus(pane);
    // (Of the rooms, in whatever order they are.)
    seat.app.sidebar.cursor = 10;
    seat.seen();
    seat
}

/// The page around the app plays on from where it was told to, and says so.
fn page_seeks(app: &mut App, at: &mut Duration) {
    for request in app.take_os_requests() {
        if let OsRequest::AudioControl {
            id,
            control: Control::Seek(seconds),
        } = request
        {
            let by = Duration::from_secs(seconds.unsigned_abs().into());
            *at = match seconds < 0 {
                true => at.saturating_sub(by),
                false => (*at + by).min(LONG),
            };
            let event = PlayerEvent::State(Reported {
                position: Some(*at),
                paused: false,
                length: Some(LONG),
            });
            app.on_audio(PlayerUpdate { id, event });
        }
    }
}

/// Whether the action brings something else every time, in the same place.
fn steps(action: Action, pane: Pane) -> bool {
    let mut seat = in_the_middle(pane);
    let mut before = vec![seat.seen()];
    let mut plays_at = LONG / 2;
    for _ in 0..TIMES {
        seat.app.perform(action);
        page_seeks(&mut seat.app, &mut plays_at);
        let now = seat.seen();
        let elsewhere = seat.app.modal.is_some() || seat.app.help_open;
        if elsewhere || before.contains(&now) {
            return false;
        }
        before.push(now);
    }
    true
}

#[test]
fn an_action_that_is_a_step_goes_on_while_its_key_is_held_and_no_other() {
    let mut wrong = Vec::new();
    for spec in ACTIONS {
        let action = spec.action;
        let steps = [Pane::Sidebar, Pane::Timeline, Pane::Composer]
            .into_iter()
            .any(|pane| steps(action, pane));
        let named = EACH_FOR_ITSELF.iter().any(|(other, _)| *other == action);
        let row = action.facts().held;
        match (row, steps, named) {
            (Held::Repeats, true, false)
            | (Held::Once, false, false)
            | (Held::Once, true, true) => {}
            (Held::Once, true, false) => wrong.push(format!(
                "`{}` brings something else every time. If it goes one step farther, its row in \
                 engine/src/action/table.rs says Repeats. If each time is for a press of its own, \
                 name it with the reason in EACH_FOR_ITSELF in engine/src/app/once/steps.rs",
                spec.name
            )),
            (Held::Repeats, false, _) => wrong.push(format!(
                "`{}` is no step here, one farther every time. So its row in \
                 engine/src/action/table.rs says Once, or `in_the_middle` in \
                 engine/src/app/once/steps.rs has to have more of what it steps through",
                spec.name
            )),
            (_, _, true) => wrong.push(format!(
                "take `{}` out of EACH_FOR_ITSELF in engine/src/app/once/steps.rs",
                spec.name
            )),
        }
    }
    none(&wrong);
}
