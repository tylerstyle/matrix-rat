//! Pure rules for browser video poster frame extraction on upload (Task 199): deciding
//! which picked files to probe, validating video dimensions and duration, capping poster
//! dimensions to the engine's upload thumbnail box (`UPLOAD_THUMBNAIL`, 800×600), picking
//! a non-black seek timestamp, and validating JPEG poster bytes. Tested natively in
//! `cargo test --workspace`.

use std::sync::Arc;
use std::time::Duration;

use matrix_rat_engine::engine::{
    BlurHash, BrowserThumbnail, MAX_DECODE_SIDE, MAX_MEDIA_DURATION, MAX_VIDEO_THUMBNAIL_BYTES,
    UPLOAD_THUMBNAIL, VideoMeta, fit_within,
};

/// Strict total time budget for decoding metadata, seeking a frame, and encoding the
/// JPEG poster. Exceeding it fails open and uploads the video without a poster.
pub const POSTER_TIMEOUT: Duration = Duration::from_secs(3);

/// JPEG encoding quality passed to `HTMLCanvasElement.toBlob("image/jpeg", quality)`,
/// matching the engine's still-image thumbnail encoder (quality 80).
pub const JPEG_QUALITY: f64 = 0.80;

/// MIME type written for extracted video poster thumbnails.
pub const POSTER_MIME: &str = "image/jpeg";

/// Time kept at the end of [`POSTER_TIMEOUT`] for the JPEG encode: frames are drawn and
/// checked only until then.
pub const ENCODE_RESERVE: Duration = Duration::from_millis(400);

/// The size a frame is checked at for a picture ([`is_blank_frame`]): drawn this small,
/// its pixels read back are 4 KiB a frame, not the poster's 1.4 MiB. Scaling averages
/// pixels, and by the rule an averaged pixel is never brighter than its pixels were on
/// average (the brightest channel of a mean is at most the mean of the brightest
/// channels): a frame taken here is one the poster's size would have taken too; a dim
/// one may be waited past.
pub const PROBE: (u32, u32) = (32, 32);

/// Longest single wait for the next frame while looking for one that is not blank; also
/// the polling step where the browser has no `requestVideoFrameCallback`.
pub const FRAME_WAIT: Duration = Duration::from_millis(150);

/// Average brightness (0-255, each pixel's brightest channel) below which a drawn frame
/// counts as black: about 3 %. A covered lens gives frames of 1-2 with sensor noise
/// well above that in single pixels (OnePlus round), so a per-pixel limit is not enough;
/// a dim but real scene stays above it.
const BLANK_MEAN: u64 = 8;

/// Minimum video duration (seconds) for which seeking past `t = 0` is attempted; shorter
/// clips capture the first decoded frame directly to avoid seeking past the sole keyframe.
const MIN_SEEK_DURATION: f64 = 0.02;

/// Preferred seek offset (seconds) to avoid a blank/black `t = 0` fade-in frame.
const MAX_SEEK_OFFSET: f64 = 0.1;

/// Video file extensions probed when the browser leaves `File.type` empty or generic.
const VIDEO_EXTENSIONS: [&str; 7] = ["mp4", "m4v", "webm", "ogv", "mov", "qt", "mkv"];

/// Whether a picked browser `File` should be probed for a video poster frame.
///
/// Probing is fail-open: unsupported codecs or corrupt containers return `None` and
/// upload as normal files/videos. Non-video MIME types (e.g. `image/png`) are skipped
/// even if the filename ends in `.mp4`.
pub fn is_video_candidate(mime: &str, name: &str) -> bool {
    let essence = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if essence.starts_with("video/") {
        return true;
    }
    if !essence.is_empty() && essence != "application/octet-stream" {
        return false;
    }
    let ext = name
        .rsplit('.')
        .next()
        .filter(|ext| ext.len() < name.len())
        .map(str::to_ascii_lowercase);
    ext.as_deref()
        .is_some_and(|ext| VIDEO_EXTENSIONS.contains(&ext))
}

