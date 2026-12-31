//! The last part of a host's name (`com`, `de`), by which a name that stands bare in a text is
//! known as a host ([`is_recognized_bare_tld`]). The lists have the common ones, and leave out some
//! that are as common as the ending of a file (`rs`, `md`). An ending that mixes Latin letters with
//! those of another script counts, too, and so does one that only looks like a listed one of three
//! letters or more: hardly anybody writes so by accident.

use super::claimed::starts_with_ignore_ascii_case;

/// Common web TLDs recognised in bare, schemeless host names (no `https://`, `www.`,
/// `/path`, or `:port`). Kept sorted for binary search. Excludes TLDs that collide
/// heavily with code/document file names and identifiers (such as `.rs`, `.md`, `.sh`,
/// `.py`, `.so`, `.zip`, `.mov`, `.id`, `.is`, `.cc`); those are still checked whenever
/// written with a scheme, `www.`, `/path`, or `:port`.
const COMMON_BARE_TLDS: &[&str] = &[
    "ae",
    "ai",
    "app",
    "ar",
    "at",
    "au",
    "bank",
    "be",
    "bg",
    "biz",
    "blog",
    "br",
    "ca",
    "ch",
    "chat",
    "cl",
    "cloud",
    "cn",
    "co",
    "com",
    "cz",
    "de",
    "dev",
    "dk",
    "edu",
    "ee",
    "eg",
    "email",
    "es",
    "eu",
    "example",
    "fi",
    "finance",
    "fr",
    "gg",
    "gov",
    "gr",
    "hk",
    "hr",
    "hu",
    "ie",
    "il",
    "in",
    "info",
    "int",
    "invalid",
    "io",
    "it",
    "jp",
    "ke",
    "kr",
    "link",
    "live",
    "localhost",
    "lt",
    "lu",
    "lv",
    "me",
    "mil",
    "money",
    "mx",
    "name",
    "net",
    "news",
    "ng",
    "nl",
    "no",
    "nz",
    "online",
    "org",
    "page",
    "pay",
    "ph",
    "pk",
    "pl",
    "pro",
    "pt",
    "ro",
    "ru",
    "sa",
    "se",
    "security",
    "services",
    "sg",
    "shop",
    "si",
    "site",
    "sk",
    "social",
    "software",
    "solutions",
    "space",
    "store",
    "support",
    "systems",
    "tech",
    "test",
    "th",
    "to",
    "today",
    "tr",
    "tv",
    "tw",
    "ua",
    "uk",
    "us",
    "vn",
    "wiki",
    "world",
    "xyz",
    "za",
];

/// Common internationalised top-level domains (punycode form), kept sorted for binary
/// search. Used for bare, schemeless host names so ordinary non-ASCII prose with periods
/// (e.g. `и т.д.`, `π.χ.`, `点击这里。谢谢`) is not misclassified as a domain.
const COMMON_BARE_IDN_TLDS: &[&str] = &[
    "xn--3e0b707e",      // .한국
    "xn--55qx5d",        // .公司
    "xn--80ao21a",       // .қаз
    "xn--80asehdb",      // .онлайн
    "xn--80aswg",        // .сайт
    "xn--90a3ac",        // .срб
    "xn--90ae",          // .бг
    "xn--90ais",         // .бел
    "xn--c1avg",         // .орг
    "xn--e1a4c",         // .ею
    "xn--fiqs8s",        // .中国
    "xn--fiqz9s",        // .中國
    "xn--h2brj9c",       // .भारत
    "xn--io0a7i",        // .网络
    "xn--j1amh",         // .укр
    "xn--j6w193g",       // .香港
    "xn--kprw13d",       // .台湾
    "xn--kpry57d",       // .台灣
    "xn--mgba3a4f16a",   // .ایران
    "xn--mgberp4a5d4ar", // .السعودية
    "xn--o3cw4h",        // .ไทย
    "xn--p1acf",         // .рус
    "xn--p1ai",          // .рф
    "xn--q9jyb4c",       // .みんな
    "xn--qxa6a",         // .ευ
    "xn--qxam",          // .ελ
    "xn--wgbh1c",        // .مصر
];

pub(super) fn is_valid_tld(tld: &str) -> bool {
    (tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()))
        || (tld.len() > 4 && tld.starts_with("xn--"))
}

pub(super) fn is_recognized_bare_tld(tld: &str, raw_tld: &str) -> bool {
    if COMMON_BARE_TLDS.binary_search(&tld).is_ok()
        || COMMON_BARE_IDN_TLDS.binary_search(&tld).is_ok()
    {
        return true;
    }
    if !tld.starts_with("xn--") {
        return false;
    }
    // Literal ASCII punycode typed directly is never ordinary prose.
    if starts_with_ignore_ascii_case(raw_tld, "xn--") {
        return true;
    }
    // Mixed ASCII + non-Latin letters in one TLD label (e.g. `bank.сom`, `bank.dе`) never
    // appear in natural prose, while allowing normal Latin diacritics (`Hallo.Über`).
    let has_ascii_alpha = raw_tld.chars().any(|c| c.is_ascii_alphabetic());
    let has_non_latin = raw_tld.chars().any(is_non_latin_non_ascii);
    if has_ascii_alpha && has_non_latin {
        return true;
    }
    // Common bare TLD (3+ letters) written wholly in look-alike letters (e.g. `bank.сом`,
    // keeping short native words such as `что.то` quiet).
    if let Some(folded) = fold_confusable_tld(raw_tld)
        && folded.len() >= 3
        && COMMON_BARE_TLDS.binary_search(&folded.as_str()).is_ok()
    {
        return true;
    }
    false
}

