//! The big uploads that a store set aside still names: the session they belonged to has ended for
//! good, so no start tells them by name any more. They are counted with what else was not sent
//! (`matrix::waited`).

use anyhow::Result;
use matrix_sdk_base::store::DynStateStore;

use super::{UNDER_WAY, UNTOLD, decode};

/// How many there are. (Not those whose message was on its way to the send queue: they went, or are
/// counted there.)
pub(in crate::matrix) async fn left_in(store: &DynStateStore) -> Result<usize> {
    let mut all = 0;
    for key in [UNDER_WAY, UNTOLD] {
        if let Some(bytes) = store.get_custom_value(key).await? {
            let (noted, more) = decode(&bytes);
            all += noted.iter().filter(|one| !one.handed).count() + more;
        }
    }
    Ok(all)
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
        let untold = encode(&[noted(9, false)], 0);
        store
            .set_custom_value_no_read(UNTOLD, untold)
            .await
            .unwrap();
        assert_eq!(left_in(&store).await.unwrap(), 7);
    }
}
