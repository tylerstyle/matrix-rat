//! The files on this machine's disk: whether a chosen one can be sent, which files a
//! paste or an `/upload` names, completing a path from its folder, and reading a file
//! to send. `~` is the `HOME` variable's folder.

use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::{
    Chosen, Completion, FALLBACK_LIMIT, NotReady, Prepared, Small, Source, display_name, prepared,
    shell_words, told_name, too_large, unreadable,
};
use crate::picture_metadata::{self, Metadata, What};

/// A paste longer than this is text, whatever it looks like.
const MAX_DROP_TEXT: usize = 16 * 1024;
/// More files than this in one paste is more likely a listing than a drop.
const MAX_DROP_FILES: usize = 20;
/// Folder entries looked at for a completion.
const MAX_ENTRIES: usize = 20_000;

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `~` and `~/…` name the home folder, as in a shell.
fn expand(path: &str) -> PathBuf {
    if path == "~" {
        home()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home().join(rest)
    } else {
        PathBuf::from(path)
    }
}

/// Opens for reading without ever waiting (a pipe would otherwise block until someone
/// writes to it). Links are followed: the user chose the path.
fn open(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

/// Whether `path` is something that can be sent. The error is a sentence for the user.
pub fn check(path: &Path) -> Result<Chosen, String> {
    let name = display_name(path);
    let meta = std::fs::metadata(path).map_err(|err| unreadable(&name, &err))?;
    if meta.is_dir() {
        return Err(is_a_folder(&name));
    }
    if !meta.is_file() {
        return Err(not_regular(&name));
    }
    open(path).map_err(|err| unreadable(&name, &err))?;
    Ok(Chosen {
        source: Source::Path(path.to_owned()),
        name,
        size: meta.len(),
    })
}

// ----- dropped and pasted paths ------------------------------------------------------

/// One pasted word as a path: `file://` addresses, `~/…` and absolute paths. A bare
/// word is never a path, or pasting "notes.txt" into a message would attach a file.
fn dropped_path(word: &str) -> Option<PathBuf> {
    if word.starts_with("file:") {
        let url = url::Url::parse(word).ok()?;
        // A file has no query and no fragment; with either, this is something else.
        return (url.scheme() == "file" && url.query().is_none() && url.fragment().is_none())
            .then(|| url.to_file_path().ok())
            .flatten();
    }
    let path = expand(word);
    (path.is_absolute() && (word.starts_with('/') || word.starts_with("~/"))).then_some(path)
}

/// A path as typed after `/upload`: like a shell would take it, and `file://` addresses.
fn typed_path(word: &str) -> PathBuf {
    match dropped_path(word) {
        Some(path) if word.starts_with("file:") => path,
        _ => expand(word),
    }
}

fn existing_files_with_hook<'a>(
    words: impl Iterator<Item = &'a str>,
    on_path: &dyn Fn(&Path),
) -> Option<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for word in words {
        let path = dropped_path(word)?;
        if paths.contains(&path) {
            continue;
        }
        on_path(&path);
        if paths.len() == MAX_DROP_FILES
            || !std::fs::metadata(&path).is_ok_and(|meta| meta.is_file())
        {
            return None;
        }
        paths.push(path);
    }
    (!paths.is_empty()).then_some(paths)
}

/// Pure syntactic pre-check for [`dropped_files_with_hook`]: returns `true` only when `text` could
/// possibly parse as one or more absolute / `~/` / `file:` paths, without touching the
/// filesystem. Normal text pastes skip off-thread statting completely.
pub fn looks_like_dropped_paths(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() || text.len() > MAX_DROP_TEXT || text.contains('\0') {
        return false;
    }
    let all_paths = |words: &[&str]| {
        !words.is_empty()
            && words.len() <= MAX_DROP_FILES
            && words.iter().all(|w| dropped_path(w).is_some())
    };
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if all_paths(&lines) {
        return true;
    }
    let Some(words) = shell_words(text) else {
        return false;
    };
    let word_refs: Vec<&str> = words.iter().map(String::as_str).collect();
    all_paths(&word_refs)
}

/// Pure syntactic extraction of candidate paths from a pasted drop string, without
/// touching the filesystem (used for mount-key tracking before starting a query).
pub fn candidate_dropped_paths(text: &str) -> Vec<PathBuf> {
    let text = text.trim();
    if text.is_empty() || text.len() > MAX_DROP_TEXT || text.contains('\0') {
        return Vec::new();
    }
    let collect = |words: &[&str]| {
        let mut out = Vec::new();
        for word in words.iter().take(MAX_DROP_FILES) {
            if let Some(path) = dropped_path(word)
                && !out.contains(&path)
            {
                out.push(path);
            }
        }
        out
    };
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let from_lines = collect(&lines);
    if !from_lines.is_empty() && from_lines.len() == lines.len().min(MAX_DROP_FILES) {
        return from_lines;
    }
    let Some(words) = shell_words(text) else {
        return from_lines;
    };
    let word_refs: Vec<&str> = words.iter().map(String::as_str).collect();
    let from_words = collect(&word_refs);
    if !from_words.is_empty() {
        from_words
    } else {
        from_lines
    }
}

