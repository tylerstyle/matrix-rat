//! Links whose text names another place, as they stand in a message: what gets a note and what does
//! not, and where the note goes. [`line_texts`] is for the tests of the files beside this, too.

use super::target::{MAX_HINT_BYTES, MAX_HINT_WIDTH};
use crate::rich::{MAX_TABLE_CELL_BYTES, Rich, RichLimits, from_html, from_html_checked, wrap};
use crate::text::width;

pub(super) fn line_texts(rich: &Rich) -> Vec<String> {
    rich.lines
        .iter()
        .map(|line| {
            line.segments
                .iter()
                .map(|segment| segment.text.as_str())
                .collect()
        })
        .collect()
}

fn wrapped_text(html: &str, max: usize) -> Vec<String> {
    wrap(&from_html(html), max)
        .into_iter()
        .map(|row| {
            let body: String = row
                .segments
                .iter()
                .map(|segment| segment.text.as_str())
                .collect();
            format!("{}{body}", row.prefix)
        })
        .collect()
}

#[test]
fn mismatched_url_and_host_text_show_real_destination() {
    // Explicit URL naming another host.
    let rich = from_html(r#"<a href="https://example.org/login">https://bank.example</a>"#);
    assert_eq!(line_texts(&rich), ["https://bank.example (example.org)"]);
    let segs = &rich.lines[0].segments;
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[0].format.link, Some(0));
    assert_eq!(segs[1].text, " (example.org)");
    assert!(segs[1].format.muted);
    assert_eq!(segs[1].format.link, None);
    assert!(
        wrapped_text(
            r#"<a href="https://example.org/login">https://bank.example</a>"#,
            80
        )[0]
        .contains("example.org")
    );

    // Bare domain naming another host.
    assert_eq!(
        line_texts(&from_html(r#"<a href="https://example.org">bank.com</a>"#)),
        ["bank.com (example.org)"]
    );
    // Domain inside a sentence.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://example.org">Open https://bank.example now</a>"#
        )),
        ["Open https://bank.example now (example.org)"]
    );
    // Subdomain differences (other than single leading `www.`) are shown.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://bob.github.io/page">alice.github.io</a>"#
        )),
        ["alice.github.io (bob.github.io)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://bank.example.evil.org">bank.example</a>"#
        )),
        ["bank.example (bank.example.evil.org)"]
    );
    // Trailing space inside link text does not double the space before the note.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://example.org">bank.com </a>next"#
        )),
        ["bank.com (example.org) next"]
    );
}

