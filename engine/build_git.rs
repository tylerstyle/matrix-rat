//! Pure helper shared between `engine/build.rs` and unit tests to discover which git
//! metadata files Cargo must watch so `MATRIX_RAT_BUILD_COMMIT` never goes stale (both in
//! normal checkouts with packed refs and in linked git worktrees).

use std::fs;
use std::path::{Path, PathBuf};

/// Returns the existing git metadata files under `repo_root` that change when `HEAD`
/// advances (`.git/HEAD`, `logs/HEAD`, shared `packed-refs`, and the loose branch ref).
/// Returns an empty list when `.git` is absent (such as Nix builds).
pub(crate) fn watch_git_paths(repo_root: &Path) -> Vec<PathBuf> {
    let dot_git = repo_root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let Ok(text) = fs::read_to_string(&dot_git) else {
            return Vec::new();
        };
        let Some(rest) = text.trim().strip_prefix("gitdir:") else {
            return Vec::new();
        };
        let path = PathBuf::from(rest.trim());
        if path.is_absolute() {
            path
        } else {
            repo_root.join(path)
        }
    } else {
        return Vec::new();
    };

    let head = git_dir.join("HEAD");
    if !head.is_file() {
        return Vec::new();
    }

    let mut out = vec![head.clone()];

    // Watching `<git_dir>/logs/HEAD` catches commits even when the branch ref was packed
    // into `packed-refs` and the next commit creates a brand-new loose ref without modifying
    // `HEAD` or `packed-refs`.
    let head_log = git_dir.join("logs").join("HEAD");
    if head_log.is_file() {
        out.push(head_log);
    }

    let common_dir = fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .map(|rel| git_dir.join(rel.trim()))
        .unwrap_or_else(|| git_dir.clone());

    let packed = common_dir.join("packed-refs");
    if packed.is_file() {
        out.push(packed);
    }

    if let Ok(head_text) = fs::read_to_string(&head)
        && let Some(ref_name) = head_text.trim().strip_prefix("ref:")
    {
        let ref_rel = ref_name.trim();
        let direct = git_dir.join(ref_rel);
        if direct.is_file() {
            out.push(direct);
        } else {
            let shared_ref = common_dir.join(ref_rel);
            if shared_ref.is_file() {
                out.push(shared_ref);
            }
        }
    }

    out
}
