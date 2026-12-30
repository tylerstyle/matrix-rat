//! Converting an HEVC video to H.264 before it is sent from the terminal (1.5).
//!
//! Why: an iPhone set to "High Efficiency" records HEVC (H.265), which Signal Desktop
//! does not play everywhere, so such a video sent into a Signal-bridged room may not
//! play there. A video attached in the terminal by its path is looked at in the
//! background (its `moov` box only, [`Movie::read_from`]); if it is HEVC and an ffmpeg
//! with the libx264 encoder is here, it is converted to an H.264 MP4 in a private
//! file of its own, without asking, while its chip shows how far it got. Nothing else
//! changes: what the file says of itself (its metadata, the place it was recorded at
//! included) is kept, and the frames are turned upright as the file says to. The
//! converted file goes to the profile's data folder, on disk (a phone's video can be
//! large, and the runtime folder may live in memory), and ffmpeg is stopped once it has
//! written more than can be sent: then the original goes as it is. The browser converts
//! nothing, as it has no ffmpeg: an HEVC video goes from there as it is. An iPhone's
//! Safari hands the page the original HEVC .mov, which goes as an MP4 where only its
//! brand says otherwise ([`crate::movie::quicktime_to_mp4`]).
//!
//! An HDR video (an iPhone's "HDR video" is HLG) is tone-mapped to SDR where ffmpeg
//! has the `zscale` and `tonemap` filters: made 8-bit SDR without that, its colours
//! wash out. Where it has not, it is converted plainly all the same.
//!
//! One video is converted at a time, the others in line in the order they were found to
//! be HEVC (as good as the order they were attached in): ffmpeg takes every core it
//! finds, so two at once would each take twice as long. One waiting for its turn says
//! so on its chip.
//!
//! What is looked at, ffmpeg's arguments, its progress lines and what the app and the
//! job tell each other are here; finding ffmpeg is in [`find`], the temporary file and the
//! job itself are in [`run`](mod@run).

#[cfg(not(target_family = "wasm"))]
mod find;
#[cfg(not(target_family = "wasm"))]
mod run;

#[cfg(any(not(target_family = "wasm"), test))]
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
#[cfg(any(not(target_family = "wasm"), test))]
use std::time::Duration;

use tokio::sync::oneshot;

#[cfg(any(not(target_family = "wasm"), test))]
use crate::movie::{Hdr, Movie};
#[cfg(not(target_family = "wasm"))]
pub use find::found_here;
#[cfg(not(target_family = "wasm"))]
pub use run::{remove_leftovers, run};

/// The endings of the files looked at: the MP4 and QuickTime files phones write.
const ENDINGS: [&str; 4] = ["mov", "qt", "mp4", "m4v"];
/// What the converted video is called in place of the original's ending.
const MP4: &str = "mp4";
/// Tone mapping from HDR (PQ or HLG, BT.2020) to SDR (BT.709): to linear light at
/// 100 nits, to the smaller colour space, the highlights rolled off by the Hable
/// curve with the colours kept, then back to BT.709's transfer, 8-bit 4:2:0. What the
/// frames are comes first ([`tone_map`]).
#[cfg(any(not(target_family = "wasm"), test))]
const TONE_MAP: &str = "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,\
                        tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,\
                        format=yuv420p";
/// What ffmpeg's own metadata keys would say of the original's brands: dropped (given
/// empty), the converted file has its own.
#[cfg(any(not(target_family = "wasm"), test))]
const BRAND_KEYS: [&str; 3] = ["major_brand", "minor_version", "compatible_brands"];

/// Whether a file of this name is looked at for HEVC: an MP4 or QuickTime file by its
/// name's ending. Nothing is read; the job reads the file.
pub fn worth_a_look(name: &str) -> bool {
    ending(name).is_some_and(|ending| {
        ENDINGS
            .iter()
            .any(|known| known.eq_ignore_ascii_case(ending))
    })
}

