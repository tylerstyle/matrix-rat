//! The worker stops while an answer is on its way, in the windows where that has a page of its own
//! or more to it than being asked again: `open_window` goes through all of them.

use super::super::needs::{SELECTED, Seat};
use super::super::samples::{self, ME, ROOM};
use super::ways::{another_worker, logged_in, refuse, refused, restart, told};
use crate::action::{Action, Pane};
use crate::app::tests::type_text;
use crate::details::{EditHistoryState, SourceState};
use crate::gallery::Walk;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::manage::{Click, NewPopup, PreviewButton, Stage};
use crate::matrix::{
    DirectoryPage, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, PastMessages, PublicRoom,
    SavedCmd, ThreadPage, UserMatch,
};
use crate::modal::Modal;
use crate::model::ItemRef;
use crate::saved::SavedItem;

/// Longer than any search waits for the next letter.
const PAUSE: std::time::Duration = std::time::Duration::from_secs(1);

/// What the worker was asked to look for since the last call.
fn searched(seat: &mut Seat) -> Vec<String> {
    words_in(&told(seat))
}

/// What is to be looked for.
fn words_in(commands: &[MatrixCmd]) -> Vec<String> {
    let words = commands.iter().filter_map(|command| match command {
        MatrixCmd::SearchMessages { query, .. }
        | MatrixCmd::SearchUsers { query, .. }
        | MatrixCmd::SearchDirectory { query, .. } => Some(query.clone()),
        _ => None,
    });
    words.collect()
}

fn press(seat: &mut Seat, code: KeyCode) {
    seat.clock.pass(PAUSE);
    seat.seen();
    let key = KeyEvent::new(code, KeyModifiers::NONE);
    seat.app.on_event(InputEvent::Key(key));
}

/// Time for a search to begin.
fn wait(seat: &mut Seat) {
    seat.clock.pass(PAUSE);
    seat.app.tick_global_search();
    seat.app.tick_user_search();
    seat.app.tick_dir_search();
}

#[test]
fn the_details_of_a_message_say_that_the_connection_stopped() {
    let mut seat = Seat::new();
    seat.app.set_focus(Pane::Timeline);
    let asks = (0..SELECTED).any(|at| {
        seat.app.modal = None;
        seat.app.timeline.selected = Some(at);
        seat.app.perform(Action::MessageDetails);
        matches!(&seat.app.modal, Some(Modal::Details(popup))
            if matches!(popup.source, SourceState::Loading))
    });
    assert!(asks);
    let Some(Modal::Details(popup)) = &mut seat.app.modal else {
        panic!("no details");
    };
    popup.history = EditHistoryState::Loading;

    seat.app.on_worker_crashed(false);
    let Some(Modal::Details(popup)) = &seat.app.modal else {
        panic!("the window stays");
    };
    let stopped = |why: &str| why.contains("connection stopped");
    assert!(matches!(&popup.source, SourceState::Missing(why) if stopped(why)));
    assert!(matches!(&popup.history, EditHistoryState::Failed(why) if stopped(why)));
}

#[test]
fn the_gallery_offers_to_go_on_where_it_was() {
    let mut seat = Seat::new();
    seat.app.perform(Action::OpenGallery);
    let walk = |seat: &Seat| match &seat.app.modal {
        Some(Modal::Gallery(list)) => list.walk.clone(),
        _ => panic!("no gallery"),
    };
    assert!(matches!(walk(&seat), Walk::Running { .. }));
    restart(&mut seat);
    assert!(matches!(walk(&seat), Walk::Paused { .. }));
}

#[test]
fn a_search_in_the_messages_says_that_it_was_cut_short_and_is_made_again() {
    let mut seat = Seat::new();
    seat.app.perform(Action::SearchEverywhere);
    type_text(&mut seat.app, "lunch");
    wait(&mut seat);
    assert_eq!(searched(&mut seat), ["lunch"]);

    seat.app.on_worker_crashed(true);
    seat.seen();
    let words = "The connection stopped before the search was done";
    assert!(seat.text().contains(words), "{}", seat.text());
    restart(&mut seat);
    assert_eq!(searched(&mut seat), ["lunch"]);
    seat.seen();
    assert!(!seat.text().contains(words), "{}", seat.text());
}

#[test]
fn words_typed_while_there_is_no_connection_are_searched_for_once_there_is() {
    let mut seat = Seat::new();
    seat.app.perform(Action::SearchEverywhere);
    seat.app.on_worker_crashed(true);
    type_text(&mut seat.app, "lunch");
    wait(&mut seat);
    seat.seen();
    assert!(seat.text().contains("Not connected"), "{}", seat.text());
    another_worker(&mut seat);
    assert_eq!(searched(&mut seat), ["lunch"]);
}

