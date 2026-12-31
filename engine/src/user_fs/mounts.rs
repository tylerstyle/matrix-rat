//! Which mount or folder a path belongs to ([`resolve_mount_key`]): the name under which it is
//! remembered that a disk does not answer.
//!
//! The mounts come from Linux' `/proc/self/mountinfo`, which is read only on a thread of its own
//! and says nothing about whether a mount answers. The path itself is never touched, only its text
//! is looked at. One FUSE mount may hold many shares (`gvfs`, `kio-fuse`): each of these counts on
//! its own. Where only `/` fits, and on other systems, the first two parts of the path are the
//! name.
//!
//! After a lazy unmount (`umount -l`) a name stays marked as hanging until the thread that is stuck
//! there ends.

use std::collections::HashSet;
use std::ffi::OsString;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};

/// Parsed entry from Linux `/proc/self/mountinfo`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct MountEntry {
    pub(crate) path: PathBuf,
    pub(crate) fs_type: String,
}

/// Decodes Linux `/proc/self/mountinfo` octal escapes (`\040`, `\011`, `\012`, `\134`, etc.)
/// into raw path bytes so non-UTF-8 mount points match losslessly on Unix.
fn unescape_mountinfo_bytes(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw.get(i) == Some(&b'\\')
            && let (Some(&a), Some(&b), Some(&c)) = (raw.get(i + 1), raw.get(i + 2), raw.get(i + 3))
            && (b'0'..=b'3').contains(&a)
            && (b'0'..=b'7').contains(&b)
            && (b'0'..=b'7').contains(&c)
        {
            let val = ((a - b'0') << 6) | ((b - b'0') << 3) | (c - b'0');
            out.push(val);
            i += 4;
            continue;
        }
        if let Some(&byte) = raw.get(i) {
            out.push(byte);
        }
        i += 1;
    }
    out
}

fn os_string_from_bytes(bytes: Vec<u8>) -> OsString {
    #[cfg(unix)]
    {
        OsString::from_vec(bytes)
    }
    #[cfg(not(unix))]
    {
        OsString::from(String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// Parses mount points and filesystem types from Linux `/proc/self/mountinfo` bytes without
/// touching any mount. Deduplicates mount points in O(n) via a `HashSet`.
pub(crate) fn parse_mountinfo_bytes(raw: &[u8]) -> Vec<MountEntry> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut mounts = Vec::new();
    for line in raw.split(|&b| b == b'\n') {
        let mut fields = line.split(|&b| b == b' ');
        let Some(mount_field) = fields.nth(4) else {
            continue;
        };
        if mount_field.is_empty() {
            continue;
        }
        // Field after the `" - "` separator is the filesystem type (e.g. `fuse.gvfsd-fuse`).
        let fs_type = fields
            .skip_while(|f| *f != b"-")
            .nth(1)
            .map(|f| String::from_utf8_lossy(f).into_owned())
            .unwrap_or_default();
        let path = PathBuf::from(os_string_from_bytes(unescape_mountinfo_bytes(mount_field)));
        if path.is_absolute() && seen.insert(path.clone()) {
            mounts.push(MountEntry { path, fs_type });
        }
    }
    mounts
}

/// Reads current mount entries from `/proc/self/mountinfo` on Linux (empty elsewhere).
/// Call ONLY from a detached OS thread, never from an async UI or Tokio worker thread.
pub(crate) fn read_mount_points() -> Vec<MountEntry> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read("/proc/self/mountinfo")
            .map(|bytes| parse_mountinfo_bytes(&bytes))
            .unwrap_or_default()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// Normalizes a path purely lexically (resolving `.` and `..` without touching the disk).
pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };
    let mut out = PathBuf::new();
    for comp in full.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = matches!(out.components().next_back(), Some(Component::Normal(_)));
                if can_pop {
                    out.pop();
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Reduces `path` to its first two normal components (e.g. `/mnt/dead/a/b` -> `/mnt/dead`).
fn first_two_components(normalized: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut normals = 0usize;
    for comp in normalized.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::Normal(part) => {
                out.push(part);
                normals += 1;
                if normals >= 2 {
                    break;
                }
            }
            Component::CurDir | Component::ParentDir => {}
        }
    }
    if out.as_os_str().is_empty() {
        normalized.to_path_buf()
    } else {
        out
    }
}