/// Pure syntactic extraction of candidate paths from an `/upload` or avatar path string,
/// without touching the filesystem.
pub fn candidate_command_paths(argument: &str) -> Vec<PathBuf> {
    let argument = argument.trim();
    if argument.is_empty() {
        return Vec::new();
    }
    if let Some(words) = shell_words(argument)
        && (words.len() > 1 || words.first().is_some_and(|w| w != argument))
    {
        let mut out = Vec::new();
        // The whole argument first, as [`command_files_with_hook`] tries it first: any
        // text that does not start with a quote (an unquoted path with spaces, relative
        // ones too), so the file a read opens is among the paths its text brings. Never
        // a quoted string like `"/mnt/nas/a.jpg"`, joined against the working folder.
        let unquoted = !(argument.starts_with('"') || argument.starts_with('\''));
        if unquoted {
            out.push(typed_path(argument));
        }
        for word in words.iter().take(MAX_DROP_FILES) {
            let path = typed_path(word);
            if !out.contains(&path) {
                out.push(path);
            }
        }
        return out;
    }
    vec![typed_path(argument)]
}

/// Pure syntactic extraction of the folder `complete(typed)` will list, without touching disk.
pub fn candidate_complete_dir(typed: &str) -> PathBuf {
    if typed == "~" {
        return home();
    }
    match typed.rfind('/') {
        Some(slash) => {
            let (folder, _) = typed.split_at(slash + 1);
            if folder.is_empty() {
                PathBuf::from(".")
            } else {
                expand(folder)
            }
        }
        None => PathBuf::from("."),
    }
}

/// [`dropped_files_with_hook`], without one.
#[cfg(test)]
pub fn dropped_files(text: &str) -> Option<Vec<PathBuf>> {
    dropped_files_with_hook(text, &|_| {})
}

/// The files a paste stands for, if it consists of nothing but the paths of existing
/// files: what a terminal types when files are dropped on it (one per line or
/// separated by spaces, plain, quoted, backslash-escaped or as `file://` addresses).
/// Anything else is text.
///
/// Invokes `on_path` right before each path is statted on disk, so that a runner on a detached
/// thread knows which folder or mount is being touched.
pub fn dropped_files_with_hook(text: &str, on_path: &dyn Fn(&Path)) -> Option<Vec<PathBuf>> {
    let text = text.trim();
    if text.is_empty() || text.len() > MAX_DROP_TEXT || text.contains('\0') {
        return None;
    }
    // Whole lines first: a plain path may contain spaces.
    let lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    if let Some(paths) = existing_files_with_hook(lines, on_path) {
        return Some(paths);
    }
    let words = shell_words(text)?;
    existing_files_with_hook(words.iter().map(String::as_str), on_path)
}

// ----- the /upload command -----------------------------------------------------------

/// [`command_files_with_hook`], without one.
#[cfg(test)]
pub fn command_files(argument: &str) -> Result<Vec<Chosen>, String> {
    command_files_with_hook(argument, &|_| {})
}

/// The files an `/upload` argument names: one path (which may contain spaces), or
/// several written as a shell would take them. Relative paths count from the folder the
/// app was started in.
///
/// Invokes `on_path` right before each path is checked on disk.
pub fn command_files_with_hook(
    argument: &str,
    on_path: &dyn Fn(&Path),
) -> Result<Vec<Chosen>, String> {
    let argument = argument.trim();
    if argument.is_empty() {
        return Err("/upload needs the path of a file (Tab completes it)".to_owned());
    }
    let whole_path = typed_path(argument);
    // When shell parsing yields quoted/multiple words, only probe the raw string first if
    // it does not start with a shell quote (avoiding a bogus cwd lookup on `"/mnt/nas/…"`).
    let raw_quoted = argument.starts_with('"') || argument.starts_with('\'');
    let whole = if raw_quoted {
        None
    } else {
        on_path(&whole_path);
        let res = check(&whole_path);
        if res.is_ok() {
            return res.map(|file| vec![file]);
        }
        Some(res)
    };
    match shell_words(argument) {
        Some(words) if words.len() > 1 || words.first().is_some_and(|w| w != argument) => words
            .iter()
            .map(|word| {
                let path = typed_path(word);
                on_path(&path);
                check(&path)
            })
            .collect(),
        _ => match whole {
            Some(res) => res.map(|file| vec![file]),
            None => {
                on_path(&whole_path);
                check(&whole_path).map(|file| vec![file])
            }
        },
    }
}