#[test]
fn a_search_that_was_done_is_not_made_again() {
    let mut seat = Seat::new();
    seat.app.perform(Action::SearchEverywhere);
    type_text(&mut seat.app, "lunch");
    wait(&mut seat);
    let generation = match &seat.app.modal {
        Some(Modal::GlobalSearch(search)) => search.generation,
        _ => panic!("no search"),
    };
    seat.app.on_matrix(MatrixEvent::SearchResults {
        generation,
        hits: Vec::new(),
        done: true,
        note: None,
    });
    restart(&mut seat);
    wait(&mut seat);
    assert!(searched(&mut seat).is_empty());
}

/// The refusal looks like an answer: nothing found, and all looked through.
#[test]
fn a_search_in_the_messages_that_was_refused_says_so_and_is_made_again() {
    let mut seat = Seat::new();
    seat.app.perform(Action::SearchEverywhere);
    type_text(&mut seat.app, "lunch");
    wait(&mut seat);
    let commands = told(&mut seat);
    assert_eq!(words_in(&commands), ["lunch"]);

    seat.app.on_matrix(MatrixEvent::SessionRestarting);
    refuse(&mut seat, commands);
    seat.seen();
    let words = "The connection stopped before the search was done";
    assert!(seat.window_text().contains(words), "{}", seat.window_text());
    logged_in(&mut seat);
    assert_eq!(searched(&mut seat), ["lunch"]);
}

/// The form for a chat, or a room, that is new.
fn new_popup(seat: &Seat) -> &NewPopup {
    match &seat.app.modal {
        Some(Modal::New(popup)) => popup,
        _ => panic!("the window stays"),
    }
}

/// The form in which somebody is looked for to write to them.
fn new_chat() -> Seat {
    let mut seat = Seat::new();
    let direct = Action::Manage(Click::Stage(Stage::Direct));
    seat.app.perform(direct);
    seat
}

/// These letters are typed, and looked for together with the ones before.
fn look_for(seat: &mut Seat, letters: &str, all: &str) {
    type_text(&mut seat.app, letters);
    wait(seat);
    assert_eq!(searched(seat), [all]);
}

fn people_found(seat: &mut Seat, results: Vec<UserMatch>) {
    let generation = new_popup(seat).user_search_gen.expect("a search");
    seat.app.on_matrix(MatrixEvent::UserSearchResults {
        generation,
        results,
        more: false,
    });
}

fn bob() -> UserMatch {
    UserMatch {
        user_id: "@bob:example.org".into(),
        display_name: Some("Bob".into()),
        avatar: None,
    }
}

/// With nobody in the list yet, and with those whom the first letters found.
#[test]
fn the_people_that_were_looked_for_are_looked_for_again() {
    let mut seat = new_chat();
    look_for(&mut seat, "bo", "bo");
    restart(&mut seat);
    wait(&mut seat);
    assert_eq!(searched(&mut seat), ["bo"]);

    people_found(&mut seat, vec![bob()]);
    look_for(&mut seat, "b", "bob");
    restart(&mut seat);
    wait(&mut seat);
    assert_eq!(searched(&mut seat), ["bob"]);
}

/// The refusal looks as if there were nobody of that name.
#[test]
fn people_whom_the_worker_refused_to_look_for_are_looked_for_again() {
    let mut seat = new_chat();
    type_text(&mut seat.app, "bo");
    wait(&mut seat);
    let commands = told(&mut seat);
    assert_eq!(words_in(&commands), ["bo"]);
    refused(&mut seat, commands);
    wait(&mut seat);
    assert_eq!(searched(&mut seat), ["bo"]);
}

/// The list of a server's rooms is open.
fn browse(seat: &mut Seat) {
    seat.app
        .perform(Action::Manage(Click::Stage(Stage::Browse)));
    wait(seat);
    assert_eq!(searched(seat), [""]);
}

/// The worker brings a room of the list, and `has_more` says whether others follow.
fn a_room_is_listed(seat: &mut Seat, has_more: bool) {
    let generation = match &seat.app.modal {
        Some(Modal::New(popup)) => popup.dir_search_gen.unwrap(),
        _ => panic!("no list of rooms"),
    };
    let room = PublicRoom {
        room_id: "!public:example.org".into(),
        name: Some("Public".into()),
        alias: None,
        topic: None,
        avatar: None,
        joined_members: 3,
        world_readable: false,
        knock: false,
        joined: false,
    };
    seat.app
        .on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
            generation,
            append: false,
            rooms: vec![room],
            has_more,
        }));
}

