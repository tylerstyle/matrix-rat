//! Convenience methods and types to sanitize HTML messages.

use crate::{Html, HtmlSanitizerMode, Limits, SanitizerConfig};

/// Sanitize the given HTML string.
///
/// This removes the [tags and attributes] that are not listed in the Matrix specification.
///
/// It can also optionally remove the [rich reply] fallback.
///
/// [tags and attributes]: https://spec.matrix.org/v1.19/client-server-api/#mroommessage-msgtypes
/// [rich reply]: https://spec.matrix.org/v1.19/client-server-api/#rich-replies
pub fn sanitize_html(
    s: &str,
    mode: HtmlSanitizerMode,
    remove_reply_fallback: RemoveReplyFallback,
) -> String {
    sanitize_html_with_limits(s, mode, remove_reply_fallback, Limits::DEFAULT)
}

/// Sanitize the given HTML string with explicit parser and output limits.
///
/// Returns an empty string if parsing or serialization exceeds `limits`.
pub fn sanitize_html_with_limits(
    s: &str,
    mode: HtmlSanitizerMode,
    remove_reply_fallback: RemoveReplyFallback,
    limits: Limits,
) -> String {
    let mut config = match mode {
        HtmlSanitizerMode::Strict => SanitizerConfig::strict(),
        HtmlSanitizerMode::Compat => SanitizerConfig::compat(),
    };

    if remove_reply_fallback == RemoveReplyFallback::Yes {
        config = config.remove_reply_fallback();
    }

    sanitize_inner(s, &config, limits)
}

/// Whether to remove the [rich reply] fallback while sanitizing.
///
/// [rich reply]: https://spec.matrix.org/v1.19/client-server-api/#rich-replies
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::exhaustive_enums)]
pub enum RemoveReplyFallback {
    /// Remove the rich reply fallback.
    Yes,

    /// Don't remove the rich reply fallback.
    No,
}

/// Remove the [rich reply] fallback of the given HTML string.
///
/// Due to the fact that the HTML is parsed, note that malformed HTML and comments will be stripped
/// from the output.
///
/// [rich reply]: https://spec.matrix.org/v1.19/client-server-api/#rich-replies
pub fn remove_html_reply_fallback(s: &str) -> String {
    let config = SanitizerConfig::new().remove_reply_fallback();
    sanitize_inner(s, &config, Limits::DEFAULT)
}

fn sanitize_inner(s: &str, config: &SanitizerConfig, limits: Limits) -> String {
    let html = Html::parse_with_limits(s, limits);
    if html.limits_exceeded() {
        return String::new();
    }
    html.sanitize_with(config);
    html.to_string()
}
