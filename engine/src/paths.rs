//! Where configuration, data, logs and runtime files live.
//!
//! The profile's names for its folders and files are here. Finding the user's folders
//! (`etcetera`) and making them with their permissions is in [`system`]; what is put into
//! one that must be this user's alone goes through [`private_files`].

#[cfg(not(target_family = "wasm"))]
pub mod private_files;
#[cfg(not(target_family = "wasm"))]
mod system;

use std::path::PathBuf;

#[cfg(any(not(target_family = "wasm"), test))]
use anyhow::{Result, bail};

#[cfg(any(not(target_family = "wasm"), test))]
const APP: &str = "matrix-rat";

/// The profile of the demo (`--demo`): a name no user can give one of theirs (see
/// [`validate_profile`]), so the demo's lock, log and runtime files are never those of
/// a profile in use, and it starts beside any running matrix-rat.
pub const DEMO_PROFILE: &str = ".demo";

#[derive(Clone)]
pub struct Paths {
    /// `~/.config/matrix-rat` — config and themes, shared by all profiles.
    pub config_dir: PathBuf,
    /// `~/.local/share/matrix-rat/<profile>` — session and SDK stores.
    pub data_dir: PathBuf,
    /// `~/.local/state/matrix-rat/<profile>` — logs.
    pub log_dir: PathBuf,
    /// `$XDG_RUNTIME_DIR/matrix-rat` (or `~/.local/state/matrix-rat/run`) — pid files used for theme reload signals.
    pub runtime_dir: PathBuf,
    pub profile: String,
}

/// Hand-written: the folders name the user's home folder, and the profile name is the
/// user's own choice.
impl std::fmt::Debug for Paths {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Paths")
    }
}

impl Paths {
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn themes_dir(&self) -> PathBuf {
        self.config_dir.join("themes")
    }

    pub fn session_file(&self) -> PathBuf {
        self.data_dir.join("session.json")
    }

    pub fn store_dir(&self) -> PathBuf {
        self.data_dir.join("store")
    }

    /// The stores of a login by QR code while it goes on: they take the store's place once
    /// it is complete, and go when it is not.
    pub fn login_store_dir(&self) -> PathBuf {
        self.data_dir.join("store.login")
    }

    pub fn search_dir(&self) -> PathBuf {
        self.data_dir.join("search")
    }

    /// Transcripts and translations kept across restarts (the `keep_notes` setting):
    /// message text in plain form, outside the encrypted store.
    pub fn notes_file(&self) -> PathBuf {
        self.data_dir.join("notes.json")
    }

    /// The saved messages and their reminders: where they are and when, no text.
    pub fn saved_file(&self) -> PathBuf {
        self.data_dir.join("saved.json")
    }

    /// Recently used emoji for the picker, per profile (owner-only).
    pub fn recent_emoji_file(&self) -> PathBuf {
        self.data_dir.join("recent-emoji.json")
    }

    pub fn lock_file(&self) -> PathBuf {
        self.data_dir.join("lock")
    }

    pub fn pid_file(&self) -> PathBuf {
        self.runtime_dir.join(format!("{}.pid", self.profile))
    }

    /// Ephemeral PNG cache for desktop notification avatars of the current session.
    pub fn notify_icons_dir(&self) -> PathBuf {
        self.runtime_dir
            .join(format!("{}-notify-icons", self.profile))
    }

    /// The socket of `matrix-rat serve`, which `send`, `read`, `listen` and `mcp`
    /// talk to.
    pub fn agent_socket(&self) -> PathBuf {
        self.runtime_dir.join(format!("{}.sock", self.profile))
    }

    /// The copies of voice and audio messages while they play, and mpv's control
    /// sockets: per profile, so that one instance's sweep at start never takes another
    /// one's sound away.
    pub fn audio_dir(&self) -> PathBuf {
        self.runtime_dir.join(format!("{}-audio", self.profile))
    }

    /// What a message being written has outside the app: a picture pasted from the
    /// clipboard until it is sent (its file's name is what the room sees), the file the
    /// external editor has. Per profile and private, so that one instance's sweep at
    /// start and exit never takes another one's.
    pub fn compose_dir(&self) -> PathBuf {
        self.runtime_dir.join(format!("{}-compose", self.profile))
    }

    /// What the external editor left that was too long to take (past 1 MiB): kept for
    /// the user with the profile's data, never removed by the app. Not in the runtime
    /// folder, which goes at logout.
    pub fn kept_edits_dir(&self) -> PathBuf {
        self.data_dir.join("kept-edits")
    }

