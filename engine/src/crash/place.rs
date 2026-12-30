//! Where in the source something failed, without what the path says of the machine it was built
//! on: no home folder, no name of a user.

/// Sanitizes a Rust source path (`Location::file()`) so crash logs and local crash notes
/// never contain home directories, usernames, `/build/source/`, or `/nix/store/<hash>`.
///
/// Shared by both the terminal and browser panic hooks (`A7-4`).
pub fn place(file: &str) -> &str {
    if file.is_empty() {
        return "unknown";
    }
    let candidate = place_raw(file);
    if candidate.is_empty()
        || candidate.starts_with('/')
        || candidate.contains("..")
        || candidate.contains('\\')
    {
        let base = basename(file);
        if base.is_empty() || base.contains("..") {
            "unknown"
        } else {
            base
        }
    } else {
        candidate
    }
}

pub(super) fn basename(file: &str) -> &str {
    file.rsplit(['/', '\\']).next().unwrap_or(file)
}

fn place_raw(file: &str) -> &str {
    if file.contains('\\') {
        return basename(file);
    }
    // 1. Cargo registry dependencies: `.../registry/src/<index>/<crate>-<ver>/src/...`
    if let Some((_, rest)) = file.split_once("/registry/src/") {
        return rest.split_once('/').map_or(rest, |(_, after)| after);
    }
    // 2. Cargo git checkouts: `.../git/checkouts/<repo>-<hash>/<rev>/...`
    if let Some((_, rest)) = file.split_once("/git/checkouts/") {
        return rest;
    }
    // 3. Rust compiler standard library: `/rustc/<hash>/library/...`
    if let Some(rest) = file.strip_prefix("/rustc/")
        && let Some((_, after)) = rest.split_once('/')
        && after.starts_with("library/")
    {
        return after;
    }
    // 4. Relative workspace paths (`engine/src/...`, `web/src/...`, `src/...`), except
    //    build-script output paths containing `/target/` or `/out/`.
    if !file.starts_with('/') {
        if file.contains("/target/") || file.contains("/out/") {
            return basename(file);
        }
        return file;
    }
    // 5. Workspace crate source roots anywhere under an absolute path (covers local
    //    checkouts, `/build/source/`, and `/nix/store/<hash>-.../` without leaking any
    //    leading directory or derivation hash).
    for marker in ["/engine/src/", "/web/src/"] {
        if let Some(idx) = file.rfind(marker) {
            return &file[idx + 1..];
        }
    }
    // 6. Nix sandbox `/build/source/...` and `/build/...` vendored crates.
    if let Some(rest) = file.strip_prefix("/build/source/") {
        if rest.starts_with("src/") {
            return rest;
        }
        return basename(rest);
    }
    // 7. Nix store `/nix/store/<hash>-<name>/...`: drop `<hash>-` and never leak `<name>`
    //    unless it is a versioned crate directory (`<crate>-<digit>.../src/...`).
    if let Some(rest) = file.strip_prefix("/nix/store/")
        && let Some((_, after_hash)) = rest.split_once('-')
        && let Some((pkg, inner)) = after_hash.split_once('/')
    {
        if inner.starts_with("src/") {
            if is_versioned_crate_dir(pkg) {
                return after_hash;
            }
            return inner;
        }
        if let Some(vendored) = strip_vendor_crate(inner) {
            return vendored;
        }
        return basename(inner);
    }
    if let Some(rest) = file.strip_prefix("/build/")
        && let Some(vendored) = strip_vendor_crate(rest)
    {
        return vendored;
    }
    // 8. Generic `/src/` inside an absolute path: keep `src/<file>` ONLY when the part
    //    after the last `/src/` has no `/` (e.g. `/some/repo/src/main.rs` -> `src/main.rs`),
    //    or when the segment immediately before `/src/` is a versioned crate directory
    //    (`<crate>-<ver>/src/...` without `/target/` or `/out/`). Otherwise fall back to
    //    basename so private repo names like `/home/alice/src/acme-client/lib.rs` or
    //    `/home/alice/src/acme/benches/x.rs` never leak (N2).
    if let Some(idx) = file.rfind("/src/") {
        let after = &file[idx + "/src/".len()..];
        if !after.is_empty() && !after.contains('/') {
            return &file[idx + 1..];
        }
        if !after.contains("/target/") && !after.contains("/out/") {
            let before = &file[..idx];
            if let Some(parent_start) = before.rfind('/') {
                let parent = &before[parent_start + 1..];
                if is_versioned_crate_dir(parent) {
                    return &file[parent_start + 1..];
                }
            }
        }
    }
    // 9. Fallback: basename only (never leaks home dir, username, or /nix/store/<hash>).
    basename(file)
}

/// True for `<crate>-<digit>...` (e.g. `ratatui-0.30.2`, `matrix-sdk-0.20.0`).
fn is_versioned_crate_dir(seg: &str) -> bool {
    let Some((name, ver)) = seg.rsplit_once('-') else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && ver.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && ver
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

/// Matches `vendor/<crate>-<ver>/src/...` or `<crate>-<ver>/src/...` inside a Nix vendor dir.
fn strip_vendor_crate(rest: &str) -> Option<&str> {
    let after = rest
        .split_once("/vendor/")
        .map(|(_, r)| r)
        .or_else(|| rest.strip_prefix("vendor/"))
        .unwrap_or(rest);
    let (pkg, inner) = after.split_once('/')?;
    (inner.starts_with("src/") && is_versioned_crate_dir(pkg)).then_some(after)
}

#[cfg(test)]
mod tests;