/// How many components below a desktop FUSE mount that multiplexes independent remote
/// shares name one share, so one dead share is keyed apart from healthy ones: one for
/// GNOME `gvfs` (`smb-share:server=a,share=b`), two for KDE `kio-fuse`, which lays URLs
/// out as `<scheme>/<authority>/...` (its folders are named `kio-fuse-XXXXXX`). `None`
/// for any other mount.
fn share_depth(entry: &MountEntry) -> Option<usize> {
    let name = entry
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if entry.fs_type == "fuse.gvfsd-fuse" || name == "gvfs" {
        Some(1)
    } else if entry.fs_type == "fuse.kio-fuse"
        || name == "kio-fuse"
        || name.starts_with("kio-fuse-")
    {
        Some(2)
    } else {
        None
    }
}

/// Maps `path` to its hung-tracking key: the longest non-root mount point prefix in
/// `mounts` (refined to one share under aggregating FUSE mounts such as `gvfs` and
/// `kio-fuse`, see [`share_depth`]), falling back to the first two path components when
/// only `/` matches or no mount table is available. Never touches `path` on disk.
pub(crate) fn resolve_mount_key(path: &Path, mounts: &[MountEntry]) -> PathBuf {
    let normalized = normalize_lexical(path);
    let root = Path::new("/");
    let best_mount = mounts
        .iter()
        .filter(|entry| {
            entry.path.as_path() != root && normalized.starts_with(entry.path.as_path())
        })
        .max_by_key(|entry| {
            (
                entry.path.components().count(),
                entry.path.as_os_str().len(),
            )
        });
    match best_mount {
        Some(entry) => {
            let mut key = entry.path.clone();
            if let Some(depth) = share_depth(entry)
                && let Ok(rel) = normalized.strip_prefix(&entry.path)
            {
                for comp in rel.components().take(depth) {
                    let Component::Normal(part) = comp else {
                        break;
                    };
                    key.push(part);
                }
            }
            key
        }
        None => first_two_components(&normalized),
    }
}

