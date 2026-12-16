//! Offline-safe build metadata for crash notes and `doctor`.
//!
//! Emits three compile-time environment variables with strict allowlisted ASCII values
//! (never host paths, hostnames, or raw git errors):
//! - `MATRIX_RAT_BUILD_COMMIT`: validated `MATRIX_RAT_BUILD_COMMIT` env override
//!   (`^[0-9a-f]{7,40}(\+dirty)?$`), else `git rev-parse --short=7 HEAD` when `.git` is
//!   present, else `"unknown"` (e.g. Nix builds without `.git`).
//! - `MATRIX_RAT_BUILD_PROFILE`: validated Cargo `PROFILE` (e.g. `"release"`, `"debug"`).
//! - `MATRIX_RAT_TARGET`: validated Cargo `TARGET` triple.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=MATRIX_RAT_BUILD_COMMIT");

    let repo_root = env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .and_then(|dir| dir.parent().map(Path::to_path_buf));

    if let Some(root) = repo_root.as_deref() {
        watch_git_head(root);
    }

    let commit = resolve_commit(repo_root.as_deref());
    let profile = env::var("PROFILE")
        .ok()
        .filter(|v| is_valid_profile(v))
        .unwrap_or_else(|| "unknown".to_owned());
    let target = env::var("TARGET")
        .ok()
        .filter(|v| is_valid_target(v))
        .unwrap_or_else(|| "unknown".to_owned());

    println!("cargo:rustc-env=MATRIX_RAT_BUILD_COMMIT={commit}");
    println!("cargo:rustc-env=MATRIX_RAT_BUILD_PROFILE={profile}");
    println!("cargo:rustc-env=MATRIX_RAT_TARGET={target}");
}

fn resolve_commit(repo_root: Option<&Path>) -> String {
    if let Ok(raw) = env::var("MATRIX_RAT_BUILD_COMMIT") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return if is_valid_commit(trimmed) {
                trimmed.to_owned()
            } else {
                "unknown".to_owned()
            };
        }
    }

    let Some(root) = repo_root else {
        return "unknown".to_owned();
    };
    if !root.join(".git").exists() {
        return "unknown".to_owned();
    }
    git_short_head(root)
        .filter(|rev| is_valid_commit(rev))
        .unwrap_or_else(|| "unknown".to_owned())
}

#[expect(
    clippy::disallowed_methods,
    reason = "build script runs once at compile time to read the git commit"
)]
fn git_short_head(repo_root: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--short=7", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let rev = String::from_utf8(output.stdout).ok()?;
    let trimmed = rev.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Registers Cargo rerun triggers for `.git/HEAD` (and the active branch ref) when `.git`
/// is present, handling both normal checkouts and git worktrees without touching anything
/// when `.git` is absent (such as Nix builds).
fn watch_git_head(repo_root: &Path) {
    let dot_git = repo_root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let Ok(text) = fs::read_to_string(&dot_git) else {
            return;
        };
        let Some(rest) = text.trim().strip_prefix("gitdir:") else {
            return;
        };
        let path = PathBuf::from(rest.trim());
        if path.is_absolute() {
            path
        } else {
            repo_root.join(path)
        }
    } else {
        return;
    };

    let head = git_dir.join("HEAD");
    if !head.is_file() {
        return;
    }
    println!("cargo:rerun-if-changed={}", head.display());
    if let Ok(head_text) = fs::read_to_string(&head)
        && let Some(ref_name) = head_text.trim().strip_prefix("ref:")
    {
        let ref_rel = ref_name.trim();
        let direct = git_dir.join(ref_rel);
        if direct.is_file() {
            println!("cargo:rerun-if-changed={}", direct.display());
            return;
        }
        // Worktree refs live under the shared commondir.
        let commondir_file = git_dir.join("commondir");
        if let Ok(common_rel) = fs::read_to_string(&commondir_file) {
            let common = git_dir.join(common_rel.trim());
            let shared_ref = common.join(ref_rel);
            if shared_ref.is_file() {
                println!("cargo:rerun-if-changed={}", shared_ref.display());
            }
            let packed = common.join("packed-refs");
            if packed.is_file() {
                println!("cargo:rerun-if-changed={}", packed.display());
            }
        }
    }
}

/// Validates `^[0-9a-f]{7,40}(\+dirty)?$`.
fn is_valid_commit(raw: &str) -> bool {
    let hex = raw.strip_suffix("+dirty").unwrap_or(raw);
    (7..=40).contains(&hex.len()) && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_profile(raw: &str) -> bool {
    (1..=32).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

fn is_valid_target(raw: &str) -> bool {
    (1..=64).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}
