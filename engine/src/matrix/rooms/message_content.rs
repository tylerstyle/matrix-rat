//! What an event of ours holds: a text with its formatting and the people it mentions, a sticker,
//! a poll and its end. Only the content is made here, nothing is sent.
//!
//! How it goes out is in [`super::sending`], and an answer or a change of a message in
//! [`super::to_send`].

use anyhow::{Result, anyhow, bail};
use matrix_sdk::ruma::EventId;
use matrix_sdk::ruma::events::Mentions;
use matrix_sdk::ruma::events::room::message::{
    RoomMessageEventContent, RoomMessageEventContentWithoutRelation,
};
use matrix_sdk_ui::timeline::{MsgLikeKind, Timeline, TimelineItemContent};

use crate::format::Outgoing;

/// The `m.sticker` event for a sticker of a pack: the picture's address as the pack
/// gives it, the name as the text that stands for the picture, and what the pack says
/// about the file.
pub(super) fn sticker_content(
    name: &str,
    url: String,
    dimensions: Option<(u32, u32)>,
    size: Option<u64>,
    mime: Option<String>,
) -> Result<matrix_sdk::ruma::events::sticker::StickerEventContent> {
    let mxc: matrix_sdk::ruma::OwnedMxcUri = url.into();
    if !mxc.is_valid() {
        bail!("invalid sticker mxc URL");
    }
    let mut info = matrix_sdk::ruma::events::room::ImageInfo::new();
    if let Some((w, h)) = dimensions {
        info.width = Some(w.into());
        info.height = Some(h.into());
    }
    if let Some(sz) = size.and_then(|s| matrix_sdk::ruma::UInt::try_from(s).ok()) {
        info.size = Some(sz);
    }
    if let Some(m) = mime {
        info.mimetype = Some(m);
    }
    let body = crate::text::sanitize_line(name);
    Ok(matrix_sdk::ruma::events::sticker::StickerEventContent::new(
        body, info, mxc,
    ))
}

pub(super) fn poll_start_block(
    question: &str,
    answers: &[String],
    disclosed: bool,
    max_selections: u32,
) -> Result<(
    matrix_sdk::ruma::events::poll::unstable_start::UnstablePollStartContentBlock,
    String,
)> {
    use matrix_sdk::ruma::events::poll::start::PollKind;
    use matrix_sdk::ruma::events::poll::unstable_start::{
        UnstablePollAnswer, UnstablePollAnswers, UnstablePollStartContentBlock,
    };

    let clean_question = crate::text::sanitize_line(question.trim());
    if clean_question.is_empty() {
        bail!("poll question cannot be empty");
    }
    let clean_answers: Vec<String> = answers
        .iter()
        .map(|s| crate::text::sanitize_line(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    if clean_answers.len() < 2 {
        bail!("a poll needs at least two answers");
    }
    if clean_answers.len() > 20 {
        bail!("a poll can have at most 20 answers");
    }
    let cap = max_selections.clamp(1, clean_answers.len() as u32);
    let poll_answers: Vec<UnstablePollAnswer> = clean_answers
        .iter()
        .enumerate()
        .map(|(i, text)| UnstablePollAnswer::new(format!("a{}", i + 1), text.clone()))
        .collect();
    let wrapped = UnstablePollAnswers::try_from(poll_answers)
        .map_err(|_| anyhow!("a poll cannot have these answers"))?;
    let mut block = UnstablePollStartContentBlock::new(clean_question.clone(), wrapped);
    block.kind = if disclosed {
        PollKind::Disclosed
    } else {
        PollKind::Undisclosed
    };
    block.max_selections = cap.into();
    let lines = clean_answers
        .iter()
        .enumerate()
        .map(|(i, ans)| format!("{}. {ans}", i + 1))
        .collect::<Vec<_>>()
        .join("\n");
    Ok((block, format!("{clean_question}\n{lines}")))
}

pub(super) async fn end_poll_fallback(timeline: &Timeline, poll_id: &EventId) -> String {
    let items = timeline.items().await;
    for item in items.iter() {
        let Some(event) = item.as_event() else {
            continue;
        };
        if event.event_id() != Some(poll_id) {
            continue;
        }
        if let TimelineItemContent::MsgLike(msg) = event.content()
            && let MsgLikeKind::Poll(poll) = &msg.kind
        {
            let results = poll.results();
            let counts: Vec<(&str, usize)> = results
                .answers
                .iter()
                .map(|a| {
                    let c = results.votes.get(&a.id).map_or(0, Vec::len);
                    (a.text.as_str(), c)
                })
                .collect();
            let top = counts.iter().map(|(_, c)| *c).max().unwrap_or(0);
            if top == 0 {
                return "The poll has ended with no votes.".to_owned();
            }
            let winners: Vec<&str> = counts
                .into_iter()
                .filter(|(_, c)| *c == top)
                .map(|(t, _)| t)
                .collect();
            return match winners.as_slice() {
                [one] => format!("Poll ended. Top answer: {one}"),
                many => format!("Poll ended. Top answers: {}", many.join(", ")),
            };
        }
    }
    "Poll ended.".to_owned()
}

pub(in crate::matrix) fn content(message: &Outgoing) -> Result<RoomMessageEventContent> {
    Ok(match message {
        Outgoing::Text {
            plain,
            html: None,
            mentions,
        } => apply_mentions(RoomMessageEventContent::text_plain(plain), mentions),
        Outgoing::Text {
            plain,
            html: Some(html),
            mentions,
        } => apply_mentions(RoomMessageEventContent::text_html(plain, html), mentions),
        Outgoing::Emote {
            plain,
            html: None,
            mentions,
        } => apply_mentions(RoomMessageEventContent::emote_plain(plain), mentions),
        Outgoing::Emote {
            plain,
            html: Some(html),
            mentions,
        } => apply_mentions(RoomMessageEventContent::emote_html(plain, html), mentions),
        Outgoing::Notice {
            plain,
            html: None,
            mentions,
        } => apply_mentions(RoomMessageEventContent::notice_plain(plain), mentions),
        Outgoing::Notice {
            plain,
            html: Some(html),
            mentions,
        } => apply_mentions(RoomMessageEventContent::notice_html(plain, html), mentions),
        Outgoing::Rejected(reason) => bail!("{reason}"),
    })
}

fn apply_mentions(
    mut content: RoomMessageEventContent,
    mentions: &Option<Mentions>,
) -> RoomMessageEventContent {
    if let Some(mentions) = mentions {
        content = content.add_mentions(mentions.clone());
    }
    content
}

pub(super) fn content_without_relation(
    message: &Outgoing,
) -> Result<RoomMessageEventContentWithoutRelation> {
    Ok(content(message)?.into())
}

#[cfg(test)]
mod tests;