/// Validates reported `videoWidth` and `videoHeight` against the engine's decode bounds.
pub fn video_dimensions(width: u32, height: u32) -> Option<(u32, u32)> {
    (width >= 1 && height >= 1 && width <= MAX_DECODE_SIDE && height <= MAX_DECODE_SIDE)
        .then_some((width, height))
}

/// Computes aspect-preserving poster canvas dimensions capped at `UPLOAD_THUMBNAIL`
/// (`800×600`) without upscaling smaller videos.
pub fn poster_size(width: u32, height: u32) -> Option<(u32, u32)> {
    let (w, h) = video_dimensions(width, height)?;
    let (tw, th) = fit_within((w, h), UPLOAD_THUMBNAIL);
    (tw >= 1 && th >= 1 && tw <= UPLOAD_THUMBNAIL.0 && th <= UPLOAD_THUMBNAIL.1).then_some((tw, th))
}

/// Computes a safe seek timestamp (`min(0.1, duration * 0.1)`) to avoid a black `t = 0`
/// frame, or `None` for unknown (`NaN`/`Infinity`) or ultra-short (`< 20 ms`) durations.
pub fn seek_time(duration: f64) -> Option<f64> {
    if !duration.is_finite() || duration < MIN_SEEK_DURATION {
        return None;
    }
    Some((duration * 0.1).min(MAX_SEEK_OFFSET))
}

/// Whether drawn RGBA pixels hold no picture: transparent (nothing drawn) or black to
/// the eye on average. A browser that has no decoded frame to give draws nothing or
/// black (iOS Safari for a video that never played, Chrome now and then right after
/// `seeked`); such a poster would show other people a black box, so none is sent.
pub fn is_blank_frame(rgba: &[u8]) -> bool {
    let pixels = rgba.as_chunks::<4>().0;
    let sum: u64 = pixels
        .iter()
        .map(|px| {
            if px[3] == 0 {
                0
            } else {
                u64::from(px[0].max(px[1]).max(px[2]))
            }
        })
        .sum();
    sum < BLANK_MEAN * pixels.len() as u64 || pixels.is_empty()
}

/// Converts a browser `HTMLMediaElement.duration` (seconds) into a bounded [`Duration`],
/// rejecting `NaN`, `Infinity`, zero/negative, or durations beyond [`MAX_MEDIA_DURATION`].
pub fn video_duration(seconds: f64) -> Option<Duration> {
    let max = MAX_MEDIA_DURATION.as_secs_f64();
    if !seconds.is_finite() || seconds <= 0.0 || seconds > max {
        return None;
    }
    Some(Duration::from_secs_f64(seconds))
}

/// Whether `bytes` is a plausible non-empty JPEG poster within [`MAX_VIDEO_THUMBNAIL_BYTES`].
pub fn check_thumbnail_bytes(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.len() <= MAX_VIDEO_THUMBNAIL_BYTES
        && bytes.starts_with(&[0xff, 0xd8, 0xff])
}

