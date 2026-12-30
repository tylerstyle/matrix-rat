//! From the question to the emoji: one device asks, or both do at once, both begin the comparison, a
//! request does not get out, or is taken back before the next one.

use std::time::Duration;

use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use matrix_sdk::ruma::user_id;
use matrix_sdk_base::crypto::Sas;
use serde_json::Value;

use super::{OTHER, OURS, Pair, THIS, known_to_the_server, me};
use crate::matrix::MatrixEvent;
use crate::matrix::crypto_handle::tests::{FLOW, event, person};
use crate::matrix::direct::Door;
use crate::matrix::spaces::fake;
use crate::matrix::verify::flow::{TWO_AT_ONCE, Target};
use crate::matrix::verify::{Answer, Verifier, VerifyCmd, VerifyStage};

/// The other side begins the comparison, too, as ours does or together with its yes.
#[derive(Clone, Copy, Debug)]
enum Begins {
    AtTheSameTime,
    WithTheYes,
}

/// Of two beginnings the one of the smaller device id counts: the other one's, or ours.
#[tokio::test(flavor = "multi_thread")]
async fn two_devices_that_both_begin_compare() {
    for (other, begins) in [
        (OTHER, Begins::AtTheSameTime),
        (OTHER, Begins::WithTheYes),
        ("YONDER", Begins::AtTheSameTime),
        ("YONDER", Begins::WithTheYes),
    ] {
        let case = format!("{other} {begins:?}");
        let mut pair = Pair::with(other, other).await;
        let request = pair.is_accepted(other).await;
        if matches!(begins, Begins::AtTheSameTime) {
            // Only our device syncs, so the other one has not heard of its beginning.
            let began = std::time::Instant::now();
            while pair.beginnings() == 0 {
                assert!(began.elapsed() < Duration::from_secs(40), "{case}");
                pair.only_ours_syncs().await;
            }
        }
        let (sas, start) = request.start_sas().await.unwrap().unwrap();
        pair.sends_this(start).await;
        let sas = match begins {
            Begins::AtTheSameTime if other > OURS => {
                let begun = |sas: &Sas| {
                    matches!(
                        sas.state(),
                        matrix_sdk_base::crypto::SasState::Started { .. }
                    )
                };
                pair.until("ours counts", |pair| {
                    pair.their_sas().is_some_and(|sas| begun(&sas))
                })
                .await;
                let sas = pair.their_sas().unwrap();
                pair.sends_this(sas.accept().unwrap()).await;
                sas
            }
            Begins::AtTheSameTime | Begins::WithTheYes => sas,
        };
        let sas = pair.up_to_the_emoji(sas).await;
        // And no second time, once the other side has begun.
        let ours = pair.client.encryption();
        let ours = ours
            .get_verification_request(me(), request.flow_id().as_str())
            .await;
        crate::matrix::verify::flow::begin(&ours.unwrap())
            .await
            .unwrap();
        let expected = usize::from(matches!(begins, Begins::AtTheSameTime));
        assert_eq!(pair.beginnings(), expected, "{case}");
        pair.both_confirm(&sas).await;
        assert_eq!(pair.ended(), (THIS, "Done".to_owned()), "{case}");
        assert!(pair.failed.is_empty(), "{case}: {:?}", pair.failed);
        pair.verifier.abandon().await;
    }
}

/// The user, or the other one, ends it in the moment between the yes and the beginning.
#[tokio::test(flavor = "multi_thread")]
async fn a_comparison_does_not_begin_after_the_end() {
    for ours in [true, false] {
        let mut pair = Pair::new(OTHER).await;
        let request = pair.is_accepted(OTHER).await;
        pair.until("the yes arrives", |pair| {
            pair.stage() == Some(&VerifyStage::Starting)
        })
        .await;
        if ours {
            pair.answers(Answer::Cancel).await;
        } else {
            pair.sends_this(request.cancel().unwrap()).await;
        }
        pair.until("the end", |pair| {
            matches!(pair.stage(), Some(VerifyStage::Cancelled { .. }))
        })
        .await;
        assert!(!pair.is_busy());
        pair.until("both know", |_| request.is_cancelled()).await;
        tokio::time::sleep(crate::matrix::verify::flow::BEGIN_AFTER * 2).await;
        assert_eq!(pair.beginnings(), 0, "ours: {ours}");
        assert!(pair.failed.is_empty(), "{:?}", pair.failed);
        pair.verifier.abandon().await;
    }
}

