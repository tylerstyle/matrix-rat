//! What the messages in view still lack is asked for: what their links lead to, custom emoji, pictures.
//! Every answer lays the rows out again.

use super::cache::RowCache;
use super::view::InView;
use crate::app::App;

/// Asks for what the messages of the room at `open` want, a few things at a time and each once.
pub(super) fn ask(app: &mut App, open: usize, seen: &InView, cache: &RowCache) {
    if let Some(on_screen) = seen.messages() {
        // Links (see `PreviewStore`).
        if app.can_fetch_previews() {
            for (msg, url) in &cache.wants {
                if on_screen.contains(msg) {
                    app.previews.request(url);
                }
            }
        }
        // The pictures of custom emoji (see `ImageStore::request_emotes`).
        if !cache.emote_wants.is_empty() {
            let wanted = cache.emote_wants.iter();
            app.images.request_emotes(
                wanted
                    .filter(|(msg, _)| on_screen.contains(msg))
                    .map(|(_, url)| url.as_str()),
            );
        }
    }
    // Pictures within a page of the view are fetched ahead.
    for row in seen.near() {
        if row.image.is_some_and(|slot| slot.row == 0)
            && let Some(message) = app.rooms[open].messages.get(row.source)
            && let Some(info) = &message.image
        {
            app.images.request(info);
        }
    }
}
