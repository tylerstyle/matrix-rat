//! The files a sound plays from, and mpv's control sockets: in a private folder of the
//! app's runtime folder, under random names that say nothing about the file (only an
//! ending from its type), removed when done, and swept at start and exit.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use super::{TempAudio, extension};
use crate::paths::private_files::{self, Leftover, new_file, private_dir, random_hex};

/// How the names of our own files start: nothing else in the folder is touched.
const SOUND: &str = "play-";
const SOCKET: &str = "ipc-";
const VOICE: &str = "voice-";
/// A unix socket's address holds 108 bytes, the closing zero included; some room is
/// kept.
const MAX_SOCKET_PATH: usize = 100;

impl TempAudio {
    /// Writes `bytes` to a new file in `dir` (made if need be, owner-only), named
    /// `play-<random>.<ending>`, the ending from the sender's stated type (`mime`),
    /// never from the sender's file name.
    pub fn create(dir: &Path, mime: Option<&str>, bytes: &[u8]) -> io::Result<Self> {
        Self::create_named(dir, SOUND, extension(mime), bytes)
    }

    /// Writes a voice message recorded here (Ogg/Opus `bytes`) to a new file in `dir`,
    /// named `voice-<random>.ogg`: it waits there until it is sent or thrown away.
    pub fn voice(dir: &Path, bytes: &[u8]) -> io::Result<Self> {
        Self::create_named(dir, VOICE, "ogg", bytes)
    }

    fn create_named(dir: &Path, start: &str, ending: &str, bytes: &[u8]) -> io::Result<Self> {
        private_dir(dir)?;
        let (path, mut file) = new_file(|_| dir.join(format!("{start}{}.{ending}", random_hex())))?;
        // Removed by `Drop` also if writing fails.
        let sound = Self { path };
        file.write_all(bytes)?;
        Ok(sound)
    }
}

impl Drop for TempAudio {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// A new name for mpv's control socket in `dir`, if a path that long can be a socket's
/// address.
pub fn socket_path(dir: &Path) -> Option<PathBuf> {
    let path = dir.join(format!("{SOCKET}{}.sock", random_hex()));
    (path.is_absolute() && path.as_os_str().len() <= MAX_SOCKET_PATH).then_some(path)
}

/// Removes what an earlier run left in `dir` (killed, or ended while a sound played or
/// a recording waited to be sent): sound files and sockets by our own names only.
pub fn remove_leftovers(dir: &Path) {
    private_files::remove_leftovers(dir, Leftover::Files, &[SOUND, SOCKET, VOICE]);
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::audio::tests::Dir;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_sound_file_is_private_randomly_named_and_removed() {
        let root = Dir::new("temp");
        let dir = root.0.join("default-audio");
        let sound = TempAudio::create(&dir, Some("audio/ogg; codecs=opus"), b"OggS...").unwrap();
        // The folder and the file: the owner's only.
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(sound.path()), 0o600);
        assert_eq!(fs::read(sound.path()).unwrap(), b"OggS...");
        let name = sound
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            name.starts_with("play-") && name.ends_with(".ogg"),
            "{name}"
        );
        assert_eq!(name.len(), "play-".len() + 16 + ".ogg".len());
        assert!(name[5..21].chars().all(|c| c.is_ascii_hexdigit()));
        // Two are never the same file.
        let other = TempAudio::create(&dir, None, b"x").unwrap();
        assert_ne!(other.path(), sound.path());
        assert!(other.path().to_string_lossy().ends_with(".audio"));
        assert_eq!(format!("{sound:?}"), "TempAudio");
        drop(sound);
        drop(other);
        assert!(names(&dir).is_empty());

        // A folder that is open to others is closed; a link is not used.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let again = TempAudio::create(&dir, Some("audio/mpeg"), b"ID3").unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert!(again.path().to_string_lossy().ends_with(".mp3"));
        let link = root.0.join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(TempAudio::create(&link, None, b"x").is_err());
    }

    #[test]
    fn leftovers_of_our_own_are_swept_and_nothing_else() {
        let root = Dir::new("leftovers");
        let dir = &root.0;
        fs::write(dir.join("play-00aa.ogg"), b"x").unwrap();
        fs::write(dir.join("voice-00aa.ogg"), b"x").unwrap();
        fs::write(dir.join("ipc-00aa.sock"), b"").unwrap();
        fs::write(dir.join("notes.txt"), b"keep").unwrap();
        fs::create_dir(dir.join("play-dir")).unwrap();
        remove_leftovers(dir);
        assert_eq!(names(dir), ["notes.txt", "play-dir"]);
        // A folder that is not there yet is fine.
        remove_leftovers(&dir.join("missing"));

        let runtime = Path::new("/run/user/1000/matrix-rat/default-audio");
        let socket = socket_path(runtime).unwrap();
        assert_eq!(socket.parent(), Some(runtime));
        let name = socket.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("ipc-") && name.ends_with(".sock"),
            "{name}"
        );
        assert_ne!(socket_path(runtime), Some(socket));
        // Too long for a socket's address: none.
        assert_eq!(socket_path(&dir.join("x".repeat(100))), None);
        assert_eq!(socket_path(Path::new("relative")), None);
    }
}
