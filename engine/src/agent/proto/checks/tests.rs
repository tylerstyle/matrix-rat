use super::{MAX_KEY_WORD, check_key, check_signed, signature};
use crate::agent::proto::MAX_TEXT;

#[test]
fn only_a_whole_signature_with_something_after_it_makes_an_edit() {
    assert_eq!(signature("builder"), "[builder] ");
    assert!(check_signed("[builder] ", "[builder] done").is_ok());
    assert!(check_signed("[a b] ", "[a b] done\nand more").is_ok());
    for (signature, text) in [
        // Anything would begin with these, or more than one agent's messages.
        ("", "[builder] done"),
        ("[", "[builder] done"),
        ("[b", "[builder] done"),
        ("[builder]", "[builder] done"),
        ("[] ", "[] done"),
        ("[a] [b] ", "[a] [b] done"),
        ("[a\n] ", "[a\n] done"),
        (" [a] ", " [a] done"),
        // The text is another agent's, or nobody's, or says nothing.
        ("[builder] ", "[other] done"),
        ("[builder] ", "done"),
        ("[builder] ", "[builder]done"),
        ("[builder] ", "[builder] "),
        ("[builder] ", "[builder]  \u{200b}\n"),
    ] {
        assert!(
            check_signed(signature, text).is_err(),
            "{signature:?} {text:?}"
        );
    }
    let long = format!("[a] {}", "x".repeat(MAX_TEXT));
    assert!(check_signed("[a] ", &long).is_err());
}

#[test]
fn a_reaction_is_one_emoji_or_one_short_word() {
    for key in [
        "\u{1f44d}",
        "\u{2705}",
        // With a skin tone, a flag, a family, a heart with its variation mark.
        "\u{1f44d}\u{1f3fd}",
        "\u{1f1e9}\u{1f1ea}",
        "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
        "\u{2764}\u{fe0f}",
        "ok",
        "done!",
        "+1",
        "\u{fc}ber",
        &"x".repeat(MAX_KEY_WORD),
    ] {
        assert!(check_key(key).is_ok(), "{key:?}");
    }
    for key in [
        "",
        " ",
        "\u{200b}",
        "two words",
        "line\nbreak",
        "esc\u{1b}[31m",
        "flip\u{202e}",
        "https://example.org",
        "example.org",
        "@ann:example.org",
        "<b>",
        "\u{1f44d}\u{1f44d}",
        &"x".repeat(MAX_KEY_WORD + 1),
        // One letter to the eye, and as long as one likes.
        &format!("e{}", "\u{301}".repeat(500)),
        "a\u{200d}b",
        // Letters that nobody sees.
        "ok\u{e0041}\u{e0042}",
    ] {
        assert!(check_key(key).is_err(), "{key:?}");
    }
}