/// Assembles validated [`VideoMeta`] from raw browser measurements and optional JPEG bytes
/// with the blurred preview of the same frame.
pub fn build_video_meta(
    width: u32,
    height: u32,
    duration_secs: f64,
    thumb: Option<(Vec<u8>, Option<BlurHash>)>,
) -> Option<VideoMeta> {
    let (width, height) = video_dimensions(width, height)?;
    let (thumb_w, thumb_h) = poster_size(width, height)?;
    let duration = video_duration(duration_secs);
    let thumbnail =
        thumb
            .filter(|(bytes, _)| check_thumbnail_bytes(bytes))
            .map(|(bytes, blurhash)| BrowserThumbnail {
                width: thumb_w,
                height: thumb_h,
                mime: POSTER_MIME,
                bytes: Arc::from(bytes),
                blurhash,
            });
    Some(VideoMeta {
        width,
        height,
        duration,
        thumbnail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_candidate_uses_mime_first_and_extension_when_generic() {
        assert!(is_video_candidate("video/mp4", "clip"));
        assert!(is_video_candidate("VIDEO/WEBM; codecs=vp9", "a.bin"));
        assert!(is_video_candidate("video/quicktime", "IMG_0001.MOV"));
        // Empty or octet-stream MIME falls back to video extensions.
        assert!(is_video_candidate("", "movie.webm"));
        assert!(is_video_candidate("application/octet-stream", "clip.MP4"));
        assert!(is_video_candidate("", "take.mov"));
        assert!(is_video_candidate("", "take.QT"));
        assert!(is_video_candidate("", "film.mkv"));
        // Explicit non-video MIME is never probed even with a video extension.
        assert!(!is_video_candidate("image/png", "fake.mp4"));
        assert!(!is_video_candidate("audio/ogg", "voice.webm"));
        assert!(!is_video_candidate("text/plain", "notes.txt"));
        assert!(!is_video_candidate("", "mp4"));
        assert!(!is_video_candidate("", "readme.txt"));
    }

    #[test]
    fn dimensions_and_poster_size_enforce_bounds_and_thumbnail_cap() {
        // Rejected bounds: zero or above MAX_DECODE_SIDE.
        assert_eq!(video_dimensions(0, 480), None);
        assert_eq!(video_dimensions(640, 0), None);
        assert_eq!(video_dimensions(MAX_DECODE_SIDE + 1, 1080), None);
        assert_eq!(video_dimensions(1920, MAX_DECODE_SIDE + 1), None);
        assert_eq!(poster_size(0, 100), None);
        assert_eq!(poster_size(MAX_DECODE_SIDE + 1, 100), None);

        // Smaller than 800×600: kept as-is (never upscaled).
        assert_eq!(poster_size(320, 240), Some((320, 240)));
        assert_eq!(poster_size(800, 600), Some((800, 600)));

        // Landscape 16:9 HD/4K capped cleanly to width 800.
        assert_eq!(poster_size(1920, 1080), Some((800, 450)));
        assert_eq!(poster_size(3840, 2160), Some((800, 450)));

        // Portrait phone video (1080×1920) capped cleanly to height 600 (1080 * 600 / 1920 = 337).
        assert_eq!(poster_size(1080, 1920), Some((337, 600)));

        // Extreme aspect ratio stays >= 1 px on the short side and <= THUMBNAIL.
        let (w, h) = poster_size(MAX_DECODE_SIDE, 1).unwrap();
        assert!(w <= UPLOAD_THUMBNAIL.0 && h >= 1 && h <= UPLOAD_THUMBNAIL.1);
    }

    #[test]
    fn seek_time_and_duration_handle_edge_values() {
        assert_eq!(seek_time(10.0), Some(0.1));
        assert_eq!(seek_time(1.0), Some(0.1));
        assert!((seek_time(0.5).unwrap() - 0.05).abs() < 1e-9);
        assert!((seek_time(0.02).unwrap() - 0.002).abs() < 1e-9);
        assert_eq!(seek_time(0.019), None);
        assert_eq!(seek_time(0.0), None);
        assert_eq!(seek_time(-1.0), None);
        assert_eq!(seek_time(f64::NAN), None);
        assert_eq!(seek_time(f64::INFINITY), None);

        assert_eq!(video_duration(2.5), Some(Duration::from_millis(2500)));
        assert_eq!(video_duration(0.0), None);
        assert_eq!(video_duration(-3.0), None);
        assert_eq!(video_duration(f64::NAN), None);
        assert_eq!(video_duration(f64::INFINITY), None);
        assert_eq!(video_duration(MAX_MEDIA_DURATION.as_secs_f64() + 1.0), None);
        assert_eq!(
            video_duration(MAX_MEDIA_DURATION.as_secs_f64()),
            Some(MAX_MEDIA_DURATION)
        );
    }

    #[test]
    fn blank_frames_are_transparent_or_black_on_average() {
        let px = |r: u8, g: u8, b: u8, a: u8| [r, g, b, a];
        let frame = |pixels: &[[u8; 4]]| pixels.concat();
        // An undrawn canvas (transparent) and a black decode are blank, JPEG noise included.
        assert!(is_blank_frame(&frame(&[px(0, 0, 0, 0); 64])));
        assert!(is_blank_frame(&frame(&[px(0, 0, 0, 255); 64])));
        assert!(is_blank_frame(&frame(&[
            px(10, 3, 7, 255),
            px(0, 0, 0, 255)
        ])));
        assert!(is_blank_frame(&[]));
        // A covered lens: mean about 2 with noisy pixels far above the limit.
        let mut covered = vec![px(2, 1, 2, 255); 1000];
        for p in covered.iter_mut().step_by(50) {
            *p = px(40, 30, 35, 255);
        }
        assert!(is_blank_frame(&frame(&covered)));
        // A dim but real scene, and a dark one with a light in it, are pictures.
        assert!(!is_blank_frame(&frame(&[px(12, 10, 9, 255); 100])));
        let mut night = vec![px(3, 3, 4, 255); 1000];
        for p in night.iter_mut().take(100) {
            *p = px(120, 110, 90, 255);
        }
        assert!(!is_blank_frame(&frame(&night)));
        // Brightness is the brightest channel: a saturated colour counts in full.
        assert!(!is_blank_frame(&frame(&[
            px(0, 0, 255, 255),
            px(0, 0, 0, 255)
        ])));
        // Colour under a transparent pixel does not count (nothing was drawn there).
        assert!(is_blank_frame(&frame(&[px(200, 200, 200, 0)])));
        // The budget leaves the encode its time and polls in short steps.
        assert!(ENCODE_RESERVE < POSTER_TIMEOUT && FRAME_WAIT < ENCODE_RESERVE);
    }

    #[test]
    fn build_video_meta_validates_jpeg_bytes_and_fails_open() {
        let valid_jpeg = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10];
        let meta = build_video_meta(1920, 1080, 4.25, Some((valid_jpeg.clone(), None))).unwrap();
        assert_eq!((meta.width, meta.height), (1920, 1080));
        assert_eq!(meta.duration, Some(Duration::from_millis(4250)));
        let thumb = meta.thumbnail.unwrap();
        assert_eq!((thumb.width, thumb.height), (800, 450));
        assert_eq!(thumb.mime, "image/jpeg");
        assert_eq!(&*thumb.bytes, valid_jpeg.as_slice());
        assert!(thumb.blurhash.is_none());
        // With the blurred preview of the same frame.
        let blurhash = BlurHash::of_rgba(32, 18, vec![90; 32 * 18 * 4]);
        assert!(blurhash.is_some());
        let poster = Some((valid_jpeg.clone(), blurhash.clone()));
        let meta = build_video_meta(1920, 1080, 4.25, poster).unwrap();
        assert_eq!(meta.thumbnail.unwrap().blurhash, blurhash);

        // Non-JPEG or empty or oversized bytes drop only the thumbnail (fail-open).
        let no_thumb =
            build_video_meta(640, 360, f64::INFINITY, Some((b"not jpeg".to_vec(), None))).unwrap();
        assert_eq!((no_thumb.width, no_thumb.height), (640, 360));
        assert_eq!(no_thumb.duration, None);
        assert!(no_thumb.thumbnail.is_none());

        let too_big: Vec<u8> = vec![0xff, 0xd8, 0xff, 0x00]
            .into_iter()
            .chain(std::iter::repeat_n(0u8, MAX_VIDEO_THUMBNAIL_BYTES))
            .collect();
        assert!(!check_thumbnail_bytes(&too_big));
        assert!(
            build_video_meta(640, 360, 1.0, Some((too_big, None)))
                .unwrap()
                .thumbnail
                .is_none()
        );

        // Zero or out-of-bounds dimensions return None.
        assert_eq!(
            build_video_meta(0, 360, 1.0, Some((valid_jpeg, None))),
            None
        );
    }
}