#[test]
fn scheme_downgrade_ports_userinfo_and_idn_mismatches_are_shown() {
    // https -> http downgrade includes the real scheme.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="http://example.org/path">https://example.org/path</a>"#
        )),
        ["https://example.org/path (http://example.org)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="http://other.example">https://bank.example</a>"#
        )),
        ["https://bank.example (http://other.example)"]
    );
    // Non-default port differences.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://example.org:8443">https://example.org</a>"#
        )),
        ["https://example.org (example.org:8443)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://example.org">https://example.org:8443</a>"#
        )),
        ["https://example.org:8443 (example.org:443)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="http://example.org">example.org:443</a>"#
        )),
        ["example.org:443 (http://example.org:80)"]
    );
    // Userinfo in href or link text always reveals the real host.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://bank.example@other.example/login">https://bank.example</a>"#
        )),
        ["https://bank.example (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://bank.example@other.example/login">open</a>"#
        )),
        ["open (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">https://bank.example@other.example</a>"#
        )),
        ["https://bank.example@other.example (other.example)"]
    );
    // Punycode / Cyrillic lookalike host differs from ASCII link text.
    assert_eq!(
        line_texts(&from_html(
            "<a href=\"https://p\u{0430}ypal.example\">https://paypal.example</a>"
        )),
        ["https://paypal.example (xn--pypal-4ve.example)"]
    );
    // Zero-width characters inside the text do not hide an address.
    assert_eq!(
        line_texts(&from_html(
            "<a href=\"https://other.example\">https\u{200b}://bank\u{200b}.com</a>"
        )),
        ["https\u{200b}://bank\u{200b}.com (other.example)"]
    );
    // Look-alike dots, colons, slashes, and glued punctuation/words are still inspected.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">URL:https://bank.example</a>"#
        )),
        ["URL:https://bank.example (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            "<a href=\"https://other.example\">bank\u{2024}com</a>"
        )),
        ["bank\u{2024}com (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            "<a href=\"https://other.example\">bank\u{fe52}com</a>"
        )),
        ["bank\u{fe52}com (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            "<a href=\"https://other.example\">https://bank\u{2024}com</a>"
        )),
        ["https://bank\u{2024}com (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            "<a href=\"https://other.example\">https\u{ff1a}//bank.com</a>"
        )),
        ["https\u{ff1a}//bank.com (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            "<a href=\"https://other.example\">https:\u{2215}\u{2215}bank.com</a>"
        )),
        ["https:\u{2215}\u{2215}bank.com (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            "<a href=\"https://other.example\">https:\u{2044}\u{2044}bank.com</a>"
        )),
        ["https:\u{2044}\u{2044}bank.com (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">Login:bank.com</a>"#
        )),
        ["Login:bank.com (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">Login|bank.com</a>"#
        )),
        ["Login|bank.com (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">bank.com,other.example</a>"#
        )),
        ["bank.com,other.example (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">note;bank.com</a>"#
        )),
        ["note;bank.com (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">Site:bank.com:8443/login</a>"#
        )),
        ["Site:bank.com:8443/login (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://bank.com/login">Site:bank.com:8443/login</a>"#
        )),
        ["Site:bank.com:8443/login (bank.com:443)"]
    );
    // Matching glued label, fraction slash in prose, or Matrix ID stays unannotated.
    assert_eq!(
        line_texts(&from_html(
            "<a href=\"https://other.example\">1\u{2044}2 off</a>"
        )),
        ["1\u{2044}2 off"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://bank.com/login">Login:bank.com</a>"#
        )),
        ["Login:bank.com"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://matrix.to/#/@alice:example.org">DM:@alice:example.org</a>"#
        )),
        ["DM:@alice:example.org"]
    );
    // Bare domain with slash or port catches non-default TLDs and IPs too.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">docs.rs/tokio</a>"#
        )),
        ["docs.rs/tokio (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">www.bank.rs</a>"#
        )),
        ["www.bank.rs (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">192.0.2.1:8080</a>"#
        )),
        ["192.0.2.1:8080 (other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">([2001:db8::1]:8443).</a>"#
        )),
        ["([2001:db8::1]:8443). (other.example)"]
    );
    // Very long destination labels stay bounded in display width and bytes.
    let long_host = format!("{}.example", "a".repeat(80));
    let long_rich = from_html(&format!(
        r#"<a href="https://{long_host}">https://bank.example</a>"#
    ));
    let note = long_rich.lines[0].segments.last().expect("note");
    assert!(note.text.starts_with(" (") && note.text.ends_with("…)"));
    assert!(width(&note.text) <= MAX_HINT_WIDTH + 3);
    assert!(note.text.len() <= MAX_HINT_BYTES + 3);
}