/// What the converted video of a file of this name is called: its ending becomes
/// `.mp4` (`IMG_0042.MOV` becomes `IMG_0042.mp4`); the room sees this name. A name that
/// is only the ending (`.mov`) keeps it, as an MP4 made of a QuickTime file does.
pub fn converted_name(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() && worth_a_look(name) => format!("{stem}.{MP4}"),
        _ => format!("{name}.{MP4}"),
    }
}

fn ending(name: &str) -> Option<&str> {
    name.rsplit_once('.').map(|(_, ending)| ending)
}

/// What was found of ffmpeg for converting, for the doctor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// ffmpeg with the libx264 encoder; `tone_map`: with the `zscale` and `tonemap`
    /// filters too.
    Ready { tone_map: bool },
    /// ffmpeg, but without libx264 (or it could not be asked).
    NoH264,
    /// No ffmpeg on `PATH`.
    NoFfmpeg,
}

/// ffmpeg here, and what it can do for a conversion.
#[derive(Clone, PartialEq, Eq)]
#[cfg(any(not(target_family = "wasm"), test))]
pub struct Converter {
    program: PathBuf,
    /// It has the `zscale` and `tonemap` filters: an HDR video is tone-mapped.
    tone_map: bool,
    /// For tests: a shell script that stands in for ffmpeg; `program` (`sh`) reads it
    /// and it is given ffmpeg's arguments.
    #[cfg(test)]
    script: Option<PathBuf>,
}

/// Hand-written: the path names the user's folders.
#[cfg(any(not(target_family = "wasm"), test))]
impl fmt::Debug for Converter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Converter")
            .field("tone_map", &self.tone_map)
            .finish_non_exhaustive()
    }
}

#[cfg(any(not(target_family = "wasm"), test))]
impl Converter {
    fn new(program: PathBuf, tone_map: bool) -> Self {
        Self {
            program,
            tone_map,
            #[cfg(test)]
            script: None,
        }
    }

    /// What the doctor is told of it.
    pub fn found(&self) -> Found {
        Found::Ready {
            tone_map: self.tone_map,
        }
    }

    /// A converter that is a shell script, read by `sh` and given ffmpeg's arguments.
    #[cfg(test)]
    pub fn for_test(script: PathBuf, tone_map: bool) -> Self {
        Self {
            program: PathBuf::from("/bin/sh"),
            tone_map,
            script: Some(script),
        }
    }
}

/// Whether a list ffmpeg prints (`ffmpeg -encoders`, `ffmpeg -filters`) names `name`:
/// on each of its lines the flags come first, then the name.
#[cfg(any(not(target_family = "wasm"), test))]
fn lists(listing: &str, name: &str) -> bool {
    listing
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(name))
}

/// How a video is converted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(not(target_family = "wasm"), test))]
pub struct Plan {
    /// HDR of this kind, tone-mapped to SDR.
    pub tone_map: Option<Hdr>,
    /// The sound is AAC already: it is copied as it is, not encoded again (which would
    /// cost a little of it). Any other sound is encoded as AAC, which every player of
    /// an MP4 plays.
    pub copy_audio: bool,
}

#[cfg(any(not(target_family = "wasm"), test))]
impl Plan {
    /// For `movie`, with what `converter` can do.
    fn for_movie(movie: &Movie, converter: &Converter) -> Self {
        Self {
            tone_map: movie.hdr.filter(|_| converter.tone_map),
            copy_audio: movie.audio == Some(*b"mp4a"),
        }
    }
}

/// The filter that tone-maps HDR frames of this kind ([`TONE_MAP`]). What they are is
/// said first (BT.2020 with this transfer function), as the file said it: an
/// iPhone's frames may say nothing of it themselves, and ffmpeg's `zscale` cannot
/// convert what it does not know.
#[cfg(any(not(target_family = "wasm"), test))]
fn tone_map(hdr: Hdr) -> String {
    let transfer = match hdr {
        Hdr::Pq => "smpte2084",
        Hdr::Hlg => "arib-std-b67",
    };
    format!("setparams=color_trc={transfer}:color_primaries=bt2020:colorspace=bt2020nc,{TONE_MAP}")
}

