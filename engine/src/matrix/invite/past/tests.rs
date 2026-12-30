use super::past_messages;
use crate::matrix::direct::Door;
use crate::matrix::invite::PastMessages;
use crate::matrix::invite::tests::{alice_in, encryption, visibility};

#[tokio::test(flavor = "multi_thread")]
async fn what_the_invited_can_read_is_known_for_each_kind_of_room() {
    for (state, expected) in [
        (vec![], PastMessages::Open),
        (vec![visibility("shared")], PastMessages::Open),
        (vec![visibility("joined")], PastMessages::FromJoin),
        (
            vec![encryption(), visibility("joined")],
            PastMessages::FromJoin,
        ),
        (
            vec![encryption(), visibility("invited")],
            PastMessages::FromInvite,
        ),
        // Nothing said is an open history; without cross-signing nothing can be shared.
        (vec![encryption()], PastMessages::NoCrossSigning),
        (
            vec![encryption(), visibility("world_readable")],
            PastMessages::NoCrossSigning,
        ),
    ] {
        let shown = format!("{state:?}");
        let (_server, _client, room) = alice_in(state, None, |_| None).await;
        assert_eq!(
            past_messages(&room, &Door::default()).await,
            expected,
            "{shown}"
        );
    }
}
