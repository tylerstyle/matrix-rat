//! Colours for code blocks: marks the pieces of a block whose sender named its language
//! as keywords, strings, comments and so on. The theme turns those marks into colours.
//!
//! The code comes from other people, so the work is bounded: blocks over a size are left
//! plain, and a block that takes too long by itself is left plain after [`TRIES`] tries (the
//! first may have gone into preparing its language's grammar), until its room is opened again
//! after a while ([`ANOTHER_TRY`]). Only the time stops a
//! slow line: a grammar whose matcher gives up on a line (fancy-regex's backtrack limit)
//! does not leave the block plain, as syntect takes that for "no match" and goes on, so
//! the time is looked at after each line. Outcomes are remembered, so a block is looked
//! at once however often the timeline is laid out again. A block left for its next try, or
//! because its message's time ran out before or while it was looked at, may be coloured by
//! the next layout: [`colour`] says when that happened, and the app has it laid out again
//! soon after (`app/code_colours.rs`).

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
#[cfg(target_family = "wasm")]
use std::sync::OnceLock;
#[cfg(target_family = "wasm")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxSet};

use crate::rich::{Rich, Segment};
use crate::time::Instant;

/// What a piece of code is, as far as colours go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Syntax {
    /// Code without a mark of its own inside a coloured block.
    Plain,
    Keyword,
    String,
    Comment,
    /// Numbers and named constants.
    Constant,
    Type,
    Function,
}

/// Blocks with more lines stay plain.
const MAX_LINES: usize = 600;
/// Blocks with more text stay plain.
const MAX_BYTES: usize = 48 * 1024;
/// A line longer than this (minified code) makes the block stay plain.
const MAX_LINE_BYTES: usize = 2000;
/// The blocks of one message may take this long together, then the rest waits for the
/// next layout; one block that takes this long by itself counts towards [`MAX_OVERRUNS`]
/// and has [`TRIES`] tries.
#[cfg(not(test))]
const BUDGET: Duration = Duration::from_millis(200);
/// Unoptimised and on a busy machine, the tests must not depend on speed.
#[cfg(test)]
const BUDGET: Duration = Duration::from_secs(30);
/// After this many blocks ran out of time, new blocks stay plain until one of these is in time
/// after all: somebody is sending code that is made to be slow.
const MAX_OVERRUNS: usize = 3;
/// So often a block that takes too long by itself is tried. The first in a language also
/// prepares that language's grammar, which can take a slow phone longer than [`BUDGET`]:
/// stopped in the middle, it goes on from there at the next try, as what is prepared stays.
const TRIES: u8 = 3;
/// So long after its last try a block that has had them all may have one more, when its message is
/// laid out anew, as in a room that is opened again: the device may have been busy only then.
const ANOTHER_TRY: Duration = Duration::from_secs(10);
/// How long after a block's last try the others wait for the outcome of its next, when
/// that decides whether colours are switched off. The app lays the room out again within a
/// moment; later than this, the room was left.
const NEXT_TRY: Duration = Duration::from_secs(5);
/// Remembered outcomes; when full, the least lately used goes.
const REMEMBERED: usize = 256;
/// Upper bound on a lazy-fetched `syntaxes-*.packdump` payload (`syntect 5.3.0`'s
/// `default_newlines.packdump` is ~368 KiB).
pub const MAX_SYNTAX_PACK_BYTES: usize = 2 * 1024 * 1024;

/// One line's pieces: byte length and mark, in order, covering the line.
type Marks = Vec<Vec<(usize, Syntax)>>;

#[cfg(not(target_family = "wasm"))]
static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);

#[cfg(target_family = "wasm")]
static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();

#[cfg(target_family = "wasm")]
static WANT_SYNTAXES: AtomicBool = AtomicBool::new(false);

/// Lowercased syntax names and file extensions of `syntect 5.3.0`'s
/// `default_newlines.packdump` (excluding `"Plain Text"` / `"txt"`), sorted for binary
/// search. Used on `wasm32` before the syntax pack is fetched so [`known`] and outgoing
/// Markdown fencing behave identically before and after lazy loading; pinned to
/// `SyntaxSet::load_defaults_newlines()` by a native unit test.
#[cfg(any(target_family = "wasm", test))]
const KNOWN_TOKENS: &[&str] = &[
    ".bash_aliases",
    ".bash_completions",
    ".bash_functions",
    ".bash_login",
    ".bash_logout",
    ".bash_profile",
    ".bash_variables",
    ".bashrc",
    ".profile",
    ".textmate_init",
    "actionscript",
    "adp",
    "appfile",
    "applescript",
    "appraisals",
    "as",
    "asa",
    "asp",
    "bash",
    "bat",
    "batch file",
    "berksfile",
    "bib",
    "bibtex",
    "bourne again shell (bash)",
    "brewfile",
    "bsh",
    "build",
    "builder",
    "c",
    "c#",
    "c++",
    "camlp4",
    "capfile",
    "cargo build results",
    "cc",
    "cgi",
    "cheffile",
    "cl",
    "clisp",
    "clj",
    "clojure",
    "cls",
    "cmd",
    "commands-builtin-shell-bash",
    "config.ru",
    "cp",
    "cpp",
    "cpy",
    "cs",
    "css",
    "css.erb",
    "css.liquid",
    "csx",
    "cxx",
    "d",
    "ddl",
    "deliverfile",
    "di",
    "diff",
    "dml",
    "dot",
    "dpr",
    "dtml",
    "el",
    "emakefile",
    "erb",
    "erbsql",
    "erl",
    "erlang",
    "fasl",
    "fastfile",
    "fcgi",
    "fish",
    "gemfile",
    "gemspec",
    "gnumakefile",
    "go",
    "gradle",
    "graphviz (dot)",
    "groovy",
    "guardfile",
    "gv",
    "gvy",
    "gyp",
    "gypi",
    "h",
    "h++",
    "haml",
    "haskell",
    "hh",
    "hpp",
    "hrl",
    "hs",
    "htc",
    "htm",
    "html",
    "html (asp)",
    "html (erlang)",
    "html (rails)",
    "html (tcl)",
    "html.erb",
    "hxx",
    "inc",
    "inl",
    "ipp",
    "irbrc",
    "java",
    "java properties",
    "java server page (jsp)",
    "javadoc",
    "javascript",
    "javascript (rails)",
    "jbuilder",
    "js",
    "js.erb",
    "json",
    "jsp",
    "l",
    "latex",
    "latex log",
    "lhs",
    "lisp",
    "literate haskell",
    "lsp",
    "ltx",
    "lua",
    "m",
    "mak",
    "make",
    "make output",
    "makefile",
    "markdn",
    "markdown",
    "matlab",
    "md",
    "mdown",
    "mk",
    "ml",
    "mli",
    "mll",
    "mly",
    "mm",
    "mud",
    "multimarkdown",
    "nant build file",
    "objective-c",
    "objective-c++",
    "ocaml",
    "ocamllex",
    "ocamlmakefile",
    "ocamlyacc",
    "opml",
    "p",
    "pas",
    "pascal",
    "patch",
    "perl",
    "php",
    "php source",
    "php3",
    "php4",
    "php5",
    "php7",
    "phps",
    "phpt",
    "phtml",
    "pl",
    "pm",
    "pod",
    "podspec",
    "prawn",
    "properties",
    "pxd",
    "pxd.in",
    "pxi",
    "pxi.in",
    "py",
    "py3",
    "pyi",
    "python",
    "pyw",
    "pyx",
    "pyx.in",
    "r",
    "r console",
    "rabl",
    "rails",
    "rake",
    "rakefile",
    "rantfile",
    "rb",
    "rbx",
    "rd",
    "rd (r documentation)",
    "re",
    "regular expression",
    "regular expressions (javascript)",
    "regular expressions (python)",
    "rest",
    "restructuredtext",
    "rhtml",
    "rjs",
    "rprofile",
    "rpy",
    "rs",
    "rss",
    "rst",
    "ruby",
    "ruby haml",
    "ruby on rails",
    "ruby.rail",
    "rust",
    "rxml",
    "s",
    "sass",
    "sbt",
    "scala",
    "scanfile",
    "scm",
    "sconscript",
    "sconstruct",
    "script editor",
    "sh",
    "shell-unix-generic",
    "shtml",
    "simplecov",
    "snakefile",
    "snapfile",
    "sql",
    "sql (rails)",
    "sql.erb",
    "ss",
    "sty",
    "sublime-build",
    "sublime-color-scheme",
    "sublime-commands",
    "sublime-completions",
    "sublime-keymap",
    "sublime-macro",
    "sublime-menu",
    "sublime-mousemap",
    "sublime-project",
    "sublime-settings",
    "sublime-syntax",
    "sublime-theme",
    "svg",
    "t",
    "tcl",
    "tex",
    "textile",
    "thor",
    "thorfile",
    "tld",
    "tmpl",
    "tpl",
    "vagrantfile",
    "wscript",
    "xhtml",
    "xml",
    "xsd",
    "xslt",
    "yaml",
    "yaws",
    "yml",
    "zsh",
];

