//! Symbolic links on the way to a user's file. A link in the home folder may lead to a share that
//! does not answer, so a path is followed link by link, on a thread of its own
//! ([`resolve_symlinks_keyed`]). Before each step into a target the caller hears where it leads: if
//! the walk hangs there, the target is what is marked, and not the folder of the link.
//!
//! The links that were walked are remembered ([`LinkAliases`]). So a later path through the same
//! link is known to lead to a hanging mount without touching the disk.

use std::collections::VecDeque;
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};

use super::mounts::{MountEntry, normalize_lexical, resolve_mount_key};

/// Maximum symlink hops followed by [`resolve_symlinks_bounded_with`].
const MAX_SYMLINK_HOPS: usize = 16;

/// Most links [`LinkAliases`] remembers; the oldest is forgotten first.
const MAX_LINK_ALIASES: usize = 64;

/// [`resolve_symlinks_bounded_with`], to its end.
#[cfg(test)]
pub(crate) fn resolve_symlinks_bounded(path: &Path) -> PathBuf {
    resolve_symlinks_bounded_with(path, |_, _, _| ControlFlow::Continue(()))
}

/// Resolves symlinks along `path` component-by-component (up to [`MAX_SYMLINK_HOPS`]) so a
/// symlink pointing onto a network mount keys the target mount rather than the link's
/// folder. Call ONLY from a detached OS thread, AFTER recording the lexical fallback key.
///
/// Calls `on_hop(link, target, now)` after each link is read and before the walk goes on into
/// its target: `link` is the link's own path, `target` where it points, `now` the path as far
/// as it is resolved (the target with the rest of `path` after it). A `Break` from `on_hop`
/// ends the walk there, before it goes into the target: what it returns is then `now`.
fn resolve_symlinks_bounded_with(
    path: &Path,
    mut on_hop: impl FnMut(&Path, &Path, &Path) -> ControlFlow<()>,
) -> PathBuf {
    let mut current = normalize_lexical(path);
    for _ in 0..MAX_SYMLINK_HOPS {
        let mut built = PathBuf::new();
        let mut comps = current.components();
        let mut followed = false;
        while let Some(comp) = comps.next() {
            match comp {
                Component::Prefix(prefix) => built.push(prefix.as_os_str()),
                Component::RootDir => built.push(comp.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    let can_pop =
                        matches!(built.components().next_back(), Some(Component::Normal(_)));
                    if can_pop {
                        built.pop();
                    }
                }
                Component::Normal(part) => {
                    built.push(part);
                    if let Ok(target) = std::fs::read_link(&built) {
                        let base = if target.is_absolute() {
                            target
                        } else {
                            built.parent().unwrap_or(Path::new("/")).join(target)
                        };
                        let target = normalize_lexical(&base);
                        let mut rebuilt = base;
                        for rest in comps {
                            rebuilt.push(rest.as_os_str());
                        }
                        current = normalize_lexical(&rebuilt);
                        if on_hop(&built, &target, &current).is_break() {
                            return current;
                        }
                        followed = true;
                        break;
                    }
                }
            }
        }
        if !followed {
            return built;
        }
    }
    current
}

/// Resolves `path`'s symlinks ([`resolve_symlinks_bounded_with`]) and keys where it leads, for
/// a runner's hung tracking. After each hop, before the walk goes into the target,
/// `on_step(Some((link, target)), key)` gets the link, where it points and the key of
/// where the path now leads, so a walk that hangs inside a dead target has marked the
/// target already (not the link's folder). At the end `on_step(None, key)` gets the key
/// of the resolved path. A `Break` from `on_step` after a hop ends the walk before it
/// goes into the target, and the result is `None`. Call ONLY from a detached OS thread.
pub(crate) fn resolve_symlinks_keyed(
    path: &Path,
    mounts: &[MountEntry],
    mut on_step: impl FnMut(Option<(&Path, &Path)>, PathBuf) -> ControlFlow<()>,
) -> Option<PathBuf> {
    let mut stopped = false;
    let resolved = resolve_symlinks_bounded_with(path, |link, target, now| {
        let step = on_step(Some((link, target)), resolve_mount_key(now, mounts));
        stopped = step.is_break();
        step
    });
    if stopped {
        return None;
    }
    let _ = on_step(None, resolve_mount_key(&resolved, mounts));
    Some(resolved)
}

