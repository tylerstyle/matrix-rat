use crate::crash::{CrashPart, catch_unwind_sync, native, read_note_file};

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
