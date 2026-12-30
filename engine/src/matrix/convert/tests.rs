use std::collections::HashSet;

use jiff::SignedDuration;
use matrix_sdk_base::crypto::types::events::UtdCause;
use matrix_sdk_ui::timeline::EncryptedMessage;

use super::{day_label, send_error, utd_why};
use crate::model::UtdWhy;
use crate::time::Zone;

#[test]
fn a_failure_that_may_pass_says_it_is_tried_again() {
    let says = |reason: &str, may_pass| send_error(reason.to_owned(), may_pass);
    assert_eq!(
        says("the server could not be reached", true),
        "the server could not be reached · trying again"
    );
    assert_eq!(says("", true), "trying again");
    assert_eq!(
        says("not allowed in this room", false),
        "not allowed in this room"
    );
}

#[test]
fn every_cause_the_sdk_knows_gets_its_own_words() {
    #[allow(deprecated)]
    let megolm = |cause| EncryptedMessage::MegolmV1AesSha2 {
        sender_key: None,
        device_id: None,
        session_id: "session".to_owned(),
        cause,
    };
    let causes = [
        (UtdCause::Unknown, UtdWhy::NoKey),
        (UtdCause::SentBeforeWeJoined, UtdWhy::SentBeforeJoin),
        (
            UtdCause::VerificationViolation,
            UtdWhy::SenderIdentityChanged,
        ),
        (UtdCause::UnsignedDevice, UtdWhy::SenderDeviceUnsigned),
        (UtdCause::UnknownDevice, UtdWhy::SenderDeviceUnknown),
        (
            UtdCause::HistoricalMessageAndBackupIsDisabled,
            UtdWhy::HistoryNoBackup,
        ),
        (
            UtdCause::HistoricalMessageAndDeviceIsUnverified,
            UtdWhy::HistoryNeedsVerification,
        ),
        (
            UtdCause::WithheldForUnverifiedOrInsecureDevice,
            UtdWhy::WithheldUnverified,
        ),
        (UtdCause::WithheldBySender, UtdWhy::Withheld),
        (UtdCause::Malformed, UtdWhy::Malformed),
    ];
    let mut texts = HashSet::new();
    for (cause, why) in causes {
        assert_eq!(utd_why(megolm(cause).utd_cause()), why);
        // One line each, different from all others, and none names an id.
        let text = why.text();
        assert!(texts.insert(text), "{text}");
        assert!(!text.contains('\n') && !text.contains("session"), "{text}");
        assert!(!why.advice().is_empty());
    }
    assert_eq!(
        utd_why(EncryptedMessage::Unknown.utd_cause()),
        UtdWhy::Unsupported
    );
    assert_eq!(
        utd_why(
            EncryptedMessage::OlmV1Curve25519AesSha2 {
                sender_key: "key".to_owned()
            }
            .utd_cause()
        ),
        UtdWhy::Unsupported
    );
    assert!(texts.insert(UtdWhy::Unsupported.text()));
}

#[test]
fn day_labels() {
    let now = Zone::Local
        .earliest(jiff::civil::date(2026, 11, 12).at(15, 0, 0, 0))
        .unwrap();
    let before = |hours| Zone::Local.at(now - SignedDuration::from_hours(hours));
    let now = Zone::Local.at(now);
    assert_eq!(day_label(&now, &now), "Today");
    assert_eq!(day_label(&before(20), &now), "Yesterday");
    assert_eq!(day_label(&before(9 * 24), &now), "Tue 3 Nov 2026");
}
