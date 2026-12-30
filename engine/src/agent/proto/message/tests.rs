use super::{EDITS_UNKNOWN, Msg, Standing, Trust};
use crate::agent::proto::tests::message;

/// A message as the worker judges it: `warning` is what the app shows,
/// `untrusted` the strict judgement.
fn judged(kind: &str, warning: Option<&str>, untrusted: Option<&str>) -> Msg {
    Msg {
        kind: kind.into(),
        warning: warning.map(str::to_owned),
        verified: untrusted.is_none(),
        untrusted: untrusted.map(str::to_owned),
        ..message()
    }
}

#[test]
fn a_message_counts_as_its_senders_only_when_nothing_is_in_doubt() {
    use Trust::{AllowUnverified, Verified};
    // (the message, strictly, allowing the unverified)
    let cases = [
        // Verified, nothing shown: counts either way.
        (judged("text", None, None), None, None),
        (judged("image", None, None), None, None),
        // Nobody verified the sender: the app shows nothing, strictly it fails.
        (
            judged("text", None, Some("unverified_identity")),
            Some("unverified_identity"),
            None,
        ),
        // A room without encryption.
        (
            judged("text", None, Some("not_encrypted")),
            Some("not_encrypted"),
            None,
        ),
        // The lenient doubts that do not contradict the sender.
        (
            judged("text", Some("unverified_device"), Some("unverified_device")),
            Some("unverified_device"),
            None,
        ),
        (
            judged("text", Some("unconfirmed"), Some("unconfirmed")),
            Some("unconfirmed"),
            None,
        ),
        // What contradicts the sender fails either way.
        (
            judged("text", Some("identity_changed"), Some("identity_changed")),
            Some("identity_changed"),
            Some("identity_changed"),
        ),
        (
            judged("text", Some("sender_mismatch"), Some("sender_mismatch")),
            Some("sender_mismatch"),
            Some("sender_mismatch"),
        ),
        (
            judged("text", Some("not_encrypted"), Some("not_encrypted")),
            Some("not_encrypted"),
            Some("not_encrypted"),
        ),
        // Also when only the strict judgement found it.
        (
            judged("text", None, Some("identity_changed")),
            Some("identity_changed"),
            Some("identity_changed"),
        ),
        (
            judged("text", None, Some("sender_mismatch")),
            Some("sender_mismatch"),
            Some("sender_mismatch"),
        ),
        (
            judged("text", Some("unverified_device"), Some("identity_changed")),
            Some("identity_changed"),
            Some("identity_changed"),
        ),
        // What may say something else by now: an edit that cannot be read, or that
        // nobody could ask for.
        (
            judged("text", None, Some("undecryptable")),
            Some("undecryptable"),
            Some("undecryptable"),
        ),
        (
            judged("text", None, Some(EDITS_UNKNOWN)),
            Some("edits_unknown"),
            Some("edits_unknown"),
        ),
        // What says nothing never counts, whatever else is claimed about it.
        (
            judged("undecryptable", None, Some("undecryptable")),
            Some("undecryptable"),
            Some("undecryptable"),
        ),
        (
            judged("undecryptable", None, None),
            Some("undecryptable"),
            Some("undecryptable"),
        ),
        (
            judged("redacted", None, Some("redacted")),
            Some("redacted"),
            Some("redacted"),
        ),
        (
            judged("redacted", None, None),
            Some("redacted"),
            Some("redacted"),
        ),
    ];
    for (message, strictly, allowing) in &cases {
        let what = (&message.kind, &message.warning, &message.untrusted);
        assert_eq!(message.doubt(Verified), *strictly, "{what:?}");
        assert_eq!(message.doubt(AllowUnverified), *allowing, "{what:?}");
    }
    // Said to be verified and shown with a warning: the warning wins.
    let odd = Msg {
        verified: true,
        ..judged("text", Some("unconfirmed"), None)
    };
    assert_eq!(odd.doubt(Verified), Some("unconfirmed"));
    // Not verified, and no reason given: still not verified.
    let bare = Msg {
        verified: false,
        ..judged("text", None, None)
    };
    assert_eq!(bare.doubt(Verified), Some("unverified"));

    // Whose word it is: the named sender's only, and never the account's own.
    let ann = judged("text", None, None);
    assert_eq!(ann.standing("@ann:example.org", Verified), Standing::Theirs);
    assert_eq!(ann.standing("@eve:example.org", Verified), Standing::Other);
    assert_eq!(ann.standing("@ann:example.org ", Verified), Standing::Other);
    let own = Msg {
        own: true,
        ..judged("text", None, None)
    };
    assert_eq!(own.standing("@ann:example.org", Verified), Standing::Other);
    assert_eq!(
        own.standing("@ann:example.org", AllowUnverified),
        Standing::Other
    );
    let unverified = judged("text", None, Some("unverified_identity"));
    assert_eq!(
        unverified.standing("@ann:example.org", Verified),
        Standing::Doubted("unverified_identity")
    );
    assert_eq!(
        unverified.standing("@ann:example.org", AllowUnverified),
        Standing::Theirs
    );
    assert_eq!(
        unverified.standing("@eve:example.org", Verified),
        Standing::Other
    );
}

