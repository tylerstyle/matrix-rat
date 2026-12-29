use super::{Hint, hints};
use crate::action::{Action, Pane};
use crate::app::App;
use crate::model::{Message, SendState};

fn texts(app: &App) -> Vec<&'static str> {
    hints(app).iter().map(|hint| hint.text).collect()
}

/// The demo with a message of somebody else selected in the open room.
fn on_a_message(change: fn(&mut Message)) -> App {
    let mut app = App::demo();
    app.screen.width = 200;
    let mut message = Message {
        id: "$m".into(),
        sender: "alice".into(),
        body: "hello".into(),
        time: "10:00".into(),
        ..Message::default()
    };
    change(&mut message);
    let room = app.active;
    app.rooms[room].messages.push(message);
    app.timeline.selected = Some(app.rooms[room].messages.len() - 1);
    app.focus = Pane::Timeline;
    app
}

#[test]
fn each_pane_says_what_its_keys_do() {
    let mut app = on_a_message(|_| {});
    let message = ["reply", "thread", "edit", "react", "delete", "copy", "back"];
    assert_eq!(texts(&app), message);
    app.focus = Pane::Sidebar;
    assert_eq!(texts(&app), ["move", "open", "to filter"]);
    app.focus = Pane::Composer;
    assert_eq!(texts(&app)[..3], ["send", "line break", "select message"]);
}

#[test]
fn where_the_room_list_is_hidden_the_first_hint_leads_to_it() {
    let mut app = on_a_message(|_| {});
    app.screen.width = 40;
    assert_eq!(
        hints(&app)[0],
        Hint {
            key: "☰".to_owned(),
            text: "rooms",
            action: Some(Action::Focus(Pane::Sidebar)),
        }
    );
    app.focus = Pane::Sidebar;
    assert!(!texts(&app).contains(&"rooms"));
}

#[test]
fn a_message_that_was_not_sent_is_tried_again_or_discarded() {
    let app = on_a_message(|message| {
        message.own = true;
        message.state = SendState::Failed;
    });
    assert_eq!(texts(&app), ["try again", "discard", "back"]);
}

#[test]
fn inside_a_thread_there_is_no_thread_but_the_way_back_to_the_room() {
    let mut app = on_a_message(|_| {});
    app.perform(Action::OpenThread);
    assert!(app.thread_open());
    app.focus = Pane::Composer;
    assert_eq!(texts(&app)[0], "back to room");
    app.focus = Pane::Timeline;
    assert!(!texts(&app).contains(&"thread"));
}
