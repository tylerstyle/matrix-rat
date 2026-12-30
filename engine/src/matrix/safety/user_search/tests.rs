use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::ruma::{OwnedUserId, UserId};
use tokio::sync::watch;

use super::UserSearcher;
use crate::matrix::MatrixEvent;
use crate::matrix::safety::IgnoredSet;
use crate::matrix::spaces::fake;

/// A search of the user directory the server never answers ends after its budget,
/// with nothing found: the popup said "Searching…" until the user typed again.
#[tokio::test]
async fn a_user_search_the_server_never_answers_ends_after_its_budget() {
    let server = fake::Server::answering(
        serde_json::json!({ "join": {} }),
        Box::new(|request| {
            request
                .path
                .contains("/user_directory/")
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let (_ignored, watched) = watch::channel(IgnoredSet::default());
    let mut searcher = UserSearcher::new(client, events, watched);
    searcher.budget = Duration::from_millis(300);
    searcher.start(7, "bob".to_owned());
    let answer = tokio::time::timeout(Duration::from_secs(5), shown.recv())
        .await
        .expect("the search waited on");
    let Some(MatrixEvent::UserSearchResults {
        generation: 7,
        results,
        more: false,
    }) = answer
    else {
        panic!("not answered");
    };
    assert!(results.is_empty());
    assert!(
        server
            .requests()
            .iter()
            .any(|request| request.path.contains("/user_directory/")),
        "the server was asked"
    );
}

/// The server says that it has more people than it was asked for, or gives just as many
/// as were asked for: the answer says so, also when the ones given are all ignored.
/// Before, nobody was told that the list is not all there is.
#[tokio::test]
async fn a_user_search_says_when_the_server_has_more_people() {
    for (given, limited, more) in [
        (0, false, false),
        (3, false, false),
        (3, true, true),
        (9, false, false),
        (10, false, true),
        (10, true, true),
    ] {
        let people: Vec<_> = (0..given)
            .map(|n| serde_json::json!({ "user_id": format!("@bob{n}:localhost") }))
            .collect();
        let found = serde_json::json!({ "results": people, "limited": limited }).to_string();
        let server = fake::Server::answering(
            serde_json::json!({ "join": {} }),
            Box::new(move |request| {
                request
                    .path
                    .contains("/user_directory/")
                    .then(|| fake::Reply::Json(found.clone()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let everyone: HashSet<OwnedUserId> = (0..given)
            .map(|n| UserId::parse(format!("@bob{n}:localhost")).unwrap())
            .collect();
        for (ignored, left) in [(HashSet::new(), given), (everyone, 0)] {
            let (events, mut shown) = crate::matrix::matrix_event_channel();
            let (_ignored, watched) = watch::channel(Arc::new(ignored));
            let mut searcher = UserSearcher::new(client.clone(), events, watched);
            searcher.start(7, "bob".to_owned());
            let answer = tokio::time::timeout(Duration::from_secs(10), shown.recv())
                .await
                .expect("the search waited on");
            let Some(MatrixEvent::UserSearchResults {
                generation: 7,
                results,
                more: said,
            }) = answer
            else {
                panic!("not answered");
            };
            assert_eq!(results.len(), left, "{given} given, limited: {limited}");
            assert_eq!(said, more, "{given} given, limited: {limited}");
        }
    }
}