/// Only the worker that brought the first rooms of a server's list can bring the next ones.
#[test]
fn a_list_of_rooms_that_goes_on_is_asked_for_again() {
    let mut seat = Seat::new();
    browse(&mut seat);
    a_room_is_listed(&mut seat, false);
    restart(&mut seat);
    assert!(searched(&mut seat).is_empty(), "all of it is there");
    a_room_is_listed(&mut seat, true);
    restart(&mut seat);
    assert_eq!(searched(&mut seat), [""]);
}

#[test]
fn a_list_of_rooms_that_was_refused_is_asked_for_again() {
    let mut seat = Seat::new();
    seat.app
        .perform(Action::Manage(Click::Stage(Stage::Browse)));
    let commands = told(&mut seat);
    assert_eq!(words_in(&commands), [""]);
    refused(&mut seat, commands);
    assert_eq!(searched(&mut seat), [""]);

    // And the next page of one.
    a_room_is_listed(&mut seat, true);
    seat.app.maybe_load_more_dir(false);
    let commands = told(&mut seat);
    let pages = commands
        .iter()
        .filter(|command| matches!(command, MatrixCmd::DirectoryNextPage { .. }));
    assert_eq!(pages.count(), 1);
    refused(&mut seat, commands);
    assert_eq!(searched(&mut seat), [""]);
}

/// The list stands behind the preview of one of its rooms while the worker is restarted.
#[test]
fn a_list_of_rooms_that_goes_on_is_asked_for_again_as_the_preview_closes() {
    for has_more in [false, true] {
        let mut seat = Seat::new();
        browse(&mut seat);
        a_room_is_listed(&mut seat, has_more);
        press(&mut seat, KeyCode::Enter);
        let stage = |seat: &Seat| match &seat.app.modal {
            Some(Modal::New(popup)) => popup.stage,
            _ => panic!("the window stays"),
        };
        assert_eq!(stage(&seat), Stage::Preview);
        restart(&mut seat);
        assert!(searched(&mut seat).is_empty(), "nobody sees the list");

        press(&mut seat, KeyCode::Esc);
        assert_eq!(stage(&seat), Stage::Browse);
        seat.seen();
        assert!(!seat.text().contains("Loading more"), "{}", seat.text());
        let again: &[&str] = if has_more { &[""] } else { &[] };
        assert_eq!(searched(&mut seat), again, "more to come: {has_more}");
    }
}

/// From where the worker was asked for threads since the last call.
fn threads_asked(seat: &mut Seat) -> Vec<Option<String>> {
    let mut pages = Vec::new();
    while let Ok(command) = seat.commands.try_recv() {
        if let MatrixCmd::ListThreads { from, .. } = command {
            pages.push(from);
        }
    }
    pages
}

#[test]
fn the_first_page_of_threads_is_asked_for_again() {
    let mut seat = Seat::new();
    seat.app.perform(Action::OpenThreads);
    assert_eq!(threads_asked(&mut seat), [None]);

    seat.app.on_worker_crashed(true);
    seat.seen();
    assert!(!seat.text().contains("Loading"), "{}", seat.text());
    another_worker(&mut seat);
    assert_eq!(threads_asked(&mut seat), [None]);
}

/// What the loaded messages know of fills the window, and is not all.
#[test]
fn the_first_page_of_threads_is_asked_for_again_below_many_that_are_known() {
    let mut seat = Seat::new();
    let messages = super::super::needs::messages();
    let root = messages.iter().find(|message| message.thread.is_some());
    let root = root.expect("a message with a thread");
    let roots = (0..40).map(|at| {
        let mut root = root.clone();
        root.id = format!("$root{at}:example.org");
        root.item = Some(ItemRef::Event(root.id.clone()));
        root
    });
    seat.say(roots.collect());
    seat.app.perform(Action::OpenThreads);
    assert_eq!(threads_asked(&mut seat), [None]);
    seat.seen();
    restart(&mut seat);
    assert_eq!(threads_asked(&mut seat), [None]);
}

#[test]
fn the_next_page_of_threads_is_asked_for_again() {
    let mut seat = Seat::new();
    seat.app.perform(Action::OpenThreads);
    let Some(Modal::Threads(popup)) = &seat.app.modal else {
        panic!("no threads");
    };
    let page = ThreadPage {
        room_id: popup.room_id.clone(),
        generation: popup.generation,
        threads: Vec::new(),
        next: Some("older".into()),
    };
    seat.app.on_matrix(MatrixEvent::Threads(page));
    seat.app.load_more_threads();
    let older = [Some("older".to_owned())];
    assert_eq!(threads_asked(&mut seat)[1..], older);
    restart(&mut seat);
    assert_eq!(threads_asked(&mut seat), older);
}