/// ffmpeg's arguments to convert `input` into an H.264 MP4 at `output`, telling how far
/// it got on its standard output (`-progress`) and nothing else anywhere.
///
/// The first video and the first sound (if there is one) are kept; H.264 at a quality
/// close to the phone's (`-crf 23`) and quickly (`veryfast`), in the 8-bit 4:2:0 every
/// player takes, with the index at the front so the video plays while it downloads.
/// At most 60 frames a second (`-fpsmax`), as an iPhone records with its "Most
/// Compatible" setting: H.264 of a 4K video at 120 is beyond what many phones decode
/// (level 6), at 60 it is not (5.2). A video of 30 or 60 frames a second is unchanged.
/// (An ffmpeg older than 4.4 knows no `-fpsmax` and refuses to start: the video goes as
/// it is, as when converting fails.)
/// Rotation is left to ffmpeg's default (it turns the frames upright). The metadata is
/// copied, Apple's own keys too (`use_metadata_tags`: the place an iPhone recorded at
/// is one, which an MP4 would leave out otherwise), but not what ffmpeg says of the
/// original's brands. Only the input file itself is read, as a QuickTime or MP4 file
/// whatever it claims to be (a playlist would name other files or addresses); both paths
/// go as `file:` so that nothing in a name is taken for a protocol or an option, and
/// the output's format is named, not guessed.
#[cfg(any(not(target_family = "wasm"), test))]
pub fn arguments(input: &Path, output: &Path, plan: Plan) -> Vec<OsString> {
    let file = |path: &Path| {
        let mut arg = OsString::from("file:");
        arg.push(path);
        arg
    };
    let words = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();
    let mut args = words(&["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]);
    args.extend(words(&["-protocol_whitelist", "file", "-f", "mov", "-i"]));
    args.push(file(input));
    args.extend(words(&["-map", "0:v:0", "-map", "0:a:0?"]));
    args.extend(words(&["-map_metadata", "0"]));
    if let Some(hdr) = plan.tone_map {
        args.push("-vf".into());
        args.push(tone_map(hdr).into());
        // Said of the result too, not left to what the frames carry: a player that took
        // it for HDR still would show it wrong.
        args.extend(words(&["-color_primaries", "bt709", "-color_trc", "bt709"]));
        args.extend(words(&["-colorspace", "bt709"]));
    }
    args.extend(words(&["-fpsmax", "60"]));
    args.extend(words(&["-c:v", "libx264", "-preset", "veryfast"]));
    args.extend(words(&["-crf", "23", "-pix_fmt", "yuv420p"]));
    let audio = if plan.copy_audio { "copy" } else { "aac" };
    args.extend(words(&["-c:a", audio]));
    for key in BRAND_KEYS {
        args.extend(words(&["-metadata", &format!("{key}=")]));
    }
    args.extend(words(&["-movflags", "+faststart+use_metadata_tags"]));
    args.extend(words(&["-progress", "pipe:1", "-nostats", "-f", "mp4"]));
    args.push(file(output));
    args
}

/// What ffmpeg's `-progress` output has said so far. It writes blocks of `key=value`
/// lines, each ended by `progress=continue`, the last one by `progress=end`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[cfg(any(not(target_family = "wasm"), test))]
pub struct Progress {
    /// How much of the movie is written, by the movie's own clock: the most said yet.
    pub done: Option<Duration>,
    /// How many bytes are written.
    pub size: Option<u64>,
    /// `progress=end` came: all of it is written.
    pub ended: bool,
}

#[cfg(any(not(target_family = "wasm"), test))]
impl Progress {
    /// Takes one line of it. True when the line ends a block: then the share done is
    /// worth telling. Anything else (a value that is not a number, `N/A`, a negative
    /// time at the start, a line that is no `key=value`) changes nothing.
    pub fn line(&mut self, line: &str) -> bool {
        let Some((key, value)) = line.split_once('=') else {
            return false;
        };
        let value = value.trim();
        match key.trim() {
            // Both in microseconds: the second is misnamed in ffmpeg, and older ones
            // write only it.
            "out_time_us" | "out_time_ms" => {
                if let Ok(micros) = value.parse::<u64>() {
                    let now = Duration::from_micros(micros);
                    // Never back: the share told only grows.
                    self.done = Some(self.done.map_or(now, |done| done.max(now)));
                }
                false
            }
            "total_size" => {
                if let Ok(bytes) = value.parse::<u64>() {
                    self.size = Some(bytes);
                }
                false
            }
            "progress" => {
                self.ended |= value == "end";
                true
            }
            _ => false,
        }
    }

    /// The share done of a movie `length` long, in percent: never more than 99 until
    /// ffmpeg says it has ended, then 100. `None` while the length is not known (or
    /// shorter than a microsecond): no number rather than a wrong one.
    pub fn percent(&self, length: Option<Duration>) -> Option<u8> {
        if self.ended {
            return Some(100);
        }
        let length = length?.as_micros();
        if length == 0 {
            return None;
        }
        let done = self.done.unwrap_or_default();
        let share = done.as_micros().saturating_mul(100) / length;
        Some(u8::try_from(share.min(99)).unwrap_or(99))
    }
}

/// A video to look at, and to convert if it is HEVC.
#[cfg_attr(
    target_family = "wasm",
    expect(
        dead_code,
        reason = "read by the terminal's job only: the browser converts nothing"
    )
)]
pub struct Request {
    /// The app's number for it, carried by every answer.
    pub id: u64,
    /// The file the user attached; it is only read.
    pub input: PathBuf,
    /// What the converted file is called ([`converted_name`]): the room sees it.
    pub name: String,
    /// The most bytes the converted file may have (what the server takes, or what is
    /// tried when that is not known): ffmpeg is stopped once it has written more.
    pub limit: u64,
    /// Sent to, or dropped by the app: stop. ffmpeg is killed and its file removed.
    pub stop: oneshot::Receiver<()>,
}

