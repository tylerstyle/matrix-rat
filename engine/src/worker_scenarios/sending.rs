//! What is sent in one go comes in its order, and each piece once.

use super::*;

/// Ann, who has the app, sends an answer, a picture and a text in one go, time and again. Each has
/// something else to wait for on its way to the server. Bob gets each once, and in that order.
///
/// Played natively, too: `what_is_sent_in_one_go_comes_in_its_order_on_a_server`.
pub(crate) async fn sends_in_order(
    app: &mut App,
    ann: &UserId,
    bob: &Client,
) -> Result<String, String> {
    const ROUNDS: u64 = 20;
    let room = encrypted_room(bob).await?;
    let id = room.room_id().to_string();
    invite(&room, ann, app).await?;
    joins(app, &id).await?;
    open(app, &id).await?;
    let mut picture = std::io::Cursor::new(Vec::new());
    crate::images::demo_picture(1200, 900)
        .write_to(&mut picture, image::ImageFormat::Png)
        .map_err(|_| "there is no picture")?;
    let picture: crate::matrix::OutgoingFile = crate::upload::Source::Bytes {
        name: "picture.png".to_owned(),
        mime: "image/png".to_owned(),
        data: picture.into_inner().into(),
        video: None,
        small: None,
    }
    .into();
    let text = |text: String| crate::format::parse_with_mentions(&text, &[], false);

    let (mut wrong, mut longest) = (Vec::new(), Duration::ZERO);
    for round in 0..ROUNDS {
        let asked = room.send(RoomMessageEventContent::text_plain(format!("asks {round}")));
        let asked = asked.await;
        let asked = asked.map_err(|err| format!("a message: {}", kind(&err)))?;
        let asked = asked.response.event_id.to_string();
        let all = ["answers", "picture", "then"].map(|what| format!("{what} {round}"));
        let [answer, caption, then] = all.clone();
        let began = Instant::now();
        let send = |send, message, reply_to| MatrixCmd::Send {
            send,
            room_id: id.clone(),
            message,
            reply_to,
        };
        app.worker.send(send(1, text(answer), Some(asked.clone())));
        app.worker.send(MatrixCmd::SendFiles {
            send: 2,
            room_id: id.clone(),
            files: vec![picture.clone()],
            caption: Some(text(caption)),
            reply_to: None,
            metadata: crate::picture_metadata::Metadata::Remove,
            noted: Vec::new(),
        });
        app.worker.send(send(3, text(then), None));
        for (number, what) in [(1, "the answer"), (2, "the picture"), (3, "the text")] {
            let queued = app.until("what was sent to be on its way", |event| match event {
                MatrixEvent::TextQueued(sent) | MatrixEvent::FilesSent(sent) => {
                    let its = sent == number;
                    Some(
                        its.then_some(())
                            .ok_or(format!("number {sent} came for {what}")),
                    )
                }
                MatrixEvent::TextNotSent { .. }
                | MatrixEvent::TextUnsure(_)
                | MatrixEvent::FilesNotSent { .. }
                | MatrixEvent::FilesUnsure { .. } => Some(Err(format!("{what} was refused"))),
                _ => None,
            });
            queued.await??;
        }
        longest = longest.max(began.elapsed());

        let mut came = Vec::new();
        let read = async {
            while came.len() < all.len() {
                came.extend(said_by(bob, &room, ann).await?);
            }
            Ok(())
        };
        let read = rt::timeout(AT_MOST, read).await;
        let read: Result<(), String> =
            read.unwrap_or_else(|_| Err("waited too long for the messages elsewhere".to_owned()));
        read?;
        let answers = came
            .iter()
            .find(|(body, _)| *body == all[0])
            .and_then(|(_, to)| to.clone());
        let came: Vec<&str> = came.iter().map(|(body, _)| body.as_str()).collect();
        if came != all || answers.as_ref() != Some(&asked) {
            wrong.push(format!(
                "round {round}: {came:?}, answering {answers:?} instead of {asked}"
            ));
        }
    }
    // Nothing came twice, later.
    let end = RoomMessageEventContent::text_plain("the end");
    let end = room.send(end).await;
    end.map_err(|err| format!("a message: {}", kind(&err)))?;
    wrong.extend(
        said_by(bob, &room, ann)
            .await?
            .into_iter()
            .map(|(body, _)| format!("in the end: {body:?}")),
    );
    if wrong.is_empty() {
        let longest = longest.as_millis();
        Ok(format!(
            "{ROUNDS} times in order, {longest} ms at most until all was on its way"
        ))
    } else {
        Err(wrong.join(", "))
    }
}

/// What `who` said in `room`, as far as the next sync of `client` brings it, and which message each
/// answers.
async fn said_by(
    client: &Client,
    room: &Room,
    who: &UserId,
) -> Result<Vec<(String, Option<String>)>, String> {
    let came = client.sync_once(Default::default()).await;
    let came = came.map_err(|err| format!("a sync elsewhere: {}", kind(&err)))?;
    let Some(update) = came.rooms.joined.get(room.room_id()) else {
        return Ok(Vec::new());
    };
    let mut said = Vec::new();
    for event in &update.timeline.events {
        let event = serde_json::from_str(event.raw().json().get());
        let event: serde_json::Value = event.unwrap_or_default();
        if event["sender"] != who.as_str() {
            continue;
        }
        let content = &event["content"];
        match event["type"].as_str() {
            Some("m.room.message") => {
                let body = content["body"].as_str().unwrap_or_default().to_owned();
                let to = content["m.relates_to"]["m.in_reply_to"]["event_id"].as_str();
                said.push((body, to.map(ToOwned::to_owned)));
            }
            Some("m.room.encrypted") => return Err("a message cannot be read".to_owned()),
            _ => {}
        }
    }
    Ok(said)
}
