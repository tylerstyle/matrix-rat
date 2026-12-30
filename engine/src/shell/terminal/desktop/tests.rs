use super::base64;

/// A6-8: what opened a link is waited for once it ends, in a process group of its
/// own. Before, it was started and forgotten: each link opened left a zombie behind
/// for as long as the app ran (`becomes` below then waits in vain), and it shared
/// the app's group.
#[tokio::test]
async fn what_opened_a_link_is_waited_for_and_has_a_group_of_its_own() {
    let pid = crate::shell::terminal::open_with("sleep", "1").expect("it started");
    let pid = libc::pid_t::try_from(pid).unwrap();
    // SAFETY: a plain system call; the program runs for a second.
    assert_eq!(unsafe { libc::getpgid(pid) }, pid);
    assert!(
        crate::child::testing::becomes(pid, |state| state.is_none()).await,
        "it was waited for"
    );
    assert_eq!(
        crate::shell::terminal::open_with("/nonexistent/opener", "x"),
        None
    );
}

#[test]
fn base64_pads_correctly() {
    for (plain, encoded) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("ünï", "w7xuw68="),
    ] {
        assert_eq!(base64(plain.as_bytes()), encoded);
    }
}

/// When a session ends the app asks for the icon files of its desktop
/// notifications to go: the folder goes, and a file still waiting to be written
/// for that session is not written any more.
#[test]
fn the_end_of_a_session_clears_the_icon_files_of_notifications() {
    use crate::notify::NotifyIcon;
    let root = crate::notify::tests::TempDir::new("shell-notice-icons");
    let dir = root.0.join("icons");
    let cache = std::sync::Arc::new(crate::shell::terminal::icon_cache::IconCache::new(
        dir.clone(),
    ));
    let tile = NotifyIcon::Tile {
        ch: 'A',
        bg: [10, 20, 30],
        fg: [240, 240, 240],
    };
    let epoch = cache.epoch();
    assert!(cache.ensure_file(&tile, epoch).is_some());
    let crash_file = root.0.join("last-crash.txt");
    std::fs::write(&crash_file, "note").unwrap();
    let cleared = crate::shell::terminal::carry_out(
        vec![
            crate::app::OsRequest::ClearNoticeIcons,
            crate::app::OsRequest::ClearCrashNote,
        ],
        &cache,
        &crash_file,
    );
    assert_eq!(cleared, Some(true));
    assert!(!dir.exists());
    assert!(!crash_file.exists());
    // Failed clear (e.g. path is a directory) reports `Some(false)`.
    let bogus_dir = root.0.join("crash-is-dir");
    std::fs::create_dir_all(&bogus_dir).unwrap();
    assert_eq!(
        crate::shell::terminal::carry_out(
            vec![crate::app::OsRequest::ClearCrashNote],
            &cache,
            &bogus_dir,
        ),
        Some(false)
    );
    assert_eq!(cache.ensure_file(&tile, epoch), None);
    assert!(!dir.exists());
}
