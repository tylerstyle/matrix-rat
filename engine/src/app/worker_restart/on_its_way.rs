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
    SavedCmd, ThreadPage, UserMatch, UserProfile,
};
use crate::modal::Modal;
use crate::model::{ItemRef, PinnedMessage};
use crate::people::UserInfoPopup;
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

#[test]
fn a_search_for_people_that_was_answered_is_not_made_again() {
    for results in [Vec::new(), vec![bob()]] {
        let mut seat = new_chat();
        look_for(&mut seat, "bo", "bo");
        let found = results.len();
        people_found(&mut seat, results);
        restart(&mut seat);
        wait(&mut seat);
        assert!(searched(&mut seat).is_empty(), "{found} found");
        assert_eq!(new_popup(&seat).user_results.len(), found);
    }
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

/// The words that were typed into the list, as those that find people.
#[test]
fn rooms_typed_while_there_is_no_connection_are_looked_for_once_there_is() {
    let mut seat = Seat::new();
    browse(&mut seat);
    a_room_is_listed(&mut seat, false);
    seat.app.on_worker_crashed(true);
    type_text(&mut seat.app, "tea");
    wait(&mut seat);
    seat.seen();
    assert!(seat.window_text().contains("Not connected"));
    another_worker(&mut seat);
    assert_eq!(searched(&mut seat), ["tea"]);
    seat.seen();
    assert!(!seat.window_text().contains("Not connected"));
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

/// The server was asked, and that it does not answer is what there is to say.
#[test]
fn a_list_of_rooms_that_failed_is_not_asked_for_again() {
    let mut seat = Seat::new();
    browse(&mut seat);
    let generation = new_popup(&seat).dir_search_gen.expect("a search");
    let message = "The server did not answer".to_owned();
    seat.app.on_matrix(MatrixEvent::DirectoryError {
        generation,
        message: message.clone(),
    });
    restart(&mut seat);
    assert!(searched(&mut seat).is_empty());
    seat.seen();
    assert!(seat.window_text().contains(&message));
}

/// Enter shows the room of that address, but there is nobody to ask for it.
#[test]
fn an_address_entered_while_there_is_no_connection_says_so_only_until_there_is() {
    let mut seat = Seat::new();
    browse(&mut seat);
    seat.app.on_worker_crashed(true);
    type_text(&mut seat.app, "#tea:example.org");
    press(&mut seat, KeyCode::Enter);
    seat.seen();
    assert!(seat.window_text().contains("Not connected"));
    another_worker(&mut seat);
    assert!(searched(&mut seat).is_empty());
    seat.seen();
    assert!(seat.window_text().contains("Enter shows the room"));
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

/// What is there of it stays to be read, and the rest is asked for later.
#[test]
fn back_from_a_preview_without_a_connection_the_list_of_rooms_is_as_it_was() {
    let mut seat = Seat::new();
    browse(&mut seat);
    a_room_is_listed(&mut seat, true);
    seat.app.maybe_load_more_dir(false);
    assert!(new_popup(&seat).dir_loading_more);
    press(&mut seat, KeyCode::Enter);
    seat.app.on_worker_crashed(true);
    for _ in 0..2 {
        assert_eq!(new_popup(&seat).stage, Stage::Preview);
        press(&mut seat, KeyCode::Esc);
        assert_eq!(new_popup(&seat).stage, Stage::Browse);
        seat.seen();
        let shown = seat.window_text();
        assert!(shown.contains("1+ public rooms"), "{shown}");
        assert!(!shown.contains("loading more"), "{shown}");
        press(&mut seat, KeyCode::Enter);
    }
    press(&mut seat, KeyCode::Esc);
    another_worker(&mut seat);
    assert_eq!(searched(&mut seat), [""]);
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

/// To open them again once there is a connection would not help.
#[test]
fn details_of_a_message_that_is_not_sent_say_so_without_a_connection_too() {
    for live in [true, false] {
        let mut seat = Seat::new();
        let mut waits = super::super::needs::messages().swap_remove(0);
        waits.item = Some(ItemRef::Transaction("waits".into()));
        waits.edited = true;
        seat.say(vec![waits]);
        if !live {
            seat.app.on_worker_crashed(true);
        }
        seat.app.set_focus(Pane::Timeline);
        seat.app.timeline.selected = Some(0);
        seat.app.perform(Action::MessageDetails);
        let Some(Modal::Details(popup)) = &seat.app.modal else {
            panic!("no details");
        };
        let is_so = |why: &str| why.contains("has not reached the server yet");
        assert!(
            matches!(&popup.source, SourceState::Missing(why) if is_so(why)),
            "connected: {live}"
        );
        assert!(
            matches!(&popup.history, EditHistoryState::Failed(why) if is_so(why)),
            "connected: {live}"
        );
    }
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

#[test]
fn a_preview_that_was_refused_is_asked_for_again() {
    let mut seat = Seat::new();
    let commands = looks_at_a_room(&mut seat);
    assert_eq!(previews(&commands), ["!public:example.org"]);
    refused(&mut seat, commands);
    assert_eq!(previews(&told(&mut seat)), ["!public:example.org"]);
    let buttons = new_popup(&seat).preview_buttons();
    assert_eq!(buttons, [PreviewButton::Cancel], "nobody joins it unseen");
}

/// The answer was that there is none, and it stands there.
#[test]
fn a_preview_that_failed_is_not_asked_for_again() {
    let mut seat = Seat::new();
    looks_at_a_room(&mut seat);
    no_preview(&mut seat);
    restart(&mut seat);
    assert!(previews(&told(&mut seat)).is_empty());
    seat.seen();
    let shown = seat.window_text();
    assert!(shown.contains("does not know this room"), "{shown}");
}

/// Another worker asks, and that the one before it found nobody says nothing of it. (Today a preview
/// that failed is not asked for again, so the two do not meet.)
#[test]
fn a_preview_that_is_asked_for_again_has_not_failed_to_find_the_server() {
    let mut seat = Seat::new();
    looks_at_a_room(&mut seat);
    seat.app.on_worker_crashed(true);
    press(&mut seat, KeyCode::Up);
    type_text(&mut seat.app, "Bob asked me to join");
    let Some(Modal::New(popup)) = &mut seat.app.modal else {
        panic!("the window stays");
    };
    popup.preview_unreached = true;
    another_worker(&mut seat);
    assert_eq!(previews(&told(&mut seat)), ["!public:example.org"]);
    assert!(!new_popup(&seat).preview_unreached);
}

/// Without a connection the window offers to join without it. Whoever has begun with that goes on.
#[test]
fn a_preview_that_comes_late_interrupts_nobody() {
    for joins in [false, true] {
        let mut seat = Seat::new();
        looks_at_a_room(&mut seat);
        seat.app.on_worker_crashed(true);
        press(&mut seat, KeyCode::Up);
        type_text(&mut seat.app, "Bob asked me to join");
        another_worker(&mut seat);
        assert_eq!(previews(&told(&mut seat)), ["!public:example.org"]);
        if joins {
            press(&mut seat, KeyCode::Down);
            press(&mut seat, KeyCode::Enter);
            assert_eq!(new_popup(&seat).busy, Some("Joining…"));
        }
        let before = new_popup(&seat).focus;
        no_preview(&mut seat);
        let popup = new_popup(&seat);
        assert_eq!(popup.focus, before, "joins: {joins}");
        assert_eq!(popup.error.is_none(), joins, "joins: {joins}");
        assert_eq!(popup.preview_reason.as_str(), "Bob asked me to join");
    }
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

/// What came of a button is no answer to the question what room that is.
#[test]
fn an_error_of_a_button_stays_while_the_room_is_previewed_again() {
    let banned = "You are banned from this room";
    let mut seat = Seat::new();
    looks_at_a_room(&mut seat);
    match &mut seat.app.modal {
        Some(Modal::New(popup)) => popup.error = Some(banned.into()),
        _ => panic!("the window stays"),
    }
    restart(&mut seat);
    assert_eq!(previews(&told(&mut seat)), ["!public:example.org"]);
    assert_eq!(new_popup(&seat).error.as_deref(), Some(banned));
}

const BOB: &str = "@bob:example.org";

/// The window of a person is open: what the worker was asked for it.
fn looks_at_a_person(seat: &mut Seat) -> Vec<MatrixCmd> {
    seat.app.open_user_info(BOB.into(), None, None);
    let commands = told(seat);
    assert_eq!(people_looked_up(&commands), [BOB]);
    commands
}

fn people_looked_up(commands: &[MatrixCmd]) -> Vec<&str> {
    let people = commands.iter().filter_map(|command| match command {
        MatrixCmd::FetchUserProfile { user_id, .. } => Some(user_id.as_str()),
        _ => None,
    });
    people.collect()
}

fn person(seat: &mut Seat) -> &mut UserInfoPopup {
    match &mut seat.app.modal {
        Some(Modal::UserInfo(popup)) => popup,
        _ => panic!("the window stays"),
    }
}

/// The answer to the last question who that is.
fn looked_up(seat: &mut Seat, result: Result<UserProfile, String>) {
    let request = person(seat).request;
    seat.app.on_matrix(MatrixEvent::UserProfile {
        request,
        result: result.map(Box::new),
    });
}

/// They were found, and there is something to say of it.
fn known(note: &str) -> Result<UserProfile, String> {
    Ok(UserProfile {
        user_id: BOB.into(),
        display_name: Some("Bob".into()),
        note: Some(note.into()),
        ..UserProfile::default()
    })
}

#[test]
fn a_person_whom_the_worker_refused_to_look_up_is_looked_up_again() {
    let note = "Their profile could not be loaded";
    let mut seat = Seat::new();
    let commands = looks_at_a_person(&mut seat);
    refused(&mut seat, commands);
    assert_eq!(person(&mut seat).error, None);
    assert_eq!(people_looked_up(&told(&mut seat)), [BOB]);

    looked_up(&mut seat, known(note));
    assert_eq!(person(&mut seat).error, None);
    assert_eq!(person(&mut seat).notice.as_deref(), Some(note));
}

/// What a button has said meanwhile stays.
#[test]
fn why_a_person_could_not_be_looked_up_is_said_until_they_are() {
    let banned = "Could not ban them";
    for of_a_button in [false, true] {
        let mut seat = Seat::new();
        looks_at_a_person(&mut seat);
        looked_up(&mut seat, Err("The server did not answer".into()));
        restart(&mut seat);
        assert_eq!(people_looked_up(&told(&mut seat)), [BOB]);
        let said = person(&mut seat).error.clone();
        assert_eq!(said.as_deref(), Some("The server did not answer"));

        if of_a_button {
            person(&mut seat).error = Some(banned.into());
        }
        looked_up(&mut seat, known("They were found"));
        let said = person(&mut seat).error.clone();
        assert_eq!(said.as_deref(), of_a_button.then_some(banned));
    }
}

fn pinned(id: &str) -> PinnedMessage {
    PinnedMessage {
        event_id: id.into(),
        sender: "Bob".into(),
        sender_id: Some(BOB.into()),
        day: "Today".into(),
        date: None,
        time: "12:00".into(),
        snippet: "Lunch at one".into(),
        redacted: false,
        undecryptable: false,
        ignored: false,
    }
}

/// Enter and Delete act on what is highlighted there, also before the answer is here.
#[test]
fn the_pinned_messages_stay_in_sight_while_a_new_connection_looks_them_up() {
    let mut seat = Seat::new();
    seat.app.perform(Action::OpenPinned);
    let list = |ids: &[&str]| MatrixEvent::PinnedList {
        room_id: ROOM.into(),
        items: ids.iter().map(|id| pinned(id)).collect(),
        error: None,
    };
    seat.app.on_matrix(list(&["$one", "$two"]));
    match &mut seat.app.modal {
        Some(Modal::Pinned(popup)) => popup.point_at(1),
        _ => panic!("the window stays"),
    }
    let highlighted = |seat: &Seat| match &seat.app.modal {
        Some(Modal::Pinned(popup)) => popup.selected_item().map(|item| item.event_id.clone()),
        _ => panic!("the window stays"),
    };

    told(&mut seat);
    restart(&mut seat);
    let asked = told(&mut seat);
    let is_asked = |command: &MatrixCmd| matches!(command, MatrixCmd::FetchPinned { .. });
    assert!(asked.iter().any(is_asked));
    seat.seen();
    let text = seat.window_text();
    assert_eq!(text.matches("Lunch at one").count(), 2, "{text}");
    assert_eq!(highlighted(&seat).as_deref(), Some("$two"));

    seat.app.on_matrix(list(&["$three", "$one", "$two"]));
    assert_eq!(highlighted(&seat).as_deref(), Some("$two"));
}

/// They are asked for again whenever one is pinned or unpinned.
#[test]
fn the_pinned_messages_stay_where_the_worker_refused_to_look_again() {
    let mut seat = Seat::new();
    seat.app.perform(Action::OpenPinned);
    let commands = told(&mut seat);
    let is_asked = |commands: &[MatrixCmd]| {
        let mut asked = commands.iter();
        asked.any(|command| matches!(command, MatrixCmd::FetchPinned { .. }))
    };
    assert!(is_asked(&commands));
    seat.app.on_matrix(MatrixEvent::PinnedList {
        room_id: ROOM.into(),
        items: vec![pinned("$one"), pinned("$two")],
        error: None,
    });
    match &mut seat.app.modal {
        Some(Modal::Pinned(popup)) => popup.point_at(1),
        _ => panic!("the window stays"),
    }

    refused(&mut seat, commands);
    match &seat.app.modal {
        Some(Modal::Pinned(popup)) => {
            assert_eq!((popup.items.len(), popup.place.selected), (2, 1));
            assert_eq!(popup.error, None);
        }
        _ => panic!("the window stays"),
    }
    assert!(is_asked(&told(&mut seat)));
}

/// The worker that fetched a file is gone, and the next one is not told of it. "Saving…" was the
/// last that the user had read.
#[test]
fn files_that_were_being_saved_are_said_to_be_not_saved() {
    type Ends = fn(&mut Seat);
    let ways: [(Ends, &str); 5] = [
        (
            |seat| seat.app.on_worker_crashed(true),
            "Connection stopped unexpectedly; restarting. ",
        ),
        (
            |seat| seat.app.on_worker_crashed(false),
            "Connection stopped. ",
        ),
        (
            |seat| seat.app.on_worker_stopped_with("Restart matrix-rat."),
            "Restart matrix-rat. ",
        ),
        (
            |seat| seat.app.on_matrix(MatrixEvent::SessionRestarting),
            "Connection restarting. ",
        ),
        (
            |seat| {
                let user_id = ME.to_owned();
                seat.app.on_matrix(MatrixEvent::LoggedIn { user_id });
            },
            "Connection restarted. ",
        ),
    ];
    let words = [
        "The file you were saving is not saved; save it again",
        "2 files you were saving are not saved; save them again",
    ];
    let toast = |seat: &Seat| seat.app.toast.as_ref().map(|(text, _)| text.clone());
    for (ends, before) in ways {
        for (n, words) in words.into_iter().enumerate() {
            let mut seat = Seat::new();
            for key in ["one", "two"].into_iter().take(n + 1) {
                seat.app.saving.insert(key.to_owned());
            }
            ends(&mut seat);
            assert_eq!(toast(&seat), Some(format!("{before}{words}")));
            assert!(seat.app.saving.is_empty(), "it can be saved again");
        }
        let mut seat = Seat::new();
        ends(&mut seat);
        let said = toast(&seat).unwrap_or_default();
        assert!(!said.contains("sav"), "{said}");
    }
}

/// It is said after what else the worker left behind.
#[test]
fn a_file_that_is_not_saved_is_told_after_the_text_that_came_back() {
    let mut seat = Seat::new();
    seat.app.perform(Action::Focus(Pane::Composer));
    type_text(&mut seat.app, "on its way");
    seat.app.perform(Action::Send);
    seat.app.saving.insert("one".to_owned());
    seat.app.on_matrix(MatrixEvent::SessionRestarting);
    assert_eq!(
        seat.app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some(
            "Connection restarting; your unsent message was kept. The file you were saving is not \
             saved; save it again"
        )
    );
}
