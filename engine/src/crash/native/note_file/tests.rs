use crate::crash::{
    CrashPart, MAX_NOTE_READ_BYTES, format_note, native, now_utc_secs, read_note_file,
    remove_note_file,
};
use crate::platform::Platform;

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