/// Why a lazy-fetched `syntect` `.packdump` could not be installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxPackError {
    /// The response payload was empty.
    Empty,
    /// The response payload exceeded [`MAX_SYNTAX_PACK_BYTES`].
    TooLarge,
    /// The bytes were not a valid uncompressed `SyntaxSet` bincode dump.
    Invalid,
}

/// Validates the uncompressed bincode layout of a `syntect::parsing::SyntaxSet` before
/// handing `bytes` to `syntect::dumps::from_uncompressed_data`. `bincode 1.x` trusts
/// raw `u64` length prefixes when pre-allocating `Vec`/`String`, so unvalidated input
/// can abort with OOM; walking the exact `SyntaxSet` wire framing here bounds every
/// count and slice length to `bytes.len()` with zero allocations.
fn validate_packdump_bounds(bytes: &[u8]) -> Result<(), SyntaxPackError> {
    const MAX_SYNTAXES: usize = 512;
    const MAX_FIELD_ITEMS: usize = 256;

    let mut pos = 0usize;
    let read_u8 = |pos: &mut usize| -> Result<u8, SyntaxPackError> {
        let b = *bytes.get(*pos).ok_or(SyntaxPackError::Invalid)?;
        *pos += 1;
        Ok(b)
    };
    let read_u64 = |pos: &mut usize| -> Result<u64, SyntaxPackError> {
        let end = pos.checked_add(8).ok_or(SyntaxPackError::Invalid)?;
        let slice = bytes.get(*pos..end).ok_or(SyntaxPackError::Invalid)?;
        let arr: [u8; 8] = slice.try_into().map_err(|_| SyntaxPackError::Invalid)?;
        *pos = end;
        Ok(u64::from_le_bytes(arr))
    };
    let read_count = |pos: &mut usize, cap: usize| -> Result<usize, SyntaxPackError> {
        let raw = read_u64(pos)?;
        let n = usize::try_from(raw).map_err(|_| SyntaxPackError::Invalid)?;
        if n > cap || n > bytes.len().saturating_sub(*pos) {
            return Err(SyntaxPackError::Invalid);
        }
        Ok(n)
    };
    let skip_bytes = |pos: &mut usize, utf8: bool| -> Result<(), SyntaxPackError> {
        let raw = read_u64(pos)?;
        let n = usize::try_from(raw).map_err(|_| SyntaxPackError::Invalid)?;
        let end = pos.checked_add(n).ok_or(SyntaxPackError::Invalid)?;
        let slice = bytes.get(*pos..end).ok_or(SyntaxPackError::Invalid)?;
        if utf8 && std::str::from_utf8(slice).is_err() {
            return Err(SyntaxPackError::Invalid);
        }
        *pos = end;
        Ok(())
    };

    // `syntaxes: Vec<SyntaxReference>`
    let n_syntaxes = read_count(&mut pos, MAX_SYNTAXES)?;
    for _ in 0..n_syntaxes {
        skip_bytes(&mut pos, true)?; // name: String
        let n_exts = read_count(&mut pos, MAX_FIELD_ITEMS)?;
        for _ in 0..n_exts {
            skip_bytes(&mut pos, true)?; // file_extensions[i]: String
        }
        skip_bytes(&mut pos, true)?; // scope: Scope (serialized as String)
        match read_u8(&mut pos)? {
            0 => {}
            1 => skip_bytes(&mut pos, true)?, // first_line_match: Option<String>
            _ => return Err(SyntaxPackError::Invalid),
        }
        if read_u8(&mut pos)? > 1 {
            return Err(SyntaxPackError::Invalid); // hidden: bool
        }
        let n_vars = read_count(&mut pos, MAX_FIELD_ITEMS)?;
        for _ in 0..n_vars {
            skip_bytes(&mut pos, true)?; // key: String
            skip_bytes(&mut pos, true)?; // val: String
        }
        skip_bytes(&mut pos, false)?; // serialized_lazy_contexts: Vec<u8>
    }
    // `path_syntaxes: Vec<(String, usize)>`
    let n_paths = read_count(&mut pos, MAX_SYNTAXES)?;
    for _ in 0..n_paths {
        skip_bytes(&mut pos, true)?; // path: String
        let _idx = read_u64(&mut pos)?; // usize (serialized as u64 in bincode 1)
    }
    if pos != bytes.len() {
        return Err(SyntaxPackError::Invalid);
    }
    Ok(())
}

