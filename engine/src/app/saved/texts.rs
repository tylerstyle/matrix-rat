//! Who wrote a saved message and what it says. None of this is kept: while the popup is open, the
//! worker is asked about the rows on the screen that it has not told about yet
//! ([`App::saved_fetch_visible`]). An answer tells of some of them, and the rest follow
//! ([`App::on_saved_event`]); the texts for reminders that are due come the same way. The demo
//! looks at its own messages.

use crate::app::App;
use crate::app::global_search::find_target_message;
use crate::matrix::{MatrixCmd, SAVED_MAX_FETCH, SavedCmd, SavedEvent};
use crate::modal::Modal;
use crate::model::MsgKind;
use crate::saved::{SavedDetails, SavedItem, SavedText, Stage};
use crate::text::{sanitize_line, truncate};

/// Rows asked for beyond those the popup showed last, so that a step down finds its
/// row filled.
const FETCH_AHEAD: usize = 4;
/// Rows asked for before the popup was drawn once.
pub(super) const FETCH_FIRST: usize = 12;

/// The demo's excerpts are as long as the worker's.
const SNIPPET_MAX: usize = 120;

/// A message of an ignored user shows nothing of them, as in the pinned list.
fn hide_ignored(
    mut details: SavedDetails,
    ignored: &std::collections::BTreeSet<String>,
) -> SavedDetails {
    if details
        .sender_id
        .as_deref()
        .is_some_and(|id| ignored.contains(id))
    {
        details.sender = "Ignored user".to_owned();
        details.sender_id = None;
        details.snippet = "Message from an ignored user".to_owned();
    }
    details
}

impl App {
    /// Asks the worker about the rows on screen that it has not told about yet (the
    /// demo looks at its own messages).
    pub(in crate::app) fn saved_fetch_visible(&mut self) {
        let Some(Modal::Saved(popup)) = &self.modal else {
            return;
        };
        if !matches!(popup.stage, Stage::List) {
            return;
        }
        let items = self.bookmarks.store.items();
        let shown = if popup.place.page == 0 {
            FETCH_FIRST
        } else {
            popup.place.page + FETCH_AHEAD
        };
        let rows = popup.place.scroll..popup.place.scroll + shown;
        // The selected row may not be in view yet: the next draw brings it there.
        let selected = Some(popup.place.selected).filter(|index| !rows.contains(index));
        let wanted: Vec<SavedItem> = rows
            .chain(selected)
            .filter_map(|index| items.get(index))
            .filter(|item| popup.details_of(&item.room_id, &item.event_id).is_none())
            .filter(|item| {
                !popup
                    .asked
                    .contains(&(item.room_id.clone(), item.event_id.clone()))
            })
            .take(SAVED_MAX_FETCH)
            .cloned()
            .collect();
        if wanted.is_empty() {
            return;
        }
        if self.is_demo() {
            let found: Vec<SavedDetails> = wanted
                .iter()
                .map(|item| self.demo_saved_details(item))
                .collect();
            if let Some(Modal::Saved(popup)) = &mut self.modal {
                for details in found {
                    popup.put_details(details);
                }
            }
            return;
        }
        // Before the session is up, and while the worker starts anew, there is nobody to
        // ask, and before the rooms are known the worker could not tell a room that was
        // left from one that has not come yet; the tick asks again.
        if self.user_id.is_none() || self.logged_out || !self.rooms_received || !self.worker_live()
        {
            return;
        }
        let keys: Vec<(String, String)> = wanted
            .into_iter()
            .map(|item| (item.room_id, item.event_id))
            .collect();
        if let Some(Modal::Saved(popup)) = &mut self.modal {
            popup.asked.extend(keys.iter().cloned());
        }
        self.bookmarks.next_request += 1;
        self.send_matrix(MatrixCmd::Saved(SavedCmd::Fetch {
            request: self.bookmarks.next_request,
            items: keys,
        }));
    }

    /// What the demo knows about a saved message: it is among the room's messages.
    pub(super) fn demo_saved_details(&self, item: &SavedItem) -> SavedDetails {
        let mut details = SavedDetails {
            room_id: item.room_id.clone(),
            event_id: item.event_id.clone(),
            sender: String::new(),
            sender_id: None,
            snippet: String::new(),
            text: SavedText::Unavailable,
        };
        let Some(room) = self.rooms.iter().find(|room| room.id == item.room_id) else {
            details.text = SavedText::RoomGone;
            return details;
        };
        let found = find_target_message(&room.messages, &item.event_id, true, false)
            .and_then(|index| room.messages.get(index));
        if let Some(message) = found {
            // As the timeline names them, and as the worker does for the others.
            details.sender = message.sender_name().into_owned();
            details.sender_id = message.sender_id.clone();
            if message.kind == MsgKind::Redacted {
                details.text = SavedText::Redacted;
            } else {
                details.snippet = truncate(sanitize_line(&message.body).trim(), SNIPPET_MAX);
                details.text = SavedText::Text;
            }
        }
        hide_ignored(details, &self.ignored_users)
    }