/// One person, two accounts: a message is judged for the account that sent it,
/// by the same rule as with one account, and never on the other's word.
#[test]
fn each_account_of_the_user_is_judged_on_its_own() {
    use Trust::{AllowUnverified, Verified};
    let users = ["@ann:example.org", "@ann:beeper.example"];
    let from = |sender: &str, message: Msg| Msg {
        sender: sender.into(),
        ..message
    };
    // Verified from either account: theirs.
    for sender in users {
        let verified = from(sender, judged("text", None, None));
        assert_eq!(verified.standing_among(&users, Verified), Standing::Theirs);
        // One account alone is the rule as it was.
        assert_eq!(
            verified.standing_among(&[sender], Verified),
            verified.standing(sender, Verified)
        );
    }
    // Not verified from the second: doubted, as it would be with that account
    // alone; taken when the unverified are allowed.
    let second = from(users[1], judged("text", None, Some("unverified_identity")));
    assert_eq!(
        second.standing_among(&users, Verified),
        Standing::Doubted("unverified_identity")
    );
    assert_eq!(
        second.standing_among(&users, AllowUnverified),
        Standing::Theirs
    );
    // What contradicts its sender is left out either way, on either account.
    let forged = from(
        users[1],
        judged("text", Some("sender_mismatch"), Some("sender_mismatch")),
    );
    for trust in [Verified, AllowUnverified] {
        assert_eq!(
            forged.standing_among(&users, trust),
            Standing::Doubted("sender_mismatch")
        );
    }
    // A third sender never counts, verified or not, nor does the account's own, nor
    // one that only looks like an account of the user (case, a suffix, a trailing dot,
    // a port, white space, a Cyrillic "а" in place of the Latin "a").
    for message in [
        from("@eve:example.org", judged("text", None, None)),
        from("@ann:example.org.evil", judged("text", None, None)),
        from("@ANN:example.org", judged("text", None, None)),
        from("@ann:example.org.", judged("text", None, None)),
        from("@ann:example.org:8448", judged("text", None, None)),
        from(" @ann:example.org", judged("text", None, None)),
        from("@ann:beeper.example ", judged("text", None, None)),
        from("@\u{430}nn:example.org", judged("text", None, None)),
        Msg {
            own: true,
            ..from(users[1], judged("text", None, None))
        },
    ] {
        for trust in [Verified, AllowUnverified] {
            assert_eq!(message.standing_among(&users, trust), Standing::Other);
        }
    }
    // Naming no account takes nobody's word.
    let none: [&str; 0] = [];
    let ann = judged("text", None, None);
    assert_eq!(ann.standing_among(&none, Verified), Standing::Other);
}
