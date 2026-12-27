//! The worker's parsers of what other people sent, for the fuzzers (`crate::fuzzing`):
//! they are the worker's own otherwise. Doors only: each passes its arguments on and
//! hands back what it got, so the fuzzers run the code the worker runs.

use std::collections::{HashMap, HashSet};

use matrix_sdk::ruma::events::room::message::{
    AudioMessageEventContent, LocationMessageEventContent,
};
use matrix_sdk::ruma::events::room::{ImageInfo as RumaImageInfo, MediaSource};
use matrix_sdk::ruma::events::sticker::StickerEventContent;
use matrix_sdk::ruma::{OwnedUserId, UserId};

use crate::model::{AudioMeta, ImageInfo, Message};

pub(crate) use super::emotes::{
    EmotePack, parse_emote_rooms_json, parse_pack_json, parse_raw_room_image_pack,
};
pub(crate) use super::previews::parse as parse_preview;

/// [`super::source`]'s bound on the source shown of an event.
pub(crate) const SOURCE_MAX: usize = super::source::SOURCE_MAX;

pub(crate) fn pretty(raw: &str, max: usize) -> (String, bool) {
    super::source::pretty(raw, max)
}

pub(crate) fn audio_meta(content: &AudioMessageEventContent) -> AudioMeta {
    super::convert::audio_meta(content)
}

pub(crate) fn location_label(content: &LocationMessageEventContent) -> String {
    super::convert::location_label(content)
}

pub(crate) fn format_location(content: &LocationMessageEventContent) -> String {
    super::convert::format_location(content)
}

pub(crate) fn image_info(
    source: MediaSource,
    filename: &str,
    caption: Option<&str>,
    info: Option<&RumaImageInfo>,
) -> ImageInfo {
    super::convert::image_info(source, filename, caption, info)
}

pub(crate) fn sticker_parts(content: &StickerEventContent) -> (ImageInfo, String) {
    super::convert::sticker_parts(content)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn convert_poll_parts(
    message: &mut Message,
    question: &str,
    disclosed: bool,
    max_selections: u64,
    answers: Vec<(String, String)>,
    votes: &HashMap<String, Vec<OwnedUserId>>,
    ended: bool,
    edited: bool,
    editable: bool,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) {
    let poll = super::convert::Poll {
        question: question.to_owned(),
        disclosed,
        max_selections,
        answers,
        votes: votes.clone(),
        ended,
        edited,
        editable,
    };
    super::convert::convert_poll(message, poll, own, ignored);
}
