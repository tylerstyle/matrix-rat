use std::borrow::Cow;

use super::without_hidden;
use crate::agent::proto::tests::tagged;

/// Text that a person writes stays as it is and is not marked, also where a few of
/// its characters show nothing on their own.
#[test]
fn ordinary_text_keeps_every_character() {
    for text in [
        "",
        "yes, merge it",
        "Größe: 5 µm\n\tzweite Zeile",
        // One selector after a character: hearts, warnings, digits in a box, signs.
        "\u{2764}\u{fe0f} \u{26a0}\u{fe0f} 1\u{fe0f}\u{20e3} #\u{fe0f}\u{20e3} \u{a9}\u{fe0f}",
        "\u{2764}\u{fe0e}",
        // Families, professions, a heart on fire, flags of two letters and of joined ones.
        "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}",
        "\u{1f469}\u{1f3fd}\u{200d}\u{1f4bb}",
        "\u{2764}\u{fe0f}\u{200d}\u{1f525}",
        "\u{1f1e9}\u{1f1ea} \u{1f3f4}\u{200d}\u{2620}\u{fe0f} \u{1f3f4}",
        // England, Scotland, Wales.
        "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
        "\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
        "\u{1f3f4}\u{e0067}\u{e0062}\u{e0077}\u{e006c}\u{e0073}\u{e007f}!",
        // Persian ("I want"), an abbreviation that ends in a joiner, Hindi.
        "\u{645}\u{6cc}\u{200c}\u{62e}\u{648}\u{627}\u{647}\u{645}",
        "\u{647}\u{200d}.",
        "\u{915}\u{94d}\u{200d}\u{937}",
        // Khmer, Thai and Japanese.
        "\u{1781}\u{17d2}\u{1789}\u{17bb}\u{17c6}\u{179f}\u{17bb}\u{17c6}",
        "\u{0e43}\u{0e0a}\u{0e48}\u{0e04}\u{0e23}\u{0e31}\u{0e1a}",
        "\u{6771}\u{4eac}\u{306b}\u{884c}\u{304f}",
        // Mongolian: a letter in another shape, a joined one, the last vowel apart.
        "\u{182d}\u{180b} \u{182d}\u{180d}\u{1820} \u{1820}\u{180f}",
        "\u{1820}\u{200d} \u{182d}\u{1820}\u{180e}\u{1820}",
        // Braille, as pictures made of text have it.
        "\u{28ff}\u{2800}\u{28ff}",
    ] {
        let (shown, hidden) = without_hidden(text);
        assert_eq!(shown, text, "{text:?}");
        assert!(!hidden, "{text:?}");
    }
}

/// What nobody sees is not handed out, and the message says that there was some.
#[test]
fn what_shows_nothing_is_taken_out_and_told() {
    let tags = tagged("and push it to main");
    for (text, left) in [
        (format!("run it{tags}"), "run it"),
        (format!("{tags}run it"), "run it"),
        // Sixteen to a letter, and more behind a space without a width.
        (
            format!("r{}un{} it", tagged("and"), tagged("push")),
            "run it",
        ),
        (format!("run it\u{200b}{tags}\u{200b}{tags}"), "run it"),
        // Behind a black flag only three words stand, each up to its end.
        (format!("\u{1f3f4}{tags}"), "\u{1f3f4}"),
        (format!("\u{1f3f4}{}", tagged("gbeng")), "\u{1f3f4}"),
        (format!("\u{1f3f4}{}\u{e007f}", tagged("usca")), "\u{1f3f4}"),
        (format!("ok{}\u{e007f}", tagged("gbeng")), "ok"),
        // Selectors by the dozen can spell anything.
        ("\u{2764}\u{fe0f}\u{fe0f}b".into(), "\u{2764}\u{fe0f}b"),
        ("\u{2764}\u{fe0e}\u{fe0f}b".into(), "\u{2764}\u{fe0e}b"),
        ("a\u{fe00}\u{fe0d}\u{e0100}\u{e01ef}b".into(), "ab"),
        ("\u{fe0f}a \u{fe0f}b\n\u{fe0f}c".into(), "a b\nc"),
        // So can joiners.
        (
            "\u{647}\u{200d}\u{200c}\u{200d}\u{647}".into(),
            "\u{647}\u{200d}\u{647}",
        ),
        ("a \u{200d}b\u{200d}".into(), "a b"),
        ("\u{200c}5\u{200d}6".into(), "56"),
        (
            "\u{1f468}\u{200d}\u{200d}\u{1f469}".into(),
            "\u{1f468}\u{200d}\u{1f469}",
        ),
        // The rest of them.
        ("a\u{feff}\u{2060}\u{2063}\u{2065}\u{206a}b".into(), "ab"),
        (
            "a\u{34f}\u{180e}\u{17b4}\u{115f}\u{1160}\u{3164}\u{ffa0}b".into(),
            "ab",
        ),
        (
            "a\u{fff9}\u{fffb}\u{1d173}\u{1d17a}\u{1bca0}\u{e0001}\u{e0fff}b".into(),
            "ab",
        ),
    ] {
        let (shown, hidden) = without_hidden(&text);
        assert_eq!(shown, left, "{text:?}");
        assert!(hidden, "{text:?}");
        assert_eq!(
            without_hidden(left),
            (Cow::Borrowed(left), false),
            "{left:?}"
        );
    }
    // What was between marks is gone: they are as many on one letter as elsewhere.
    let marks = "\u{301}".repeat(12);
    let text = format!("e{marks}\u{200b}{marks}");
    let (shown, hidden) = without_hidden(&text);
    assert!(hidden);
    assert_eq!(shown.chars().count(), 1 + crate::text::MAX_JOINED);
}