/// The room can have threads that the loaded messages do not know of.
#[test]
fn the_threads_opened_while_there_is_no_connection_are_asked_for_once_there_is() {
    let mut seat = Seat::new();
    seat.app.on_worker_crashed(true);
    seat.app.perform(Action::OpenThreads);
    seat.seen();
    assert!(
        !seat.text().contains("No threads in this room"),
        "{}",
        seat.text()
    );
    another_worker(&mut seat);
    assert_eq!(threads_asked(&mut seat), [None]);
}

/// How often the worker is to measure its stores.
fn measures(commands: &[MatrixCmd]) -> usize {
    let measure = |command: &&MatrixCmd| matches!(command, MatrixCmd::MeasureStores { .. });
    commands.iter().filter(measure).count()
}

/// A worker that starts anew refuses everything at once, and what it could not measure is not
/// measured again.
#[test]
fn the_doctor_opened_during_a_restart_measures_once_there_is_a_connection() {
    let mut seat = Seat::new();
    seat.app.on_matrix(MatrixEvent::SessionRestarting);
    seat.app.perform(Action::Doctor);
    assert_eq!(measures(&told(&mut seat)), 0);
    logged_in(&mut seat);
    assert_eq!(measures(&told(&mut seat)), 1);
}

#[test]
fn what_the_worker_refused_to_measure_is_measured_once_there_is_a_connection() {
    let mut seat = Seat::new();
    seat.app.perform(Action::Doctor);
    let commands = told(&mut seat);
    assert_eq!(measures(&commands), 1);
    refused(&mut seat, commands);
    assert_eq!(measures(&told(&mut seat)), 1);
}

/// Which saved messages the worker was asked about since the last call.
fn saved_asked(seat: &mut Seat) -> Vec<String> {
    let mut events = Vec::new();
    while let Ok(command) = seat.commands.try_recv() {
        if let MatrixCmd::Saved(SavedCmd::Fetch { items, .. }) = command {
            events.extend(items.into_iter().map(|(_, event)| event));
        }
    }
    events
}

#[test]
fn the_texts_of_saved_messages_are_asked_for_again() {
    let mut seat = Seat::new();
    let saved = SavedItem {
        room_id: ROOM.to_owned(),
        event_id: "$saved:example.org".into(),
        thread: None,
        saved_at: 1,
        remind_at: None,
        done: false,
    };
    seat.app.bookmarks.store.add(saved).unwrap();
    seat.app.perform(Action::OpenSaved);
    assert_eq!(saved_asked(&mut seat), ["$saved:example.org"]);
    restart(&mut seat);
    assert_eq!(saved_asked(&mut seat), ["$saved:example.org"]);

    // While the worker starts anew it is not asked, for it refuses everything.
    seat.app.modal = None;
    seat.app.on_matrix(MatrixEvent::SessionRestarting);
    seat.app.perform(Action::OpenSaved);
    seat.app.on_tick();
    assert!(saved_asked(&mut seat).is_empty());
    seat.app.on_matrix(MatrixEvent::LoggedIn {
        user_id: ME.to_owned(),
    });
    seat.app.on_tick();
    assert_eq!(saved_asked(&mut seat), ["$saved:example.org"]);
}

/// Whether there is something to say about a person before the past of the room goes to them.
#[test]
fn a_person_to_invite_is_asked_about_again() {
    let mut seat = Seat::new();
    let people = |seat: &mut Seat| {
        let mut asked = Vec::new();
        while let Ok(command) = seat.commands.try_recv() {
            if let MatrixCmd::Manage(ManageCmd::CheckPerson { user_id, .. }) = command {
                asked.push(user_id);
            }
        }
        asked
    };
    seat.app.perform(Action::InviteUser);
    let Some(Modal::New(popup)) = &mut seat.app.modal else {
        panic!("no invitation");
    };
    popup.past = Some(PastMessages::Shareable);
    type_text(&mut seat.app, "@bob:example.org");
    wait(&mut seat);
    assert_eq!(people(&mut seat), ["@bob:example.org"]);
    restart(&mut seat);
    assert_eq!(people(&mut seat), ["@bob:example.org"]);
}

#[test]
fn details_opened_while_there_is_no_connection_say_so() {
    let mut seat = Seat::new();
    seat.app.set_focus(Pane::Timeline);
    seat.app.timeline.selected = Some(0);
    seat.app.on_worker_crashed(true);
    seat.app.perform(Action::MessageDetails);
    let Some(Modal::Details(popup)) = &seat.app.modal else {
        panic!("no details");
    };
    let SourceState::Missing(why) = &popup.source else {
        panic!("nobody can bring the source");
    };
    assert!(why.contains("Not connected"), "{why}");
}

