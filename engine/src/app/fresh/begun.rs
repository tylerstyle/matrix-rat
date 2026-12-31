//! What a user can have begun when the session ends and that no single action, window or event
//! makes: a message half written, files that wait, a push that is being switched on. Each entry of
//! [`BEGUN`] makes one of them in an app.

use std::io::Cursor;
use std::time::Duration;

use super::stage::{STEP, Stage, folder, small};
use crate::action::Action;
use crate::app::question::About;
use crate::app::{Pane, late_news, samples};
use crate::audio::record::{RecordEvent, RecordUpdate, Recording};
use crate::child::Ran;
use crate::clipboard::{self, Done, Tool};
use crate::files::{Picked, Source};
use crate::gallery;
use crate::input::{InputEvent, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crate::keybar::BarKey;
use crate::keymap::{Keymap, Preset};
use crate::matrix::{Interrupted, KeywordsEvent, MatrixEvent, RecoveryStatus, RoomCategory};
use crate::menu::Run;
use crate::modal::{Modal, Setting, SettingKind};
use crate::model::ItemRef;
use crate::platform::Platform;
use crate::transcode::{self, Converted, TempVideo, Update};
use crate::ui::hit::HitId;

const TERMINAL: &[Platform] = &[Platform::Terminal];
const BROWSER: &[Platform] = &[Platform::Browser];
const BOTH: &[Platform] = &[Platform::Terminal, Platform::Browser];

/// What a user begins that no single action does: its name, where it can be done, and how.
type Begun = (&'static str, &'static [Platform], fn(&mut Stage));

pub(super) const BEGUN: &[Begun] = &[
    ("every setting changed", BOTH, |stage| {
        for setting in Setting::ALL {
            if let SettingKind::Switch | SettingKind::Choice = setting.kind() {
                stage.app.change_setting(setting, 1);
            }
        }
        stage.app.keymap = Keymap::from_preset(Preset::Vim);
    }),
    ("a day behind other windows", BOTH, |stage| {
        stage.app.on_event(InputEvent::FocusLost);
        stage.clock.pass(Duration::from_secs(86_400));
        stage.app.on_tick();
    }),
    ("a phone, with a window open", BROWSER, |stage| {
        stage.app.set_coarse_pointer(true);
        stage.app.set_key_bar(true);
        stage.app.key_bar_latch.press_bar(BarKey::Ctrl);
        stage.app.request_clipboard_paste();
        stage.app.perform(Action::OpenSettings);
        stage.draw_at(41, 23);
    }),
    ("a click on a message", BOTH, |stage| {
        let kind = MouseEventKind::Down(MouseButton::Left);
        let at = stage.app.hits.entries().iter();
        let message = at.rev().find(|(_, id)| matches!(id, HitId::Message(_)));
        let (rect, _) = message.unwrap();
        let (column, row, modifiers) = (rect.x, rect.y, KeyModifiers::NONE);
        stage.app.on_event(InputEvent::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }));
    }),
    ("a menu that asks before it deletes", BOTH, |stage| {
        let own = samples::messages().iter().rposition(|it| it.own);
        stage.app.set_focus(Pane::Timeline);
        stage.app.timeline.selected = own;
        stage.app.perform(Action::ContextMenu);
        let delete = About::Entry(Run::Do(Action::Delete));
        stage.app.set_window_asks(Some(delete));
    }),
    ("a word that is to notify", BOTH, |stage| {
        stage.app.open_keywords();
        stage.hear(MatrixEvent::Keywords(KeywordsEvent::List {
            watch: stage.app.keywords.next_watch,
            keywords: vec!["lunch".to_owned()],
            total: 1,
        }));
        for letter in "tea".chars() {
            stage.press(KeyCode::Char(letter));
        }
        stage.press(KeyCode::Enter);
    }),
    ("a message that is being written", BOTH, |stage| {
        for letter in "Hello @bo".chars() {
            stage.press(KeyCode::Char(letter));
        }
        // The question for the recovery key waits until it is written.
        stage.hear(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    }),
    (
        "a draft as a session from an earlier run is made anew",
        TERMINAL,
        |stage| {
            // Such a run has no new store, and has not read the account's drafts file yet.
            stage.app.offline_drafts.clear();
            stage.app.offline_drafts.file_due_for(samples::ME);
            stage.press(KeyCode::Char('H'));
            stage.app.flush_draft();
            stage.hear(MatrixEvent::SessionRestarting);
        },
    ),
    ("a notice that is too long for the window", BOTH, |stage| {
        stage
            .app
            .show_toast("It did not go as it should have. ".repeat(9));
        stage.draw_at(41, 8);
    }),
    ("a room that is upgraded", BOTH, |stage| {
        stage.app.note_upgrade(1)
    }),
    ("a room that is looked for", BOTH, |stage| {
        stage.app.perform(Action::FilterUnread);
        stage.app.perform(Action::FilterPeople);
        stage.app.set_focus(Pane::Sidebar);
        stage.press(KeyCode::Char('/'));
        stage.press(KeyCode::Char('l'));
    }),
    ("what the app keeps of a chat", BOTH, |stage| {
        late_news::keep_of_a_chat(&mut stage.app);
    }),
    ("a chat to open again", BOTH, |stage| {
        stage.app.set_reopen_room("!gone:example.org".to_owned());
    }),
    ("a recording, and to leave", BROWSER, |stage| {
        stage.app.perform(Action::RecordVoice);
        stage.app.voice_holds_leaving();
        stage.app.quit_asked();
    }),
    ("a voice message that waits", BROWSER, |stage| {
        stage.app.perform(Action::RecordVoice);
        for event in [
            RecordEvent::Started,
            RecordEvent::Done(Recording::from_bytes(
                b"OggS and so on".to_vec(),
                STEP,
                vec![100, 1024],
                false,
                false,
            )),
        ] {
            let id = stage.app.audio.next_id;
            stage.app.on_recording(RecordUpdate { id, event });
        }
    }),
    ("files that wait", BOTH, |stage| {
        stage
            .app
            .on_files(vec![small("notes.txt"), small("cat.png")]);
    }),
    ("files that wait where nobody sees them", BOTH, |stage| {
        stage.app.on_files(vec![small("notes.txt")]);
        stage.draw_at(80, 4);
    }),
    ("files that wait, and to leave", BROWSER, |stage| {
        stage.app.set_reading_files(2);
        stage.app.files_hold_reload();
    }),
    ("files that wait, and to leave anyway", BROWSER, |stage| {
        stage.app.set_reading_files(2);
        stage.app.files_hold_reload();
        stage.app.files_hold_reload();
    }),
    ("files that are sent", BOTH, |stage| {
        stage.app.on_files(vec![small("notes.txt")]);
        stage.app.perform(Action::Send);
    }),
    ("files that come back", BOTH, |stage| {
        stage
            .app
            .on_files(vec![small("notes.txt"), small("cat.png")]);
        stage.app.perform(Action::Send);
        let send = stage.app.attach.last_send();
        let refused = Err("The server said no".to_owned());
        let went = Ok(ItemRef::Transaction("notes".to_owned()));
        for (at, result) in [went, refused].into_iter().enumerate() {
            stage.hear(MatrixEvent::FileOfSend { send, at, result });
        }
    }),
    ("a file that is taken back", BOTH, |stage| {
        stage.app.on_files(vec![small("notes.txt")]);
        stage.app.perform(Action::Send);
        stage.app.a_second_passes();
        let mut shown = stage.app.messages().iter();
        stage.app.timeline.selected = shown.rposition(|it| it.local.is_some());
        stage.app.set_focus(Pane::Timeline);
        stage.app.perform(Action::Delete);
    }),
    ("the clipboard is read", TERMINAL, |stage| {
        stage.app.request_paste_with(vec![Tool::WlPaste]);
    }),
    ("a pasted picture", TERMINAL, |stage| {
        let dir = folder();
        stage.app.request_paste_with(vec![Tool::WlPaste]);
        let request = stage.app.take_paste_request().unwrap();
        let result = clipboard::paste_from(&request, &dir.0, |argv, _| {
            Ran::well(match argv.contains(&"--list-types") {
                true => b"image/png\n".to_vec(),
                false => png(),
            })
        });
        let id = request.id;
        stage.app.finish_paste(Done { id, result });
    }),
    ("a video that is looked at", TERMINAL, |stage| {
        stage.a_video();
    }),
    ("a video that was converted", TERMINAL, |stage| {
        let dir = stage.a_video();
        let id = stage.app.attach.conversion_ids;
        let file = TempVideo::create(&dir.0, "film.mp4").unwrap();
        for event in [
            transcode::Event::Found(transcode::Found::NoFfmpeg),
            transcode::Event::Done(Converted { file, size: 3 }),
        ] {
            stage.app.on_transcode(Update { id, event });
        }
    }),
    ("more files than are read at a time", TERMINAL, |stage| {
        let dir = folder();
        let path = dir.file("notes.txt", b"notes");
        stage.app.set_async_fs_queries(false);
        for _ in 0..6 {
            stage
                .app
                .on_files(vec![Picked::Read(Source::Path(path.clone()))]);
            stage.app.perform(Action::Send);
        }
        stage.app.set_async_fs_queries(true);
        stage.turn();
        // The turn of the fifth has come.
        let first = stage.app.attach.last_send() - 5;
        stage.hear(MatrixEvent::FilesSent(first));
    }),
    ("a big file, and one behind it", BROWSER, |stage| {
        stage.a_big_file_and_one_behind_it();
    }),
    ("a file that waited is with the worker", BROWSER, |stage| {
        stage.a_big_file_and_one_behind_it();
        stage.the_big_file_is_sent();
    }),
    (
        "the worker crashes with a file that waited",
        BROWSER,
        |stage| {
            stage.a_big_file_and_one_behind_it();
            stage.the_big_file_is_sent();
            stage.hear(MatrixEvent::WorkerCrashing);
            stage.hear(MatrixEvent::WorkerCrashed);
            stage.next_worker();
        },
    ),
    ("uploads cut off, before there are rooms", BOTH, |stage| {
        stage.hear(MatrixEvent::NeedLogin { reason: None });
        stage.hear(MatrixEvent::LoggedIn {
            user_id: samples::ME.to_owned(),
        });
        stage.hear(MatrixEvent::BigUploadsInterrupted {
            uploads: vec![Interrupted {
                room_id: samples::ROOM.to_owned(),
                name: "cat.mp4".to_owned(),
                size: 3,
                waiting: false,
                maybe_sent: false,
            }],
            more: 2,
        });
    }),
    ("a count of unread messages that rises", BOTH, |stage| {
        for _ in 0..5 {
            stage.clock.pass(STEP);
        }
        let mut room = samples::room(samples::ROOM, "Lunch", RoomCategory::Room);
        room.server_notifications += 1;
        stage.hear(MatrixEvent::Rooms(vec![room]));
    }),
    ("the list of sessions", BOTH, |stage| {
        stage.app.open_sessions()
    }),
    ("the list of keywords", BOTH, |stage| {
        stage.app.open_keywords()
    }),
    ("push that is being switched on", BROWSER, |stage| {
        // An uncompressed point, which is all that is looked at.
        let key = format!("B{}", "A".repeat(86));
        let offer = format!(
            r#"{{"de.tergelius.matrix_rat.push": {{
                "url": "https://example.org/_matrix/push/v1/notify",
                "vapid_public_key": "{key}"
            }}}}"#
        );
        let offer = crate::push::Offer::read(offer.as_bytes());
        stage.app.on_push_offer_for_test(offer);
    }),
    ("a jump to a message that is not there yet", BOTH, |stage| {
        let message = "$earlier:example.org".to_owned();
        stage
            .app
            .jump_to_event(samples::ROOM.to_owned(), message, None);
    }),
    ("a picture of the gallery", BOTH, |stage| {
        stage.app.perform(Action::OpenGallery);
        let Some(Modal::Gallery(list)) = &mut stage.app.modal else {
            panic!("the gallery is open");
        };
        let picture = |item: &gallery::Item| item.kind == gallery::Kind::Picture;
        list.place.selected = list.found.items().iter().position(picture).unwrap();
        stage.press(KeyCode::Enter);
    }),
];

fn png() -> Vec<u8> {
    let mut bytes = Vec::new();
    crate::images::demo_picture(4, 4)
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
        .unwrap();
    bytes
}