/// Completes the last component of `typed` from the folder it is in. `None` when
/// nothing matches. `may_follow` is asked about each link entry right before it is
/// followed: the listed folder is keyed by the caller, and a link may lead to a mount
/// that does not answer, which is then what a runner marks, not the folder holding the
/// link. A link it answers `false` for (where a look already hangs) is listed as a plain
/// name, unfollowed, and the rest completes.
pub fn complete(typed: &str, may_follow: &dyn Fn(&Path) -> bool) -> Option<Completion> {
    if typed == "~" {
        return Some(Completion {
            text: "~/".to_owned(),
            options: Vec::new(),
        });
    }
    let (folder, prefix) = match typed.rfind('/') {
        Some(slash) => typed.split_at(slash + 1),
        None => ("", typed),
    };
    let dir = if folder.is_empty() {
        PathBuf::from(".")
    } else {
        expand(folder)
    };
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .ok()?
        .take(MAX_ENTRIES)
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            // Hidden files only when asked for; names that cannot be typed, never.
            if !name.starts_with(prefix)
                || (name.starts_with('.') && !prefix.starts_with('.'))
                || name.contains(char::is_control)
            {
                return None;
            }
            // The folder listing says what most entries are; only a link has to be
            // followed, so that a linked folder completes like a folder.
            let is_dir = match entry.file_type() {
                Ok(kind) if kind.is_symlink() => {
                    let path = entry.path();
                    may_follow(&path) && std::fs::metadata(&path).is_ok_and(|meta| meta.is_dir())
                }
                Ok(kind) => kind.is_dir(),
                Err(_) => false,
            };
            Some(if is_dir { format!("{name}/") } else { name })
        })
        .collect();
    names.sort();
    let mut common = names.first()?.as_str();
    for name in &names[1..] {
        let same = common
            .char_indices()
            .zip(name.chars())
            .find(|((_, a), b)| a != b)
            .map_or(common.len().min(name.len()), |((at, _), _)| at);
        common = &common[..same];
    }
    Some(Completion {
        text: format!("{folder}{common}"),
        options: if names.len() > 1 { names } else { Vec::new() },
    })
}

// ----- getting a file ready ----------------------------------------------------------

/// Reads `path` and works out its type; for pictures also the size and a small
/// version. Slow (disk, decoding): runs on a blocking thread. The error is a sentence
/// for the user.
pub fn prepare(path: &Path, metadata: Metadata, limit: Option<u64>) -> Result<Prepared, NotReady> {
    prepare_as(path, display_name(path), metadata, limit)
}

/// [`prepare`] reporting open/metadata completion, chunk read progress, and decoding
/// phase transitions so the worker runner can separate open hangs from slow reads. Each
/// report answers whether to go on; on `false` the read stops (see
/// [`prepare_as_with_progress`]).
pub fn prepare_with_progress(
    path: &Path,
    metadata: Metadata,
    limit: Option<u64>,
    on_opened: impl FnMut() -> bool,
    on_progress: impl FnMut(usize) -> bool,
    on_decoding: impl FnMut() -> bool,
) -> Result<Prepared, NotReady> {
    prepare_as_with_progress(
        path,
        display_name(path),
        metadata,
        limit,
        on_opened,
        on_progress,
        on_decoding,
    )
}

/// [`prepare`] for a file that is called `name` whatever its path says: what cannot
/// be sent is then reported under that name.
pub fn prepare_as(
    path: &Path,
    name: String,
    metadata: Metadata,
    limit: Option<u64>,
) -> Result<Prepared, NotReady> {
    prepare_as_with_progress(path, name, metadata, limit, || true, |_| true, || true)
}

/// Chunked [`prepare_as`] reporting `on_opened` after `open` + `metadata` succeed,
/// `on_progress(n)` after each chunk read, and `on_decoding` right before decoding. Each
/// answers whether the read is still wanted: on `false` (whoever waited for it gave up)
/// it stops there, so a read given up on frees its thread at its next chunk instead of
/// reading on to the end of the file.
pub fn prepare_as_with_progress(
    path: &Path,
    name: String,
    metadata: Metadata,
    limit: Option<u64>,
    on_opened: impl FnMut() -> bool,
    on_progress: impl FnMut(usize) -> bool,
    mut on_decoding: impl FnMut() -> bool,
) -> Result<Prepared, NotReady> {
    let bytes = read(path, &name, limit, |_| true, on_opened, on_progress)?;
    if !on_decoding() {
        return Err(stopped(&name).into());
    }
    prepared(name, bytes, None, None, Small::Decode, metadata)
}

/// Whether the file at `path` can be sent with its metadata removed
/// ([`Metadata::Remove`]), or is no picture: asked of each of several files before the
/// first goes out, so that all of them stay where one is refused. Read as
/// [`prepare_as_with_progress`] reads it, but of a file that is no picture only the
/// beginning. What else may be wrong with it is found, and told, when it is sent.
pub fn can_be_cleaned(
    path: &Path,
    limit: Option<u64>,
    on_opened: impl FnMut() -> bool,
    on_progress: impl FnMut(usize) -> bool,
    mut on_decoding: impl FnMut() -> bool,
) -> Result<(), NotReady> {
    let name = display_name(path);
    let picture = |head: &[u8]| picture_metadata::what(&name, None, head) != What::Other;
    let Ok(bytes) = read(path, &name, limit, picture, on_opened, on_progress) else {
        return Ok(());
    };
    if !on_decoding() {
        return Ok(());
    }
    picture_metadata::check(&name, None, &bytes)
        .map_err(|picture_metadata::CannotClean| NotReady::Metadata(name))
}