/// The window has said by then that the source does not come, and what to make of it.
#[test]
fn details_that_were_refused_say_that_the_connection_stopped() {
    let mut seat = Seat::new();
    seat.app.set_focus(Pane::Timeline);
    let edited = seat.app.messages().iter().position(|it| it.edited);
    seat.app.timeline.selected = Some(edited.expect("a message that was edited"));
    seat.app.perform(Action::MessageDetails);
    let commands = told(&mut seat);
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, MatrixCmd::FetchEditHistory { .. }))
    );
    refused(&mut seat, commands);
    let Some(Modal::Details(popup)) = &seat.app.modal else {
        panic!("the window stays");
    };
    let stopped = |why: &str| why.contains("connection stopped");
    assert!(matches!(&popup.source, SourceState::Missing(why) if stopped(why)));
    assert!(matches!(&popup.history, EditHistoryState::Failed(why) if stopped(why)));
}

#[test]
fn emoji_picked_while_there_is_no_connection_have_the_custom_ones_once_there_is() {
    let mut seat = Seat::new();
    seat.app.on_worker_crashed(true);
    seat.app.perform(Action::OpenEmoji);
    assert!(matches!(seat.app.modal, Some(Modal::Emoji(_))));
    another_worker(&mut seat);
    let mut asked = 0;
    while let Ok(command) = seat.commands.try_recv() {
        asked += usize::from(matches!(command, MatrixCmd::EnsureEmotePacks { .. }));
    }
    assert_eq!(asked, 1);
}

/// The rooms of which a preview was asked for.
fn previews(commands: &[MatrixCmd]) -> Vec<&str> {
    let previews = commands.iter().filter_map(|command| match command {
        MatrixCmd::Manage(ManageCmd::Preview { target, .. }) => Some(target.as_str()),
        _ => None,
    });
    previews.collect()
}

#[test]
fn a_room_looked_at_while_there_is_no_connection_is_previewed_once_there_is() {
    let mut seat = Seat::new();
    browse(&mut seat);
    a_room_is_listed(&mut seat, false);
    seat.app.on_worker_crashed(true);
    press(&mut seat, KeyCode::Down);
    press(&mut seat, KeyCode::Enter);
    let Some(Modal::New(popup)) = &seat.app.modal else {
        panic!("the window stays");
    };
    assert_eq!(popup.stage, Stage::Preview);
    another_worker(&mut seat);
    let commands = told(&mut seat);
    assert_eq!(previews(&commands), ["!public:example.org"]);

    // One that has come is not asked for again.
    let (_, preview) = samples::MANAGE
        .iter()
        .find(|(kind, _)| *kind == "Preview")
        .unwrap();
    let came = preview(&samples::Asked {
        app: &seat.app,
        commands: &commands,
    });
    for event in came {
        seat.app.on_matrix(MatrixEvent::Manage(event));
    }
    restart(&mut seat);
    assert!(previews(&told(&mut seat)).is_empty());
}

/// The preview of a room is open, and was asked for in what is returned.
fn looks_at_a_room(seat: &mut Seat) -> Vec<MatrixCmd> {
    browse(seat);
    a_room_is_listed(seat, false);
    press(seat, KeyCode::Down);
    press(seat, KeyCode::Enter);
    assert_eq!(new_popup(seat).stage, Stage::Preview);
    told(seat)
}

fn no_preview(seat: &mut Seat) {
    let request = new_popup(seat).preview_request.expect("a preview");
    seat.app
        .on_matrix(MatrixEvent::Manage(ManageEvent::Preview {
            request,
            result: Err("The server does not know this room".into()),
        }));
}

/// With nobody in the list yet, and with those whom the first letters found.
#[test]
fn people_typed_while_there_is_no_connection_are_looked_for_once_there_is() {
    let mut seat = new_chat();
    seat.app.on_worker_crashed(true);
    type_text(&mut seat.app, "bo");
    wait(&mut seat);
    another_worker(&mut seat);
    wait(&mut seat);
    assert_eq!(searched(&mut seat), ["bo"]);

    people_found(&mut seat, vec![bob()]);
    seat.app.on_worker_crashed(true);
    type_text(&mut seat.app, "b");
    wait(&mut seat);
    another_worker(&mut seat);
    wait(&mut seat);
    assert_eq!(searched(&mut seat), ["bob"]);
}
