use super::*;

/// Each kind has its name and its number, and only a single thing is one.
#[test]
fn all_that_is_not_sent_is_listed_with_its_kind_and_number() {
    let listed = |messages, voice, files, drafts| {
        let waits = Waits {
            messages,
            voice,
            files,
            drafts,
        };
        waits.listed()
    };
    let nothing = Queued::Nothing;
    assert_eq!(listed(nothing, 0, 0, 0), None);
    // Who asks has to say that nobody knows.
    assert_eq!(listed(Queued::Unknown, 0, 0, 0), None);
    for (waits, words, is_one) in [
        (listed(Queued::Something(1), 0, 0, 0), "1 message", true),
        (listed(nothing, 1, 0, 0), "1 voice message", true),
        (listed(nothing, 0, 1, 0), "1 file", true),
        (listed(nothing, 0, 0, 1), "1 draft", true),
        (
            listed(Queued::Something(0), 0, 0, 0),
            "some messages",
            false,
        ),
        (listed(nothing, 0, 2, 0), "2 files", false),
        (
            listed(nothing, 1, 1, 0),
            "1 voice message and 1 file",
            false,
        ),
        (
            listed(Queued::Something(3), 2, 1, 4),
            "3 messages, 2 voice messages, 1 file and 4 drafts",
            false,
        ),
        (
            listed(Queued::Unknown, 0, 1, 0),
            "1 file and maybe some messages",
            false,
        ),
    ] {
        assert_eq!(waits, Some((words.to_owned(), is_one)));
    }
}