/// Resolves deduplicated mount/folder keys for a query's target paths without touching disk.
pub(crate) fn resolve_mount_keys(paths: &[PathBuf], mounts: &[MountEntry]) -> Vec<PathBuf> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut keys = Vec::new();
    for path in paths {
        let key = resolve_mount_key(path, mounts);
        if seen.insert(key.clone()) {
            keys.push(key);
        }
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_mountinfo_decodes_octal_escapes_non_utf8_and_keys_aggregating_fuse_shares() {
        let mut raw = Vec::new();
        raw.extend_from_slice(
            b"22 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw\n\
              45 22 0:42 / /mnt/nas rw,relatime - nfs4 server:/export rw\n\
              46 45 0:43 / /mnt/nas/my\\040share rw,relatime - fuse.sshfs host:/dir rw\n\
              47 22 0:44 / /tmp rw,nosuid - tmpfs tmpfs rw\n\
              48 22 0:45 / /run/user/1000/gvfs rw,nosuid - fuse.gvfsd-fuse gvfsd-fuse rw\n\
              49 22 0:46 / /run/user/1000/kio-fuse-abc rw,nosuid - fuse.kio-fuse kio-fuse rw\n\
              51 22 0:48 / /run/user/1001/kio-fuse-XyZ12 rw,nosuid - fuse kio-fuse rw\n",
        );
        #[cfg(unix)]
        raw.extend_from_slice(b"50 22 0:47 / /mnt/raw\xffdir rw - nfs4 server:/raw rw\n");

        let mounts = parse_mountinfo_bytes(&raw);
        let paths: Vec<&Path> = mounts.iter().map(|m| m.path.as_path()).collect();
        assert!(paths.contains(&Path::new("/")));
        assert!(paths.contains(&Path::new("/mnt/nas")));
        assert!(paths.contains(&Path::new("/mnt/nas/my share")));
        assert!(paths.contains(&Path::new("/tmp")));

        // Nested mount wins over parent mount.
        assert_eq!(
            resolve_mount_key(Path::new("/mnt/nas/my share/deep/photo.jpg"), &mounts),
            PathBuf::from("/mnt/nas/my share")
        );
        // Sibling path under /mnt/nas uses /mnt/nas (and never falsely matches /mnt/nas2).
        assert_eq!(
            resolve_mount_key(Path::new("/mnt/nas/docs/a.pdf"), &mounts),
            PathBuf::from("/mnt/nas")
        );
        // Path matching only `/` falls back to first two components instead of `/`.
        assert_eq!(
            resolve_mount_key(Path::new("/mnt/nas2/other/a.pdf"), &mounts),
            PathBuf::from("/mnt/nas2")
        );
        assert_eq!(
            resolve_mount_key(Path::new("/var/data/a/b/c.txt"), &mounts),
            PathBuf::from("/var/data")
        );
        // Distinct mount `/tmp` stays separate from `/mnt/nas`.
        assert_eq!(
            resolve_mount_key(Path::new("/tmp/local/file.txt"), &mounts),
            PathBuf::from("/tmp")
        );
        // Aggregating FUSE mounts (gvfs / kio-fuse) key by first child share, not whole mount.
        assert_eq!(
            resolve_mount_key(
                Path::new("/run/user/1000/gvfs/smb-share:server=a/photos/1.jpg"),
                &mounts
            ),
            PathBuf::from("/run/user/1000/gvfs/smb-share:server=a")
        );
        assert_ne!(
            resolve_mount_key(
                Path::new("/run/user/1000/gvfs/smb-share:server=a/1.jpg"),
                &mounts
            ),
            resolve_mount_key(
                Path::new("/run/user/1000/gvfs/mtp:host=phone/2.jpg"),
                &mounts
            ),
        );
        // kio-fuse lays URLs out as `<scheme>/<authority>/...`: one host's share is keyed
        // apart from another's under the same scheme.
        assert_eq!(
            resolve_mount_key(
                Path::new("/run/user/1000/kio-fuse-abc/sftp/host/file.txt"),
                &mounts
            ),
            PathBuf::from("/run/user/1000/kio-fuse-abc/sftp/host")
        );
        assert_ne!(
            resolve_mount_key(
                Path::new("/run/user/1000/kio-fuse-abc/sftp/dead-host/a.txt"),
                &mounts
            ),
            resolve_mount_key(
                Path::new("/run/user/1000/kio-fuse-abc/sftp/live-host/b.txt"),
                &mounts
            ),
        );
        // Known by its folder's name too (`kio-fuse-XXXXXX`), whatever type it reports.
        assert_eq!(
            resolve_mount_key(
                Path::new("/run/user/1001/kio-fuse-XyZ12/smb/nas/photos/1.jpg"),
                &mounts
            ),
            PathBuf::from("/run/user/1001/kio-fuse-XyZ12/smb/nas")
        );
        // Non-UTF-8 mount point matches losslessly on Unix.
        #[cfg(unix)]
        {
            let non_utf8_mount = PathBuf::from(OsString::from_vec(b"/mnt/raw\xffdir".to_vec()));
            let non_utf8_file = non_utf8_mount.join("file.bin");
            assert_eq!(resolve_mount_key(&non_utf8_file, &mounts), non_utf8_mount);
        }
    }
}
