//! A text that is in the send queue and in the draft of its place as well.
//!
//! A message is taken out of its draft only once the queue has it, so that at no moment it is in
//! neither. If the app is killed in between, the store has it twice: the message would go out, and
//! its text would stand in the message box again, to be sent once more. So whatever waits in the
//! queue is taken out of the drafts before a session begins ([`taken_out`]), and is not counted as a
//! draft where none can begin yet ([`only_drafts`]).
//!
//! What tells the two is the text alone, and the place: a draft has no time. Whoever sent a text
//! without a connection and has written the very same one again finds it once, as the message that
//! waits.

use std::time::Duration;

use anyhow::Result;
use matrix_sdk::Client;
use matrix_sdk_base::store::DynStateStore;

use super::{Found, Place, queue_in, read_in, without_waiting, write_in};
use crate::{logsafe, rt};

/// So long the start of a session waits for this. What is left then is there twice until the next
/// start.
const LIMIT: Duration = Duration::from_secs(5);

/// What is left of `draft`, the one of `place`, without those of `waited` that it begins with. `None` if
/// it begins with none of them.
fn left_of<'a>(waited: &[(Place, String)], place: &Place, draft: &'a str) -> Option<&'a str> {
    // (A message is sent without the blanks before it.)
    let draft = draft.trim_start();
    let left = without_waiting(waited, place, draft);
    (left.len() < draft.len()).then_some(left)
}

/// Takes what waits in the send queue of `client` out of the drafts it has. To be done before the
/// app or anybody else reads one. Once it is `fenced`, nothing is written there any more.
pub(in crate::matrix) async fn taken_out(client: &Client, fenced: &(dyn Fn() -> bool + Sync)) {
    if fenced() {
        return;
    }
    let why = match rt::timeout(LIMIT, take_out(client.state_store(), fenced)).await {
        Ok(Ok(())) => return,
        Ok(Err(err)) => logsafe::kind_any(&err),
        Err(_) => logsafe::TIMED_OUT,
    };
    tracing::warn!(%why, "could not take all that waits out of the drafts");
}

pub(super) async fn take_out(
    store: &DynStateStore,
    fenced: &(dyn Fn() -> bool + Sync),
) -> Result<()> {
    let waited = queue_in(store).await?.texts;
    let mut places: Vec<&Place> = waited.iter().map(|(place, _)| place).collect();
    places.sort();
    places.dedup();
    let mut failed = None;
    for place in places {
        let one = async {
            let draft = read_in(store, place).await?;
            match left_of(&waited, place, &draft) {
                // (Its place may stay on the list of drafts: nothing is found there.)
                Some(left) if !fenced() => write_in(store, place, left.to_owned()).await,
                _ => Ok(()),
            }
        };
        // (One that cannot be read does not keep the others back.)
        failed = one.await.err().or(failed);
    }
    failed.map_or(Ok(()), Err)
}

/// The places of those of `drafts` that have more than what waits in the queue of `store`.
pub(super) async fn only_drafts(
    store: &DynStateStore,
    drafts: Vec<(Place, String)>,
) -> Result<Vec<Place>> {
    let Found { texts, .. } = queue_in(store).await?;
    let is_more = |(place, draft): &(Place, String)| {
        left_of(&texts, place, draft).is_none_or(|left| !left.trim().is_empty())
    };
    let more = drafts.into_iter().filter(is_more);
    Ok(more.map(|(place, _)| place).collect())
}
