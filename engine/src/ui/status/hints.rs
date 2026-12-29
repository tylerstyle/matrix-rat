//! What the keys do where the focus is, for the free end of the terminal's status line.

use crate::app::App;

/// Short verb for `Action::Open` on a selected timeline message (`"vote"`, `"play"`, or
/// `"view"`). Used directly by the terminal status bar; the browser status bar
/// (`draw_browser`) omits per-message hints, while keeping the same non-fallthrough rule
/// so a video with a thumbnail never turns into `"view"`.
pub(crate) fn timeline_open_hint(
    app: &App,
    message: &crate::model::Message,
    in_app_audio: bool,
) -> Option<&'static str> {
    if message.poll.as_ref().is_some_and(|poll| !poll.ended) {
        Some("vote")
    } else if message.is_playable() && !(in_app_audio && message.is_sound()) {
        (!app.platform.is_browser() || (message.is_video() && app.video_offered()))
            .then_some("play")
    } else if let Some(image) = &message.image {
        Some(if app.images.plays_on_click(image) {
            "play"
        } else {
            "view"
        })
    } else {
        None
    }
}