/// The whole file at `path`, called `name`, within `limit`; only its first chunk if that is
/// not `wanted`. The error is a sentence for the user.
fn read(
    path: &Path,
    name: &str,
    limit: Option<u64>,
    wanted: impl Fn(&[u8]) -> bool,
    mut on_opened: impl FnMut() -> bool,
    mut on_progress: impl FnMut(usize) -> bool,
) -> Result<Vec<u8>, String> {
    let file = open(path).map_err(|err| unreadable(name, &err))?;
    // Asked of the open file, so it is the very thing that gets read.
    let meta = file.metadata().map_err(|err| unreadable(name, &err))?;
    if !on_opened() {
        return Err(stopped(name));
    }
    if meta.is_dir() {
        return Err(is_a_folder(name));
    }
    if !meta.is_file() {
        return Err(not_regular(name));
    }
    if let Some(reason) = too_large(name, meta.len(), limit) {
        return Err(reason);
    }
    // The file may have grown since: never read past the limit.
    let most = limit.unwrap_or(FALLBACK_LIMIT);
    let cap = usize::try_from(meta.len().min(most)).unwrap_or(0);
    let mut bytes = Vec::with_capacity(cap);
    let mut reader = file.take(most.saturating_add(1));
    let mut chunk = vec![0u8; crate::user_fs::READ_CHUNK_BYTES];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let first = bytes.is_empty();
                bytes.extend_from_slice(&chunk[..n]);
                if !on_progress(n) {
                    return Err(stopped(name));
                }
                if first && !wanted(&bytes) {
                    break;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(unreadable(name, &err)),
        }
    }
    if let Some(reason) = too_large(name, bytes.len() as u64, limit) {
        return Err(reason);
    }
    Ok(bytes)
}

/// Why a read stopped half-way: whoever waited for it gave up (and told the user why).
fn stopped(name: &str) -> String {
    format!("Stopped reading {}", told_name(name))
}

fn is_a_folder(name: &str) -> String {
    format!("{} is a folder; only files can be sent", told_name(name))
}

fn not_regular(name: &str) -> String {
    format!("{} is not a regular file", told_name(name))
}

/// How much of a picture the avatar field's check reads: its type, and for nearly every
/// file its size in pixels, are in its first bytes. The whole picture is read and
/// decoded once, by the Matrix worker when it is sent, under that read's own progress
/// bounds (`user_fs`).
pub const AVATAR_SNIFF_BYTES: u64 = 64 * 1024;

/// Whether the file at `path` can be an avatar, from its start alone: a regular file
/// within `limit`, of a picture type this app reads, and, when the first
/// [`AVATAR_SNIFF_BYTES`] are the whole file, a picture whose header reads within the
/// bounds. Calls `on_opened` once the file is open and its metadata read, before
/// anything of it is read. The error is a sentence for the user.
pub fn avatar_header_check(
    path: &Path,
    limit: Option<u64>,
    on_opened: impl FnOnce(),
) -> Result<(), String> {
    let name = display_name(path);
    let file = open(path).map_err(|err| unreadable(&name, &err))?;
    let meta = file.metadata().map_err(|err| unreadable(&name, &err))?;
    on_opened();
    if meta.is_dir() {
        return Err(is_a_folder(&name));
    }
    if !meta.is_file() {
        return Err(not_regular(&name));
    }
    if let Some(reason) = too_large(&name, meta.len(), limit) {
        return Err(reason);
    }
    avatar_header(&name, file, meta.len())
}

