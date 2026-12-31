mod on_a_server;

use std::collections::BTreeMap;

use matrix_sdk::ruma::events::ToDeviceEvent;
use matrix_sdk::ruma::events::room::encrypted::{
    CiphertextInfo, EncryptedEventScheme, MegolmV1AesSha2ContentInit,
    OlmV1Curve25519AesSha2Content, ToDeviceRoomEncryptedEventContent,
};
use matrix_sdk::ruma::{UInt, device_id, user_id};

use super::{MAX_SENDER_KEY_BYTES, extract_candidate};

fn make_olm_event(
    sender: &str,
    sender_key: &str,
    recipient_key: &str,
) -> ToDeviceEvent<ToDeviceRoomEncryptedEventContent> {
    let mut ciphertext = BTreeMap::new();
    if !recipient_key.is_empty() {
        ciphertext.insert(
            recipient_key.to_owned(),
            CiphertextInfo::new("opaque-ciphertext".to_owned(), UInt::from(1u32)),
        );
    }
    ToDeviceEvent::new(
        sender.try_into().expect("valid user id"),
        ToDeviceRoomEncryptedEventContent::new(EncryptedEventScheme::OlmV1Curve25519AesSha2(
            OlmV1Curve25519AesSha2Content::new(ciphertext, sender_key.to_owned()),
        )),
    )
}

#[test]
fn extract_candidate_filters_by_scheme_key_length_and_recipient() {
    let own = "ourCurveKeyBase64";
    // Matching Olm event addressed to our key passes.
    let good = make_olm_event("@bot:example.org", "botCurveKey", own);
    let cand = extract_candidate(&good, Some(own)).expect("valid candidate");
    assert_eq!(cand.sender, user_id!("@bot:example.org"));
    assert_eq!(cand.sender_key, "botCurveKey");

    // Olm event addressed to a different recipient key is dropped.
    let wrong_recipient = make_olm_event("@bot:example.org", "botCurveKey", "otherKey");
    assert!(extract_candidate(&wrong_recipient, Some(own)).is_none());

    // Empty ciphertext map is dropped even when own key is not cached yet.
    let empty_ct = make_olm_event("@bot:example.org", "botCurveKey", "");
    assert!(extract_candidate(&empty_ct, None).is_none());

    // Empty or oversized sender_key is dropped (hostile input bound).
    let empty_sk = make_olm_event("@bot:example.org", "", own);
    assert!(extract_candidate(&empty_sk, Some(own)).is_none());
    let huge_sk = make_olm_event(
        "@bot:example.org",
        &"A".repeat(MAX_SENDER_KEY_BYTES + 1),
        own,
    );
    assert!(extract_candidate(&huge_sk, Some(own)).is_none());

    // Non-Olm (Megolm) scheme is dropped.
    let megolm = ToDeviceEvent::new(
        user_id!("@bot:example.org").to_owned(),
        ToDeviceRoomEncryptedEventContent::new(EncryptedEventScheme::MegolmV1AesSha2(
            MegolmV1AesSha2ContentInit {
                ciphertext: "ct".to_owned(),
                sender_key: "sk".to_owned(),
                device_id: device_id!("DEV").to_owned(),
                session_id: "sess".to_owned(),
            }
            .into(),
        )),
    );
    assert!(extract_candidate(&megolm, Some(own)).is_none());
}
