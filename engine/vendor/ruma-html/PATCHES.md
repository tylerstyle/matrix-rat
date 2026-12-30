# Local patches to vendored `ruma-html` (0.10.0)

Vendored from the crates.io release 0.10.0 (`https://github.com/ruma/ruma`): `Cargo.toml`,
`README.md`, `CHANGELOG.md`, and `src/`, with the upstream MIT license text added in
`LICENSE` (the crates.io archive declares `license = "MIT"` in `Cargo.toml` without a
standalone license file). Upstream `[dev-dependencies]` (`assert_matches`, `strass`) and
`tests/` integration suite are omitted so no extra crates are pulled into the workspace
`Cargo.lock`; unit tests for the bounds live in `src/html.rs` and are also exercised from
`engine/src/matrix/convert/says/tests.rs`.

## 1. Input, attribute, node, depth, and output limits with iterative drop
- **Files:** `src/html.rs`, `src/helpers.rs`, `src/sanitizer_config/clean.rs`
- **What:**
  - Adds `Limits` (`max_input_bytes`, `max_attributes`, `max_nodes`, `max_depth`,
    `max_output_bytes`) with `Limits::DEFAULT` (`128 KiB`, `64` attributes per tag,
    `4_096` nodes, depth `128`, `128 KiB` output).
  - Adds `Html::parse_with_limits`, `Html::limits_exceeded`, and `sanitize_html_with_limits`;
    `Html::parse`, `sanitize_html`, and `remove_html_reply_fallback` delegate to `Limits::DEFAULT`.
  - Rejects inputs over `max_input_bytes` or any possible start/end tag carrying more than
    `max_attributes` attributes (linear multi-state quote-aware pre-scan) before parsing.
  - Feeds input to `html5ever` in UTF-8-aligned slices split at `>` (up to 512 bytes) and checks
    the shared `exceeded` flag after each slice (and after `finish()`).
  - Tracks node count and per-node DOM depth in `TreeSink`, updating subtree depths iteratively.
    Once a limit is reached, `TreeSink` mutators become no-ops and `create_element` returns a
    detached empty element carrying only the requested name (no attributes) so `html5ever`
    finishes the current token without stack mismatches before parsing stops.
  - Clears the DOM tree iteratively in `Drop for Html` and immediately when parsing stops early
    so dropping deep trees uses constant call stack.
  - Serializes through a `BoundedWriter` in `Display for Html`, returning an empty string without
    panicking when `max_output_bytes` or any parse limit is exceeded.
  - Skips `SanitizerConfig::clean` and child traversal when `limits_exceeded()` is true.

## 2. Check allowed schemes across all attributes (upstream fix)
- **Files:** `src/sanitizer_config/clean.rs`, `src/html.rs`
- **What:**
  - Backports the upstream `ruma/ruma` `main` fix in `SanitizerConfig::node_action`: when an
    attribute has no allowed-scheme rule, `continue` checking the remaining attributes instead of
    returning `NodeAction::None` early.
  - Adds a unit test in `src/html.rs` verifying that allowed and disallowed URI schemes on `<a>`
    and `<img>` are enforced regardless of other attributes (`class`, `title`, `alt`) or their
    order.