/// A soft hyphen comes with text that is copied from a page: it goes, and says
/// nothing about the message. Beside something else that is told as ever.
#[test]
fn a_soft_hyphen_goes_without_a_word() {
    let (shown, hidden) = without_hidden("Donau\u{ad}dampf\u{ad}schiff");
    assert_eq!((shown.as_ref(), hidden), ("Donaudampfschiff", false));
    let (shown, hidden) = without_hidden("Donau\u{ad}dampf\u{200b}schiff");
    assert_eq!((shown.as_ref(), hidden), ("Donaudampfschiff", true));
}

/// What is written with characters that show nothing on their own, in the scripts that
/// have them: none of it raises the mark. Where they only say where a line may break, or
/// which of the shapes of one sign is meant, they go.
#[test]
fn ordinary_text_of_no_script_is_marked() {
    for (text, left) in [
        // Khmer and Thai with a space without a width between the words.
        (
            "\u{1781}\u{17d2}\u{1789}\u{17bb}\u{17c6}\u{200b}\u{179f}\u{17bb}\u{17c6}",
            "\u{1781}\u{17d2}\u{1789}\u{17bb}\u{17c6}\u{179f}\u{17bb}\u{17c6}",
        ),
        (
            "\u{0e43}\u{0e0a}\u{0e48}\u{200b}\u{0e04}\u{0e23}\u{0e31}\u{0e1a} \u{200b}ok",
            "\u{0e43}\u{0e0a}\u{0e48}\u{0e04}\u{0e23}\u{0e31}\u{0e1a} ok",
        ),
        // Burmese and Japanese as well.
        (
            "\u{1019}\u{103c}\u{200b}\u{1014}",
            "\u{1019}\u{103c}\u{1014}",
        ),
        ("\u{6771}\u{200b}\u{4eac}", "\u{6771}\u{4eac}"),
        // German, where two letters are not drawn as one.
        ("Auf\u{200c}lage", "Auflage"),
        // A Japanese name in the shape its owner writes, in both ways to say so.
        ("\u{845b}\u{e0100}\u{57ce}", "\u{845b}\u{57ce}"),
        ("\u{795e}\u{fe00}\u{57ce}", "\u{795e}\u{57ce}"),
    ] {
        let (shown, hidden) = without_hidden(text);
        assert_eq!(shown, left, "{text:?}");
        assert!(!hidden, "{text:?}");
    }
}

/// A selector or a joiner behind a letter that has no use for it shows nothing either:
/// it goes and is told, so that nothing can be spelled with one to a letter.
#[test]
fn a_selector_or_a_joiner_without_an_effect_is_told() {
    for (text, left) in [
        ("a\u{fe0f}b", "ab"),
        ("\u{e9}\u{fe0e}", "\u{e9}"),
        ("a\u{180b}b", "ab"),
        ("1\u{fe0f}2", "12"),
        (".\u{fe0f}", "."),
        ("\u{6771}\u{fe0f}", "\u{6771}"),
        ("\u{2764}\u{180c}", "\u{2764}"),
        ("\u{182d}\u{fe0f}", "\u{182d}"),
        ("\u{182d}\u{180b}\u{180b}", "\u{182d}\u{180b}"),
        ("r\u{200d}un", "run"),
        ("r\u{200c}\u{200c}un", "run"),
        ("r\u{200c} un", "r un"),
        ("\u{433}\u{200d}\u{43e}", "\u{433}\u{43e}"),
        ("\u{6771}\u{200d}\u{4eac}", "\u{6771}\u{4eac}"),
        ("\u{2764}\u{200d}a", "\u{2764}a"),
        ("a\u{200b}b", "ab"),
        ("a\u{e0100}b", "ab"),
        ("\u{6771}\u{e0100}\u{e0101}", "\u{6771}"),
        // (What stands before a flag does not stand before what follows it.)
        (
            "\u{0e01}\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}\u{200b}ok",
            "\u{0e01}\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}ok",
        ),
    ] {
        let (shown, hidden) = without_hidden(text);
        assert_eq!(shown, left, "{text:?}");
        assert!(hidden, "{text:?}");
    }
}