/// Hand-written: the path and the name can say a lot about the user.
impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// What a look at a video, or its conversion, came to.
#[derive(Debug)]
#[cfg(any(not(target_family = "wasm"), test))]
pub enum Event {
    /// What was found of ffmpeg, when the video needed it (it is HEVC).
    Found(Found),
    /// Nothing to convert: no HEVC (or no movie at all), or no ffmpeg that can. The
    /// file goes as it is.
    Unchanged,
    /// Another video is being converted: this one is in line for its turn (one at a
    /// time) and is converted after those before it.
    Waiting,
    /// ffmpeg runs: the share done, if the movie's length is known.
    Progress(Option<u8>),
    /// The last word, one of four: the converted video.
    Done(Converted),
    /// ffmpeg could not be started, failed, got no further for a long while, or wrote
    /// no H.264 movie: the original goes as it is. Nothing of ffmpeg's is left.
    Failed,
    /// ffmpeg wrote more than the request's limit and was stopped: the original goes as
    /// it is. Nothing of ffmpeg's is left.
    TooLarge,
    /// It was told to stop: ffmpeg is gone and waited for, its file removed.
    Stopped,
}

/// An [`Event`] for the conversion with this number.
#[derive(Debug)]
#[cfg(any(not(target_family = "wasm"), test))]
pub struct Update {
    pub id: u64,
    pub event: Event,
}

/// A converted video, waiting to be sent.
#[derive(Debug)]
#[cfg(any(not(target_family = "wasm"), test))]
pub struct Converted {
    /// Removed when this is dropped.
    pub file: TempVideo,
    /// The file's size in bytes.
    pub size: u64,
}

/// A converted video in a file of its own: under the name the room sees, alone in a
/// private folder (`video-<random>`) of the profile's folder for videos (with its data,
/// on disk), owner-only; the file and its folder are gone when this is dropped (made
/// and removed in [`run`](mod@run)).
#[cfg_attr(
    target_family = "wasm",
    expect(
        dead_code,
        reason = "made by the terminal's job only: the browser converts nothing"
    )
)]
pub struct TempVideo {
    dir: PathBuf,
    path: PathBuf,
}