#[test]
fn non_http_schemes_and_cross_scheme_mismatches_are_shown() {
    // Different email recipient.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="mailto:bob@other.example">alice@example.org</a>"#
        )),
        ["alice@example.org (mailto:bob@other.example)"]
    );
    // Hidden extra recipient in mailto query.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="mailto:alice@example.org?cc=bob@other.example">alice@example.org</a>"#
        )),
        ["alice@example.org (mailto:alice@example.org?cc=bob@other.example)"]
    );
    // Cross-scheme: email text pointing to a website, or web text pointing to mailto.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">alice@example.org</a>"#
        )),
        ["alice@example.org (https://other.example)"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="mailto:bob@other.example">https://example.org</a>"#
        )),
        ["https://example.org (mailto:bob@other.example)"]
    );
    // Explicit non-HTTP scheme text pointing to an HTTP destination.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">ftp://files.bank.example</a>"#
        )),
        ["ftp://files.bank.example (https://other.example)"]
    );
    // Different matrix: target.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="matrix:u/bob:other.example">matrix:u/alice:example.org</a>"#
        )),
        ["matrix:u/alice:example.org (matrix:u/bob:other.example)"]
    );
    // Different geo: coordinates.
    assert_eq!(
        line_texts(&from_html(r#"<a href="geo:0,0">geo:48.8566,2.3522</a>"#)),
        ["geo:48.8566,2.3522 (geo:0,0)"]
    );
    // Malformed href still triggers an annotation instead of silently matching.
    assert_eq!(
        line_texts(&from_html(r#"<a href="https://">https://bank.example</a>"#)),
        ["https://bank.example (https://)"]
    );
}

#[test]
fn matching_links_mentions_and_filenames_are_not_annotated() {
    let unchanged = [
        // Plain descriptive words.
        (
            r#"<a href="https://example.org/docs">read the docs</a>"#,
            "read the docs",
        ),
        // Exact URL or same host with another path.
        (
            r#"<a href="https://example.org/a/b">https://example.org/x</a>"#,
            "https://example.org/x",
        ),
        // http -> https upgrade.
        (
            r#"<a href="https://example.org">http://example.org</a>"#,
            "http://example.org",
        ),
        // Single leading `www.` equivalence in either direction.
        (
            r#"<a href="https://www.example.org/login">example.org</a>"#,
            "example.org",
        ),
        (
            r#"<a href="https://example.org/login">www.example.org</a>"#,
            "www.example.org",
        ),
        // Same IDN in Unicode vs punycode.
        (
            r#"<a href="https://xn--bcher-kva.example">https://bücher.example</a>"#,
            "https://bücher.example",
        ),
        (
            r#"<a href="https://bücher.example">https://bücher.example</a>"#,
            "https://bücher.example",
        ),
        // Default port matches omitted port (and schemeless :443 matches https).
        (
            r#"<a href="https://example.org:443/x">https://example.org</a>"#,
            "https://example.org",
        ),
        (
            r#"<a href="https://example.org/x">example.org:443</a>"#,
            "example.org:443",
        ),
        // Matching bracketed IPv6 literal.
        (
            r#"<a href="https://[2001:db8::1]:8443/app">[2001:db8::1]:8443</a>"#,
            "[2001:db8::1]:8443",
        ),
        // Matching mailto (subject query allowed).
        (
            r#"<a href="mailto:alice@example.org?subject=Hi">alice@example.org</a>"#,
            "alice@example.org",
        ),
        // Matching matrix: and geo: with extra parameters.
        (
            r#"<a href="matrix:r/rust:example.org?via=example.org">matrix:r/rust:example.org</a>"#,
            "matrix:r/rust:example.org",
        ),
        (
            r#"<a href="geo:48.8566,2.3522;u=10">geo:48.8566,2.3522</a>"#,
            "geo:48.8566,2.3522",
        ),
        // Matrix mentions, room aliases, room IDs, and Fediverse handles.
        (
            r#"<a href="https://matrix.to/#/@alice:example.org">@alice:example.org</a>"#,
            "@alice:example.org",
        ),
        (
            r#"<a href="https://matrix.to/#/%23rust:example.org">#rust:example.org</a>"#,
            "#rust:example.org",
        ),
        (
            r#"<a href="https://matrix.to/#/!room:example.org">!room:example.org</a>"#,
            "!room:example.org",
        ),
        (
            r#"<a href="https://mastodon.example/@alice">@alice@mastodon.example</a>"#,
            "@alice@mastodon.example",
        ),
        // Code/document filenames, paths, versions, package pins, abbreviations, identifiers.
        (
            r#"<a href="https://git.example.org/repo/rich.rs">rich.rs</a>"#,
            "rich.rs",
        ),
        (
            r#"<a href="https://git.example.org/repo/rich.rs#L10">rich.rs#L10</a>"#,
            "rich.rs#L10",
        ),
        (
            r#"<a href="https://git.example.org/repo/README.md">README.md</a>"#,
            "README.md",
        ),
        (
            r#"<a href="https://git.example.org/repo/README.md#top">README.md#top</a>"#,
            "README.md#top",
        ),
        (
            r#"<a href="https://git.example.org/repo/check.sh">check.sh</a>"#,
            "check.sh",
        ),
        (
            r#"<a href="https://git.example.org/repo/test.py">test.py</a>"#,
            "test.py",
        ),
        (
            r#"<a href="https://git.example.org/repo/Cargo.toml">Cargo.toml</a>"#,
            "Cargo.toml",
        ),
        (
            r#"<a href="https://git.example.org/repo/default.nix">default.nix</a>"#,
            "default.nix",
        ),
        (
            r#"<a href="https://git.example.org/repo/engine/src/rich.rs">engine/src/rich.rs</a>"#,
            "engine/src/rich.rs",
        ),
        (
            r#"<a href="https://example.org/release">v1.9.1</a>"#,
            "v1.9.1",
        ),
        (
            r#"<a href="https://example.org/release">1.9.1</a>"#,
            "1.9.1",
        ),
        (
            r#"<a href="https://example.org/release">1.9.0.1</a>"#,
            "1.9.0.1",
        ),
        (
            r#"<a href="https://crates.io/crates/serde">serde@1.0.210</a>"#,
            "serde@1.0.210",
        ),
        (
            r#"<a href="https://spec.matrix.org">event.id</a>"#,
            "event.id",
        ),
        (r#"<a href="https://example.org">e.g.</a>"#, "e.g."),
        (r#"<a href="https://example.org">foo.bar</a>"#, "foo.bar"),
        // Archive URL pointing to same host with embedded second URL in path.
        (
            r#"<a href="https://web.archive.org/web/2026/https://bank.example">https://web.archive.org/web/2026/https://bank.example</a>"#,
            "https://web.archive.org/web/2026/https://bank.example",
        ),
    ];
    for (html, expected) in unchanged {
        assert_eq!(line_texts(&from_html(html)), [expected], "html: {html}");
    }
}

#[test]
fn split_tags_unclosed_links_spoilers_tables_and_caps_work() {
    // Formatted pieces inside one link are inspected together.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example"><b>https://</b><i>bank.example</i></a>"#
        )),
        ["https://bank.example (other.example)"]
    );
    // Multi-line link places the note on the line holding the first mismatching address.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">https://bank.example<br>click here</a>"#
        )),
        ["https://bank.example (other.example)", "click here"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">https://bank.com<br><br><br><br><br><br>x</a>"#
        )),
        ["https://bank.com (other.example)", "", "", "", "", "", "x"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example"><p>https://bank.com</p><p>more</p><p>end</p></a>"#
        )),
        ["https://bank.com (other.example)", "", "more", "", "end"]
    );
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">click here<br>https://bank.example<br>end</a>"#
        )),
        ["click here", "https://bank.example (other.example)", "end"]
    );
    // Multi-line link with embedded userinfo and plain prose annotates its first line.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://bank.example@other.example/login">open<br>more<br>end</a>"#
        )),
        ["open (other.example)", "more", "end"]
    );
    // Unclosed <a> still gets annotated at the end of the message.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://other.example">https://bank.example"#
        )),
        ["https://bank.example (other.example)"]
    );
    // Multiple mismatched links on the same line keep their order.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://one.example">a.com</a> and <a href="https://two.example">b.com</a>"#
        )),
        ["a.com (one.example) and b.com (two.example)"]
    );
    // Nested <a> tags do not merge outer fragments across the inner link.
    assert_eq!(
        line_texts(&from_html(
            r#"<a href="https://one.example">see <a href="https://two.example">https://bank.example</a> now</a>"#
        )),
        ["see https://bank.example (two.example) now"]
    );
    // Spoilered link keeps the appended note inside the spoiler.
    let spoiler = from_html(
        r#"<span data-mx-spoiler><a href="https://other.example">https://bank.example</a></span>"#,
    );
    let note = spoiler.lines[0].segments.last().expect("annotation");
    assert_eq!(note.text, " (other.example)");
    assert!(note.format.spoiler);
    assert!(note.format.muted);
    assert_eq!(note.format.link, None);

    // Link inside a table cell is annotated on the line holding the address and stays
    // within MAX_TABLE_CELL_BYTES.
    let table = from_html(
        r#"<table><tr><td><a href="https://other.example">https://bank.example<br>click here</a></td></tr></table>"#,
    );
    let cell_lines: Vec<String> = table.tables[0].rows[0].cells[0]
        .lines
        .iter()
        .map(|line| line.iter().map(|s| s.text.as_str()).collect())
        .collect();
    assert_eq!(
        cell_lines,
        ["https://bank.example (other.example)", "click here"]
    );

    let huge_path = "a".repeat(MAX_TABLE_CELL_BYTES);
    let full_table = from_html(&format!(
        r#"<table><tr><td><a href="https://other.example">https://bank.example/{huge_path}</a></td></tr></table>"#
    ));
    let full_cell = &full_table.tables[0].rows[0].cells[0];
    let full_bytes: usize = full_cell.lines.iter().flatten().map(|s| s.text.len()).sum();
    assert!(full_bytes <= MAX_TABLE_CELL_BYTES + '…'.len_utf8());
    let full_text: String = full_cell
        .lines
        .iter()
        .flatten()
        .map(|s| s.text.as_str())
        .collect();
    assert!(full_text.contains("(other.example)"));

    // Cell packed with non-link text before a tiny mismatched link never exceeds the
    // byte cap and never leaves an un-annotated clickable mismatched link.
    let filler = "x".repeat(MAX_TABLE_CELL_BYTES - 9);
    let packed_table = from_html(&format!(
        r#"<table><tr><td>{filler} <a href="https://other.example">bank.com</a></td></tr></table>"#
    ));
    let packed_cell = &packed_table.tables[0].rows[0].cells[0];
    let packed_bytes: usize = packed_cell
        .lines
        .iter()
        .flatten()
        .map(|s| s.text.len())
        .sum();
    assert!(packed_bytes <= MAX_TABLE_CELL_BYTES + '…'.len_utf8());
    assert!(
        packed_cell
            .lines
            .iter()
            .flatten()
            .all(|s| s.format.link.is_none()),
        "when the note cannot fit the cell byte cap, the link is disarmed"
    );

    // Segment cap accounts for appended annotations.
    let tight = RichLimits {
        max_segments: 1,
        ..RichLimits::DEFAULT
    };
    assert_eq!(
        from_html_checked(
            r#"<a href="https://other.example">https://bank.example</a>"#,
            tight
        ),
        None
    );
    assert_eq!(
        line_texts(&Rich::of_with_limits(
            Some(r#"<a href="https://other.example">https://bank.example</a>"#),
            "plain fallback",
            tight
        )),
        ["plain fallback"]
    );
}
