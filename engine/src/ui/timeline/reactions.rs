//! The chips under a message, one for each reaction. One made with a custom emoji shows its
//! picture, or the emoji's name, and never its address.

use crate::matrix::EmoteCatalog;
use crate::rich;

/// Whether a reaction is made with a custom emoji: its key is an `mxc://` address.
pub(super) fn is_mxc_key(key: &str) -> bool {
    key.trim_start()
        .get(..6)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("mxc://"))
}

/// What a reaction chip shows without a picture. A custom emoji shows by its shortcode
/// where the packs know it, and never by its address.
pub(super) fn reaction_label(key: &str, emotes: &EmoteCatalog) -> String {
    if !is_mxc_key(key) {
        return key.to_owned();
    }
    match emotes.shortcode_for_url(key.trim()) {
        Some(code) => format!(":{code}:"),
        None => rich::EMOTICON_PLACEHOLDER.to_owned(),
    }
}

/// How a reaction chip of ours that could not be sent ends: ✕ after its count.
pub(super) const FAILED_CHIP: &str = " ✕ ";

#[cfg(test)]
mod tests;