    /// What the worker found about some of the messages of a request; the rest
    /// follows in answers of its own.
    pub(in crate::app) fn on_saved_event(&mut self, event: SavedEvent) {
        let SavedEvent::Details { request, items } = event;
        // For reminders that waited for their messages' text.
        if let Some(at) = self
            .bookmarks
            .waiting
            .iter()
            .position(|waiting| waiting.request == request)
        {
            for found in items {
                let waiting = &mut self.bookmarks.waiting[at];
                let Some(index) = waiting
                    .items
                    .iter()
                    .position(|item| item.is(&found.room_id, &found.event_id))
                else {
                    continue;
                };
                let item = waiting.items.remove(index);
                let found = hide_ignored(found, &self.ignored_users);
                self.notify_reminder(&item, Some(&found));
            }
            if self.bookmarks.waiting[at].items.is_empty() {
                self.bookmarks.waiting.remove(at);
            }
            return;
        }
        let ignored = &self.ignored_users;
        let rooms = &self.rooms;
        if let Some(Modal::Saved(popup)) = &mut self.modal {
            for details in items {
                // Of a room that is not joined (yet) the worker may know more later.
                if details.text == SavedText::Unavailable
                    && !rooms
                        .iter()
                        .any(|room| room.id == details.room_id && !room.is_pending())
                {
                    popup
                        .retry
                        .insert((details.room_id.clone(), details.event_id.clone()));
                }
                popup.put_details(hide_ignored(details, ignored));
            }
        }
    }

    /// The room list arrived: what could not be loaded because its room was not
    /// joined then is asked again (by the next tick) where the room is joined now.
    pub(in crate::app) fn saved_rooms_arrived(&mut self) {
        let rooms = &self.rooms;
        if let Some(Modal::Saved(popup)) = &mut self.modal
            && !popup.retry.is_empty()
        {
            let here: Vec<(String, String)> = popup
                .retry
                .iter()
                .filter(|(room_id, _)| {
                    rooms
                        .iter()
                        .any(|room| room.id == *room_id && !room.is_pending())
                })
                .cloned()
                .collect();
            for key in here {
                popup.retry.remove(&key);
                popup
                    .details
                    .retain(|known| !(known.room_id == key.0 && known.event_id == key.1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::app::saved::TEXT_WAIT;
    use crate::app::saved::tests::{
        answer, connected, fetches, save_with_reminder, screen, text_of,
    };
    use crate::model::{Room, RoomKind};

    #[test]
    fn a_message_of_an_ignored_user_shows_nothing_of_them() {
        let (mut app, mut terminal, mut commands) = connected();
        app.ignored_users.insert("@bob:example.org".into());
        app.perform(Action::SaveForLater);
        app.perform(Action::OpenSaved);
        let asked = fetches(&mut commands);
        answer(
            &mut app,
            asked[0].0,
            vec![text_of("$e1", "Bob", "the shed key is under the pot")],
        );
        let text = screen(&mut app, &mut terminal);
        // The popup covers the room's messages.
        assert!(text.contains("Ignored user"), "{text}");
        assert!(!text.contains("Garden · Bob"), "{text}");
    }

    #[test]
    fn nothing_is_asked_before_the_rooms_are_known_and_a_room_that_comes_later_is_asked_again() {
        let (mut app, mut terminal, mut commands) = connected();
        app.rooms_received = false;
        save_with_reminder(&mut app, "$late", "!late:example.org", 99_999);
        app.perform(Action::OpenSaved);
        screen(&mut app, &mut terminal);
        app.saved_tick(TEXT_WAIT);
        assert!(fetches(&mut commands).is_empty());
        app.rooms_received = true;
        app.saved_tick(TEXT_WAIT);
        let asked = fetches(&mut commands);
        assert_eq!(asked.len(), 1);
        // The worker does not know the room (yet): not "left", and not for good.
        let mut unknown = text_of("$late", "", "");
        unknown.room_id = "!late:example.org".into();
        unknown.sender_id = None;
        unknown.text = SavedText::Unavailable;
        answer(&mut app, asked[0].0, vec![unknown.clone()]);
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("could not be loaded"), "{text}");
        app.saved_tick(TEXT_WAIT);
        assert!(fetches(&mut commands).is_empty());
        // The room arrives as an invite first: still not joined, so not asked again yet.
        app.rooms
            .push(Room::new("!late:example.org", "Late", RoomKind::Invite));
        app.saved_rooms_arrived();
        app.saved_tick(TEXT_WAIT);
        assert!(fetches(&mut commands).is_empty());
        // The room is joined now: asked again, once.
        app.rooms.last_mut().unwrap().kind = RoomKind::Room;
        app.saved_rooms_arrived();
        app.saved_tick(TEXT_WAIT);
        let again = fetches(&mut commands);
        assert_eq!(again.len(), 1);
        assert_eq!(
            again[0].1,
            [("!late:example.org".to_owned(), "$late".to_owned())]
        );
        // Not to be had from a room that is there: that stands.
        answer(&mut app, again[0].0, vec![unknown]);
        app.saved_rooms_arrived();
        app.saved_tick(TEXT_WAIT);
        assert!(fetches(&mut commands).is_empty());
    }
}
