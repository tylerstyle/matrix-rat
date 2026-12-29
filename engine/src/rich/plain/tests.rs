use super::{GEO_MAX, safe_geo_uri};
use crate::rich::tests::texts;
use crate::rich::{Rich, from_html};

#[test]
fn plain_text_passes_through() {
    let rich = Rich::plain("a <b> &amp;\nsecond");
    assert_eq!(texts(&rich), ["a <b> &amp;", "second"]);
    assert!(rich.links.is_empty());
}

#[test]
fn plain_text_addresses_become_links() {
    let rich = Rich::plain(
        "see https://example.org/a?b=1, or (http://x.test). https:// alone\nhttps://last.example",
    );
    assert_eq!(
        rich.links,
        [
            "https://example.org/a?b=1",
            "http://x.test",
            "https://last.example"
        ]
    );
    assert_eq!(
        texts(&rich),
        [
            "see https://example.org/a?b=1, or (http://x.test). https:// alone",
            "https://last.example"
        ]
    );
    let linked: Vec<&str> = rich.lines[0]
        .segments
        .iter()
        .filter(|s| s.format.link.is_some())
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(linked, ["https://example.org/a?b=1", "http://x.test"]);

    let matrix = Rich::plain(
        "foo_matrix:skip (matrix:u/bob:example.org?action=chat). matrix: alone\nsee matrix:r/rust:matrix.org!",
    );
    assert_eq!(
        matrix.links,
        [
            "matrix:u/bob:example.org?action=chat",
            "matrix:r/rust:matrix.org"
        ]
    );
}

#[test]
fn geo_uris_are_validated_and_linked() {
    assert!(safe_geo_uri("geo:51.5074,-0.1278"));
    assert!(safe_geo_uri("geo:-33.8688,151.2093,12.5;crs=wgs84;u=35"));
    assert!(!safe_geo_uri("geo:95.0,0.0"));
    assert!(!safe_geo_uri("geo:0.0,185.0"));
    assert!(!safe_geo_uri("geo:51.5,-0.1;u=evil<script>"));
    assert!(!safe_geo_uri("geo:bad"));

    let plain = Rich::plain(
        "Meet at geo:51.5074,-0.1278;u=35. Skip geo:bad and still link https://example.org",
    );
    assert_eq!(
        plain.links,
        ["geo:51.5074,-0.1278;u=35", "https://example.org"]
    );

    let html =
        from_html("<a href=\"geo:48.8566,2.3522\">Paris</a> <a href=\"geo:999,0\">Nowhere</a>");
    assert_eq!(html.links, ["geo:48.8566,2.3522"]);
}

/// Each `geo:` of a word was read to the word's end (and checked from there), and
/// each link found read the rest of the line again for every scheme: a body of 1 MB
/// took minutes, room after room, and froze the browser's tab.
/// (The limits leave room for other builds on the machine.)
#[test]
fn plain_bodies_full_of_addresses_or_geo_are_read_in_one_pass() {
    let started = crate::time::Instant::now();
    let geo = Rich::plain(&"geo:;".repeat(200_000));
    assert!(geo.links.is_empty());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );

    let started = crate::time::Instant::now();
    let web = Rich::plain(&"http://a ".repeat(100_000));
    assert_eq!(web.links.len(), 100_000);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );

    // After a long word of candidates, a real one is still found.
    let after = format!("{} geo:1,2", "geo:;".repeat(1000));
    assert_eq!(Rich::plain(&after).links, ["geo:1,2"]);
    // The end of a sentence is cut off once for all candidates of a word.
    let trailing = format!("geo:1,2{}", ";".repeat(10_000));
    assert_eq!(Rich::plain(&trailing).links, ["geo:1,2"]);
    // Longer than any real one: no link, in plain text, in HTML, or as a location.
    let long = format!("geo:1,2;x={}", "a".repeat(GEO_MAX));
    assert!(!safe_geo_uri(&long));
    assert!(Rich::plain(&long).links.is_empty());
}
