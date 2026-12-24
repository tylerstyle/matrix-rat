//! Looking for the player on this machine: the known ones on `PATH`, or the program a
//! command of the user's names. Nothing is run; a program counts when it is an
//! executable file (a `stat`, no more).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::{Kind, NoPlayer, Player, is_auto};

/// The player for an `audio_player` setting. `"auto"` looks for the known players on
/// `path` (the `PATH` variable), in order, without running anything; anything else is
/// a command line, split into words as a shell would (`mpv --volume=60`,
/// `'/opt/my player/play' -q`), to which the file is added. Its program is looked up
/// on `path` too, unless it names a file (`~/bin/play`, with `home` for `~`).
pub fn choose(
    setting: &str,
    path: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<Player, NoPlayer> {
    if is_auto(setting) {
        return Kind::KNOWN
            .into_iter()
            .find_map(|kind| {
                find_on_path(kind.program(), path).map(|program| Player {
                    kind,
                    program,
                    args: Vec::new(),
                    custom: false,
                })
            })
            .ok_or(NoPlayer::NoneFound);
    }
    let words = shlex::split(setting.trim()).ok_or(NoPlayer::BadCommand)?;
    let (first, args) = words.split_first().ok_or(NoPlayer::BadCommand)?;
    let program = named_program(first, path, home).ok_or(NoPlayer::Missing)?;
    // A known player under the user's own arguments is still that player: mpv gets
    // its control socket.
    let kind = Kind::KNOWN
        .into_iter()
        .find(|kind| program.file_name() == Some(OsStr::new(kind.program())))
        .unwrap_or(Kind::Other);
    Ok(Player {
        kind,
        program,
        args: args.to_vec(),
        custom: true,
    })
}

/// [`choose`] with this process's `PATH` and `HOME`.
pub fn choose_here(setting: &str) -> Result<Player, NoPlayer> {
    choose(
        setting,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

/// The program a command of the user's starts with: looked up on `path`, unless it
/// names a file (`~/bin/play`, with `home` for `~`). `None`: not there, or not to be
/// run.
pub(super) fn named_program(
    first: &str,
    path: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if first.contains('/') {
        let named = match (first.strip_prefix("~/"), home) {
            (Some(rest), Some(home)) => Path::new(home).join(rest),
            _ => PathBuf::from(first),
        };
        is_executable(&named).then_some(named)
    } else {
        find_on_path(first, path)
    }
}

/// The first executable file called `name` in a folder of `path`. Relative folders
/// (and the empty entry, which means the current folder) are skipped.
pub(crate) fn find_on_path(name: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

pub(crate) fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::tests::Dir;

    fn os(text: &str) -> Option<&OsStr> {
        Some(OsStr::new(text))
    }

    #[test]
    fn auto_takes_the_first_known_player_on_the_path_without_running_it() {
        let a = Dir::new("path-a");
        let b = Dir::new("path-b");
        // Never run: a player that would leave a mark if it were.
        let mark = a.0.join("ran");
        let script = format!("#!/bin/sh\ntouch {}\n", mark.display());
        a.file("paplay", &script, 0o755);
        b.file("ffplay", &script, 0o755);
        // Not executable, a folder, and a relative entry: none of them count.
        a.file("mpv", &script, 0o644);
        std::fs::create_dir(b.0.join("pw-play")).unwrap();
        let path = format!("relative:{}::{}", a.0.display(), b.0.display());

        let player = choose("auto", os(&path), None).unwrap();
        assert_eq!(player.kind(), Kind::Ffplay);
        assert_eq!(player.name(), "ffplay");
        assert!(!player.controllable());
        // The order of the players counts, not the order of the folders.
        let player = choose("", os(&format!("{}", a.0.display())), None).unwrap();
        assert_eq!(player.kind(), Kind::Paplay);
        a.file("mpv", &script, 0o755);
        let player = choose(" AUTO ", os(&path), None).unwrap();
        assert_eq!(player.kind(), Kind::Mpv);
        assert!(player.controllable());
        assert!(!mark.exists(), "nothing was run");

        assert_eq!(
            choose("auto", os("/nonexistent"), None),
            Err(NoPlayer::NoneFound)
        );
        assert_eq!(choose("auto", None, None), Err(NoPlayer::NoneFound));
        assert_eq!(choose("auto", os(""), None), Err(NoPlayer::NoneFound));
    }

    #[test]
    fn known_players_get_fixed_quiet_arguments_and_the_file_last() {
        let dir = Dir::new("args");
        let file = Path::new("/run/user/1000/matrix-rat/default-audio/play-0123.ogg");
        let socket = Path::new("/run/user/1000/matrix-rat/default-audio/ipc-0123.sock");
        let argv = |name: &str, socket: Option<&Path>| {
            let found = dir.file(name, "", 0o755);
            let player = choose("auto", Some(dir.0.as_os_str()), None).unwrap();
            assert_eq!(
                player.argv(file, socket, super::super::PlaybackSpeed::X1).0,
                found
            );
            let args: Vec<String> = player
                .argv(file, socket, super::super::PlaybackSpeed::X1)
                .1
                .into_iter()
                .map(|arg| arg.into_string().unwrap())
                .collect();
            std::fs::remove_file(found).unwrap();
            args
        };
        let mpv = argv("mpv", Some(socket));
        assert_eq!(
            mpv,
            [
                "--no-video",
                "--force-window=no",
                "--audio-display=no",
                "--no-terminal",
                "--really-quiet",
                "--idle=no",
                "--keep-open=no",
                "--save-position-on-quit=no",
                "--resume-playback=no",
                "--access-references=no",
                "--ytdl=no",
                "--autoload-files=no",
                "--input-ipc-server=/run/user/1000/matrix-rat/default-audio/ipc-0123.sock",
                "--speed=1",
                "/run/user/1000/matrix-rat/default-audio/play-0123.ogg",
            ]
        );
        // Without a socket (its path would be too long), mpv plays all the same.
        assert!(!argv("mpv", None).iter().any(|arg| arg.contains("ipc")));
        assert_eq!(
            argv("ffplay", Some(socket)),
            [
                "-nodisp",
                "-autoexit",
                "-loglevel",
                "quiet",
                "-protocol_whitelist",
                "file",
                "/run/user/1000/matrix-rat/default-audio/play-0123.ogg"
            ]
        );
        assert_eq!(
            argv("pw-play", Some(socket)),
            ["/run/user/1000/matrix-rat/default-audio/play-0123.ogg"]
        );
        assert_eq!(
            argv("paplay", None),
            ["/run/user/1000/matrix-rat/default-audio/play-0123.ogg"]
        );
        assert_eq!(
            argv("aplay", None),
            [
                "-q",
                "/run/user/1000/matrix-rat/default-audio/play-0123.ogg"
            ]
        );
    }

    #[test]
    fn a_command_of_the_users_is_split_like_a_shell_would() {
        let bin = Dir::new("custom-bin");
        let home = Dir::new("custom-home");
        let file = Path::new("/tmp/x/play-1.ogg");
        bin.file("cvlc", "", 0o755);
        bin.file("mpv", "", 0o755);
        std::fs::create_dir(home.0.join("bin")).unwrap();
        home.file("bin/my player", "", 0o755);
        let path = bin.0.display().to_string();
        let words = |player: &Player| -> Vec<String> {
            let (program, args, _) = player.argv(
                file,
                Some(Path::new("/s.sock")),
                super::super::PlaybackSpeed::X1,
            );
            std::iter::once(program.into_os_string())
                .chain(args)
                .map(|word| word.into_string().unwrap())
                .collect()
        };

        let player = choose(
            "cvlc --play-and-exit 'a b' c\\ d",
            os(&path),
            Some(home.0.as_os_str()),
        )
        .unwrap();
        assert_eq!(player.kind(), Kind::Other);
        assert!(!player.controllable());
        let cvlc = bin.0.join("cvlc").display().to_string();
        assert_eq!(
            words(&player),
            [
                cvlc.as_str(),
                "--play-and-exit",
                "a b",
                "c d",
                "/tmp/x/play-1.ogg"
            ]
        );
        // Under the user's own words mpv is still mpv: no fixed arguments of ours,
        // but its control socket.
        let player = choose("mpv --volume=60", os(&path), None).unwrap();
        assert!(player.controllable());
        assert_eq!(
            words(&player)[1..],
            [
                "--volume=60",
                "--access-references=no",
                "--ytdl=no",
                "--autoload-files=no",
                "--input-ipc-server=/s.sock",
                "--speed=1",
                "/tmp/x/play-1.ogg"
            ]
        );
        // A path, with `~` for the home folder.
        let player = choose("'~/bin/my player' -q", os(""), Some(home.0.as_os_str())).unwrap();
        assert_eq!(player.name(), "my player");
        assert_eq!(words(&player)[1..], ["-q", "/tmp/x/play-1.ogg"]);

        assert_eq!(
            choose("'unclosed", os(&path), None),
            Err(NoPlayer::BadCommand)
        );
        assert_eq!(
            choose("\"\"", os(&path), None).map(|_| ()),
            Err(NoPlayer::Missing)
        );
        assert_eq!(
            choose("nosuchplayer -x", os(&path), None),
            Err(NoPlayer::Missing)
        );
        assert_eq!(
            choose("/no/such/player", os(&path), None),
            Err(NoPlayer::Missing)
        );
        // A shell is never what runs it: what looks like shell syntax is a word.
        let player = choose("cvlc ; rm -rf ~", os(&path), None).unwrap();
        assert_eq!(words(&player)[1..4], [";", "rm", "-rf"]);
        // The user's command line stays out of debug output.
        assert_eq!(format!("{player:?}"), "Player(Other, custom: true)");
    }

    #[test]
    fn playback_speed_argv_for_mpv_ffplay_and_unsupported_players() {
        use super::super::{PlaybackSpeed, SpeedSupport};

        let dir = Dir::new("speed-args");
        let file = Path::new("/tmp/x/play-1.ogg");
        let socket = Path::new("/tmp/x/ipc.sock");
        for name in ["mpv", "ffplay", "paplay", "pw-play", "aplay"] {
            dir.file(name, "", 0o755);
        }
        let path = dir.0.display().to_string();
        let args_of =
            |spec: &str, speed: PlaybackSpeed| -> (SpeedSupport, Vec<String>, PlaybackSpeed) {
                let player = choose(spec, os(&path), None).unwrap();
                let support = player.speed_support();
                let (_, args, applied) = player.argv(file, Some(socket), speed);
                assert_eq!(player.applied_speed(speed), applied, "{spec} @ {speed:?}");
                (
                    support,
                    args.into_iter().map(|a| a.into_string().unwrap()).collect(),
                    applied,
                )
            };

        // mpv always gets --speed= (even at 1x, overriding mpv.conf or user --speed=).
        let (sup, mpv_1, app_1) = args_of("auto", PlaybackSpeed::X1);
        assert_eq!(sup, SpeedSupport::Live);
        assert_eq!(app_1, PlaybackSpeed::X1);
        assert!(mpv_1.contains(&"--speed=1".to_owned()), "{mpv_1:?}");
        let (_, mpv_override, app_ov) = args_of("mpv --speed=1.25", PlaybackSpeed::X1);
        assert_eq!(app_ov, PlaybackSpeed::X1);
        assert_eq!(
            mpv_override,
            [
                "--speed=1.25",
                "--access-references=no",
                "--ytdl=no",
                "--autoload-files=no",
                "--input-ipc-server=/tmp/x/ipc.sock",
                "--speed=1",
                "/tmp/x/play-1.ogg"
            ]
        );
        let (_, mpv_15, app_15) = args_of("auto", PlaybackSpeed::X1_5);
        assert_eq!(app_15, PlaybackSpeed::X1_5);
        assert!(mpv_15.contains(&"--speed=1.5".to_owned()), "{mpv_15:?}");
        assert_eq!(mpv_15.last().map(String::as_str), Some("/tmp/x/play-1.ogg"));
        let (sup, custom_mpv, app_2) = args_of("mpv --volume=60", PlaybackSpeed::X2);
        assert_eq!(sup, SpeedSupport::Live);
        assert_eq!(app_2, PlaybackSpeed::X2);
        assert_eq!(
            custom_mpv,
            [
                "--volume=60",
                "--access-references=no",
                "--ytdl=no",
                "--autoload-files=no",
                "--input-ipc-server=/tmp/x/ipc.sock",
                "--speed=2",
                "/tmp/x/play-1.ogg"
            ]
        );

        // ffplay gets -af atempo= when not 1x; custom ffplay with its own -af gets
        // ,atempo= appended to the last -af value; trailing bare -af leaves applied=X1.
        let (sup, ff_1, app_ff1) = args_of("ffplay", PlaybackSpeed::X1);
        assert_eq!(sup, SpeedSupport::NextPlay);
        assert_eq!(app_ff1, PlaybackSpeed::X1);
        assert!(!ff_1.iter().any(|a| a == "-af"));
        assert_eq!(ff_1, ["-protocol_whitelist", "file", "/tmp/x/play-1.ogg"]);
        let (_, ff_125, app_ff125) = args_of("ffplay", PlaybackSpeed::X1_25);
        assert_eq!(app_ff125, PlaybackSpeed::X1_25);
        assert_eq!(
            ff_125,
            [
                "-af",
                "atempo=1.25",
                "-protocol_whitelist",
                "file",
                "/tmp/x/play-1.ogg"
            ]
        );
        let (_, ff_custom_af, app_custom) = args_of("ffplay -af volume=0.5", PlaybackSpeed::X1_5);
        assert_eq!(app_custom, PlaybackSpeed::X1_5);
        assert_eq!(
            ff_custom_af,
            [
                "-af",
                "volume=0.5,atempo=1.5",
                "-protocol_whitelist",
                "file",
                "/tmp/x/play-1.ogg"
            ]
        );
        let (_, ff_two_af, app_two) =
            args_of("ffplay -af volume=0.5 -af highpass=f=80", PlaybackSpeed::X2);
        assert_eq!(app_two, PlaybackSpeed::X2);
        assert_eq!(
            ff_two_af,
            [
                "-af",
                "volume=0.5",
                "-af",
                "highpass=f=80,atempo=2.0",
                "-protocol_whitelist",
                "file",
                "/tmp/x/play-1.ogg"
            ]
        );
        let (_, ff_bare_af, app_bare) = args_of("ffplay -af", PlaybackSpeed::X1_5);
        assert_eq!(app_bare, PlaybackSpeed::X1);
        assert_eq!(
            ff_bare_af,
            ["-protocol_whitelist", "file", "-af", "/tmp/x/play-1.ogg"]
        );
        // Auto-found ffplay (remove mpv) gets quiet args + -af atempo=.
        std::fs::remove_file(dir.0.join("mpv")).unwrap();
        let (sup, auto_ff, app_auto) = args_of("auto", PlaybackSpeed::X2);
        assert_eq!(sup, SpeedSupport::NextPlay);
        assert_eq!(app_auto, PlaybackSpeed::X2);
        assert_eq!(
            auto_ff,
            [
                "-nodisp",
                "-autoexit",
                "-loglevel",
                "quiet",
                "-af",
                "atempo=2.0",
                "-protocol_whitelist",
                "file",
                "/tmp/x/play-1.ogg"
            ]
        );

        // paplay / pw-play / aplay do not support speed and take no speed flags.
        for name in ["paplay", "pw-play", "aplay"] {
            let (sup, args, app) = args_of(name, PlaybackSpeed::X2);
            assert_eq!(sup, SpeedSupport::Unsupported, "{name}");
            assert_eq!(app, PlaybackSpeed::X1, "{name}");
            assert_eq!(args, ["/tmp/x/play-1.ogg"], "{name}");
        }
    }

    #[test]
    fn mpv_and_ffplay_disable_external_references_for_auto_and_custom_commands() {
        use super::super::PlaybackSpeed;

        let dir = Dir::new("ref-args");
        let file = Path::new("/tmp/x/play-1.ogg");
        let socket = Path::new("/tmp/x/ipc.sock");
        dir.file("mpv", "", 0o755);
        dir.file("ffplay", "", 0o755);
        let path = dir.0.display().to_string();
        let args_of = |spec: &str, speed: PlaybackSpeed| -> Vec<String> {
            choose(spec, os(&path), None)
                .unwrap()
                .argv(file, Some(socket), speed)
                .1
                .into_iter()
                .map(|a| a.into_string().unwrap())
                .collect()
        };

        // Custom mpv flags attempting to re-enable references are overridden later on argv.
        let mpv_custom = args_of(
            "mpv --access-references=yes --ytdl=yes --autoload-files=yes",
            PlaybackSpeed::X1,
        );
        assert_eq!(
            mpv_custom,
            [
                "--access-references=yes",
                "--ytdl=yes",
                "--autoload-files=yes",
                "--access-references=no",
                "--ytdl=no",
                "--autoload-files=no",
                "--input-ipc-server=/tmp/x/ipc.sock",
                "--speed=1",
                "/tmp/x/play-1.ogg",
            ]
        );
        let mpv_auto = args_of("auto", PlaybackSpeed::X1);
        for flag in ["--access-references=no", "--ytdl=no", "--autoload-files=no"] {
            let pos = mpv_auto.iter().position(|a| a == flag).expect(flag);
            assert!(pos < mpv_auto.len() - 1, "{flag} must precede file");
        }

        // Custom ffplay with a broader whitelist gets `-protocol_whitelist file` appended
        // before the file; an exact trailing whitelist is not duplicated.
        let ff_broader = args_of(
            "ffplay -protocol_whitelist file,http,https",
            PlaybackSpeed::X1_5,
        );
        assert_eq!(
            ff_broader,
            [
                "-protocol_whitelist",
                "file,http,https",
                "-af",
                "atempo=1.5",
                "-protocol_whitelist",
                "file",
                "/tmp/x/play-1.ogg",
            ]
        );
        let ff_exact = args_of("ffplay -protocol_whitelist file", PlaybackSpeed::X1);
        assert_eq!(
            ff_exact,
            ["-protocol_whitelist", "file", "/tmp/x/play-1.ogg"]
        );
        // Trailing bare `-af` after a broader whitelist still places `-protocol_whitelist file`
        // after the user's whitelist so `file` wins.
        let ff_broader_bare_af = args_of(
            "ffplay -protocol_whitelist file,http -af",
            PlaybackSpeed::X1_5,
        );
        assert_eq!(
            ff_broader_bare_af,
            [
                "-protocol_whitelist",
                "file,http",
                "-protocol_whitelist",
                "file",
                "-af",
                "/tmp/x/play-1.ogg",
            ]
        );
    }
}
