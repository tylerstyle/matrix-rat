use core::fmt::Write as _;

use super::{
    BuildInfo, CrashNote, CrashPart, StackBuf, format_note, format_note_with_where,
    format_utc_into, is_valid_build, is_valid_target, is_valid_version,
};
use crate::crash::{MAX_NOTE_READ_BYTES, MAX_NOTE_WRITE_BYTES, NOTE_HEADER};
use crate::platform::Platform;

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

#[cfg(not(target_family = "wasm"))]
#[test]
fn build_git_watches_head_reflog_and_packed_refs_for_normal_and_worktree_checkouts() {
    mod build_git {
        include!("../../../build_git.rs");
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
