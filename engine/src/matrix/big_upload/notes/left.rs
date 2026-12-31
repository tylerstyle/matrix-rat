//! The big uploads that a store set aside still names: the session they belonged to has ended for
//! good, so no start tells them by name any more. They are counted with what else was not sent
//! (`matrix::waited`).

use anyhow::Result;
use matrix_sdk_base::store::DynStateStore;

use super::together::{Read, together};
use super::{UNDER_WAY, UNTOLD, decode};

/// How many there are.
///
/// Without one whose message was being handed to the send queue as the session ended: it went, or is
/// counted there. If it never got as far as that, nobody counts it; but to count it here would name
/// the others twice. (Of those that a note counts without a name this is not known.)
pub(in crate::matrix) async fn left_in(store: &DynStateStore) -> Result<usize> {
    let untold = read(store, UNTOLD).await?;
    let under_way = read(store, UNDER_WAY).await?;
    let (named, more) = together(untold, under_way);
    let named = named.iter().filter(|one| !one.handed).count();
    Ok(named.saturating_add(more))
}

async fn read(store: &DynStateStore, key: &[u8]) -> Result<Read> {
    let bytes = store.get_custom_value(key).await?;
    Ok(bytes.map(|bytes| decode(&bytes)).unwrap_or_default())
}

/// For tests: the session of this store ends with `files` big uploads under way.
#[cfg(test)]
pub(in crate::matrix) async fn leave_in(store: &DynStateStore, files: usize) {
    let noted = super::encode(&[], files);
    store
        .set_custom_value_no_read(UNDER_WAY, noted)
        .await
        .unwrap();
}

#[cfg(test)]
mod tests {
    use matrix_sdk_base::store::{IntoStateStore as _, MemoryStore, StateStore as _};

    use super::super::{Noted, encode};
    use super::*;

    #[tokio::test]
    async fn the_uploads_that_an_old_store_names_are_counted_but_for_those_that_may_have_gone() {
        let store = MemoryStore::new().into_state_store();
        assert_eq!(left_in(&store).await.unwrap(), 0);
        let noted = |upload, handed| Noted {
            upload,
            room_id: "!room:localhost".into(),
            name: "film.mp4".into(),
            size: 1,
            waiting: upload > 1,
            handed,
        };
        let running = encode(&[noted(1, false), noted(2, false), noted(3, true)], 4);
        store
            .set_custom_value_no_read(UNDER_WAY, running)
            .await
            .unwrap();
        assert_eq!(left_in(&store).await.unwrap(), 6);
        // Another start has found some and was not done: the second is in both.
        let untold = encode(&[noted(9, false), noted(2, false)], 0);
        store
            .set_custom_value_no_read(UNTOLD, untold)
            .await
            .unwrap();
        assert_eq!(left_in(&store).await.unwrap(), 7);
    }
}