/// [`avatar_header_check`] of the open `file` of `len` bytes: reads at most
/// [`AVATAR_SNIFF_BYTES`] of it.
fn avatar_header(name: &str, file: impl Read, len: u64) -> Result<(), String> {
    let mut head = Vec::new();
    file.take(AVATAR_SNIFF_BYTES)
        .read_to_end(&mut head)
        .map_err(|err| unreadable(name, &err))?;
    let not_an_image = || format!("{name} is not a supported image");
    let whole = head.len() as u64 >= len;
    if whole {
        return super::picture_type(&head)
            .map(|_| ())
            .ok_or_else(not_an_image);
    }
    // Only the start was read: its type must be a picture's this app reads. Whether the
    // rest decodes, and its size in pixels (a JPEG's can come after more than this of
    // camera data), the worker's read of the whole has the last word on.
    match image::guess_format(&head) {
        Ok(format) if format.reading_enabled() && format.to_mime_type().starts_with("image/") => {
            Ok(())
        }
        _ => Err(not_an_image()),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::images::MAX_DECODE_SIDE;
    use crate::upload::BY_EXTENSION;
    use crate::upload::tests::Scratch;

    fn text(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    #[test]
    fn dropped_paths_in_the_forms_terminals_paste_them() {
        let scratch = Scratch::new("drop");
        let plain = scratch.file("report.pdf", b"x");
        let spaced = scratch.file("my holiday (1).jpg", b"x");
        let odd = scratch.file("it's 100%.txt", b"x");
        let dir = text(&scratch.0).to_owned();

        // One plain path, with the trailing space or newline some terminals add.
        assert_eq!(dropped_files(text(&plain)), Some(vec![plain.clone()]));
        assert_eq!(
            dropped_files(&format!("{} \n", text(&plain))),
            Some(vec![plain.clone()])
        );
        // Spaces: unquoted on a line of its own, quoted, or escaped.
        assert_eq!(dropped_files(text(&spaced)), Some(vec![spaced.clone()]));
        assert_eq!(
            dropped_files(&format!("'{dir}/my holiday (1).jpg'")),
            Some(vec![spaced.clone()])
        );
        assert_eq!(
            dropped_files(&format!("\"{dir}/my holiday (1).jpg\"")),
            Some(vec![spaced.clone()])
        );
        assert_eq!(
            dropped_files(&format!("{dir}/my\\ holiday\\ \\(1\\).jpg")),
            Some(vec![spaced.clone()])
        );
        // A quote inside single quotes, the way shells write it.
        assert_eq!(
            dropped_files(&format!("'{dir}/it'\\''s 100%.txt'")),
            Some(vec![odd.clone()])
        );
        // Addresses, with percent-encoding and with the host some programs add.
        assert_eq!(
            dropped_files(&format!("file://{dir}/my%20holiday%20(1).jpg")),
            Some(vec![spaced.clone()])
        );
        assert_eq!(
            dropped_files(&format!("file://localhost{dir}/it's%20100%25.txt")),
            Some(vec![odd.clone()])
        );
        // Several: by line, by space, mixed forms; a repeated one counts once.
        assert_eq!(
            dropped_files(&format!("{}\n{}\n", text(&plain), text(&spaced))),
            Some(vec![plain.clone(), spaced.clone()])
        );
        assert_eq!(
            dropped_files(&format!(
                "{} '{dir}/my holiday (1).jpg' file://{dir}/report.pdf",
                text(&plain)
            )),
            Some(vec![plain.clone(), spaced.clone()])
        );
    }

    #[test]
    fn everything_else_stays_text() {
        let scratch = Scratch::new("text");
        let file = scratch.file("a.txt", b"x");
        let dir = text(&scratch.0).to_owned();
        for paste in [
            "",
            "   ",
            "hello world",
            // A bare or relative name is a word, not a file.
            "a.txt",
            "./a.txt",
            "Cargo.toml",
            // Does not exist, or is a folder.
            &format!("{dir}/missing.txt"),
            &dir,
            "/",
            // A path inside a sentence, or next to one that does not exist.
            &format!("see {}", text(&file)),
            &format!("{} {dir}/missing.txt", text(&file)),
            &format!("{}\nand some words", text(&file)),
            // An unfinished quote, another kind of address, another host.
            &format!("'{}", text(&file)),
            "https://example.org/a.txt",
            &format!("file://{}?download=1", text(&file)),
            &format!("file://{}#top", text(&file)),
            &format!("file://elsewhere.example{}", text(&file)),
        ] {
            assert_eq!(dropped_files(paste), None, "{paste:?}");
        }
        // A device is not a regular file.
        assert_eq!(dropped_files("/dev/null"), None);
        // Far too many at once.
        let many: Vec<String> = (0..=MAX_DROP_FILES)
            .map(|n| text(&scratch.file(&format!("{n}.bin"), b"x")).to_owned())
            .collect();
        assert_eq!(dropped_files(&many.join("\n")), None);
        // The same few files named many times over are still those few.
        let repeated = [many[0].as_str(); MAX_DROP_FILES + 5].join("\n");
        assert_eq!(dropped_files(&repeated).map(|files| files.len()), Some(1));
        assert!(dropped_files(&many[1..].join("\n")).is_some());
    }

    #[test]
    fn home_is_expanded_in_dropped_paths() {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return;
        };
        // Any regular file directly in the home folder will do.
        let Some(name) = std::fs::read_dir(&home).ok().and_then(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.metadata().is_ok_and(|meta| meta.is_file()))
                .filter_map(|entry| entry.file_name().into_string().ok())
                .find(|name| !name.contains(char::is_whitespace))
        }) else {
            return;
        };
        assert_eq!(
            dropped_files(&format!("~/{name}")),
            Some(vec![home.join(&name)])
        );
    }

    #[test]
    fn folders_devices_and_missing_files_are_refused_with_a_reason() {
        let scratch = Scratch::new("check");
        let file = scratch.file("notes.txt", b"hello");
        let chosen = check(&file).unwrap();
        assert_eq!((chosen.name.as_str(), chosen.size), ("notes.txt", 5));

        assert_eq!(
            check(&scratch.0.join("nope.txt")).unwrap_err(),
            "nope.txt does not exist"
        );
        assert!(check(&scratch.0).unwrap_err().contains("is a folder"));
        assert_eq!(
            check(Path::new("/dev/null")).unwrap_err(),
            "null is not a regular file"
        );
        assert!(prepare(Path::new("/dev/zero"), Metadata::Keep, None).is_err());
        assert!(prepare(&scratch.0, Metadata::Keep, None).is_err());

        // A link is followed to the file it names.
        let link = scratch.0.join("link.txt");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(check(&link).unwrap().size, 5);
        assert_eq!(
            prepare(&link, Metadata::Keep, None).unwrap().name,
            "link.txt"
        );

        // No permission (root reads anything, so only checked when it fails to).
        use std::os::unix::fs::PermissionsExt;
        let locked = scratch.file("locked.txt", b"secret");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&locked).is_err() {
            assert_eq!(
                check(&locked).unwrap_err(),
                "locked.txt cannot be read (permission denied)"
            );
            assert!(prepare(&locked, Metadata::Keep, None).is_err());
        }

        // Control characters in a name never reach the screen.
        let odd = scratch.file("a\u{1b}[31mb.txt", b"x");
        assert_eq!(check(&odd).unwrap().name, "a[31mb.txt");
    }

    #[test]
    fn size_limits_when_a_file_is_read() {
        let scratch = Scratch::new("limit");
        let file = scratch.file("big.bin", &[0; 2000]);
        assert!(prepare(&file, Metadata::Keep, Some(2000)).is_ok());
        assert_eq!(
            prepare(&file, Metadata::Keep, Some(1999))
                .err()
                .unwrap()
                .told(),
            "big.bin is too large: 2.0 kB, the server takes up to 1.9 kB"
        );
    }

    #[test]
    fn the_files_an_upload_command_names() {
        let scratch = Scratch::new("command");
        let spaced = scratch.file("a b.txt", b"12");
        let other = scratch.file("c.txt", b"345");
        let dir = text(&scratch.0).to_owned();
        let names = |argument: &str| -> Result<Vec<String>, String> {
            Ok(command_files(argument)?
                .into_iter()
                .map(|file| file.name)
                .collect())
        };
        // One path, spaces and all; or several, written as for a shell.
        assert_eq!(names(text(&spaced)).unwrap(), ["a b.txt"]);
        assert_eq!(names(&format!("'{dir}/a b.txt'")).unwrap(), ["a b.txt"]);
        assert_eq!(
            names(&format!("{dir}/a\\ b.txt {}", text(&other))).unwrap(),
            ["a b.txt", "c.txt"]
        );
        // An address, as a file manager copies it.
        assert_eq!(
            names(&format!("file://{dir}/a%20b.txt")).unwrap(),
            ["a b.txt"]
        );
        assert_eq!(
            names(&format!("file://{dir}/c.txt {dir}/a\\ b.txt")).unwrap(),
            ["c.txt", "a b.txt"]
        );
        assert!(names("").unwrap_err().contains("needs the path"));
        assert_eq!(
            names(&format!("{dir}/missing.txt")).unwrap_err(),
            "missing.txt does not exist"
        );
        assert!(names(&dir).unwrap_err().contains("is a folder"));
        // One bad path among several refuses them all.
        assert_eq!(
            names(&format!("{} {dir}/missing.txt", text(&other))).unwrap_err(),
            "missing.txt does not exist"
        );
    }

    #[test]
    fn tab_completes_folders_and_files() {
        let scratch = Scratch::new("complete");
        scratch.file("photos/cat.png", b"x");
        scratch.file("photos/car.png", b"x");
        scratch.file("photos/dog one.png", b"x");
        scratch.file("photos/.hidden", b"x");
        scratch.file("plan.md", b"x");
        let dir = text(&scratch.0).to_owned();
        let complete_in = |typed: &str| complete(&format!("{dir}/{typed}"), &|_| true);
        let done = |typed: &str| Completion {
            text: format!("{dir}/{typed}"),
            options: Vec::new(),
        };

        // A single match is completed whole; a folder gets its slash.
        assert_eq!(complete_in("pho"), Some(done("photos/")));
        assert_eq!(complete_in("photos/d"), Some(done("photos/dog one.png")));
        // Several: as far as they agree, and the choices.
        assert_eq!(
            complete_in("p"),
            Some(Completion {
                text: format!("{dir}/p"),
                options: vec!["photos/".into(), "plan.md".into()],
            })
        );
        assert_eq!(
            complete_in("photos/c"),
            Some(Completion {
                text: format!("{dir}/photos/ca"),
                options: vec!["car.png".into(), "cat.png".into()],
            })
        );
        // Hidden files only when the dot is typed.
        assert_eq!(
            complete_in("photos/").unwrap().options,
            ["car.png", "cat.png", "dog one.png"]
        );
        assert_eq!(complete_in("photos/."), Some(done("photos/.hidden")));
        // Nothing matches; no such folder.
        assert_eq!(complete_in("zzz"), None);
        assert_eq!(complete_in("nowhere/x"), None);
        assert_eq!(complete("~", &|_| true).unwrap().text, "~/");
        // The home folder is looked into, and the text keeps its short form.
        if std::env::var_os("HOME").is_some()
            && let Some(completion) = complete("~/", &|_| true)
        {
            assert!(completion.text.starts_with("~/"));
        }
    }

    #[test]
    fn pictures_get_their_size_and_a_small_version() {
        let scratch = Scratch::new("picture");
        let mut png = Vec::new();
        crate::images::demo_picture(1600, 900)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        // The name does not matter: the content says what it is.
        let prepared = prepare(&scratch.file("large.dat", &png), Metadata::Keep, None).unwrap();
        assert_eq!(prepared.mime, "image/png");
        assert_eq!(prepared.bytes, png);
        let picture = prepared.picture.unwrap();
        assert_eq!((picture.width, picture.height), (1600, 900));
        let thumbnail = picture.thumbnail.unwrap();
        assert_eq!((thumbnail.width, thumbnail.height), (800, 450));
        assert!(thumbnail.bytes.len() < png.len());
        let small = image::load_from_memory(&thumbnail.bytes).unwrap();
        assert_eq!((small.width(), small.height()), (800, 450));

        // A small picture needs no small version.
        let mut png = Vec::new();
        crate::images::demo_picture(320, 200)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let picture = prepare(&scratch.file("small.png", &png), Metadata::Keep, None)
            .unwrap()
            .picture
            .unwrap();
        assert_eq!((picture.width, picture.height), (320, 200));
        assert!(picture.thumbnail.is_none());

        // A picture cut off after its header is still sent as what it says it is.
        let prepared = prepare(&scratch.file("cut.png", &png[..60]), Metadata::Keep, None).unwrap();
        assert_eq!(prepared.mime, "image/png");
    }

    #[test]
    fn oversized_pictures_are_sent_as_plain_files_of_their_type() {
        let scratch = Scratch::new("bounds");
        // Wider than any picture this app decodes: no pixel size, no small version,
        // and no attempt to load it.
        let mut png = Vec::new();
        crate::images::demo_picture(MAX_DECODE_SIDE + 1, 2)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let prepared = prepare(&scratch.file("wide.png", &png), Metadata::Keep, None).unwrap();
        assert!(prepared.picture.is_none());
        assert_eq!(prepared.mime, "image/png");
        // A header that claims an absurd size is refused the same way, without the
        // arithmetic on it going wrong.
        let mut header = png[..33].to_vec();
        header[16..24].copy_from_slice(&[0x7f, 0xff, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff]);
        let prepared = prepare(&scratch.file("absurd.png", &header), Metadata::Keep, None).unwrap();
        assert!(prepared.picture.is_none());
        assert_eq!(prepared.mime, "image/png");
    }

    #[test]
    fn other_files_get_a_type() {
        let scratch = Scratch::new("mime");
        let mime = |name: &str, content: &[u8]| {
            let prepared = prepare(&scratch.file(name, content), Metadata::Keep, None).unwrap();
            assert!(prepared.picture.is_none());
            prepared.mime
        };
        assert_eq!(mime("a.PDF", b"%PDF-1.7"), "application/pdf");
        assert_eq!(mime("song.mp3", &[0xff, 0xfb, 0]), "audio/mpeg");
        assert_eq!(mime("clip.mkv", &[0x1a, 0x45]), "video/x-matroska");
        assert_eq!(
            mime("notes", "plain words\nand ümlauts".as_bytes()),
            "text/plain"
        );
        assert_eq!(mime("main.rs", b"fn main() {}\n"), "text/plain");
        assert_eq!(
            mime("blob", &[0, 159, 146, 150]),
            "application/octet-stream"
        );
        assert_eq!(mime("empty", b""), "text/plain");
        // Called a picture, but not one: the name decides, nothing is decoded.
        assert_eq!(mime("fake.png", b"not a png"), "image/png");
        assert_eq!(mime("x.zst", &[0x28, 0xb5]), "application/zstd");
        assert!(BY_EXTENSION.is_sorted_by(|a, b| a.0 < b.0));
    }

    /// The paths an unquoted text brings hold the whole text, which is what
    /// `command_files_with_hook` opens first, relative paths with spaces too; a quoted
    /// one brings only what is inside its quotes.
    #[test]
    fn the_whole_unquoted_text_is_the_first_path_it_brings() {
        for text in [
            "Pictures/My photo.jpg",
            "/mnt/nas/My Photos/a.jpg",
            "~/My Photos/a.jpg",
        ] {
            assert_eq!(
                candidate_command_paths(text).first(),
                Some(&typed_path(text)),
                "{text}"
            );
        }
        assert_eq!(
            candidate_command_paths("'Pictures/My photo.jpg'"),
            vec![PathBuf::from("Pictures/My photo.jpg")]
        );
    }

    #[test]
    fn candidate_command_paths_does_not_join_quoted_absolute_path_with_cwd() {
        let paths = candidate_command_paths("\"/mnt/nas/My Photos/a.jpg\"");
        assert_eq!(paths, vec![PathBuf::from("/mnt/nas/My Photos/a.jpg")]);

        let multi = candidate_command_paths("\"/mnt/nas/a.jpg\" \"/tmp/b.jpg\"");
        assert_eq!(
            multi,
            vec![PathBuf::from("/mnt/nas/a.jpg"), PathBuf::from("/tmp/b.jpg"),]
        );
    }

    /// The reader a worker read runs reports the file open, each chunk and the decode in
    /// that order, and stops where a report says the read is no longer wanted.
    #[test]
    fn the_reader_reports_open_chunks_and_decode_in_order_and_stops_when_told() {
        #[derive(Debug, PartialEq)]
        enum Seen {
            Opened,
            Bytes(usize),
            Decoding,
        }
        let scratch = Scratch::new("reader");
        let chunk = crate::user_fs::READ_CHUNK_BYTES;
        let path = scratch.file("clip.bin", &vec![7u8; 2 * chunk + 100]);

        let seen = std::cell::RefCell::new(Vec::new());
        let prepared = prepare_as_with_progress(
            &path,
            "clip.bin".to_owned(),
            Metadata::Keep,
            None,
            || {
                seen.borrow_mut().push(Seen::Opened);
                true
            },
            |n| {
                seen.borrow_mut().push(Seen::Bytes(n));
                true
            },
            || {
                seen.borrow_mut().push(Seen::Decoding);
                true
            },
        )
        .unwrap();
        assert_eq!(prepared.bytes.len(), 2 * chunk + 100);
        assert_eq!(
            seen.take(),
            vec![
                Seen::Opened,
                Seen::Bytes(chunk),
                Seen::Bytes(chunk),
                Seen::Bytes(100),
                Seen::Decoding
            ]
        );

        // Told to stop after the first chunk: nothing more is read or decoded.
        let stopped = prepare_as_with_progress(
            &path,
            "clip.bin".to_owned(),
            Metadata::Keep,
            None,
            || {
                seen.borrow_mut().push(Seen::Opened);
                true
            },
            |n| {
                seen.borrow_mut().push(Seen::Bytes(n));
                false
            },
            || {
                seen.borrow_mut().push(Seen::Decoding);
                true
            },
        );
        assert!(stopped.is_err());
        assert_eq!(seen.take(), vec![Seen::Opened, Seen::Bytes(chunk)]);

        // Told to stop once open: nothing is read.
        let stopped = prepare_as_with_progress(
            &path,
            "clip.bin".to_owned(),
            Metadata::Keep,
            None,
            || false,
            |n| {
                seen.borrow_mut().push(Seen::Bytes(n));
                true
            },
            || true,
        );
        assert!(stopped.is_err());
        assert!(seen.take().is_empty());
    }

    /// The avatar field's check reads the picture's start only, however large the file:
    /// the whole is read once, by the worker, when it is sent.
    #[test]
    fn the_avatar_check_reads_only_the_start_of_a_picture() {
        struct Counted<'a> {
            data: &'a [u8],
            at: usize,
        }
        impl Read for Counted<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let rest = self.data.get(self.at..).unwrap_or_default();
                let n = rest.len().min(buf.len());
                buf[..n].copy_from_slice(&rest[..n]);
                self.at += n;
                Ok(n)
            }
        }
        let mut big = crate::upload::tests::png(64, 48);
        big.resize(8 * 1024 * 1024, 0);
        let mut reader = Counted { data: &big, at: 0 };
        assert_eq!(
            avatar_header("big.png", &mut reader, big.len() as u64),
            Ok(())
        );
        assert!(
            reader.at as u64 <= AVATAR_SNIFF_BYTES,
            "read {} bytes of the picture",
            reader.at
        );

        // On disk: a large picture passes on its start, once it is open; a large file
        // that is no picture, or a small damaged one, does not.
        let scratch = Scratch::new("avatar-start");
        let opened = std::cell::Cell::new(false);
        let path = scratch.file("photo.dat", &big);
        assert_eq!(
            avatar_header_check(&path, Some(16 * 1024 * 1024), || opened.set(true)),
            Ok(())
        );
        assert!(opened.get());
        let text = scratch.file("notes.png", &vec![b'a'; 200 * 1024]);
        assert_eq!(
            avatar_header_check(&text, None, || {}),
            Err("notes.png is not a supported image".to_owned())
        );
        let damaged = scratch.file("damaged.png", b"\x89PNG\r\n\x1a\nnot a picture at all");
        assert!(avatar_header_check(&damaged, None, || {}).is_err());
        // Over the server's limit, from its metadata alone.
        assert!(avatar_header_check(&path, Some(1024 * 1024), || {}).is_err());
        // A file that cannot be opened never says it was.
        let opened = std::cell::Cell::new(false);
        assert!(
            avatar_header_check(&scratch.0.join("missing.png"), None, || opened.set(true)).is_err()
        );
        assert!(!opened.get());
    }

    /// Before the first of several files goes each is looked at: a picture whole, any other
    /// file no further than its beginning; what cannot be read is told when it is sent.
    #[test]
    fn of_a_file_that_is_no_picture_only_the_beginning_is_looked_at() {
        use crate::picture_metadata::tests::full;

        let scratch = Scratch::new("metadata-looked");
        let read = |path: &Path| {
            let read = std::cell::Cell::new(0);
            let looked = can_be_cleaned(
                path,
                None,
                || true,
                |n| {
                    read.set(read.get() + n);
                    true
                },
                || true,
            );
            (looked, read.get())
        };
        let film = scratch.file("film.mkv", &vec![7; 1 << 20]);
        let (looked, length) = read(&film);
        assert_eq!(looked, Ok(()));
        assert!(length <= crate::user_fs::READ_CHUNK_BYTES, "{length}");
        // What follows a picture is a part of it here.
        let mut photo = full(image::ImageFormat::Jpeg, 6);
        photo.resize(1 << 20, 7);
        let path = scratch.file("photo.jpg", &photo);
        assert_eq!(read(&path), (Ok(()), 1 << 20));
        assert_eq!(read(&scratch.0.join("missing.heic")).0, Ok(()));
        // Whoever waited for it gave up.
        let given_up = can_be_cleaned(&path, None, || false, |_| true, || true);
        assert_eq!(given_up, Ok(()));
        // The work on what was read has a limit of its own, from when it begins.
        let begun = std::cell::Cell::new(0);
        let looked = can_be_cleaned(
            &path,
            None,
            || true,
            |_| begun.get() == 0,
            || {
                begun.set(begun.get() + 1);
                true
            },
        );
        assert_eq!((looked, begun.get()), (Ok(()), 1));
    }
}