/// The same with another person, in the chat with them: there the smaller user id counts.
#[tokio::test(flavor = "multi_thread")]
async fn two_people_who_both_begin_compare() {
    for (them, begins) in [
        (user_id!("@ann:localhost"), Begins::AtTheSameTime),
        (user_id!("@ann:localhost"), Begins::WithTheYes),
        (user_id!("@them:localhost"), Begins::AtTheSameTime),
        (user_id!("@them:localhost"), Begins::WithTheYes),
    ] {
        let case = format!("{them} {begins:?}");
        let theirs = person(them).await;
        let (client, handle, ours, _home, server) =
            known_to_the_server(&theirs, fake::joined(false, Vec::new())).await;
        // We ask, and they say yes.
        let (_request, asked) = ours.asks_for_real(&theirs).await;
        let (kind, yes) = theirs.accepts(&ours, &asked).await;
        let yes = event(them, &kind, "$yes:localhost", yes);
        let (tx, mut events) = crate::matrix::matrix_event_channel();
        let mut verifier = Verifier::start(&client, &handle, tx, Door::default());
        let request = client
            .encryption()
            .get_verification_request(them, FLOW)
            .await;
        verifier.launch(Some(request.unwrap()), Target::User(them.to_owned()));
        ours.gets(&yes).await;

        let mut their_beginning = None;
        if matches!(begins, Begins::WithTheYes) {
            ours.gets(&theirs.begins(&ours).await).await;
            their_beginning = Some(());
        }
        let (mut heard, mut stage) = (0, None);
        let compared = async {
            loop {
                let sent = sent_to_the_chat(&server);
                if their_beginning.is_none() && !sent.is_empty() {
                    ours.gets(&theirs.begins(&ours).await).await;
                    their_beginning = Some(());
                }
                for (kind, content) in &sent[heard..] {
                    theirs
                        .gets(&event(ours.user, kind, "$ours:localhost", content.clone()))
                        .await;
                    if let Some(agreed) = theirs.agrees(&ours).await {
                        ours.gets(&agreed).await;
                    }
                }
                heard = sent.len();
                for theirs in theirs.sends_what_waits().await.0 {
                    ours.gets(&theirs).await;
                }
                // What waits to be sent goes with a sync.
                let synced = client.sync_once(SyncSettings::default()).await;
                synced.unwrap();
                while let Ok(event) = events.try_recv() {
                    if let MatrixEvent::Verification(update) = event {
                        stage = Some(update.stage);
                    }
                }
                if matches!(stage, Some(VerifyStage::Compare { .. })) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let compared = tokio::time::timeout(Duration::from_secs(20), compared).await;
        let sent = sent_to_the_chat(&server);
        if compared.is_err() {
            let kinds: Vec<_> = sent.iter().map(|(kind, _)| kind).collect();
            panic!("no comparison: {case} {stage:?} {kinds:?}");
        }
        let beginnings = sent.iter().filter(|(kind, _)| kind.ends_with(".start"));
        let expected = usize::from(matches!(begins, Begins::AtTheSameTime));
        assert_eq!(beginnings.count(), expected, "{case}");
        verifier.abandon().await;
    }
}

/// What our side has sent to the chat so far: the kind and the content of each.
fn sent_to_the_chat(server: &fake::Server) -> Vec<(String, Value)> {
    let sent = server.requests().into_iter().filter_map(|request| {
        let (_, rest) = request.path.split_once("/send/")?;
        let kind = rest.split('/').next()?.to_owned();
        Some((kind, serde_json::from_str(&request.body).unwrap()))
    });
    sent.collect()
}

/// A request that could not be sent, or whose sending was not confirmed, is over at once, and
/// the next one is not taken for a second one at the same time.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_request_that_was_not_sent_the_next_one_counts() {
    for arrived in [false, true] {
        let mut pair = Pair::new(OTHER).await;
        {
            let mut home = pair.home.lock().unwrap();
            (home.down, home.loses_answers) = (!arrived, arrived);
        }
        pair.verifier.handle(VerifyCmd::Request).await;
        let over = async {
            while !pair.stage().is_some_and(VerifyStage::is_final) {
                tokio::time::sleep(Duration::from_millis(5)).await;
                pair.take_events();
            }
        };
        tokio::time::timeout(Duration::from_secs(30), over)
            .await
            .expect("it is never over");
        assert_eq!(pair.ended(), (THIS, "Cancelled".to_owned()));
        {
            let mut home = pair.home.lock().unwrap();
            (home.down, home.loses_answers) = (false, false);
        }
        let sas = pair.we_ask(VerifyCmd::Request).await;
        pair.both_confirm(&sas).await;
        assert_eq!(pair.ended(), (THIS, "Done".to_owned()), "{arrived}");
        pair.verifier.abandon().await;
    }
}

/// If a request arrived without its answer and the user asks again while `not_sent` is still
/// withdrawing the first request over a slow connection, the new flow waits for the cancel
/// to finish instead of aborting it and letting the other device see two requests at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_request_waits_for_the_cancelled_one_to_be_withdrawn() {
    let mut pair = Pair::new(OTHER).await;
    {
        let mut home = pair.home.lock().unwrap();
        home.loses_answers = true;
        home.cancel_late = true;
    }
    pair.verifier.handle(VerifyCmd::Request).await;
    let over = async {
        while !pair.stage().is_some_and(VerifyStage::is_final) {
            tokio::time::sleep(Duration::from_millis(5)).await;
            pair.take_events();
        }
    };
    tokio::time::timeout(Duration::from_secs(30), over)
        .await
        .expect("first request is never over");
    assert_eq!(pair.ended(), (THIS, "Cancelled".to_owned()));
    // Note flow #1's transaction id (it arrived on the server despite the lost 500 answer).
    let first_flow = pair
        .home
        .lock()
        .unwrap()
        .from_us
        .iter()
        .find(|ev| ev["type"] == "m.key.verification.request")
        .and_then(|ev| ev["content"]["transaction_id"].as_str())
        .expect("request #1 arrived at server")
        .to_owned();
    pair.home.lock().unwrap().loses_answers = false;

    // Ask again right away while `not_sent` is still sending the cancel for request #1.
    // The other device receives request #1 first, then cancel #1, then request #2 cleanly.
    pair.verifier.handle(VerifyCmd::Request).await;
    pair.until("request #2 arrives uncancelled at other", |pair| {
        pair.asked()
            .is_some_and(|r| r.flow_id().as_str() != first_flow)
    })
    .await;
    let request = pair.asked().unwrap();
    let ready = request
        .accept_with_methods(vec![VerificationMethod::SasV1])
        .unwrap();
    pair.sends_this(ready).await;
    pair.until("our device begins", |pair| pair.their_sas().is_some())
        .await;
    let sas = pair.their_sas().unwrap();
    pair.sends_this(sas.accept().unwrap()).await;
    let sas = pair.up_to_the_emoji(sas).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));

    // The withdrawal of request #1 must have been sent before request #2 went out.
    let sent: Vec<String> = pair
        .server
        .requests()
        .into_iter()
        .filter_map(|r| {
            let (_, rest) = r.path.split_once("/sendToDevice/")?;
            Some(rest.split('/').next()?.to_owned())
        })
        .collect();
    let reqs: Vec<usize> = sent
        .iter()
        .enumerate()
        .filter_map(|(i, k)| (k == "m.key.verification.request").then_some(i))
        .collect();
    let cancel = sent
        .iter()
        .position(|k| k == "m.key.verification.cancel")
        .expect("cancel of failed request was sent");
    assert_eq!(reqs.len(), 2, "sent={sent:?}");
    assert!(
        reqs[0] < cancel && cancel < reqs[1],
        "expected request1 < cancel < request2, got {sent:?}"
    );
    pair.verifier.abandon().await;
}

