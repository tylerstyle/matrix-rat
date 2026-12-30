use super::*;

#[test]
fn build_info_current_produces_valid_ascii_fields_without_git() {
    let info = BuildInfo::current();
    assert!(
        is_valid_version(info.version),
        "version: {:?}",
        info.version
    );
    assert!(
        info.commit == "unknown" || {
            let hex = info.commit.strip_suffix("+dirty").unwrap_or(info.commit);
            (7..=40).contains(&hex.len())
                && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        },
        "commit: {:?}",
        info.commit
    );
    assert!(
        !info.profile.is_empty() && info.profile.is_ascii(),
        "profile: {:?}",
        info.profile
    );
    assert!(is_valid_target(info.target), "target: {:?}", info.target);
    let label = info.build_label();
    assert!(is_valid_build(&label), "build label: {label:?}");
    for forbidden in ["/home/", "/Users/", "/root/", "/nix/store/", "@"] {
        assert!(!label.contains(forbidden), "{forbidden} in {label}");
        assert!(!info.target.contains(forbidden), "{forbidden} in target");
    }
}

#[test]
fn place_strips_registry_git_checkouts_build_source_nix_store_and_home_paths() {
    assert_eq!(place("src/app.rs"), "src/app.rs");
    assert_eq!(place("engine/src/app.rs"), "engine/src/app.rs");
    assert_eq!(place("web/src/page.rs"), "web/src/page.rs");
    assert_eq!(
        place(
            "/home/alice/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ratatui-0.30.2/src/buffer.rs"
        ),
        "ratatui-0.30.2/src/buffer.rs"
    );
    assert_eq!(
        place(
            "/home/someone/.cargo/git/checkouts/ratzilla-7e2b124d88432e8b/2f6f7ef/src/backend/dom.rs"
        ),
        "ratzilla-7e2b124d88432e8b/2f6f7ef/src/backend/dom.rs"
    );
    assert_eq!(
        place("/build/source/engine/src/matrix/mod.rs"),
        "engine/src/matrix/mod.rs"
    );
    assert_eq!(place("/build/source/web/src/start.rs"), "web/src/start.rs");
    assert_eq!(place("/build/source/src/main.rs"), "src/main.rs");
    assert_eq!(
        place("/nix/store/0123456789abcdef-matrix-rat/engine/src/app.rs"),
        "engine/src/app.rs"
    );
    assert_eq!(
        place("/nix/store/012345-matrix-rat-1.7.0/web/src/shell.rs"),
        "web/src/shell.rs"
    );
    assert_eq!(place("/nix/store/012345-source/src/main.rs"), "src/main.rs");
    assert_eq!(
        place("/nix/store/012345-ratatui-0.30.2/src/buffer.rs"),
        "ratatui-0.30.2/src/buffer.rs"
    );
    assert_eq!(
        place("/nix/store/012345-vendor/matrix-sdk-0.20.0/src/client.rs"),
        "matrix-sdk-0.20.0/src/client.rs"
    );
    assert_eq!(
        place("/nix/store/012345-alice-secret/private/foo.rs"),
        "foo.rs"
    );
    assert_eq!(place("/home/alice/elsewhere/lib.rs"), "lib.rs");
    assert_eq!(place("/home/alice/secret/foo.rs"), "foo.rs");
    assert_eq!(
        place("/rustc/1234567890abcdef/library/core/src/panicking.rs"),
        "library/core/src/panicking.rs"
    );
    assert_eq!(place("../home/alice/secret.rs"), "secret.rs");
    assert_eq!(place(r"C:\Users\alice\secret\foo.rs"), "foo.rs");
    // Finding #15 & N2: build-script output paths and absolute paths with a higher
    // `/src/` (e.g. `~/src/<private-repo>/...`) must fall back to basename so private
    // repo names never leak, while `<crate>-<ver>/src/...` and `.../src/<file>` stay.
    assert_eq!(
        place("/home/alice/src/acme-client/target/release/build/x-1/out/gen.rs"),
        "gen.rs"
    );
    assert_eq!(
        place("/home/alice/src/acme-client/out/bindings.rs"),
        "bindings.rs"
    );
    assert_eq!(place("/home/alice/src/acme-client/lib.rs"), "lib.rs");
    assert_eq!(place("/home/alice/src/acme/benches/x.rs"), "x.rs");
    assert_eq!(place("/home/alice/my-repo/src/main.rs"), "src/main.rs");
    assert_eq!(
        place("/home/alice/vendor/ratatui-0.30.2/src/widgets/block.rs"),
        "ratatui-0.30.2/src/widgets/block.rs"
    );
    assert_eq!(place("target/debug/build/foo/out/gen.rs"), "gen.rs");
    assert_eq!(place(""), "unknown");
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn build_git_watches_head_reflog_and_packed_refs_for_normal_and_worktree_checkouts() {
    mod build_git {
        include!("../../build_git.rs");
    }

    let base = std::env::temp_dir().join(format!("mr-build-git-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);

    // 1. No `.git` (Nix build): empty watch list.
    let nix_src = base.join("nix-src");
    std::fs::create_dir_all(&nix_src).unwrap();
    assert!(build_git::watch_git_paths(&nix_src).is_empty());

    // 2. Normal checkout whose active branch ref is packed (no loose refs/heads/main).
    let normal = base.join("normal");
    let dot_git = normal.join(".git");
    std::fs::create_dir_all(dot_git.join("logs")).unwrap();
    std::fs::write(dot_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        dot_git.join("logs").join("HEAD"),
        "0000000 1111111 commit\n",
    )
    .unwrap();
    std::fs::write(
        dot_git.join("packed-refs"),
        "1111111111111111111111111111111111111111 refs/heads/main\n",
    )
    .unwrap();
    let watched = build_git::watch_git_paths(&normal);
    assert!(watched.contains(&dot_git.join("HEAD")), "{watched:?}");
    assert!(
        watched.contains(&dot_git.join("logs").join("HEAD")),
        "must watch logs/HEAD for packed refs: {watched:?}"
    );
    assert!(
        watched.contains(&dot_git.join("packed-refs")),
        "must watch packed-refs in normal checkouts: {watched:?}"
    );

    // 3. Linked git worktree with `commondir`.
    let wt = base.join("worktree");
    let wt_git = dot_git.join("worktrees").join("wt1");
    std::fs::create_dir_all(wt_git.join("logs")).unwrap();
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
    std::fs::write(wt_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();
    std::fs::write(wt_git.join("logs").join("HEAD"), "0000000 1111111 commit\n").unwrap();
    let wt_watched = build_git::watch_git_paths(&wt);
    assert!(wt_watched.contains(&wt_git.join("HEAD")), "{wt_watched:?}");
    assert!(
        wt_watched.contains(&wt_git.join("logs").join("HEAD")),
        "{wt_watched:?}"
    );
    assert!(
        wt_watched
            .iter()
            .any(|p| p.ends_with("packed-refs") && p.is_file()),
        "{wt_watched:?}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn utc_civil_date_math_matches_jiff_across_epoch_leaps_and_centuries() {
    let cases: &[(u64, &str)] = &[
        (0, "1970-01-01T00:00:00Z"),
        (951_868_799, "2000-02-29T23:59:59Z"),
        (1_700_000_000, "2023-11-14T22:13:20Z"),
        (1_709_210_096, "2024-02-29T12:34:56Z"),
        (1_797_430_925, "2026-12-16T14:22:05Z"),
        (4_107_542_400, "2100-03-01T00:00:00Z"),
    ];
    for &(secs, expected) in cases {
        let mut buf = StackBuf::<32>::new();
        format_utc_into(&mut buf, Some(secs));
        assert_eq!(buf.as_str(), expected, "secs={secs}");
        let jiff_ts = jiff::Timestamp::from_second(secs as i64).unwrap();
        assert_eq!(jiff_ts.to_string(), expected);
    }
    let mut unknown = StackBuf::<32>::new();
    format_utc_into(&mut unknown, None);
    assert_eq!(unknown.as_str(), "unknown");
}

#[test]
fn crash_note_roundtrip_enforces_schema_caps_and_strict_allowlist() {
    let text = format_note(
        Platform::Terminal,
        CrashPart::Ui,
        Some("717c556 (release)"),
        Some("x86_64-unknown-linux-gnu"),
        Some("/nix/store/deadbeef-matrix-rat/engine/src/ui/timeline.rs"),
        Some(412),
        Some(1_797_430_925),
    );
    assert!(text.len() <= MAX_NOTE_WRITE_BYTES, "len={}", text.len());
    let note = CrashNote::parse(&text).expect("valid note parses");
    assert_eq!(note.build, "717c556 (release)");
    assert_eq!(note.target, "x86_64-unknown-linux-gnu");
    assert_eq!(note.platform, Platform::Terminal);
    assert_eq!(note.part, CrashPart::Ui);
    assert_eq!(note.location, "engine/src/ui/timeline.rs:412");
    assert_eq!(note.when, "2026-12-16T14:22:05Z");
    assert_eq!(note.format(), text);

    // Browser JS trap kind without `:line` is also valid.
    let trap = format_note_with_where(
        Platform::Browser,
        CrashPart::JsTrap,
        Some("1.7.0+717c556"),
        Some("wasm32-unknown-unknown"),
        "wasm-oom-or-trap",
        Some(1_797_430_925),
    );
    let parsed = CrashNote::parse(&trap).expect("js trap note parses");
    assert_eq!(parsed.platform, Platform::Browser);
    assert_eq!(parsed.part, CrashPart::JsTrap);
    assert_eq!(parsed.location, "wasm-oom-or-trap");

    // Debug output never echoes location or build fields.
    let dbg = format!("{note:?}");
    assert!(!dbg.contains("timeline.rs"), "{dbg}");

    // Reject unknown fields, tampered paths, Matrix IDs, URLs, panic messages, oversize.
    let bad_cases = [
        // Extra field (e.g. raw panic message)
        format!("{text}message: secret body\n"),
        // Leading slash path in where
        text.replace("engine/src/ui/timeline.rs:412", "/home/alice/secret.rs:1"),
        // Matrix ID in where
        text.replace("engine/src/ui/timeline.rs:412", "@alice:example.org"),
        // URL in where
        text.replace("engine/src/ui/timeline.rs:412", "https://evil.example/a"),
        // Path traversal in where
        text.replace("engine/src/ui/timeline.rs:412", "../etc/passwd:1"),
        // Unknown part
        text.replace("part: ui", "part: custom-secret"),
        // Bad platform
        text.replace("platform: terminal", "platform: desktop"),
        // Bad timestamp
        text.replace("2026-12-16T14:22:05Z", "2026-99-99T99:99:99Z"),
        // Missing header
        text.replacen(NOTE_HEADER, "other header", 1),
        // Oversized > 1024 bytes
        format!("{text}{}", " ".repeat(MAX_NOTE_READ_BYTES)),
    ];
    for bad in bad_cases {
        assert_eq!(CrashNote::parse(&bad), None, "must reject: {bad:?}");
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn hook_action_keeps_background_ui_panics_silent_and_covers_all_modes() {
    use native::{HookAction, hook_action};
    assert_eq!(hook_action(CrashPart::Ui, true), HookAction::UiFatal);
    // A7-2: background panic in UI (including during `$EDITOR` / `Ctrl-Z` when
    // released) is ALWAYS UiBackground: zero restore, zero stdout/stderr.
    assert_eq!(hook_action(CrashPart::Ui, false), HookAction::UiBackground);
    assert_eq!(
        hook_action(CrashPart::Serve, true),
        HookAction::ProcessFatal
    );
    assert_eq!(
        hook_action(CrashPart::Serve, false),
        HookAction::DaemonBackground
    );
    assert_eq!(hook_action(CrashPart::Mcp, true), HookAction::ProcessFatal);
    assert_eq!(
        hook_action(CrashPart::Mcp, false),
        HookAction::DaemonBackground
    );
    assert_eq!(hook_action(CrashPart::Cli, true), HookAction::ProcessFatal);
    assert_eq!(
        hook_action(CrashPart::Doctor, true),
        HookAction::ProcessFatal
    );
    // PushGateway main thread is fatal; worker handler panics survive with dedicated wording.
    assert_eq!(
        hook_action(CrashPart::PushGateway, true),
        HookAction::ProcessFatal
    );
    assert_eq!(
        hook_action(CrashPart::PushGateway, false),
        HookAction::PushGatewayHandler
    );

    // `split_validated_location` only extracts sanitized `place:line` pairs for logging.
    assert_eq!(
        native::split_validated_location("engine/src/app.rs:42"),
        Some(("engine/src/app.rs", 42))
    );
    assert_eq!(native::split_validated_location("unknown"), None);
    assert_eq!(native::split_validated_location("not-a-line:abc"), None);
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn native_note_file_enforces_0600_refuses_symlinks_fifos_oversize_and_reports_remove_errors() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!(
        "mr-crash-file-{}-{}",
        std::process::id(),
        now_utc_secs().unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let file = dir.join("last-crash.txt");
    let target = dir.join("target-secret.txt");
    std::fs::write(&target, "DO NOT TOUCH").unwrap();

    // Finding #8: temp siblings include PID and separate hook vs worker writers.
    let (tmp_hook, tmp_worker) = native::note_tmp_names_for_test(&file).unwrap();
    let pid_str = std::process::id().to_string();
    assert!(tmp_hook.contains(&pid_str), "{tmp_hook}");
    assert!(tmp_worker.contains(&pid_str), "{tmp_worker}");
    assert_ne!(tmp_hook, tmp_worker);

    // Pre-plant symlinks at both `last-crash.txt` and the hook temp path.
    std::os::unix::fs::symlink(&target, &file).unwrap();
    std::os::unix::fs::symlink(&target, &tmp_hook).unwrap();
    // Reading a symlink must return None.
    assert!(read_note_file(&file).is_none());

    // Atomic write unlinks `.tmp` symlink and replaces `last-crash.txt` symlink without
    // modifying `target-secret.txt`, with mode `0600`.
    let text = format_note(
        Platform::Terminal,
        CrashPart::Ui,
        Some("717c556 (debug)"),
        Some("x86_64-unknown-linux-gnu"),
        Some("engine/src/app.rs"),
        Some(99),
        Some(1_797_430_925),
    );
    assert!(native::write_note_file_for_test(&file, text.as_bytes()));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "DO NOT TOUCH");
    let meta = std::fs::symlink_metadata(&file).unwrap();
    assert!(meta.is_file() && !meta.file_type().is_symlink());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);

    let parsed = read_note_file(&file).expect("valid written note reads back");
    assert_eq!(parsed.location, "engine/src/app.rs:99");

    // Oversized file is refused on read.
    std::fs::write(&file, format!("{text}{}", "x".repeat(MAX_NOTE_READ_BYTES))).unwrap();
    assert!(read_note_file(&file).is_none());

    // Remove cleans up the note, is idempotent on missing files, and sweeps stale
    // per-PID regular `.tmp` files while leaving symlinks and symlink targets untouched (N6).
    let stale_tmp = dir.join("last-crash.txt.99999.hook.tmp");
    let symlink_tmp = dir.join("last-crash.txt.88888.hook.tmp");
    std::fs::write(&stale_tmp, "orphaned").unwrap();
    std::os::unix::fs::symlink(&target, &symlink_tmp).unwrap();
    remove_note_file(&file).expect("remove existing file");
    assert!(!file.exists());
    assert!(!stale_tmp.exists(), "stale regular .tmp must be swept");
    assert!(
        std::fs::symlink_metadata(&symlink_tmp).is_ok(),
        "symlink .tmp must not be followed or unlinked by sweep"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "DO NOT TOUCH");
    let _ = std::fs::remove_file(&symlink_tmp);
    remove_note_file(&file).expect("remove already-missing file is Ok");

    // Finding #7: FIFO at `last-crash.txt` must return `None` immediately (`O_NONBLOCK`),
    // never blocking startup or `doctor`.
    let fifo = dir.join("fifo-crash.txt");
    let fifo_c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: `fifo_c` is a valid NUL-terminated path in our temp dir.
    let rc = unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo failed");
    assert!(
        read_note_file(&fifo).is_none(),
        "FIFO must be rejected non-blockingly"
    );
    let _ = std::fs::remove_file(&fifo);

    // Finding #6: `remove_note_file` returns `Err` when deletion fails (directory path
    // and read-only parent directory for non-root).
    let subdir = dir.join("is-a-dir");
    std::fs::create_dir_all(&subdir).unwrap();
    assert!(remove_note_file(&subdir).is_err());

    // SAFETY: `geteuid()` is always safe to call.
    if unsafe { libc::geteuid() } != 0 {
        let ro_dir = dir.join("ro");
        std::fs::create_dir_all(&ro_dir).unwrap();
        let ro_file = ro_dir.join("last-crash.txt");
        assert!(native::write_note_file_for_test(&ro_file, text.as_bytes()));
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(
            remove_note_file(&ro_file).is_err(),
            "failed delete in read-only directory must return Err"
        );
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    // Finding #8 & #23: concurrent writers with distinct per-process temp tags never
    // corrupt the target file and leave zero temp files behind.
    let conc_dir = dir.join("concurrent");
    std::fs::create_dir_all(&conc_dir).unwrap();
    let conc_file = conc_dir.join("last-crash.txt");
    let mut threads = Vec::new();
    for tid in 0u32..8 {
        let p = conc_file.clone();
        threads.push(std::thread::spawn(move || {
            let note = format_note(
                Platform::Terminal,
                CrashPart::Mcp,
                Some("717c556 (debug)"),
                Some("x86_64-unknown-linux-gnu"),
                Some("engine/src/app.rs"),
                Some(100 + tid),
                Some(1_797_430_925 + u64::from(tid)),
            );
            for iter in 0u32..25 {
                let tag = format!("pid{tid}-{iter}");
                assert!(native::write_note_file_with_tag_for_test(
                    &p,
                    &tag,
                    note.as_bytes()
                ));
            }
        }));
    }
    for t in threads {
        t.join().unwrap();
    }
    let final_note = read_note_file(&conc_file).expect("final concurrent note must be valid");
    assert!(final_note.location.starts_with("engine/src/app.rs:10"));
    let leftover_tmps: Vec<_> = std::fs::read_dir(&conc_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(
        leftover_tmps.is_empty(),
        "leftover temp files: {leftover_tmps:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn worker_panic_slot_protects_supervised_uncaught_panic_from_caught_and_unsupervised_panics() {
    let dir = std::env::temp_dir().join(format!("mr-crash-slot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("last-crash.txt");

    native::clear_worker_slot_for_test();

    // 1. Caught panic via `catch_unwind_sync` suppresses slot writes completely.
    let caught = catch_unwind_sync(|| {
        native::stash_worker_panic_for_test(
            Some("/nix/store/abc-matrix-rat/engine/src/matrix/paging.rs"),
            Some(162),
            Some(1_797_430_925),
            false,
        );
        panic!("simulated #5416");
    });
    assert!(caught.is_err());
    assert!(
        native::worker_slot_is_empty_for_test(),
        "caught unwind must leave WORKER_PANIC_SLOT empty"
    );

    // 2. Unsupervised background panic followed by supervised worker panic: the
    //    supervised panic overwrites the unsupervised one (N3), and subsequent caught
    //    or unsupervised panics CANNOT overwrite the supervised slot.
    native::stash_worker_panic_for_test(
        Some("/build/source/engine/src/portal.rs"),
        Some(55),
        Some(1_797_430_929),
        false,
    );
    assert!(!native::worker_slot_is_empty_for_test());
    assert!(!native::worker_slot_is_supervised_for_test());
    native::stash_worker_panic_for_test(
        Some("/build/source/engine/src/matrix/mod.rs"),
        Some(2500),
        Some(1_797_430_930),
        true,
    );
    assert!(native::worker_slot_is_supervised_for_test());
    let caught_after = catch_unwind_sync(|| {
        native::stash_worker_panic_for_test(
            Some("/nix/store/abc-matrix-rat/engine/src/matrix/paging.rs"),
            Some(162),
            Some(1_797_430_931),
            true,
        );
    });
    assert!(caught_after.is_ok());
    // Unsupervised background thread panic also cannot clobber the supervised slot.
    native::stash_worker_panic_for_test(
        Some("/build/source/engine/src/portal.rs"),
        Some(77),
        Some(1_797_430_932),
        false,
    );

    assert!(native::record_worker_panic_to(&file, CrashPart::Worker));
    let note = read_note_file(&file).expect("worker crash note written");
    assert_eq!(note.part, CrashPart::Worker);
    assert_eq!(note.location, "engine/src/matrix/mod.rs:2500");
    assert_eq!(note.when, "2026-12-16T14:22:10Z");
    assert!(native::worker_slot_is_empty_for_test());

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(not(target_family = "wasm"))]
#[inline(never)]
fn child_trigger_first_panic(canary: &str) -> ! {
    panic!("{canary}");
}

#[cfg(not(target_family = "wasm"))]
#[inline(never)]
fn child_trigger_caught_paging_panic(canary: &str) -> ! {
    panic!("{canary}");
}

#[cfg(not(target_family = "wasm"))]
#[inline(never)]
fn child_trigger_uncaught_worker_panic(canary: &str) -> ! {
    panic!("{canary}");
}

#[cfg(not(target_family = "wasm"))]
#[inline(never)]
fn child_trigger_unsupervised_bg_panic(canary: &str) -> ! {
    panic!("{canary}");
}

/// Subprocess helper invoked by `panic_hook_redacts_payloads_across_all_modes`.
#[cfg(not(target_family = "wasm"))]
#[test]
fn child_panic_helper() {
    let Ok(mode) = std::env::var("MR_CRASH_CHILD_MODE") else {
        return;
    };
    let dir =
        std::path::PathBuf::from(std::env::var("MR_CRASH_CHILD_DIR").expect("MR_CRASH_CHILD_DIR"));
    let paths = crate::paths::Paths {
        config_dir: dir.join("config"),
        data_dir: dir.join("data"),
        log_dir: dir.join("log"),
        runtime_dir: dir.join("run"),
        profile: "test".to_owned(),
    };
    let canary = "CANARY_SECRET_BODY @alice:secret.org /home/alice/private.key";

    match mode.as_str() {
        "ui" => {
            std::fs::create_dir_all(&paths.log_dir).unwrap();
            install_panic_hook(CrashPart::Ui);
            set_note_path(&paths);
            let _guard = crate::logging::init(&paths).unwrap();
            panic!("{canary}");
        }
        "serve" => {
            std::fs::create_dir_all(&paths.log_dir).unwrap();
            install_panic_hook(CrashPart::Serve);
            set_note_path(&paths);
            let _guard = crate::logging::init(&paths).unwrap();
            panic!("{canary}");
        }
        "mcp" => {
            std::fs::create_dir_all(&paths.log_dir).unwrap();
            install_panic_hook(CrashPart::Mcp);
            set_note_path(&paths);
            panic!("{canary}");
        }
        "mcp-bg" => {
            std::fs::create_dir_all(&paths.log_dir).unwrap();
            install_panic_hook(CrashPart::Mcp);
            set_note_path(&paths);
            let handle = std::thread::spawn(move || {
                panic!("{canary}");
            });
            let _ = handle.join();
        }
        "doctor-reinstall" => {
            // Finding #11: second `install_panic_hook(Ui)` (as `TerminalGuard::enter`
            // does during `doctor`) must NOT overwrite `CrashPart::Doctor`.
            std::fs::create_dir_all(&paths.log_dir).unwrap();
            install_panic_hook(CrashPart::Doctor);
            install_panic_hook(CrashPart::Ui);
            assert_eq!(native::active_part(), CrashPart::Doctor);
            set_note_path(&paths);
            panic!("{canary}");
        }
        "nested-drop" => {
            // Finding #3: a second panic inside a `Drop` destructor during unwinding
            // (and Rust's subsequent cleanup abort) must NOT overwrite the first panic's
            // crash note or emit duplicate stderr lines.
            struct PanickingDrop(&'static str);
            impl Drop for PanickingDrop {
                fn drop(&mut self) {
                    panic!("secondary drop panic {}", self.0);
                }
            }
            std::fs::create_dir_all(&paths.log_dir).unwrap();
            install_panic_hook(CrashPart::Ui);
            set_note_path(&paths);
            let _guard = PanickingDrop(canary);
            child_trigger_first_panic(canary);
        }
        "restore-aborts" => {
            // Finding #9: discriminating test proving `last-crash.txt` is written
            // BEFORE `restore()` runs. If `restore()` aborts/exits immediately (exit 77),
            // the note file must already be durably renamed on disk.
            fn abort_in_restore() {
                // SAFETY: `_exit` terminates immediately without further writes.
                unsafe { libc::_exit(77) };
            }
            std::fs::create_dir_all(&paths.log_dir).unwrap();
            install_panic_hook(CrashPart::Ui);
            set_note_path(&paths);
            native::set_restore_override_for_test(abort_in_restore);
            child_trigger_first_panic(canary);
        }
        "mcp-survivable-then-fatal" => {
            // Terminal N1: on `mcp`'s `current_thread` runtime, a panic inside a
            // spawned `JoinSet` task wrapped in `scope_survivable_task` (or a caught
            // `catch_unwind_sync`) runs on the interface thread, MUST NOT write
            // `last-crash.txt` or latch `FATAL_PANIC_RECORDED`, so a subsequent real
            // fatal panic still writes its own location to `last-crash.txt`.
            std::fs::create_dir_all(&paths.log_dir).unwrap();
            install_panic_hook(CrashPart::Mcp);
            set_note_path(&paths);
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let mut calls: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
                calls.spawn(scope_survivable_task(async move {
                    child_trigger_caught_paging_panic(canary);
                }));
                let joined = calls.join_next().await.expect("task completed");
                assert!(joined.unwrap_err().is_panic());
                assert!(
                    !paths.crash_note_file().exists(),
                    "survived MCP JoinSet task must not write last-crash.txt"
                );
                let caught = catch_unwind_sync(|| {
                    child_trigger_caught_paging_panic(canary);
                });
                assert!(caught.is_err());
                assert!(
                    !paths.crash_note_file().exists(),
                    "caught main-thread unwind must not write last-crash.txt"
                );
            });
            // Now trigger the real fatal panic on the main thread.
            child_trigger_first_panic(canary);
        }
        "tls-teardown" => {
            // Finding #12: trigger a panic inside a `pthread_key_create` destructor
            // deferred to pass 2 of `PTHREAD_DESTRUCTOR_ITERATIONS`, after std's TLS
            // guard key has completed `std::rt::thread_cleanup()` -> `drop_current()`
            // in pass 1 (regardless of pthread key index order). Under the old hook,
            // `std::thread::current()` panicked inside the hook ("panicked while
            // processing panic") and wrote no note; our hook uses `try_with` +
            // `pthread_self()` fallback and writes the sanitized note cleanly.
            static TLS_MARKER: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
            static PTHREAD_KEY: std::sync::OnceLock<libc::pthread_key_t> =
                std::sync::OnceLock::new();
            static PASS_1: u8 = 1;
            static PASS_2: u8 = 2;
            struct DummyTlsDrop;
            impl Drop for DummyTlsDrop {
                fn drop(&mut self) {}
            }
            thread_local! {
                static PRIME_STD_TLS_GUARD: std::cell::RefCell<Option<DummyTlsDrop>> =
                    const { std::cell::RefCell::new(None) };
            }
            extern "C" fn after_std_tls_dtor(val: *mut libc::c_void) {
                if std::ptr::eq(val.cast::<u8>(), &raw const PASS_1) {
                    // Pass 1: re-arm for pass 2 so std's `DTORS` guard key is
                    // guaranteed to have run `drop_current()` before we panic.
                    if let Some(&key) = PTHREAD_KEY.get() {
                        // SAFETY: `key` was created by `pthread_key_create` and `PASS_2`
                        // is a valid non-null static sentinel.
                        unsafe {
                            libc::pthread_setspecific(
                                key,
                                (&raw const PASS_2).cast_mut().cast::<libc::c_void>(),
                            );
                        }
                    }
                    return;
                }
                if let Some(marker) = TLS_MARKER.get() {
                    let drop_tls_gone = PRIME_STD_TLS_GUARD.try_with(|_| ()).is_err();
                    let std_current_gone = catch_unwind_sync(|| {
                        let _ = std::thread::current();
                    })
                    .is_err();
                    let line = format!(
                        "drop_tls_gone={},std_current_gone={}",
                        u8::from(drop_tls_gone),
                        u8::from(std_current_gone),
                    );
                    let _ = std::fs::write(marker, line);
                }
                panic!("CANARY_SECRET_BODY pthread_key dtor");
            }
            std::fs::create_dir_all(&paths.log_dir).unwrap();
            let _ = TLS_MARKER.set(dir.join("tls-marker.txt"));
            install_panic_hook(CrashPart::Cli);
            set_note_path(&paths);
            let handle = std::thread::spawn(|| {
                let _ = std::thread::current();
                PRIME_STD_TLS_GUARD.with(|s| *s.borrow_mut() = Some(DummyTlsDrop));
                let mut key: libc::pthread_key_t = 0;
                // SAFETY: valid pointer to `key` and C-ABI destructor fn.
                let rc = unsafe { libc::pthread_key_create(&mut key, Some(after_std_tls_dtor)) };
                assert_eq!(rc, 0, "pthread_key_create failed");
                let _ = PTHREAD_KEY.set(key);
                // SAFETY: non-null static sentinel causes glibc to invoke pass 1 on exit.
                let rc = unsafe {
                    libc::pthread_setspecific(
                        key,
                        (&raw const PASS_1).cast_mut().cast::<libc::c_void>(),
                    )
                };
                assert_eq!(rc, 0, "pthread_setspecific failed");
            });
            let _ = handle.join();
        }
        "raw-panic-optin" => {
            // Finding #13: opt-in `MATRIX_RAT_RAW_PANIC=1` chains the default hook.
            std::fs::create_dir_all(&paths.log_dir).unwrap();
            install_panic_hook(CrashPart::Cli);
            set_note_path(&paths);
            child_trigger_first_panic(canary);
        }
        "push-gateway" => {
            install_panic_hook(CrashPart::PushGateway);
            let _ = crate::logging::init_stderr();
            // Panic on a background worker thread (like an axum request handler).
            let handle = std::thread::spawn(move || {
                panic!("{canary}");
            });
            let _ = handle.join();
        }
        "ui-bg-editor" => {
            std::fs::create_dir_all(&paths.log_dir).unwrap();
            install_panic_hook(CrashPart::Ui);
            set_note_path(&paths);
            let _guard = crate::logging::init(&paths).unwrap();
            // Terminal is released (e.g. `$EDITOR` or `Ctrl-Z`): background panic must
            // write ZERO bytes to stdout/stderr and write NO crash note on its own.
            let handle = std::thread::spawn(move || {
                let _ = catch_unwind_sync(|| {
                    child_trigger_caught_paging_panic(canary);
                });
            });
            handle.join().unwrap();
        }
        "worker-supervisor" => {
            // Finding #14 & #23: distinguish caught `#5416` location vs uncaught worker
            // location by exact line number, including a caught panic occurring *after*
            // the uncaught worker panic before `record_worker_panic()` runs.
            std::fs::create_dir_all(&paths.log_dir).unwrap();
            install_panic_hook(CrashPart::Ui);
            set_note_path(&paths);
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                // 1. Caught `#5416` panic via `catch_unwind_future` -> no note, empty slot.
                let caught = rt.spawn(async move {
                    let res = catch_unwind_future(async move {
                        child_trigger_caught_paging_panic(canary);
                    })
                    .await;
                    assert!(res.is_err());
                });
                caught.await.unwrap();
                assert!(!paths.crash_note_file().exists());
                assert!(native::worker_slot_is_empty_for_test());

                // 2. Finding #14 / N3: an UNSUPERVISED background thread panics FIRST
                //    (un-drained), setting `supervised = false`. Then a SUPERVISED worker
                //    task panics inside `supervise_worker_task`, which MUST overwrite the
                //    unsupervised slot and mark `supervised = true`!
                let early_bg = std::thread::spawn(move || {
                    child_trigger_unsupervised_bg_panic(canary);
                });
                assert!(early_bg.join().is_err());
                assert!(!native::worker_slot_is_empty_for_test());
                assert!(!native::worker_slot_is_supervised_for_test());

                let uncaught = rt.spawn(supervise_worker_task(async move {
                    child_trigger_uncaught_worker_panic(canary);
                }));
                let join_err = uncaught.await.unwrap_err();
                assert!(join_err.is_panic());
                assert!(
                    native::worker_slot_is_supervised_for_test(),
                    "supervise_worker_task must publish with supervised = true"
                );

                // 3. Another caught `#5416` panic *after* the uncaught worker panic,
                //    before the supervisor calls `record_worker_panic()`: must NOT
                //    clobber the uncaught worker panic's exact line!
                let caught_after = rt.spawn(async move {
                    let res = catch_unwind_future(async move {
                        child_trigger_caught_paging_panic(canary);
                    })
                    .await;
                    assert!(res.is_err());
                });
                caught_after.await.unwrap();

                // 4. Unsupervised background thread panic after supervised worker panic:
                //    must NOT clobber the supervised worker panic either!
                let other_bg = std::thread::spawn(move || {
                    child_trigger_unsupervised_bg_panic(canary);
                });
                assert!(other_bg.join().is_err());

                assert!(record_worker_panic());
            });
        }
        other => panic!("unknown mode: {other}"),
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn panic_hook_redacts_payloads_across_all_modes() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let exe = std::env::current_exe().expect("test binary path");
    let run_child_env = |mode: &str, dir: &std::path::Path, extra_env: &[(&str, &str)]| {
        let mut cmd = Command::new(&exe);
        cmd.args(["--exact", "crash::tests::child_panic_helper", "--nocapture"])
            .env("MR_CRASH_CHILD_MODE", mode)
            .env("MR_CRASH_CHILD_DIR", dir)
            .env_remove(RAW_PANIC_ENV);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.output().expect("spawn child test")
    };
    let run_child = |mode: &str, dir: &std::path::Path| run_child_env(mode, dir, &[]);

    let forbidden = [
        "CANARY_SECRET_BODY",
        "@alice",
        "secret.org",
        "/home/alice",
        "private.key",
    ];

    // 1. UI, Serve, MCP, Doctor (after second install_panic_hook(Ui)):
    //    sanitized stderr, sanitized log, 0600 last-crash.txt, zero canary.
    for (mode, expected_part) in [
        ("ui", CrashPart::Ui),
        ("serve", CrashPart::Serve),
        ("mcp", CrashPart::Mcp),
        ("doctor-reinstall", CrashPart::Doctor),
    ] {
        let dir =
            std::env::temp_dir().join(format!("mr-crash-child-{mode}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = run_child(mode, &dir);
        assert!(
            !out.status.success(),
            "{mode} should exit non-zero on panic"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("engine/src/crash/tests.rs:"),
            "{mode} stderr missing sanitized place: {stderr}"
        );
        for secret in forbidden {
            assert!(
                !stderr.contains(secret),
                "{mode} stderr leaked {secret}: {stderr}"
            );
        }
        if mode == "mcp" {
            let stdout = String::from_utf8_lossy(&out.stdout);
            for secret in forbidden {
                assert!(!stdout.contains(secret), "mcp stdout leaked {secret}");
            }
        }
        let note_path = dir.join("log").join("last-crash.txt");
        let meta = std::fs::symlink_metadata(&note_path)
            .unwrap_or_else(|e| panic!("{mode} missing last-crash.txt: {e}"));
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let raw_note = std::fs::read_to_string(&note_path).unwrap();
        for secret in forbidden {
            assert!(!raw_note.contains(secret), "{mode} note leaked {secret}");
        }
        let parsed = read_note_file(&note_path).expect("valid crash note");
        assert_eq!(parsed.part, expected_part);
        assert!(
            parsed.location.starts_with("engine/src/crash/tests.rs:"),
            "{mode} location: {}",
            parsed.location
        );
        for entry in std::fs::read_dir(dir.join("log")).unwrap().flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with("matrix-rat.log")
            {
                let log = std::fs::read_to_string(entry.path()).unwrap();
                for secret in forbidden {
                    assert!(!log.contains(secret), "{mode} log leaked {secret}: {log}");
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 2. Finding #3: Nested panic inside Drop during unwinding — FIRST panic wins
    //    (both in `last-crash.txt` and single stderr banner).
    {
        let dir =
            std::env::temp_dir().join(format!("mr-crash-child-nested-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = run_child("nested-drop", &dir);
        assert!(!out.status.success());
        let expected_line =
            line_of_fn_panic_in_source(include_str!("tests.rs"), "fn child_trigger_first_panic");
        let expected_loc = format!("engine/src/crash/tests.rs:{expected_line}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            stderr.matches("matrix-rat stopped unexpectedly").count(),
            1,
            "nested panic must emit only ONE banner: {stderr}"
        );
        assert!(
            stderr.contains(&expected_loc),
            "stderr must report first panic ({expected_loc}): {stderr}"
        );
        for secret in forbidden {
            assert!(!stderr.contains(secret), "nested stderr leaked {secret}");
        }
        let parsed =
            read_note_file(&dir.join("log").join("last-crash.txt")).expect("nested crash note");
        assert_eq!(
            parsed.location, expected_loc,
            "first panic must win in last-crash.txt"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 3. Finding #12: Panic inside a post-std `pthread_key_create` destructor (after
    //    `drop_current()` has torn down Rust TLS) does not double-panic on
    //    `std::thread::current()`, writes sanitized crash note with zero canary.
    {
        let dir = std::env::temp_dir().join(format!("mr-crash-child-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = run_child("tls-teardown", &dir);
        assert!(!out.status.success(), "pthread_key dtor aborts after hook");
        let marker = std::fs::read_to_string(dir.join("tls-marker.txt"))
            .expect("pthread_key destructor ran");
        assert_eq!(
            marker, "drop_tls_gone=1,std_current_gone=1",
            "destructor must execute AFTER Rust Drop-TLS and std::thread::current() are torn down"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("engine/src/crash/tests.rs:"),
            "tls teardown stderr missing sanitized place: {stderr}"
        );
        assert!(
            !stderr.contains("panicked while processing panic"),
            "hook must not double-panic after TLS teardown: {stderr}"
        );
        for secret in forbidden {
            assert!(!stderr.contains(secret), "tls stderr leaked {secret}");
        }
        let parsed =
            read_note_file(&dir.join("log").join("last-crash.txt")).expect("tls crash note");
        assert_eq!(parsed.part, CrashPart::Cli);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 3b. Finding #9: discriminating test — if `restore()` aborts immediately (exit 77),
    //     `last-crash.txt` MUST already be durably written before `restore()` ran.
    {
        let dir =
            std::env::temp_dir().join(format!("mr-crash-child-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = run_child("restore-aborts", &dir);
        assert_eq!(
            out.status.code(),
            Some(77),
            "expected _exit(77) inside restore override: {out:?}"
        );
        let parsed = read_note_file(&dir.join("log").join("last-crash.txt"))
            .expect("last-crash.txt must already exist before restore() runs");
        let first_line =
            line_of_fn_panic_in_source(include_str!("tests.rs"), "fn child_trigger_first_panic");
        assert_eq!(parsed.part, CrashPart::Ui);
        assert_eq!(
            parsed.location,
            format!("engine/src/crash/tests.rs:{first_line}")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 3c. Terminal N1: survived MCP JoinSet task panic + caught main-thread unwind do NOT
    //     write `last-crash.txt` or latch `FATAL_PANIC_RECORDED`; a subsequent real fatal
    //     panic writes its own exact line.
    {
        let dir = std::env::temp_dir().join(format!("mr-crash-child-mcpn1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = run_child("mcp-survivable-then-fatal", &dir);
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("matrix-rat background task panicked"),
            "survived MCP task must print background warning: {stderr}"
        );
        assert_eq!(
            stderr.matches("matrix-rat stopped unexpectedly").count(),
            1,
            "only the real fatal panic prints stopped unexpectedly: {stderr}"
        );
        for secret in forbidden {
            assert!(!stderr.contains(secret), "mcp-n1 stderr leaked {secret}");
        }
        let parsed = read_note_file(&dir.join("log").join("last-crash.txt"))
            .expect("fatal panic after survived task must write last-crash.txt");
        let fatal_line =
            line_of_fn_panic_in_source(include_str!("tests.rs"), "fn child_trigger_first_panic");
        assert_eq!(parsed.part, CrashPart::Mcp);
        assert_eq!(
            parsed.location,
            format!("engine/src/crash/tests.rs:{fatal_line}"),
            "last-crash.txt must hold the SECOND (fatal) location, not the survived task's"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 4. Finding #13: MCP background thread panic prints sanitized stderr line, zero stdout
    //    leak, zero canary.
    {
        let dir = std::env::temp_dir().join(format!("mr-crash-child-mcpbg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = run_child("mcp-bg", &dir);
        assert!(out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("matrix-rat background task panicked (engine/src/crash/tests.rs:"),
            "mcp background panic missing sanitized stderr line: {stderr}"
        );
        for secret in forbidden {
            assert!(!stderr.contains(secret), "mcp-bg stderr leaked {secret}");
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        for secret in forbidden {
            assert!(!stdout.contains(secret), "mcp-bg stdout leaked {secret}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 5. Finding #13: PushGateway survived handler panic uses survived-handler wording
    //    (never "stopped unexpectedly"), zero canary, NO crash file.
    {
        let dir = std::env::temp_dir().join(format!("mr-crash-child-pg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = run_child("push-gateway", &dir);
        assert!(out.status.success(), "push-gateway helper caught join");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("matrix-rat push-gateway handler panicked (engine/src/crash/tests.rs:"),
            "push-gateway stderr missing handler wording: {stderr}"
        );
        assert!(
            !stderr.contains("stopped unexpectedly"),
            "survived handler panic must not claim server stopped: {stderr}"
        );
        for secret in forbidden {
            assert!(
                !stderr.contains(secret),
                "push-gateway stderr leaked {secret}: {stderr}"
            );
        }
        assert!(
            !dir.join("log").exists(),
            "push-gateway must write no files"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 6. Finding #13: Opt-in `MATRIX_RAT_RAW_PANIC=1` chains Rust's default hook (for
    //    developer debugging / RUST_BACKTRACE), whereas default OFF redacts it.
    {
        let dir = std::env::temp_dir().join(format!("mr-crash-child-raw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = run_child_env("raw-panic-optin", &dir, &[(RAW_PANIC_ENV, "1")]);
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("matrix-rat stopped unexpectedly (engine/src/crash/tests.rs:"),
            "{stderr}"
        );
        assert!(
            stderr.contains("CANARY_SECRET_BODY"),
            "MATRIX_RAT_RAW_PANIC=1 should chain default hook: {stderr}"
        );
        // The local crash note itself MUST STILL remain strictly redacted!
        let raw_note = std::fs::read_to_string(dir.join("log").join("last-crash.txt")).unwrap();
        for secret in forbidden {
            assert!(
                !raw_note.contains(secret),
                "crash note must stay redacted even under MATRIX_RAT_RAW_PANIC=1"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 7. Background panic while `$EDITOR` is active (A7-2): zero stderr, zero note file.
    {
        let dir = std::env::temp_dir().join(format!("mr-crash-child-bg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = run_child("ui-bg-editor", &dir);
        assert!(out.status.success(), "ui-bg-editor failed: {:?}", out);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.is_empty(),
            "background UI panic wrote to stderr during $EDITOR: {stderr:?}"
        );
        assert!(
            !dir.join("log").join("last-crash.txt").exists(),
            "caught background panic must not write last-crash.txt"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 8. Finding #14 & #23: Worker supervisor P6 — caught `#5416` panic (before OR after
    //    the uncaught panic) AND unsupervised background panics cannot clobber the
    //    supervised worker's exact uncaught location.
    {
        let dir =
            std::env::temp_dir().join(format!("mr-crash-child-worker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = run_child("worker-supervisor", &dir);
        assert!(out.status.success(), "worker-supervisor failed: {:?}", out);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.is_empty(),
            "worker panic must stay silent on stderr: {stderr:?}"
        );
        let note_path = dir.join("log").join("last-crash.txt");
        let parsed = read_note_file(&note_path).expect("supervisor wrote worker note");
        assert_eq!(parsed.part, CrashPart::Worker);
        // Verify exact line of `child_trigger_uncaught_worker_panic`, NOT the line of
        // `child_trigger_caught_paging_panic`.
        let uncaught_fn_line = line_of_fn_panic_in_source(
            include_str!("tests.rs"),
            "fn child_trigger_uncaught_worker_panic",
        );
        let caught_fn_line = line_of_fn_panic_in_source(
            include_str!("tests.rs"),
            "fn child_trigger_caught_paging_panic",
        );
        assert_ne!(uncaught_fn_line, caught_fn_line);
        assert_eq!(
            parsed.location,
            format!("engine/src/crash/tests.rs:{uncaught_fn_line}"),
            "must record exact uncaught worker line, not caught paging line ({caught_fn_line})"
        );
        let raw = std::fs::read_to_string(&note_path).unwrap();
        for secret in forbidden {
            assert!(!raw.contains(secret), "worker note leaked {secret}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(not(target_family = "wasm"))]
fn line_of_fn_panic_in_source(src: &str, fn_sig: &str) -> usize {
    let mut saw_fn = false;
    for (idx, line) in src.lines().enumerate() {
        if line.contains(fn_sig) {
            saw_fn = true;
        } else if saw_fn && line.contains("panic!(") {
            return idx + 1;
        }
    }
    panic!("could not locate panic! inside {fn_sig}");
}
