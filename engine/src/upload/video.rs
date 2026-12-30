//! What is sent beside a video: its size, length and a picture of it. A video of QuickTime's kind that holds
//! what an MP4 holds is sent as an MP4, which more programs play.

use std::time::Duration;

use super::picture::{Thumbnail, validated_blurhash, validated_thumbnail};
use crate::files::VideoMeta;
use crate::images::{BlurHash, MAX_DECODE_SIDE};
use crate::movie::Movie;

pub struct Video {
    pub width: u32,
    pub height: u32,
    pub duration: Option<Duration>,
    pub thumbnail: Option<Thumbnail>,
    /// A blurred preview of its small version ([`Picture::blurhash`](super::picture::Picture::blurhash)).
    pub blurhash: Option<BlurHash>,
}

/// What a video file says of its size and length, within the same bounds as the
/// browser's; no small version (the terminal makes none).
fn movie_video(movie: Movie) -> Option<Video> {
    if movie.width == 0
        || movie.height == 0
        || movie.width > MAX_DECODE_SIDE
        || movie.height > MAX_DECODE_SIDE
    {
        return None;
    }
    Some(Video {
        width: movie.width,
        height: movie.height,
        duration: movie.duration.and_then(crate::audio::bounded_duration),
        thumbnail: None,
        blurhash: None,
    })
}

/// `name` with `.mp4` for its `.mov` (or `.qt`): the file is an MP4 now. A name that is
/// only the ending (`.mov`, a hidden file's) is no such name, and stays.
fn mp4_name(name: String) -> String {
    match name.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty()
                && (extension.eq_ignore_ascii_case("mov")
                    || extension.eq_ignore_ascii_case("qt")) =>
        {
            format!("{stem}.mp4")
        }
        _ => name,
    }
}

/// Validates browser-extracted video metadata against engine bounds (fail-open).
fn validated_video(meta: &VideoMeta) -> Option<Video> {
    if meta.width == 0
        || meta.height == 0
        || meta.width > MAX_DECODE_SIDE
        || meta.height > MAX_DECODE_SIDE
    {
        return None;
    }
    let duration = meta
        .duration
        .filter(|d| !d.is_zero())
        .and_then(crate::audio::bounded_duration);
    let thumbnail = meta.thumbnail.as_ref().and_then(validated_thumbnail);
    Some(Video {
        width: meta.width,
        height: meta.height,
        duration,
        thumbnail,
        blurhash: meta.thumbnail.as_ref().and_then(validated_blurhash),
    })
}

/// A QuickTime video whose tracks an MP4 holds (an iPhone's .mov), as [`Movie`] read
/// it, made an MP4: the brand in its first bytes (`head`, where its `ftyp` box is)
/// rewritten in place, and its `name` given `.mp4`. Its new type; `None` (and nothing
/// changed) for any other file.
pub(super) fn as_mp4(
    head: &mut [u8],
    movie: Option<Movie>,
    name: &mut String,
) -> Option<&'static str> {
    if movie.is_some_and(|movie| movie.mp4_in_all_but_brand())
        && crate::movie::quicktime_to_mp4(head)
    {
        *name = mp4_name(std::mem::take(name));
        Some("video/mp4")
    } else {
        None
    }
}

/// A video's size and length (and poster): what the browser found (`video`), else
/// what the file says (`movie`); a length the browser could not tell is the file's.
pub(super) fn video_details(video: Option<&VideoMeta>, movie: Option<Movie>) -> Option<Video> {
    match video.and_then(validated_video) {
        Some(given) => Some(Video {
            duration: given.duration.or_else(|| {
                movie
                    .and_then(|movie| movie.duration)
                    .and_then(crate::audio::bounded_duration)
            }),
            ..given
        }),
        None => movie.and_then(movie_video),
    }
}

#[cfg(test)]
mod tests;
