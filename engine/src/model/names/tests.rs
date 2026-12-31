use super::*;
use crate::model::{ReadBy, Reader, ThreadSummary};

/// Namesakes the SDK did not find (loaded senders without display names, someone
/// who left) are told apart among what is loaded: senders, whom a line is about,
/// who is quoted, who replied last in a thread, readers. Whoever the SDK found
/// ambiguous is told apart there too. Once is enough: a second pass changes
/// nothing.
#[test]
fn namesakes_among_the_loaded_messages_are_told_apart() {
    let said = |id: &str, name: &str, user: &str| Message {
        id: id.into(),
        sender: name.into(),
        sender_id: Some(user.into()),
        body: format!("said {id}"),
        ..Message::default()
    };
    let mut quoting = said("q", "carol", "@carol:example.org");
    quoting.reply_to = Some(("bob".into(), "what bob said".into()));
    quoting.reply_sender = Some("@bob:elsewhere.org".into());
    quoting.thread = Some(ThreadSummary {
        replies: 1,
        latest: Some(("bob".into(), "a reply".into())),
        latest_sender: Some("@bob:example.org".into()),
        ..ThreadSummary::default()
    });
    quoting.read_by = ReadBy {
        readers: vec![Reader {
            name: "bob".into(),
            id: Some("@bob:example.org".into()),
            ..Reader::default()
        }],
        total: 1,
    };
    let mut banned = said("x", "carol", "@carol:example.org");
    banned.kind = MsgKind::System;
    banned.body = "bob was banned by carol".into();
    banned.subject = Some(("bob".into(), "@bob:third.org".into()));
    // Carol is a namesake too, as the SDK found: her quotes say so.
    let mut dave = said("d", "dave", "@dave:example.org");
    dave.reply_to = Some(("carol".into(), "what carol said".into()));
    dave.reply_sender = Some("@carol:example.org".into());
    let mut other_carol = said("c", "carol", "@carol:example.org");
    other_carol.sender_ambiguous = true;
    let mut messages = vec![
        said("a", "bob", "@bob:example.org"),
        said("b", "bob", "@bob:elsewhere.org"),
        quoting,
        banned,
        dave,
        other_carol,
    ];
    assert!(mark_namesakes(&mut messages));
    let names: Vec<String> = messages.iter().map(|m| m.sender_name().into()).collect();
    assert_eq!(
        names,
        [
            "bob (@bob:example.org)",
            "bob (@bob:elsewhere.org)",
            "carol",
            "carol",
            "dave",
            "carol (@carol:example.org)"
        ]
    );
    let quoting = &messages[2];
    assert_eq!(
        quoting.reply_to.as_ref().unwrap().0,
        "bob (@bob:elsewhere.org)"
    );
    let latest = &quoting.thread.as_ref().unwrap().latest;
    assert_eq!(latest.as_ref().unwrap().0, "bob (@bob:example.org)");
    assert_eq!(
        quoting.read_by.readers[0].shown_name(),
        "bob (@bob:example.org)"
    );
    assert_eq!(
        messages[3].body,
        "bob (@bob:third.org) was banned by carol (@carol:example.org)"
    );
    assert_eq!(
        messages[4].reply_to.as_ref().unwrap().0,
        "carol (@carol:example.org)"
    );
    let once = messages.clone();
    // Marked once, nothing changes: as it says.
    assert!(!mark_namesakes(&mut messages));
    for (again, before) in messages.iter().zip(&once) {
        assert_eq!(again.body, before.body);
        assert_eq!(again.reply_to, before.reply_to);
        assert_eq!(again.sender_name(), before.sender_name());
    }

    // Nobody shares a name: nothing changes.
    let mut alone = vec![
        said("a", "bob", "@bob:example.org"),
        said("e", "eve", "@eve:x.org"),
    ];
    assert!(!mark_namesakes(&mut alone));
    assert!(alone.iter().all(|m| !m.sender_ambiguous));
}

/// A moderator who deleted a message and shares a name with a sender in view is
/// named with their ID on the deleted line, and the sender too; a second pass
/// changes nothing. Alone with their name, they keep it as it is.
#[test]
fn a_moderator_who_shares_a_name_is_told_apart() {
    let said = |id: &str, name: &str, user: &str| Message {
        id: id.into(),
        sender: name.into(),
        sender_id: Some(user.into()),
        body: format!("said {id}"),
        ..Message::default()
    };
    let deleted_by = |name: &str, user: &str| {
        let mut message = said("x", "bob", "@bob:example.org");
        message.kind = MsgKind::Redacted;
        message.body = "Message deleted".into();
        message.deleted = Some(Deletion {
            reason: Some("spam".into()),
            by: DeletedBy::Other {
                user_id: user.into(),
                name: name.into(),
            },
        });
        message
    };
    let mut messages = vec![
        said("a", "carol", "@carol:elsewhere.org"),
        deleted_by("carol", "@carol:example.org"),
    ];
    mark_namesakes(&mut messages);
    assert_eq!(messages[0].sender_name(), "carol (@carol:elsewhere.org)");
    assert_eq!(
        messages[1].deleted_line(),
        "Deleted by carol (@carol:example.org): spam"
    );
    let once = messages.clone();
    mark_namesakes(&mut messages);
    assert_eq!(messages[1].deleted, once[1].deleted);

    let mut alone = vec![
        said("a", "dave", "@dave:example.org"),
        deleted_by("carol", "@carol:example.org"),
    ];
    mark_namesakes(&mut alone);
    assert_eq!(alone[1].deleted_line(), "Deleted by carol: spam");
    // A name that is the user ID is not told apart again.
    let mut bare = [deleted_by("@carol:example.org", "@carol:example.org")];
    let mut namesakes = Namesakes::default();
    namesakes.learn(&said("a", "@carol:example.org", "@mallory:example.org"));
    namesakes.learn(&bare[0]);
    namesakes.mark(&mut bare[0]);
    assert_eq!(
        bare[0].deleted_line(),
        "Deleted by @carol:example.org: spam"
    );
}

#[test]
fn a_name_told_apart_keeps_its_id_when_it_is_shortened() {
    let shown = disambiguated("Alexander Hamilton", "@alexander:example.org");
    // Wide enough: as it is.
    assert_eq!(fit_name(&shown, 60), shown);
    // The name gives way, down to a letter.
    assert_eq!(fit_name(&shown, 30), "Alex… (@alexander:example.org)");
    assert_eq!(fit_name(&shown, 27), "A… (@alexander:example.org)");
    // Then the ID alone, then the whole cut from its end.
    assert_eq!(fit_name(&shown, 26), "@alexander:example.org");
    assert_eq!(fit_name(&shown, 22), "@alexander:example.org");
    assert_eq!(fit_name(&shown, 12), "Alexander H…");
    // A name not told apart is cut as before.
    assert_eq!(fit_name("Alexander Hamilton", 10), "Alexander…");
    for columns in 0..50 {
        assert!(crate::text::width(&fit_name(&shown, columns)) <= columns);
    }
}
