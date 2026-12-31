//! What the page holds outside its shell, in a `thread_local!` or another `static`, and what
//! becomes of each when a session ends. A field of the shell cannot be forgotten there, for
//! `Shell::let_go_of_session` names them all and does not compile without; of a static the
//! compiler says nothing, so the test here looks for them in the files.

use std::path::Path;

/// What holds something of a chat, and the call in `shell/session.rs` that lets go of it.
const LET_GO: [(&str, &str); 4] = [
    // The addresses of the files that were saved.
    (
        "files_dom.rs PENDING_DOWNLOADS",
        "files_dom::let_go_of_downloads();",
    ),
    // The pictures that are being made smaller or encoded for sending.
    ("encode_dom.rs POOL", "crate::encode_dom::terminate();"),
    // Makes the tags of the notifications.
    (
        "notify_dom.rs NOTICE_KEY_STORE",
        "notify_dom::clear_notice_key_cache();",
    ),
    // What is being written. Not when the worker stopped the page, which then offers it.
    (
        "written.rs WRITTEN",
        "crate::written::on_session_end(event);",
    ),
];

/// What stays, whoever is logged in.
const STAYS: &[&str] = &[
    // What the browser can do.
    "decode_dom.rs RESIZE_SUPPORTED",
    "dom.rs KNOWN",
    // How many pictures are decoded at once: a number, and who waits for it.
    "decode_dom.rs FALLBACK_GATE",
    // What the page itself shows over the app, and what its buttons do.
    "dom.rs OVERLAY_BUTTON_HANDLER",
    "dom.rs OVERLAY_SECONDARY_HANDLER",
    "dom.rs SPLASH_HIDDEN",
    // Which tab has the login: of the browser's locks, and let go of there.
    "lock.rs GRANTED",
    "lock.rs ACTIVE_SESSION",
    "lock.rs STOP_HANDLER",
    "lock.rs STORAGE_SEQ",
    // Whom a click on a notification is told, and whether it can be.
    "notify_dom.rs ACTIVE_SHELL",
    "notify_dom.rs OWNERSHIP_PENDING",
    "notify_dom.rs WORKER_LISTENER_INSTALLED",
    // The step before in turning pushes on or off, for the next to wait for.
    "push_dom.rs LAST",
    // The service worker and newer versions of the app.
    "service_worker.rs LAST_ASKED",
    "service_worker.rs UPDATE",
    "service_worker.rs SHOWN",
    "service_worker.rs REGISTRATION",
    "service_worker.rs INITIAL_CONTROLLER",
    "service_worker.rs INITIAL_ACTIVE",
    "service_worker.rs FOLLOWED",
    "service_worker.rs ACTIVATING_WATCHED",
    "service_worker.rs BANNER_LISTENER",
    "service_worker.rs REGISTER_ALLOWED",
    "service_worker.rs REGISTERED",
    "service_worker.rs REGISTER_FAILED",
    // How the page ended.
    "shell.rs STOPPED",
    "start.rs PANICKED",
    "start.rs ENDED_WELL",
    // Only in a build that measures how fast pictures are drawn.
    "bench.rs SHELL",
    "bench.rs DRAW_MS",
    "bench.rs KEYS",
    "bench.rs PAYLOADS",
];

/// Each static of the files in `folder`, as "file NAME". Not those of the tests, which stand at the
/// end of a file, or in a `tests.rs` or a folder `tests` beside it.
fn statics(folder: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.file_stem().is_some_and(|name| name == "tests") {
            continue;
        }
        if path.is_dir() {
            statics(&path, found);
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let program = text.split("\n#[cfg(test)]\nmod ").next().unwrap();
        let file = path.file_name().unwrap().to_str().unwrap();
        found.extend(names(program).map(|name| format!("{file} {name}")));
    }
}

/// The names of the statics in `code`, whoever may use them.
fn names(code: &str) -> impl Iterator<Item = &str> {
    code.lines().filter_map(|line| {
        let line = line.trim_start();
        let line = match line.strip_prefix("pub") {
            Some(rest) if rest.starts_with('(') => rest.split_once(") ")?.1,
            Some(rest) => rest.trim_start(),
            None => line,
        };
        let line = line.strip_prefix("static ")?;
        let line = line.strip_prefix("mut ").unwrap_or(line);
        line.split_once(':').map(|(name, _)| name)
    })
}

/// If this fails for a new static: does it hold anything of a chat, or of who is logged in?
/// Then let go of it in `Shell::let_go_of_session`, and say here by which call.
#[test]
fn whatever_the_page_holds_outside_its_shell_is_let_go_of_or_stays_for_a_reason() {
    let mut found = Vec::new();
    statics(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    let mut named: Vec<&str> = LET_GO.iter().map(|(held, _)| *held).collect();
    named.extend(STAYS);
    named.sort_unstable();
    found.sort_unstable();
    assert_eq!(found, named);
}

#[test]
fn the_end_of_a_session_lets_go_of_what_is_said_here() {
    let code = include_str!("shell/session.rs");
    let ends = code.split_once("fn on_session_ended(").unwrap().1;
    let ends = ends.split_once("fn arm_write_fence(").unwrap().0;
    for (held, call) in LET_GO {
        assert!(ends.contains(call), "{held}");
    }
}

#[test]
fn a_static_is_found_however_it_is_declared() {
    let code = [
        "static A: u8 = 0;",
        "thread_local! {",
        "    static B: Cell<u8> = Cell::new(0);",
        "}",
        "pub(crate) static C: u8 = 0;",
        "pub static D: u8 = 0;",
        "// static E: u8",
        "let s: &'static str;",
        "static mut F: u8 = 0;",
        "public: u8,",
    ]
    .join("\n");
    assert_eq!(names(&code).collect::<Vec<_>>(), ["A", "B", "C", "D", "F"]);
}
