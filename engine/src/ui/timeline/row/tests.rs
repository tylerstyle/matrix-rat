use super::{DOT, INDENT};
use crate::text::width;

#[test]
fn the_dot_is_as_wide_as_the_indent() {
    // Nothing moves: what follows the dot starts where it starts after the indent.
    assert_eq!(width(DOT), INDENT.len());
    assert!(DOT.starts_with('·'));
}
