use unicode_segmentation::UnicodeSegmentation;

use super::{MAX_SNIPPET_CHARS, sanitize_query, window_snippet};

#[test]
fn sanitize_query_handles_syntax_characters() {
    assert_eq!(
        sanitize_query("http://example.com:8080/chat"),
        "http example.com 8080 chat"
    );
    assert_eq!(sanitize_query("\"unclosed (paren"), "unclosed paren");
    assert_eq!(sanitize_query(":::"), "");
}

#[test]
fn window_snippet_centers_far_match() {
    let pad = "word ".repeat(120);
    let text = format!("{pad}needle_here trailing");
    let snippet = window_snippet(&text, "needle_here");
    assert!(snippet.contains("needle_here"), "{snippet}");
    assert!(snippet.starts_with('…'), "{snippet}");
    assert!(snippet.graphemes(true).count() <= MAX_SNIPPET_CHARS + 2);
}