/// Cancelling a second verification while it waits for the first one's withdrawal does not
/// abort that withdrawal: the first cancel still reaches the server, and a third request
/// right after waits for it too and succeeds.
#[tokio::test(flavor = "multi_thread")]
async fn cancelling_a_waiting_request_still_finishes_the_first_withdrawal() {
    let mut pair = Pair::new(OTHER).await;
    {
        let mut home = pair.home.lock().unwrap();
        home.loses_answers = true;
        home.cancel_late = true;
    }
    pair.verifier.handle(VerifyCmd::Request).await;
    let began = std::time::Instant::now();
    while !pair.stage().is_some_and(VerifyStage::is_final) {
        assert!(began.elapsed() < Duration::from_secs(20), "flow 1 hung");
        tokio::time::sleep(Duration::from_millis(5)).await;
        pair.take_events();
    }
    assert_eq!(pair.ended(), (THIS, "Cancelled".to_owned()));
    let first_flow = pair
        .home
        .lock()
        .unwrap()
        .from_us
        .iter()
        .find(|ev| ev["type"] == "m.key.verification.request")
        .and_then(|ev| ev["content"]["transaction_id"].as_str())
        .expect("request #1 arrived at server")
        .to_owned();
    pair.home.lock().unwrap().loses_answers = false;

    // Flow 2 begins waiting for flow 1's slow cancel, and the user cancels flow 2 immediately.
    pair.verifier.handle(VerifyCmd::Request).await;
    let began = std::time::Instant::now();
    while !pair
        .stages
        .last()
        .is_some_and(|u| u.flow == 2 && u.stage == VerifyStage::Waiting)
    {
        assert!(began.elapsed() < Duration::from_secs(20), "flow 2 waiting");
        tokio::time::sleep(Duration::from_millis(5)).await;
        pair.take_events();
    }
    pair.answers(Answer::Cancel).await;
    let began = std::time::Instant::now();
    while !pair
        .stages
        .last()
        .is_some_and(|u| u.flow == 2 && matches!(u.stage, VerifyStage::Cancelled { .. }))
    {
        assert!(began.elapsed() < Duration::from_secs(20), "flow 2 cancel");
        tokio::time::sleep(Duration::from_millis(5)).await;
        pair.take_events();
    }

    // Flow 3 starts right away: it must still wait for flow 1's cancel and succeed.
    pair.verifier.handle(VerifyCmd::Request).await;
    pair.until("request #3 arrives uncancelled at other", |pair| {
        pair.asked()
            .is_some_and(|r| r.flow_id().as_str() != first_flow)
    })
    .await;
    let request = pair.asked().unwrap();
    let ready = request
        .accept_with_methods(vec![VerificationMethod::SasV1])
        .unwrap();
    pair.sends_this(ready).await;
    pair.until("our device begins", |pair| pair.their_sas().is_some())
        .await;
    let sas = pair.their_sas().unwrap();
    pair.sends_this(sas.accept().unwrap()).await;
    let sas = pair.up_to_the_emoji(sas).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));

    let sent: Vec<String> = pair
        .server
        .requests()
        .into_iter()
        .filter_map(|r| {
            let (_, rest) = r.path.split_once("/sendToDevice/")?;
            Some(rest.split('/').next()?.to_owned())
        })
        .collect();
    let reqs: Vec<usize> = sent
        .iter()
        .enumerate()
        .filter_map(|(i, k)| (k == "m.key.verification.request").then_some(i))
        .collect();
    let cancel = sent
        .iter()
        .position(|k| k == "m.key.verification.cancel")
        .expect("cancel of failed request #1 was sent");
    assert_eq!(reqs.len(), 2, "flow 2 should not have sent: sent={sent:?}");
    assert!(
        reqs[0] < cancel && cancel < reqs[1],
        "expected request1 < cancel < request3, got {sent:?}"
    );
    pair.verifier.abandon().await;
}

/// Both devices ask before they hear of each other: that ends both requests, and it was not the
/// user who did it.
#[tokio::test(flavor = "multi_thread")]
async fn two_requests_at_the_same_time_are_not_called_cancelled_by_the_user() {
    let ended = |pair: &Pair, reason: &str| {
        let reason = reason.to_owned();
        pair.stage() == Some(&VerifyStage::Cancelled { reason })
    };
    let mut pair = Pair::new(OTHER).await;
    pair.verifier.handle(VerifyCmd::Request).await;
    pair.other_asks().await;
    pair.until("the end", |pair| {
        pair.stage().is_some_and(VerifyStage::is_final)
    })
    .await;
    assert!(ended(&pair, TWO_AT_ONCE), "{:?}", pair.stages);

    // The button is the user's.
    pair.verifier.handle(VerifyCmd::Request).await;
    pair.until("the request is out", |pair| {
        pair.stage() == Some(&VerifyStage::Waiting) && pair.asked().is_some()
    })
    .await;
    pair.answers(Answer::Cancel).await;
    pair.until("the end", |pair| {
        pair.stage().is_some_and(VerifyStage::is_final)
    })
    .await;
    assert!(ended(&pair, "You cancelled the verification"));
    pair.verifier.abandon().await;
}