    /// The videos converted to be sent, until they went: on disk with the profile's
    /// data (a phone's video can be large, and the runtime folder may live in memory).
    pub fn video_dir(&self) -> PathBuf {
        self.data_dir.join("videos")
    }

    /// Local crash note written on an uncaught panic (`<log_dir>/last-crash.txt`, `0600`).
    /// Holds only build metadata, component, sanitized source location, and UTC time.
    pub fn crash_note_file(&self) -> PathBuf {
        self.log_dir.join("last-crash.txt")
    }

    /// The folders of the demo: the same configuration and themes (it reads them and
    /// writes nothing there), and the demo's own profile beside this one for what it
    /// does write or sweep (lock, pid file, log, recent emoji, the leftovers of sounds,
    /// videos and notification icons), which would otherwise be this profile's while it
    /// runs.
    pub fn for_demo(&self) -> Self {
        let beside = |dir: &PathBuf| match dir.parent() {
            Some(parent) => parent.join(DEMO_PROFILE),
            None => dir.join(DEMO_PROFILE),
        };
        Self {
            config_dir: self.config_dir.clone(),
            data_dir: beside(&self.data_dir),
            log_dir: beside(&self.log_dir),
            runtime_dir: self.runtime_dir.clone(),
            profile: DEMO_PROFILE.to_owned(),
        }
    }

    /// Whether these are the demo's folders.
    pub fn is_demo(&self) -> bool {
        self.profile == DEMO_PROFILE
    }

    /// Private (`0600`) fallback file storing unsent drafts if the user quits while the
    /// background Matrix worker is down. Loaded after login and removed once flushed.
    pub fn pending_drafts_file(&self) -> PathBuf {
        self.data_dir.join("pending-drafts.json")
    }
}

/// Profiles become directory names, so keep them to a safe character set.
#[cfg(any(not(target_family = "wasm"), test))]
fn validate_profile(profile: &str) -> Result<()> {
    let ok = !profile.is_empty()
        && profile.len() <= 64
        && profile
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !ok {
        bail!("invalid profile name {profile:?}: use letters, digits, '-' and '_' only");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_names_no_folder_and_no_profile() {
        let paths = Paths {
            config_dir: "/home/alice/.config/matrix-rat".into(),
            data_dir: "/home/alice/.local/share/matrix-rat/secret-profile".into(),
            log_dir: "/home/alice/.local/state/matrix-rat/secret-profile".into(),
            runtime_dir: "/run/user/1000/matrix-rat".into(),
            profile: "secret-profile".into(),
        };
        let shown = format!("{paths:?}");
        for private in ["alice", "/home", "/run", "secret-profile"] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
    }

    #[test]
    fn the_demo_has_a_profile_of_its_own_that_no_user_can_name() {
        let paths = Paths {
            config_dir: "/home/alice/.config/matrix-rat".into(),
            data_dir: "/home/alice/.local/share/matrix-rat/default".into(),
            log_dir: "/home/alice/.local/state/matrix-rat/default".into(),
            runtime_dir: "/run/user/1000/matrix-rat".into(),
            profile: "default".into(),
        };
        let demo = paths.for_demo();
        assert!(demo.is_demo() && !paths.is_demo());
        // Everything it writes or sweeps is its own.
        assert_ne!(demo.lock_file(), paths.lock_file());
        assert_ne!(demo.pid_file(), paths.pid_file());
        assert_ne!(demo.log_dir, paths.log_dir);
        assert_ne!(demo.audio_dir(), paths.audio_dir());
        assert_ne!(demo.video_dir(), paths.video_dir());
        assert_ne!(demo.notify_icons_dir(), paths.notify_icons_dir());
        assert_ne!(demo.recent_emoji_file(), paths.recent_emoji_file());
        // Beside the profiles, with the settings and themes of all of them.
        assert_eq!(demo.data_dir.parent(), paths.data_dir.parent());
        assert_eq!(demo.log_dir.parent(), paths.log_dir.parent());
        assert_eq!(demo.config_file(), paths.config_file());
        assert_eq!(demo.runtime_dir, paths.runtime_dir);
        // No `--profile` reaches it.
        assert!(validate_profile(DEMO_PROFILE).is_err());
        // `--reload-theme` finds it by its pid file, as any running instance.
        assert_eq!(
            demo.pid_file().extension().and_then(|ext| ext.to_str()),
            Some("pid")
        );
    }

    #[test]
    fn profile_names() {
        assert!(validate_profile("default").is_ok());
        assert!(validate_profile("work_2-b").is_ok());
        assert!(validate_profile("").is_err());
        assert!(validate_profile("../etc").is_err());
        assert!(validate_profile("a b").is_err());
    }
}