fn decode_syntaxes(bytes: &[u8]) -> Result<SyntaxSet, SyntaxPackError> {
    if bytes.is_empty() {
        return Err(SyntaxPackError::Empty);
    }
    if bytes.len() > MAX_SYNTAX_PACK_BYTES {
        return Err(SyntaxPackError::TooLarge);
    }
    validate_packdump_bounds(bytes)?;
    syntect::dumps::from_uncompressed_data::<SyntaxSet>(bytes).map_err(|_| SyntaxPackError::Invalid)
}

/// Installs a lazy-fetched `syntect` `.packdump` into the browser highlight engine.
/// Returns a [`SyntaxPackError`] if `bytes` are empty, oversized, or fail deserialisation.
pub fn install_syntaxes(bytes: &[u8]) -> Result<(), SyntaxPackError> {
    let set = decode_syntaxes(bytes)?;
    #[cfg(target_family = "wasm")]
    {
        let _ = SYNTAXES.set(set);
        WANT_SYNTAXES.store(false, Ordering::Relaxed);
    }
    #[cfg(not(target_family = "wasm"))]
    let _ = set;
    Ok(())
}

/// Whether browser timeline layout saw a code block with a known language while the
/// lazy syntax pack was not yet loaded (cleared on read). Always `false` natively.
pub fn take_want_syntaxes() -> bool {
    #[cfg(target_family = "wasm")]
    {
        WANT_SYNTAXES.swap(false, Ordering::Relaxed)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        false
    }
}

fn loaded_syntaxes() -> Option<&'static SyntaxSet> {
    #[cfg(not(target_family = "wasm"))]
    {
        Some(LazyLock::force(&SYNTAXES))
    }
    #[cfg(target_family = "wasm")]
    {
        SYNTAXES.get()
    }
}

/// Scope prefixes and what they mean; the first that matches wins, so the more specific
/// come first.
static KINDS: LazyLock<Vec<(Scope, Syntax)>> = LazyLock::new(|| {
    [
        ("comment", Syntax::Comment),
        ("string", Syntax::String),
        ("constant.character.escape", Syntax::Constant),
        ("constant", Syntax::Constant),
        ("keyword", Syntax::Keyword),
        ("storage", Syntax::Keyword),
        ("entity.name.tag", Syntax::Keyword),
        ("entity.name.function", Syntax::Function),
        ("support.function", Syntax::Function),
        ("variable.function", Syntax::Function),
        ("variable.parameter.option", Syntax::Constant),
        ("variable.other.readwrite", Syntax::Type),
        ("variable.language", Syntax::Type),
        ("entity.name", Syntax::Type),
        ("entity.other.inherited-class", Syntax::Type),
        ("entity.other.attribute-name", Syntax::Type),
        ("support.type", Syntax::Type),
        ("support.class", Syntax::Type),
    ]
    .into_iter()
    .filter_map(|(name, kind)| Some((Scope::new(name).ok()?, kind)))
    .collect()
});

