//! Files named in the message box: the words of the `/upload` command and of a paste, and what a path that
//! is being typed can be completed to. Whether there is such a file is found out in `disk`.

/// Splits like a shell would: quotes group, a backslash takes the next character
/// literally. `None` for an unfinished quote.
#[cfg(any(not(target_family = "wasm"), test))]
pub(super) fn shell_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            c @ ('"' | '\\' | '$' | '`') => word.push(c),
                            c => {
                                word.push('\\');
                                word.push(c);
                            }
                        },
                        c => word.push(c),
                    }
                }
            }
            '\\' => {
                in_word = true;
                word.push(chars.next()?);
            }
            c if c.is_whitespace() => {
                if std::mem::take(&mut in_word) {
                    words.push(std::mem::take(&mut word));
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Some(words)
}

/// Whether something is written below `text`'s first paragraph. A command with a text below
/// it is more than a command: what waits in a conversation when a message for it comes along
/// from elsewhere is above that. The text is a draft like any other, to be kept and stored.
pub fn has_text_below(text: &str) -> bool {
    text.trim().contains("\n\n")
}

/// Whether `text` is an `/upload` command with a text below it: that is not run, as it cannot
/// be told whether the text is the file's caption.
pub fn is_command_with_text_below(text: &str) -> bool {
    let first = text.trim().split("\n\n").next();
    has_text_below(text) && first.and_then(command_argument).is_some()
}

/// The argument of `/upload` (or `/file`) if `input` is that command, and nothing else.
pub fn command_argument(input: &str) -> Option<&str> {
    if has_text_below(input) {
        return None;
    }
    let rest = input.trim_start().strip_prefix('/')?;
    let rest = ["upload", "file"]
        .iter()
        .find_map(|name| rest.strip_prefix(name))?;
    if rest.is_empty() {
        Some("")
    } else {
        rest.starts_with(char::is_whitespace)
            .then(|| rest.trim_start())
    }
}

/// What Tab makes of a path being typed.
// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, PartialEq, Eq)]
pub struct Completion {
    /// The path, extended as far as it is certain.
    pub text: String,
    /// What could follow, when there is more than one possibility.
    pub options: Vec<String>,
}

/// Outside tests: the paths stay out of logs.
#[cfg(not(test))]
impl std::fmt::Debug for Completion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Completion")
            .field("options", &self.options.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