/// Symlinks the runners walked through, each with where it points (bounded to
/// [`MAX_LINK_ALIASES`], the oldest forgotten first). A path is keyed by its own text
/// before anything touches the disk, so without this a retry through a link to a dead
/// mount (`~/nas -> /mnt/nas`) would be keyed by the link's folder, never match the
/// target's hung key, and take a new thread each time.
#[derive(Default)]
pub(crate) struct LinkAliases {
    links: VecDeque<(PathBuf, PathBuf)>,
}

impl LinkAliases {
    /// Records that `link` points to `target`.
    pub(crate) fn record(&mut self, link: &Path, target: &Path) {
        if let Some(entry) = self.links.iter_mut().find(|(known, _)| known == link) {
            entry.1 = target.to_path_buf();
            return;
        }
        if self.links.len() >= MAX_LINK_ALIASES {
            self.links.pop_front();
        }
        self.links
            .push_back((link.to_path_buf(), target.to_path_buf()));
    }

    /// The key of where `path` leads through the recorded links, followed as the walk
    /// would meet them (the one nearest the root first, up to [`MAX_SYMLINK_HOPS`]);
    /// `None` if it lies under none. Never touches the disk.
    pub(crate) fn target_key(&self, path: &Path, mounts: &[MountEntry]) -> Option<PathBuf> {
        let mut current = normalize_lexical(path);
        let mut followed = false;
        for _ in 0..MAX_SYMLINK_HOPS {
            let Some((link, target)) = self
                .links
                .iter()
                .filter(|(link, _)| current.starts_with(link))
                .min_by_key(|(link, _)| link.components().count())
            else {
                break;
            };
            let rest = current.strip_prefix(link).unwrap_or(Path::new(""));
            current = normalize_lexical(&target.join(rest));
            followed = true;
        }
        followed.then(|| resolve_mount_key(&current, mounts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recorded links are followed as a walk meets them: a link high up
    /// (`/home -> /usr/home`) takes paths under it to their own place, and only those
    /// under the inner link (`/usr/home/alice/nas -> /mnt/nas`) lead to the share.
    #[test]
    fn recorded_links_are_followed_in_order_and_only_for_paths_under_them() {
        let mounts = vec![
            MountEntry {
                path: PathBuf::from("/usr/home"),
                fs_type: "ext4".to_owned(),
            },
            MountEntry {
                path: PathBuf::from("/mnt/nas"),
                fs_type: "nfs4".to_owned(),
            },
        ];
        let mut aliases = LinkAliases::default();
        aliases.record(Path::new("/home"), Path::new("/usr/home"));
        aliases.record(Path::new("/usr/home/alice/nas"), Path::new("/mnt/nas"));
        assert_eq!(
            aliases.target_key(Path::new("/home/alice/nas/film.mkv"), &mounts),
            Some(PathBuf::from("/mnt/nas"))
        );
        assert_eq!(
            aliases.target_key(Path::new("/home/bob/notes.txt"), &mounts),
            Some(PathBuf::from("/usr/home"))
        );
        assert_eq!(aliases.target_key(Path::new("/srv/data/x"), &mounts), None);
        // A link to its own folder ends within the hop bound.
        aliases.record(Path::new("/srv/loop"), Path::new("/srv"));
        assert_eq!(
            aliases.target_key(Path::new("/srv/loop/loop/loop/x"), &mounts),
            Some(PathBuf::from("/srv/x"))
        );
        // The table stays bounded.
        for n in 0..(MAX_LINK_ALIASES + 10) {
            aliases.record(&PathBuf::from(format!("/l/{n}")), Path::new("/mnt/nas"));
        }
        assert_eq!(aliases.links.len(), MAX_LINK_ALIASES);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_symlinks_bounded_keys_target_mount_instead_of_link_folder() {
        let root =
            std::env::temp_dir().join(format!("matrix-rat-symlink-mount-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home_dir = root.join("home-alice");
        let nas_dir = root.join("mnt-nas");
        std::fs::create_dir_all(&home_dir).unwrap();
        std::fs::create_dir_all(&nas_dir).unwrap();
        let link = home_dir.join("nas");
        std::os::unix::fs::symlink(&nas_dir, &link).unwrap();

        let mounts = vec![
            MountEntry {
                path: home_dir.clone(),
                fs_type: "ext4".to_owned(),
            },
            MountEntry {
                path: nas_dir.clone(),
                fs_type: "nfs4".to_owned(),
            },
        ];
        let through_link = link.join("movie.mp4");
        let resolved = resolve_symlinks_bounded(&through_link);
        assert_eq!(resolved, nas_dir.join("movie.mp4"));
        assert_eq!(resolve_mount_key(&resolved, &mounts), nas_dir);

        let _ = std::fs::remove_dir_all(&root);
    }
}