fn is_non_latin_non_ascii(c: char) -> bool {
    if c.is_ascii() {
        return false;
    }
    let is_latin = matches!(
        c,
        '\u{00c0}'..='\u{00d6}'
            | '\u{00d8}'..='\u{00f6}'
            | '\u{00f8}'..='\u{024f}'
            | '\u{1e00}'..='\u{1eff}'
    );
    !is_latin
}

/// Maps common Cyrillic, Greek, fullwidth, and dotless-i look-alike characters to their
/// ASCII lowercase equivalent. Returns `None` if any character has no such look-alike.
fn fold_confusable_tld(raw_tld: &str) -> Option<String> {
    let mut out = String::with_capacity(raw_tld.len());
    for c in raw_tld.chars() {
        let mapped = match c {
            'a'..='z' => c,
            'A'..='Z' => c.to_ascii_lowercase(),
            '\u{ff21}'..='\u{ff3a}' => char::from_u32(c as u32 - 0xff21 + u32::from(b'a'))?,
            '\u{ff41}'..='\u{ff5a}' => char::from_u32(c as u32 - 0xff41 + u32::from(b'a'))?,
            // Cyrillic look-alikes
            '\u{0430}' | '\u{0410}' => 'a',
            '\u{0432}' | '\u{0412}' => 'b',
            '\u{0441}' | '\u{0421}' => 'c',
            '\u{0501}' | '\u{0500}' => 'd',
            '\u{0435}' | '\u{0415}' => 'e',
            '\u{0261}' => 'g',
            '\u{04bb}' | '\u{04ba}' | '\u{043d}' | '\u{041d}' => 'h',
            '\u{0456}' | '\u{0406}' | '\u{0131}' => 'i',
            '\u{0458}' | '\u{0408}' => 'j',
            '\u{043a}' | '\u{041a}' => 'k',
            '\u{04cf}' | '\u{04c0}' => 'l',
            '\u{043c}' | '\u{041c}' => 'm',
            '\u{043e}' | '\u{041e}' => 'o',
            '\u{0440}' | '\u{0420}' => 'p',
            '\u{051b}' | '\u{051a}' => 'q',
            '\u{0455}' | '\u{0405}' => 's',
            '\u{0442}' | '\u{0422}' => 't',
            '\u{0475}' | '\u{0474}' => 'v',
            '\u{051d}' | '\u{051c}' => 'w',
            '\u{0445}' | '\u{0425}' => 'x',
            '\u{0443}' | '\u{0423}' => 'y',
            // Greek look-alikes
            '\u{03b1}' | '\u{0391}' => 'a',
            '\u{03b2}' | '\u{0392}' => 'b',
            '\u{03f2}' | '\u{03f9}' => 'c',
            '\u{03b5}' | '\u{0395}' => 'e',
            '\u{0397}' => 'h',
            '\u{03b9}' | '\u{0399}' => 'i',
            '\u{03ba}' | '\u{039a}' => 'k',
            '\u{03bc}' | '\u{039c}' => 'm',
            '\u{039d}' => 'n',
            '\u{03bf}' | '\u{039f}' => 'o',
            '\u{03c1}' | '\u{03a1}' => 'p',
            '\u{03c4}' | '\u{03a4}' => 't',
            '\u{03c5}' | '\u{03a5}' => 'u',
            '\u{03bd}' => 'v',
            '\u{03c7}' | '\u{03a7}' => 'x',
            '\u{0396}' => 'z',
            _ => return None,
        };
        out.push(mapped);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{COMMON_BARE_IDN_TLDS, COMMON_BARE_TLDS};
    use crate::rich::from_html;
    use crate::rich::links::tests::line_texts;

    #[test]
    fn common_bare_tlds_table_is_strictly_sorted() {
        assert!(
            COMMON_BARE_TLDS.windows(2).all(|pair| pair[0] < pair[1]),
            "COMMON_BARE_TLDS must stay strictly sorted for binary_search"
        );
        assert!(
            COMMON_BARE_IDN_TLDS
                .windows(2)
                .all(|pair| pair[0] < pair[1]),
            "COMMON_BARE_IDN_TLDS must stay strictly sorted for binary_search"
        );
    }

    #[test]
    fn non_ascii_prose_stays_quiet_while_idn_and_lookalike_tlds_are_annotated() {
        // Ordinary text in Russian, Greek, Chinese, Japanese, and German is not annotated.
        for prose in [
            "и т.д.",
            "т.е. здесь",
            "Привет.Как дела",
            "что.то",
            "π.χ. εδώ",
            "点击这里。谢谢",
            "詳しくはこちら。ご覧ください",
            "Hallo.Über",
        ] {
            let html = format!(r#"<a href="https://other.example">{prose}</a>"#);
            assert_eq!(line_texts(&from_html(&html)), [prose], "prose: {prose}");
        }

        // Real IDN TLDs, mixed-script TLDs, look-alike bare TLDs, and explicit schemes/paths
        // in other scripts still get annotated.
        for addr in [
            "президент.рф",
            "例子.中国",
            "bank.\u{0441}om",
            "bank.\u{0441}\u{043e}\u{043c}",
            "https://что.то",
            "что.то/login",
            "что.то:8080",
        ] {
            let html = format!(r#"<a href="https://other.example">{addr}</a>"#);
            assert_eq!(
                line_texts(&from_html(&html)),
                [format!("{addr} (other.example)")],
                "addr: {addr}"
            );
        }
    }
}