/// Fuzzing: each input is coloured as by a program that has just started. Three slow
/// inputs would otherwise switch colours off for the rest of a run of hours, and the
/// fuzzer would look at plain text from then on. Not in tests, not even with the feature
/// on (`--all-features`): they run side by side, and one of them counts the overruns.
#[cfg(all(feature = "fuzzing", not(test)))]
pub(crate) fn forget_overruns() {
    if let Ok(mut memory) = MEMORY.lock() {
        memory.overruns = 0;
        let slow = |found: &Found| matches!(found, Found::Slow { .. });
        memory.found.retain(|_, (found, _)| !slow(found));
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: each message's time is spent before its blocks are looked at.
    static OUT_OF_TIME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests: each block takes longer than [`BUDGET`] by itself.
    static TOO_SLOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Tests: while one of these lives, every message's time on this thread is spent before
/// its blocks are looked at (as when an earlier block took it all), without counting as
/// a block that ran out of time itself.
#[cfg(test)]
pub(crate) struct OutOfTime;

#[cfg(test)]
impl OutOfTime {
    pub(crate) fn start() -> Self {
        OUT_OF_TIME.with(|spent| spent.set(true));
        Self
    }
}

#[cfg(test)]
impl Drop for OutOfTime {
    fn drop(&mut self) {
        OUT_OF_TIME.with(|spent| spent.set(false));
    }
}

/// Whether the time of a message whose colouring `started` then is spent.
fn spent(started: Instant) -> bool {
    #[cfg(test)]
    if OUT_OF_TIME.with(std::cell::Cell::get) {
        return true;
    }
    started.elapsed() > BUDGET
}

/// Whether a block whose own work `started` then has taken too long by itself.
fn too_slow(started: Instant) -> bool {
    #[cfg(test)]
    if TOO_SLOW.with(std::cell::Cell::get) {
        return true;
    }
    started.elapsed() > BUDGET
}

/// The block may be coloured by the next layout.
#[derive(Debug, PartialEq)]
struct Late;

/// Why a block has no marks yet.
#[derive(Debug, PartialEq)]
enum Unfinished {
    /// The time of its message ran out before or while it was looked at.
    MessageLate,
    /// It took too long by itself.
    TooSlow,
}

/// What is known of a block.
#[derive(Clone)]
enum Found {
    /// Its marks; `None`: it stays plain.
    Marks(Option<Arc<Marks>>),
    /// It took too long at each of its tries so far, and counts as an overrun until it is in
    /// time. After [`TRIES`] of them it is plain (see [`ANOTHER_TRY`]).
    Slow { tries: u8, last: Instant },
}

static MEMORY: LazyLock<Mutex<Memory>> = LazyLock::new(Mutex::default);

/// What was found for blocks, by a hash of their language and lines. When it is full the
/// one least lately used goes, not the lot: a room with more code blocks than it holds
/// had every block looked at again (a grammar's work each) whenever one more came.
#[derive(Default)]
struct Memory {
    /// Each block, and when it was last used.
    found: HashMap<u64, (Found, u64)>,
    /// Uses so far: the higher, the later.
    uses: u64,
    /// How many blocks took too long by themselves (see [`MAX_OVERRUNS`]).
    overruns: usize,
}

impl Memory {
    /// What was found for the block `key`, if it is remembered.
    fn get(&mut self, key: u64) -> Option<Found> {
        self.uses += 1;
        let now = self.uses;
        self.found.get_mut(&key).map(|(found, used)| {
            *used = now;
            found.clone()
        })
    }

    /// Remembers what was found for the block `key`, in place of the least lately used
    /// block when [`REMEMBERED`] are remembered already. One that may be tried again stays:
    /// forgotten, it would count as an overrun for good.
    fn insert(&mut self, key: u64, found: Found) {
        if self.found.len() >= REMEMBERED
            && !self.found.contains_key(&key)
            && let Some(oldest) = self
                .found
                .iter()
                .min_by_key(|(_, (found, used))| (matches!(found, Found::Slow { .. }), *used))
                .map(|(oldest, _)| *oldest)
        {
            self.found.remove(&oldest);
        }
        self.uses += 1;
        self.found.insert(key, (found, self.uses));
    }

    /// Whether too many blocks took too long for others to be looked at at `now`; `Err` when
    /// that can change in a moment, with the next tries that are due.
    fn is_switched_off(&self, now: Instant) -> Result<bool, Late> {
        if self.overruns < MAX_OVERRUNS {
            return Ok(false);
        }
        let due = |found: &Found| match found {
            Found::Slow { tries, last } => {
                *tries < TRIES && now.saturating_duration_since(*last) < NEXT_TRY
            }
            Found::Marks(_) => false,
        };
        let due = self.found.values().filter(|(found, _)| due(found)).count();
        if self.overruns.saturating_sub(due) < MAX_OVERRUNS {
            return Err(Late);
        }
        Ok(true)
    }
}

/// Whether blocks can be coloured at all: always in the terminal, in the browser once the
/// lazy syntax pack is there.
pub(crate) fn is_ready() -> bool {
    #[cfg(not(target_family = "wasm"))]
    {
        true
    }
    #[cfg(target_family = "wasm")]
    {
        SYNTAXES.get().is_some()
    }
}

/// Marks the code blocks of `rich` that have a known language. Whether a block was left
/// plain for now, for lack of time (or of the syntax pack): laid out again, the message may
/// get more colours.
pub fn colour(rich: &mut Rich) -> bool {
    let mut cut_short = false;
    if rich.code_blocks.iter().all(|block| block.lang.is_none()) {
        return cut_short;
    }
    let Some(syntaxes) = loaded_syntaxes() else {
        // Browser before the lazy syntax pack has been fetched: only ask for the pack
        // when this message actually holds a highlightable block with a known language,
        // and mark `cut_short` so `memo.rs` re-lays it out once the pack arrives.
        let needs_pack = rich.code_blocks.iter().any(|block| {
            block
                .lang
                .as_deref()
                .is_some_and(|lang| block.text.len() <= MAX_BYTES && known(lang))
        });
        #[cfg(target_family = "wasm")]
        if needs_pack {
            WANT_SYNTAXES.store(true, Ordering::Relaxed);
        }
        return needs_pack;
    };
    // One budget for the whole message, however many blocks it has.
    let started = Instant::now();
    for block in 0..rich.code_blocks.len() {
        let Some(lang) = rich.code_blocks[block].lang.clone() else {
            continue;
        };
        // What can be told without looking at the lines is told first, and not
        // remembered: it costs nothing to find out again.
        if rich.code_blocks[block].text.len() > MAX_BYTES || !known(&lang) {
            continue;
        }
        let lines: Vec<usize> = (0..rich.lines.len())
            .filter(|&i| rich.lines[i].block == Some(block))
            .collect();
        let texts: Vec<String> = lines
            .iter()
            .map(|&i| {
                rich.lines[i]
                    .segments
                    .iter()
                    .map(|s| s.text.as_str())
                    .collect()
            })
            .collect();
        if texts.len() > MAX_LINES
            || texts.iter().map(String::len).sum::<usize>() > MAX_BYTES
            || texts.iter().any(|l| l.len() > MAX_LINE_BYTES)
        {
            continue;
        }
        let marks = match remembered(syntaxes, &lang, &texts, started) {
            Ok(Some(marks)) => marks,
            Ok(None) => continue,
            Err(Late) => {
                cut_short = true;
                continue;
            }
        };
        for (&line, marks) in lines.iter().zip(marks.iter()) {
            let segments = std::mem::take(&mut rich.lines[line].segments);
            rich.lines[line].segments = apply(segments, marks);
        }
    }
    cut_short
}

fn canonical_token(lang: &str) -> String {
    let lower = lang.to_ascii_lowercase();
    match lower.as_str() {
        "shell" | "shellscript" | "console" | "terminal" | "fish" => "bash".to_owned(),
        "ts" | "typescript" | "jsx" | "tsx" | "mjs" => "js".to_owned(),
        "jsonc" | "json5" => "json".to_owned(),
        "kotlin" | "kt" => "java".to_owned(),
        "h" | "hpp" | "cc" | "cxx" => "cpp".to_owned(),
        _ => lower,
    }
}

/// The grammar for what a sender wrote as the language. Some usual names are not the
/// grammars' own, and some languages without a grammar here read well enough with a
/// relative's.
fn syntax_for<'a>(
    syntaxes: &'a SyntaxSet,
    lang: &str,
) -> Option<&'a syntect::parsing::SyntaxReference> {
    let token = canonical_token(lang);
    syntaxes.find_syntax_by_token(&token)
}

/// Whether there is a grammar for this language name (and it is not just plain text).
pub(crate) fn known(lang: &str) -> bool {
    if let Some(syntaxes) = loaded_syntaxes() {
        return syntax_for(syntaxes, lang)
            .is_some_and(|syntax| syntax.name != syntaxes.find_syntax_plain_text().name);
    }
    #[cfg(target_family = "wasm")]
    {
        let token = canonical_token(lang);
        KNOWN_TOKENS.binary_search(&token.as_str()).is_ok()
    }
    #[cfg(not(target_family = "wasm"))]
    {
        false
    }
}

/// The marks of a block, remembered or found now; `None` when it stays plain.
fn remembered(
    syntaxes: &SyntaxSet,
    lang: &str,
    lines: &[String],
    started: Instant,
) -> Result<Option<Arc<Marks>>, Late> {
    let Ok(mut memory) = MEMORY.lock() else {
        return Ok(None);
    };
    remembered_in(&mut memory, syntaxes, lang, lines, started)
}