impl TempVideo {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Hand-written: the path names the user's folder and the video's name.
impl fmt::Debug for TempVideo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TempVideo")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_mp4_and_quicktime_files_are_looked_at() {
        for name in ["IMG_0042.MOV", "clip.mov", "a.b.mp4", "x.M4V", "old.qt"] {
            assert!(worth_a_look(name), "{name}");
        }
        for name in [
            "notes.txt",
            "mov",
            "clip.mkv",
            "film.webm",
            "IMG_0042.HEIC",
            "",
        ] {
            assert!(!worth_a_look(name), "{name}");
        }
        assert_eq!(converted_name("IMG_0042.MOV"), "IMG_0042.mp4");
        assert_eq!(converted_name("a.b.m4v"), "a.b.mp4");
        assert_eq!(converted_name("clip.mp4"), "clip.mp4");
        assert_eq!(converted_name("movie"), "movie.mp4");
        assert_eq!(converted_name(".MOV"), ".MOV.mp4");
    }

    #[test]
    fn what_ffmpeg_can_do_is_read_from_its_lists() {
        let encoders = "Encoders:\n V..... = Video\n ------\n V....D libx264              libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (codec h264)\n V....D libx264rgb           libx264 H.264 RGB\n A....D aac                  AAC (Advanced Audio Coding)\n";
        assert!(lists(encoders, "libx264"));
        assert!(lists(encoders, "aac"));
        assert!(!lists(encoders, "libx265"));
        // Named in another's description is not listed.
        assert!(!lists(encoders, "h264"));
        let filters = "Filters:\n  T.. = Timeline support\n ... tonemap           V->V       Conversion to/from different dynamic ranges.\n TSC zscale            V->V       Apply resizing, colorspace and bit depth conversion.\n";
        assert!(lists(filters, "tonemap") && lists(filters, "zscale"));
        assert!(!lists(filters, "scale"));
        assert!(!lists("", "libx264"));
    }

    fn words(args: &[OsString]) -> Vec<&str> {
        args.iter().map(|arg| arg.to_str().unwrap()).collect()
    }

    #[test]
    fn the_arguments_for_sdr_and_hdr() {
        let input = Path::new("/home/a/my clip -i x.MOV");
        let output =
            Path::new("/home/a/.local/share/matrix-rat/default/videos/video-1/my clip -i x.mp4");
        let plain = Plan {
            tone_map: None,
            copy_audio: true,
        };
        let sdr = arguments(input, output, plain);
        assert_eq!(
            words(&sdr),
            [
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-protocol_whitelist",
                "file",
                "-f",
                "mov",
                "-i",
                "file:/home/a/my clip -i x.MOV",
                "-map",
                "0:v:0",
                "-map",
                "0:a:0?",
                "-map_metadata",
                "0",
                "-fpsmax",
                "60",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-crf",
                "23",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "copy",
                "-metadata",
                "major_brand=",
                "-metadata",
                "minor_version=",
                "-metadata",
                "compatible_brands=",
                "-movflags",
                "+faststart+use_metadata_tags",
                "-progress",
                "pipe:1",
                "-nostats",
                "-f",
                "mp4",
                "file:/home/a/.local/share/matrix-rat/default/videos/video-1/my clip -i x.mp4",
            ]
        );
        // Never told not to turn the frames: ffmpeg's autorotation stays on.
        assert!(!words(&sdr).contains(&"-noautorotate"));
        assert!(!words(&sdr).contains(&"-vf"));
        // A name that starts like an option, or names a protocol, is a file all the same.
        for (name, said) in [
            ("-i", "file:-i"),
            ("-y.mov", "file:-y.mov"),
            ("http://x/a.mov", "file:http://x/a.mov"),
            ("concat:a.mov|b.mov", "file:concat:a.mov|b.mov"),
            ("c:d.mov", "file:c:d.mov"),
        ] {
            let args = arguments(Path::new(name), Path::new(name), plain);
            let args = words(&args);
            let at = args.iter().position(|word| *word == "-i").unwrap();
            assert_eq!(args[at + 1], said);
            assert_eq!(args.last(), Some(&said));
        }

        // HDR: the tone mapping, before the encoder, from what the file said the frames
        // are; a sound that is no AAC is made so.
        let tone_map = "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p";
        for (hdr, transfer) in [(Hdr::Hlg, "arib-std-b67"), (Hdr::Pq, "smpte2084")] {
            let plan = Plan {
                tone_map: Some(hdr),
                copy_audio: false,
            };
            let args = arguments(input, output, plan);
            let args = words(&args);
            let vf = args.iter().position(|word| *word == "-vf").unwrap();
            assert_eq!(
                args[vf + 1],
                format!(
                    "setparams=color_trc={transfer}:color_primaries=bt2020:colorspace=bt2020nc,{tone_map}"
                )
            );
            assert_eq!(
                args[vf + 2..vf + 8],
                [
                    "-color_primaries",
                    "bt709",
                    "-color_trc",
                    "bt709",
                    "-colorspace",
                    "bt709"
                ]
            );
            // The frames are capped after the filters too.
            let cap = args.iter().position(|word| *word == "-fpsmax").unwrap();
            assert!(vf < cap && cap < args.iter().position(|word| *word == "-c:v").unwrap());
            let audio = args.iter().position(|word| *word == "-c:a").unwrap();
            assert_eq!(args[audio + 1], "aac");
            assert_eq!(args.len(), sdr.len() + 8);
        }
    }

    #[test]
    fn the_plan_follows_the_movie_and_what_ffmpeg_can_do() {
        let movie = |hdr: Option<Hdr>, audio: Option<&[u8; 4]>| Movie {
            quicktime: true,
            codec: Some(*b"hvc1"),
            width: 1080,
            height: 1920,
            duration: None,
            hdr,
            audio: audio.copied(),
            mp4_sound: true,
        };
        let with = Converter::new(PathBuf::from("/bin/ffmpeg"), true);
        let without = Converter::new(PathBuf::from("/bin/ffmpeg"), false);
        let plan = |movie: &Movie, converter: &Converter| {
            let Plan {
                tone_map,
                copy_audio,
            } = Plan::for_movie(movie, converter);
            (tone_map, copy_audio)
        };
        // With zscale and tonemap: HDR is tone-mapped; without: converted plainly.
        let (hlg, pq) = (Some(Hdr::Hlg), Some(Hdr::Pq));
        assert_eq!(plan(&movie(hlg, Some(b"mp4a")), &with), (hlg, true));
        assert_eq!(plan(&movie(pq, Some(b"mp4a")), &with), (pq, true));
        assert_eq!(plan(&movie(hlg, Some(b"mp4a")), &without), (None, true));
        assert_eq!(plan(&movie(None, Some(b"mp4a")), &with), (None, true));
        // AAC is copied; anything else, or none, is AAC from ffmpeg.
        assert_eq!(plan(&movie(None, Some(b"lpcm")), &with), (None, false));
        assert_eq!(plan(&movie(None, None), &with), (None, false));
        assert_eq!(with.found(), Found::Ready { tone_map: true });
        // The path stays out of the log.
        assert_eq!(format!("{with:?}"), "Converter { tone_map: true, .. }");
    }

    /// Feeds `text` to a fresh progress, line by line; the percent after each block.
    fn blocks(text: &str, length: Option<Duration>) -> (Progress, Vec<Option<u8>>) {
        let mut progress = Progress::default();
        let mut told = Vec::new();
        for line in text.lines() {
            if progress.line(line) {
                told.push(progress.percent(length));
            }
        }
        (progress, told)
    }

    #[test]
    fn progress_is_read_from_ffmpegs_lines() {
        // As ffmpeg 6 and 7 write it, for a movie of ten seconds.
        let text = "frame=0\nfps=0.00\nout_time_us=N/A\nout_time_ms=N/A\nout_time=N/A\nspeed=N/A\nprogress=continue\n\
                    frame=120\nfps=60.00\nbitrate=1000.0kbits/s\ntotal_size=524288\nout_time_us=4200000\nout_time_ms=4200000\nout_time=00:00:04.200000\nspeed=2.1x\nprogress=continue\n\
                    frame=300\nout_time_us=9990000\nout_time_ms=9990000\nprogress=continue\n\
                    frame=301\nout_time_us=10010000\nprogress=continue\n\
                    frame=301\nout_time_us=10010000\nprogress=end\n";
        let ten = Some(Duration::from_secs(10));
        let (progress, told) = blocks(text, ten);
        assert_eq!(told, [Some(0), Some(42), Some(99), Some(99), Some(100)]);
        assert!(progress.ended);
        assert_eq!(progress.done, Some(Duration::from_micros(10_010_000)));

        // An older ffmpeg's `out_time_ms` alone: microseconds too.
        let (_, told) = blocks("out_time_ms=2500000\nprogress=continue\n", ten);
        assert_eq!(told, [Some(25)]);

        // Garbage changes nothing, and never panics.
        let garbage = "\n=\nout_time_us\nout_time_us=\nout_time_us=-9223372036854775807\nout_time_us=1e9\nout_time_us=99999999999999999999999\n\u{1b}[31m\nprogress\nprogrès=end\n";
        let (progress, told) = blocks(garbage, ten);
        assert_eq!(progress, Progress::default());
        assert!(told.is_empty());
        let (_, told) = blocks(
            "out_time_us=3000000\nnonsense\nout_time_us=x\nprogress=continue\n",
            ten,
        );
        assert_eq!(told, [Some(30)]);
        // Longer than the movie said: still not done until ffmpeg says so.
        let (_, told) = blocks(
            &format!("out_time_us={}\nprogress=continue\n", u64::MAX),
            ten,
        );
        assert_eq!(told, [Some(99)]);

        // With no length known: no number, until the end.
        let (_, told) = blocks(text, None);
        assert_eq!(told, [None, None, None, None, Some(100)]);
        // Nor with none, or less than a microsecond, to share.
        for length in [
            Duration::ZERO,
            Duration::from_nanos(1),
            Duration::from_nanos(999),
        ] {
            let (_, told) = blocks("out_time_us=1\nprogress=continue\n", Some(length));
            assert_eq!(told, [None], "{length:?}");
        }
        // The bytes written so far; and the time told never goes back.
        let (progress, told) = blocks(
            "total_size=1000\nout_time_us=5000000\nprogress=continue\n\
             total_size=N/A\nout_time_us=4000000\nprogress=continue\n\
             total_size=2500\nprogress=continue\n",
            ten,
        );
        assert_eq!(told, [Some(50), Some(50), Some(50)]);
        assert_eq!(progress.size, Some(2500));
        assert_eq!(progress.done, Some(Duration::from_secs(5)));
        // The end, with spaces and a carriage return about it.
        let (progress, told) = blocks("progress = end \r\n", ten);
        assert!(progress.ended);
        assert_eq!(told, [Some(100)]);
    }

    #[test]
    fn nothing_names_a_file_in_the_log() {
        let (_stop, stopped) = oneshot::channel();
        let request = Request {
            id: 7,
            input: PathBuf::from("/home/alice/secret/IMG_0042.MOV"),
            name: "IMG_0042.mp4".to_owned(),
            limit: 1000,
            stop: stopped,
        };
        let video = TempVideo {
            dir: PathBuf::from("/run/alice"),
            path: PathBuf::from("/run/alice/IMG_0042.mp4"),
        };
        let shown = format!("{request:?} {video:?} {:?}", Event::Failed);
        for private in ["alice", "secret", "IMG", "/run"] {
            assert!(!shown.contains(private), "{shown}");
        }
        // Not dropped as a file of ours: it was never made.
        std::mem::forget(video);
    }
}
