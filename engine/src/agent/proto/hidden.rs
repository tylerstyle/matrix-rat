//! Characters that draw nothing. Somebody can hide words with them that a program reads and no
//! person sees. They are taken out, except where ordinary text is written with them: emoji, and
//! the scripts that join letters or have no spaces.

use std::borrow::Cow;

/// Characters that draw nothing: those that Unicode has every program pass over
/// ("default ignorable"), and the marks around notes between lines.
fn draws_nothing(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'
            | '\u{1160}'
            | '\u{17b4}'
            | '\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

/// The black flag, and what makes it the flag of England, of Scotland or of Wales: the
/// letters `gbeng`, `gbsct` or `gbwls` as tags, and the tag that ends them. No other flag
/// is written with tags.
const FLAG: char = '\u{1f3f4}';

const FLAGS: [&str; 3] = [
    "\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
    "\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
    "\u{e0067}\u{e0062}\u{e0077}\u{e006c}\u{e0073}\u{e007f}",
];

/// `text` without the characters that draw nothing, for those who go by the characters of
/// a text and not by what a screen shows of it: nobody who reads it in an app knows that
/// they are there. And whether there were any that ordinary text does not have.
///
/// What ordinary text is written with stays where it changes what is seen ([`is_seen`]):
/// the selector of an emoji (❤️, 1️⃣), the joiners of an emoji (families) or of letters
/// (Persian, Indic scripts), the [`FLAGS`]. What it has besides goes and is not told
/// ([`is_ordinary`]).
pub fn without_hidden(text: &str) -> (Cow<'_, str>, bool) {
    if !text.contains(draws_nothing) {
        return (Cow::Borrowed(text), false);
    }
    let mut shown = String::with_capacity(text.len());
    let mut hidden = false;
    // What was kept last, and that without spaces; and what came last.
    let mut last: Option<char> = None;
    let mut word: Option<char> = None;
    let mut before: Option<char> = None;
    let mut rest = text.chars();
    while let Some(c) = rest.next() {
        let after = rest.as_str();
        if c == FLAG
            && let Some((flag, after)) = FLAGS
                .iter()
                .find_map(|flag| Some((flag, after.strip_prefix(flag)?)))
        {
            shown.push(c);
            shown.push_str(flag);
            last = Some(c);
            word = last;
            before = last;
            rest = after.chars();
            continue;
        }
        let next = after.chars().next();
        if !draws_nothing(c) || is_seen(c, last, next) {
            shown.push(c);
            last = Some(c);
            word = last.filter(|c| !c.is_whitespace()).or(word);
        } else if !is_ordinary(c, before, word, next) {
            hidden = true;
        }
        before = Some(c);
    }
    // What was taken out can have stood between marks that now join on one character.
    let shown = crate::text::cap_marks(&shown).into_owned();
    (Cow::Owned(shown), hidden)
}

/// Whether `c`, which draws nothing itself, changes how what stands before it (`last`) or
/// behind it (`next`) is drawn. Only one at a time does, so nothing can be spelled with a
/// row of them, and behind an ordinary letter none does.
fn is_seen(c: char, last: Option<char>, next: Option<char>) -> bool {
    let is = |c: Option<char>, of: fn(char) -> bool| c.is_some_and(of);
    match c {
        // As an emoji or as a plain sign. A digit is one with the box around it.
        '\u{fe0e}' | '\u{fe0f}' => match last {
            Some('0'..='9' | '#' | '*') => next == Some('\u{20e3}'),
            last => is(last, is_sign),
        },
        // The shape of a Mongolian letter, and the last vowel that stands apart.
        '\u{180b}'..='\u{180d}' | '\u{180f}' => is(last, is_mongolian),
        '\u{180e}' => is(last, is_mongolian) && is(next, is_mongolian),
        '\u{200c}' | '\u{200d}' => {
            let after_one = matches!(last, Some('\u{200c}' | '\u{200d}'));
            // Letters that join by themselves, also at the end or the start of a word.
            (!after_one && (is(last, joins_letters) || is(next, joins_letters)))
                // An emoji of several.
                || (c == '\u{200d}'
                    && is(last, |c| is_sign(c) || matches!(c, '\u{fe0e}' | '\u{fe0f}'))
                    && is(next, is_sign))
        }
        _ => false,
    }
}

/// Whether `c` stands in ordinary text behind `before` and in front of `next` though nobody
/// sees it: it only says where a line may break, how letters are set, or which of the
/// shapes of one sign is meant. `word`: the last character before it that is no space.
fn is_ordinary(c: char, before: Option<char>, word: Option<char>, next: Option<char>) -> bool {
    let is = |c: Option<char>, of: fn(char) -> bool| c.is_some_and(of);
    match c {
        // Where a word may be divided: in text that is copied from pages.
        '\u{ad}' => true,
        // Between the words of a script that writes none apart.
        '\u{200b}' => is(word, has_no_spaces) || is(next, has_no_spaces),
        // Two letters that are not to be drawn as one (Auf|lage).
        '\u{200c}' => is(before, char::is_alphabetic) && is(next, char::is_alphabetic),
        // Vowels that Khmer has no letter for, and that old text has.
        '\u{17b4}' | '\u{17b5}' => is(before, |c| matches!(c, '\u{1780}'..='\u{17b3}')),
        // Which shape of a sign is meant, as in the name of a person in Japan.
        '\u{fe00}'..='\u{fe02}' | '\u{e0100}'..='\u{e01ef}' => is(before, is_ideograph),
        _ => false,
    }
}

/// Whether `c` is a sign that is drawn as an emoji or plainly, or an emoji.
fn is_sign(c: char) -> bool {
    matches!(
        c,
        '\u{a9}'
            | '\u{ae}'
            | '\u{203c}'
            | '\u{2049}'
            | '\u{20e3}'
            | '\u{2122}'
            | '\u{2139}'
            | '\u{2190}'..='\u{21ff}'
            | '\u{2300}'..='\u{23ff}'
            | '\u{24c2}'
            | '\u{25a0}'..='\u{27bf}'
            | '\u{2900}'..='\u{297f}'
            | '\u{2b00}'..='\u{2bff}'
            | '\u{3030}'
            | '\u{303d}'
            | '\u{3297}'
            | '\u{3299}'
            | '\u{1f000}'..='\u{1faff}'
    )
}

fn is_mongolian(c: char) -> bool {
    matches!(c, '\u{1820}'..='\u{18aa}')
}

fn is_ideograph(c: char) -> bool {
    matches!(
        c,
        '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{20000}'..='\u{3ffff}'
    )
}

/// Whether `c` belongs to a script whose letters change their shape beside each other:
/// Arabic and those like it, those of India, Khmer, Burmese and their neighbours,
/// Mongolian.
fn joins_letters(c: char) -> bool {
    !draws_nothing(c)
        && matches!(
            c,
            '\u{600}'..='\u{8ff}'
                | '\u{900}'..='\u{dff}'
                | '\u{f00}'..='\u{109f}'
                | '\u{1700}'..='\u{18af}'
                | '\u{1900}'..='\u{1cff}'
                | '\u{a800}'..='\u{a8ff}'
                | '\u{a900}'..='\u{aaff}'
                | '\u{abc0}'..='\u{abff}'
                | '\u{fb50}'..='\u{fdff}'
                | '\u{fe70}'..='\u{fefc}'
                | '\u{10a00}'..='\u{10fff}'
                | '\u{11000}'..='\u{11fff}'
                | '\u{1e900}'..='\u{1e95f}'
        )
}

/// Whether `c` belongs to a script that has no spaces between its words: Thai, Lao, Burmese,
/// Khmer and their neighbours, Japanese and Chinese.
fn has_no_spaces(c: char) -> bool {
    is_ideograph(c)
        || matches!(
            c,
            '\u{e00}'..='\u{eff}'
                | '\u{1000}'..='\u{109f}'
                | '\u{1780}'..='\u{17ff}'
                | '\u{1950}'..='\u{19ff}'
                | '\u{1a20}'..='\u{1aaf}'
                | '\u{3001}'..='\u{30ff}'
                | '\u{a9e0}'..='\u{a9ff}'
                | '\u{aa60}'..='\u{aadf}'
        )
}

#[cfg(test)]
mod tests;