/// [`remembered`] with what `memory` holds.
fn remembered_in(
    memory: &mut Memory,
    syntaxes: &SyntaxSet,
    lang: &str,
    lines: &[String],
    started: Instant,
) -> Result<Option<Arc<Marks>>, Late> {
    let mut hasher = DefaultHasher::new();
    lang.hash(&mut hasher);
    lines.hash(&mut hasher);
    let key = hasher.finish();
    let tries = match memory.get(key) {
        Some(Found::Marks(marks)) => return Ok(marks),
        Some(Found::Slow { tries, last })
            if tries >= TRIES && started.saturating_duration_since(last) < ANOTHER_TRY =>
        {
            return Ok(None);
        }
        Some(Found::Slow { tries, .. }) => tries,
        None => 0,
    };
    // Switched off or out of time (this time): the block was not looked at, so nothing is
    // remembered about it. A next try is due all the same: the block is counted already, and
    // in time it is one overrun less.
    if tries == 0 && memory.is_switched_off(Instant::now())? {
        return Ok(None);
    }
    if spent(started) {
        return Err(Late);
    }
    let marks = match marks(syntaxes, lang, lines, started) {
        Ok(marks) => {
            if tries > 0 {
                memory.overruns = memory.overruns.saturating_sub(1);
            }
            marks.map(Arc::new)
        }
        Err(Unfinished::MessageLate) => return Err(Late),
        Err(Unfinished::TooSlow) => {
            if tries == 0 {
                memory.overruns += 1;
            }
            let tries = tries.saturating_add(1).min(TRIES);
            let last = Instant::now();
            memory.insert(key, Found::Slow { tries, last });
            return if tries < TRIES { Err(Late) } else { Ok(None) };
        }
    };
    memory.insert(key, Found::Marks(marks.clone()));
    Ok(marks)
}

/// The marks for every line, or `None` when the block stays plain; [`Unfinished`] when the
/// time of its message (which `started` then) or its own ran out. Only a block
/// that takes longer than [`BUDGET`] by itself counts as one that ran out of time: the
/// time the blocks before it in the message took is not its doing, and a message of many
/// small blocks switched colours off for the session after three such messages.
fn marks(
    syntaxes: &SyntaxSet,
    lang: &str,
    lines: &[String],
    started: Instant,
) -> Result<Option<Marks>, Unfinished> {
    let Some(syntax) = syntax_for(syntaxes, lang) else {
        return Ok(None);
    };
    let block_started = Instant::now();
    let mut state = ParseState::new(syntax);
    let mut stack = ScopeStack::new();
    let mut all = Vec::with_capacity(lines.len());
    let mut marked = false;
    for line in lines {
        let with_end = format!("{line}\n");
        // Asked within the line as well: a single line can be made to take very long.
        let ops = state.parse_line_until(&with_end, syntaxes, &mut || {
            too_slow(block_started) || spent(started)
        });
        if too_slow(block_started) {
            return Err(Unfinished::TooSlow);
        }
        if spent(started) {
            return Err(Unfinished::MessageLate);
        }
        let Ok(ops) = ops else {
            return Ok(None);
        };
        let mut pieces: Vec<(usize, Syntax)> = Vec::new();
        let mut at = 0;
        let mut push = |from: usize, to: usize, stack: &ScopeStack| {
            // The grammar sees the line end; the line itself does not have it.
            let to = to.min(line.len());
            if to <= from || !line.is_char_boundary(from) || !line.is_char_boundary(to) {
                return;
            }
            let kind = kind(stack);
            match pieces.last_mut() {
                Some((len, last)) if *last == kind => *len += to - from,
                _ => pieces.push((to - from, kind)),
            }
        };
        for (offset, op) in ops {
            push(at, offset, &stack);
            at = at.max(offset.min(line.len()));
            if stack.apply(&op).is_err() {
                return Ok(None);
            }
        }
        push(at, line.len(), &stack);
        if pieces.iter().map(|(len, _)| len).sum::<usize>() != line.len() {
            // A piece fell on something that is not a character boundary: no colours.
            return Ok(None);
        }
        marked |= pieces.iter().any(|(_, kind)| *kind != Syntax::Plain);
        all.push(pieces);
    }
    Ok(marked.then_some(all))
}

/// The innermost scope that means something decides.
fn kind(stack: &ScopeStack) -> Syntax {
    stack
        .as_slice()
        .iter()
        .rev()
        .find_map(|scope| {
            KINDS
                .iter()
                .find(|(prefix, _)| prefix.is_prefix_of(*scope))
                .map(|(_, kind)| *kind)
        })
        .unwrap_or(Syntax::Plain)
}

/// Cuts `segments` where the marks change, keeping each segment's own format.
fn apply(segments: Vec<Segment>, marks: &[(usize, Syntax)]) -> Vec<Segment> {
    let mut out = Vec::with_capacity(segments.len().max(marks.len()));
    let mut marks = marks.iter().copied();
    let mut current = marks.next();
    for segment in segments {
        let mut rest = segment.text.as_str();
        while !rest.is_empty() {
            let Some((left, kind)) = current.as_mut() else {
                // The marks ran out (they should not): the rest stays as it was.
                out.push(Segment {
                    text: rest.to_owned(),
                    format: segment.format.clone(),
                });
                break;
            };
            let take = (*left).min(rest.len());
            if take == 0 || !rest.is_char_boundary(take) {
                out.push(Segment {
                    text: rest.to_owned(),
                    format: segment.format.clone(),
                });
                current = None;
                break;
            }
            let mut format = segment.format.clone();
            format.syntax = Some(*kind);
            out.push(Segment {
                text: rest[..take].to_owned(),
                format,
            });
            rest = &rest[take..];
            *left -= take;
            if *left == 0 {
                current = marks.next();
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rich::from_html;

    /// Full, the memory lets go of the block least lately used, and of that one only.
    #[test]
    fn the_memory_forgets_the_least_lately_used_block() {
        let mut memory = Memory::default();
        let plain = || Found::Marks(None);
        for key in 0..REMEMBERED as u64 {
            memory.insert(key, plain());
        }
        // Block 0 is used again: block 1 is now the least lately used.
        assert!(memory.get(0).is_some());
        memory.insert(1000, plain());
        assert_eq!(memory.found.len(), REMEMBERED);
        assert!(memory.get(1).is_none());
        assert!(memory.get(0).is_some());
        assert!(memory.get(2).is_some());
        assert!(memory.get(1000).is_some());
        // One remembered already takes no other's place.
        memory.insert(2, plain());
        assert_eq!(memory.found.len(), REMEMBERED);
        assert!(memory.get(3).is_some());
    }

    /// Blocks take too long by themselves while `slow`, looked at with a memory of the
    /// test's own.
    fn tried(memory: &mut Memory, code: &str, slow: bool) -> Result<bool, Late> {
        tried_at(memory, code, slow, Instant::now())
    }

    fn tried_at(memory: &mut Memory, code: &str, slow: bool, at: Instant) -> Result<bool, Late> {
        let syntaxes = loaded_syntaxes().expect("the built-in grammars");
        TOO_SLOW.with(|too_slow| too_slow.set(slow));
        let found = remembered_in(memory, syntaxes, "rust", &[code.to_owned()], at);
        TOO_SLOW.with(|too_slow| too_slow.set(false));
        found.map(|marks| marks.is_some())
    }

    #[test]
    fn a_block_too_slow_at_first_is_tried_again() {
        let mut memory = Memory::default();
        // The first try prepared the grammar and took too long with it.
        assert_eq!(tried(&mut memory, "fn a() {}", true), Err(Late));
        assert_eq!(tried(&mut memory, "fn a() {}", true), Err(Late));
        assert_eq!(memory.overruns, 1);
        assert_eq!(tried(&mut memory, "fn a() {}", false), Ok(true));
        assert_eq!(memory.overruns, 0, "in time after all");
        // One that is slow by itself stays plain after its tries, and counts once.
        for _ in 1..TRIES {
            assert_eq!(tried(&mut memory, "fn b() {}", true), Err(Late));
        }
        assert_eq!(tried(&mut memory, "fn b() {}", true), Ok(false));
        assert_eq!(memory.overruns, 1);
        assert_eq!(tried(&mut memory, "fn b() {}", false), Ok(false));
        assert_eq!(memory.overruns, 1);
    }

    /// A phone that was busy with something else, and the room opened again later.
    #[test]
    fn a_block_that_has_had_its_tries_gets_another_one_after_a_while() {
        let mut memory = Memory::default();
        for _ in 0..TRIES {
            for code in SLOW {
                let _ = tried(&mut memory, code, true);
            }
        }
        assert_eq!(memory.is_switched_off(Instant::now()), Ok(true));
        // Not right away, and still slow later it has one try, and is plain again at once.
        assert_eq!(tried(&mut memory, SLOW[0], false), Ok(false));
        let later = Instant::now() + ANOTHER_TRY;
        assert_eq!(tried_at(&mut memory, SLOW[0], true, later), Ok(false));
        assert_eq!(tried(&mut memory, SLOW[0], false), Ok(false));
        assert_eq!(memory.overruns, MAX_OVERRUNS, "each counts once");
        // In time now: colours are on again, for others too.
        let later = Instant::now() + ANOTHER_TRY;
        for code in SLOW {
            assert_eq!(tried_at(&mut memory, code, false, later), Ok(true));
        }
        assert_eq!(memory.overruns, 0);
        assert_eq!(tried(&mut memory, "fn d() {}", false), Ok(true));
    }

    /// A room of many blocks: those that were quick go first.
    #[test]
    fn a_block_whose_next_try_is_due_is_not_forgotten() {
        let mut memory = Memory::default();
        assert_eq!(tried(&mut memory, "fn a() {}", true), Err(Late));
        for key in 0..2 * REMEMBERED as u64 {
            memory.insert(key, Found::Marks(None));
        }
        assert_eq!(memory.found.len(), REMEMBERED);
        assert_eq!(tried(&mut memory, "fn a() {}", false), Ok(true));
        assert_eq!(memory.overruns, 0);
    }

    const SLOW: [&str; 3] = ["fn a() {}", "fn b() {}", "fn c() {}"];

    /// Three languages in one room, each with its grammar to prepare on a slow phone.
    #[test]
    fn colours_stay_on_when_the_slow_blocks_were_in_time_after_all() {
        let mut memory = Memory::default();
        for code in SLOW {
            assert_eq!(tried(&mut memory, code, true), Err(Late));
        }
        // Another block is not looked at now, but once these were tried again.
        assert_eq!(tried(&mut memory, "fn d() {}", false), Err(Late));
        for code in SLOW {
            assert_eq!(tried(&mut memory, code, false), Ok(true));
        }
        assert_eq!(tried(&mut memory, "fn d() {}", false), Ok(true));
        assert_eq!(memory.overruns, 0);
    }

    #[test]
    fn many_slow_blocks_switch_colours_off() {
        let mut memory = Memory::default();
        for expected in [Err(Late), Err(Late), Ok(false)] {
            for code in SLOW {
                assert_eq!(tried(&mut memory, code, true), expected);
            }
        }
        // No other block is looked at, however quick it would be.
        assert_eq!(tried(&mut memory, "fn d() {}", false), Ok(false));
        assert_eq!(memory.overruns, MAX_OVERRUNS);
    }

    /// The room with the slow blocks was left before their next try: another room's blocks
    /// do not wait for it, and are not laid out again and again.
    #[test]
    fn nothing_waits_long_for_a_next_try() {
        let mut memory = Memory::default();
        for code in SLOW {
            assert_eq!(tried(&mut memory, code, true), Err(Late));
        }
        assert_eq!(memory.is_switched_off(Instant::now()), Err(Late));
        let later = Instant::now() + NEXT_TRY;
        assert_eq!(memory.is_switched_off(later), Ok(true));
        // Back in that room, they have it all the same.
        for code in SLOW {
            assert_eq!(tried(&mut memory, code, false), Ok(true));
        }
        assert_eq!(tried(&mut memory, "fn d() {}", false), Ok(true));
    }

    fn coloured(html: &str) -> Rich {
        let mut rich = from_html(html);
        colour(&mut rich);
        rich
    }

    /// Found by the fuzzer: two contexts of the grammar that hand over to each other
    /// without reading anything kept the parser at one character forever, and the app
    /// with it. It moves on now, and what follows is coloured as ever.
    #[test]
    fn a_grammar_that_goes_in_circles_moves_on() {
        let syntaxes = loaded_syntaxes().expect("the built-in grammars");
        let lines = [":m@?".to_owned(), "// a comment".to_owned()];
        let asked = std::cell::Cell::new(0usize);
        let mut state = ParseState::new(syntax_for(syntaxes, "scala").expect("scala"));
        for line in &lines {
            let ops = state.parse_line_until(&format!("{line}\n"), syntaxes, &mut || {
                asked.set(asked.get() + 1);
                asked.get() > 100_000
            });
            assert!(ops.is_ok(), "still at it after {} matches", asked.get());
        }
        let marks = marks(syntaxes, "scala", &lines, Instant::now());
        assert!(matches!(marks, Ok(Some(marks)) if marks.len() == 2));
    }

    /// The time is looked at within a line, not only after it.
    #[test]
    fn a_line_that_takes_too_long_is_given_up() {
        let syntaxes = loaded_syntaxes().expect("the built-in grammars");
        let mut state = ParseState::new(syntax_for(syntaxes, "rust").expect("rust"));
        let line = "let a = 1; ".repeat(100);
        let mut asked = 0;
        let ops = state.parse_line_until(&line, syntaxes, &mut || {
            asked += 1;
            asked == 5
        });
        assert!(ops.is_err());
        assert_eq!(asked, 5);
    }

    /// The pieces of one line as (text, mark).
    fn pieces(rich: &Rich, line: usize) -> Vec<(&str, Option<Syntax>)> {
        rich.lines[line]
            .segments
            .iter()
            .map(|s| (s.text.as_str(), s.format.syntax))
            .collect()
    }

    fn mark_of(rich: &Rich, text: &str) -> Option<Syntax> {
        rich.lines
            .iter()
            .flat_map(|l| &l.segments)
            .find(|s| s.text.trim() == text)
            .and_then(|s| s.format.syntax)
    }

    #[test]
    fn a_block_with_a_known_language_is_marked() {
        let rich = coloured(
            "<pre><code class=\"language-rust\">// hello\nfn main() {\n    let x = \"a\";\n    let n = 42;\n}\n</code></pre>",
        );
        assert_eq!(mark_of(&rich, "// hello"), Some(Syntax::Comment));
        assert_eq!(mark_of(&rich, "fn"), Some(Syntax::Keyword));
        assert_eq!(mark_of(&rich, "main"), Some(Syntax::Function));
        assert_eq!(mark_of(&rich, "let"), Some(Syntax::Keyword));
        assert_eq!(mark_of(&rich, "\"a\""), Some(Syntax::String));
        assert_eq!(mark_of(&rich, "42"), Some(Syntax::Constant));
    }

    #[test]
    fn the_text_is_never_changed() {
        let html = "<pre><code class=\"language-py\">def f(a):\n\treturn \"ü→\" + a  # ok\n\n</code></pre>";
        let plain = from_html(html);
        let rich = coloured(html);
        assert_eq!(plain.lines.len(), rich.lines.len());
        for (a, b) in plain.lines.iter().zip(&rich.lines) {
            let text = |l: &crate::rich::RichLine| -> String {
                l.segments.iter().map(|s| s.text.as_str()).collect()
            };
            assert_eq!(text(a), text(b));
            assert_eq!(a.block, b.block);
            assert_eq!(a.preformatted, b.preformatted);
        }
        assert_eq!(plain.code_blocks, rich.code_blocks);
        assert_eq!(mark_of(&rich, "def"), Some(Syntax::Keyword));
    }

    #[test]
    fn a_block_left_for_lack_of_time_is_said_so_and_coloured_next_time() {
        // Text of its own: what other tests coloured is remembered.
        let html =
            "<pre><code class=\"language-rust\">fn left_for_lack_of_time() {}\n</code></pre>";
        let late = OutOfTime::start();
        let mut rich = from_html(html);
        assert!(colour(&mut rich));
        assert_eq!(mark_of(&rich, "fn"), None);
        drop(late);
        let mut rich = from_html(html);
        assert!(!colour(&mut rich));
        assert_eq!(mark_of(&rich, "fn"), Some(Syntax::Keyword));
        // Once looked at, the block is remembered, and time does not matter any more.
        let _late = OutOfTime::start();
        let mut rich = from_html(html);
        assert!(!colour(&mut rich));
        assert_eq!(mark_of(&rich, "fn"), Some(Syntax::Keyword));
        // Nor for a block without a language.
        assert!(!colour(&mut from_html(
            "<pre><code>fn main() {}\n</code></pre>"
        )));
    }

    /// The time of a block was measured from its message's start: a block that ran on
    /// past the message's time because the blocks before it had taken most of it counted
    /// as one that took too long, and three such messages switched colours off for good.
    #[test]
    fn a_block_late_for_its_message_is_not_counted_as_too_slow() {
        let Some(syntaxes) = loaded_syntaxes() else {
            panic!("the terminal has its grammars built in");
        };
        let lines = vec!["fn late_for_its_message() {}".to_owned()];
        // The message's time spent, as when the blocks before took it; not a start
        // long ago, which a clock that began less than the budget ago cannot give.
        let late = OutOfTime::start();
        assert!(matches!(
            marks(syntaxes, "rust", &lines, Instant::now()),
            Err(Unfinished::MessageLate)
        ));
        drop(late);
        // In time, the same block is coloured.
        let marked = marks(syntaxes, "rust", &lines, Instant::now());
        assert!(matches!(marked, Ok(Some(_))));
    }

    #[test]
    fn blocks_without_a_language_or_with_an_unknown_one_stay_as_they_are() {
        for html in [
            "<pre><code>fn main() {}\n</code></pre>",
            "<pre><code class=\"language-nosuchlanguage\">fn main() {}\n</code></pre>",
            "<pre><code class=\"language-txt\">fn main() {}\n</code></pre>",
        ] {
            assert_eq!(coloured(html), from_html(html), "{html}");
        }
    }

    #[test]
    fn text_around_a_block_is_left_alone() {
        let rich = coloured(
            "<p>let before</p><pre><code class=\"language-rust\">let x = 1;\n</code></pre><p>let after</p>",
        );
        for line in rich.lines.iter().filter(|l| l.block.is_none()) {
            assert!(line.segments.iter().all(|s| s.format.syntax.is_none()));
        }
        assert_eq!(mark_of(&rich, "let"), Some(Syntax::Keyword));
    }

    #[test]
    fn a_string_over_several_lines_keeps_its_mark() {
        let rich = coloured(
            "<pre><code class=\"language-python\">x = \"\"\"one\ntwo\nthree\"\"\"\ny = 1\n</code></pre>",
        );
        assert_eq!(pieces(&rich, 1), vec![("two", Some(Syntax::String))]);
    }

    #[test]
    fn two_blocks_are_marked_each_in_its_language() {
        let rich = coloured(
            "<pre><code class=\"language-json\">{\"a\": true}\n</code></pre>\
             <pre><code class=\"language-sh\">echo hi # c\n</code></pre>",
        );
        assert_eq!(mark_of(&rich, "true"), Some(Syntax::Constant));
        assert_eq!(mark_of(&rich, "# c"), Some(Syntax::Comment));
    }

    #[test]
    fn the_usual_names_of_common_languages_are_known() {
        // What people write after the three backticks, not only the official names.
        for lang in [
            "sh",
            "bash",
            "zsh",
            "shell",
            "console",
            "rust",
            "rs",
            "python",
            "py",
            "js",
            "ts",
            "typescript",
            "json",
            "yaml",
            "c",
            "cpp",
            "go",
            "java",
            "html",
            "css",
            "sql",
            "diff",
            "Bash",
            "RUST",
        ] {
            assert!(known(lang), "{lang}");
        }
        // No grammar for these: such blocks stay in the one code colour.
        for lang in ["nix", "toml", "swift", "dockerfile"] {
            assert!(!known(lang), "{lang}");
        }
    }

    #[test]
    fn a_plain_shell_command_is_coloured_too() {
        let rich = coloured(
            "<pre><code class=\"language-bash\">ls -la /tmp\nexport FOO=bar\necho $FOO\n</code></pre>",
        );
        assert_eq!(mark_of(&rich, "ls"), Some(Syntax::Function));
        // Options and variables: without them a command line is one word of colour.
        assert_eq!(mark_of(&rich, "-la"), Some(Syntax::Constant));
        assert_eq!(mark_of(&rich, "FOO"), Some(Syntax::Type));
        assert_eq!(mark_of(&rich, "export"), Some(Syntax::Keyword));
        assert_eq!(mark_of(&rich, "bar"), Some(Syntax::String));
    }

    #[test]
    fn big_blocks_stay_plain() {
        let many = "let x = 1;\n".repeat(MAX_LINES + 1);
        let long = format!("let x = \"{}\";\n", "a".repeat(MAX_LINE_BYTES));
        for code in [many, long] {
            let html = format!("<pre><code class=\"language-rust\">{code}</code></pre>");
            assert_eq!(coloured(&html), from_html(&html));
        }
    }

    #[test]
    fn marks_that_do_not_fit_leave_the_rest_as_it_was() {
        let segment = |text: &str| Segment {
            text: text.to_owned(),
            format: Default::default(),
        };
        // Too short, and one that would cut a character in two.
        let out = apply(vec![segment("abcdef")], &[(2, Syntax::Keyword)]);
        assert_eq!(
            out.iter().map(|s| s.text.as_str()).collect::<String>(),
            "abcdef"
        );
        assert_eq!(out[1].format.syntax, None);
        let out = apply(
            vec![segment("aü")],
            &[(2, Syntax::Keyword), (1, Syntax::Plain)],
        );
        assert_eq!(
            out.iter().map(|s| s.text.as_str()).collect::<String>(),
            "aü"
        );
    }

    #[test]
    fn a_format_inside_a_block_survives() {
        let mut bold = Segment {
            text: "let".to_owned(),
            format: Default::default(),
        };
        bold.format.bold = true;
        let out = apply(
            vec![
                bold,
                Segment {
                    text: " x".to_owned(),
                    format: Default::default(),
                },
            ],
            &[(3, Syntax::Keyword), (2, Syntax::Plain)],
        );
        assert!(out[0].format.bold);
        assert_eq!(out[0].format.syntax, Some(Syntax::Keyword));
        assert!(!out[1].format.bold);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn known_tokens_matches_bundled_syntect_defaults() {
        use std::collections::BTreeSet;

        assert!(
            KNOWN_TOKENS.windows(2).all(|w| w[0] < w[1]),
            "KNOWN_TOKENS must be strictly sorted and deduplicated"
        );
        let syntaxes = SyntaxSet::load_defaults_newlines();
        let plain_name = syntaxes.find_syntax_plain_text().name.as_str();
        let mut plain_tokens = BTreeSet::new();
        let mut expected = BTreeSet::new();
        for s in syntaxes.syntaxes() {
            if s.name == plain_name {
                plain_tokens.insert(s.name.to_ascii_lowercase());
                for ext in &s.file_extensions {
                    plain_tokens.insert(ext.to_ascii_lowercase());
                }
            } else {
                expected.insert(s.name.to_ascii_lowercase());
                for ext in &s.file_extensions {
                    expected.insert(ext.to_ascii_lowercase());
                }
            }
        }
        for pt in &plain_tokens {
            expected.remove(pt);
        }
        let actual: BTreeSet<String> = KNOWN_TOKENS.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(
            actual, expected,
            "KNOWN_TOKENS drifted from syntect's bundled default_newlines.packdump"
        );
    }

    #[test]
    fn install_syntaxes_rejects_empty_oversized_and_corrupt_bytes() {
        assert_eq!(install_syntaxes(&[]), Err(SyntaxPackError::Empty));
        assert_eq!(
            install_syntaxes(b"not a valid bincode syntax dump"),
            Err(SyntaxPackError::Invalid)
        );
        // Crafted huge nested length prefix (1 syntax, name len = u64::MAX) must fail
        // bounds validation without attempting a huge allocation.
        let mut crafted = Vec::new();
        crafted.extend_from_slice(&1u64.to_le_bytes());
        crafted.extend_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(install_syntaxes(&crafted), Err(SyntaxPackError::Invalid));
        // Trailing bytes after a valid empty SyntaxSet are rejected.
        let mut trailing = vec![0u8; 17];
        trailing[16] = 1;
        assert_eq!(install_syntaxes(&trailing), Err(SyntaxPackError::Invalid));
        let too_big = vec![0u8; MAX_SYNTAX_PACK_BYTES + 1];
        assert_eq!(install_syntaxes(&too_big), Err(SyntaxPackError::TooLarge));
    }

    #[test]
    fn decode_syntaxes_accepts_valid_uncompressed_packdump() {
        // An empty `SyntaxSet` in bincode is two zero-length Vecs (two little-endian u64 zeros).
        let empty_packdump = [0u8; 16];
        let loaded = decode_syntaxes(&empty_packdump).expect("decode uncompressed packdump");
        assert!(loaded.syntaxes().is_empty());
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn decode_syntaxes_accepts_real_bundled_packdump() {
        let defaults = SyntaxSet::load_defaults_newlines();
        let tmp = std::env::temp_dir().join(format!(
            "matrix-rat-syntect-real-{}.packdump",
            std::process::id()
        ));
        syntect::dumps::dump_to_uncompressed_file(&defaults, &tmp)
            .expect("dump real SyntaxSet to uncompressed packdump");
        let mut bytes = std::fs::read(&tmp).expect("read dumped packdump");
        let _ = std::fs::remove_file(&tmp);

        let loaded = decode_syntaxes(&bytes).expect("validate and decode real packdump");
        assert_eq!(loaded.syntaxes().len(), defaults.syntaxes().len());
        assert!(syntax_for(&loaded, "rust").is_some());
        assert!(syntax_for(&loaded, "ts").is_some());

        // Truncating the real packdump must be rejected by bounds validation.
        bytes.pop();
        assert_eq!(
            decode_syntaxes(&bytes).unwrap_err(),
            SyntaxPackError::Invalid
        );
    }
}
