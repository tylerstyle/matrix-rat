//! What is attached to a message: a file, a sound or a video ([`Attachment`]), or a picture
//! ([`ImageInfo`]). Here is what its sender says of it, and where the worker fetches it. The
//! pictures themselves are in `crate::images`.

use std::fmt;

use crate::images::BlurHash;

/// What kind of attachment this is, for typed labels and playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MediaKind {
    #[default]
    File,
    Audio,
    Voice,
    Video,
    Picture,
}

/// Something that can be saved to disk: a file, or the original of a picture.
#[derive(Clone)]
pub struct Attachment {
    /// The file's `mxc://` address.
    pub key: String,
    /// File name as the sender gave it, safe to show (not yet safe as a path).
    pub name: String,
    /// Size in bytes, as stated by the sender.
    pub size: Option<u64>,
    pub kind: MediaKind,
    pub source: Box<matrix_sdk::ruma::events::room::MediaSource>,
    /// For voice and audio: what the sender said about the sound, to draw how far it
    /// has played.
    pub audio: Option<std::sync::Arc<AudioMeta>>,
    /// Stated MIME type from the sender (e.g. `"video/mp4"`), untrusted and never logged.
    pub mime: Option<String>,
    /// Bridged silent looping video (`fi.mau.gif == true` on `m.video`).
    pub gif_loop: bool,
}

/// Hand-written: an encrypted source carries the key of the file, and the name and MIME
/// type come from the sender.
impl std::fmt::Debug for Attachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Attachment({:?}, size: {:?}, audio: {:?}, mime: {}, gif_loop: {})",
            self.kind,
            self.size,
            self.audio,
            self.mime.is_some(),
            self.gif_loop
        )
    }
}

/// What a voice or audio message says about its sound. From the sender, so bounded
/// (see `crate::audio`): the length is believable, the waveform short.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct AudioMeta {
    pub duration: Option<std::time::Duration>,
    /// Loudness along the sound, from 0 to 1024; at most a few hundred values.
    pub waveform: Vec<u16>,
    /// The stated type (`audio/ogg`), only to give the played copy a file ending.
    pub mime: Option<String>,
}

/// Hand-written: only the shape (the type is the sender's text).
impl fmt::Debug for AudioMeta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioMeta")
            .field("duration", &self.duration)
            .field("waveform", &self.waveform.len())
            .field("mime", &self.mime.is_some())
            .finish()
    }
}

/// A picture attached to a message.
#[derive(Clone)]
pub struct ImageInfo {
    /// Identifies the picture in the image cache (its `mxc://` address).
    pub key: String,
    pub source: ImageSource,
    /// File name, safe to show.
    pub name: String,
    /// Text the sender wrote under the picture.
    pub caption: Option<String>,
    /// Pixel size as stated by the sender; used for layout and to skip browser downloads
    /// when no thumbnail exists (untrusted: decoded headers are still checked).
    pub dimensions: Option<(u32, u32)>,
    /// File size in bytes, as stated by the sender.
    pub size: Option<u64>,
    /// MIME type as stated by the sender (e.g. `"image/jpeg"`), untrusted.
    pub mime: Option<String>,
    /// Whether this picture is an `m.sticker` (small size, no caption line).
    pub sticker: bool,
    /// A blurred preview of it, as the sender made it: drawn in its place until the
    /// picture is there. On the message rather than in the image cache, so it is still
    /// here after the cache let go of the picture.
    pub blurhash: Option<BlurHash>,
    /// Whether it moves (a GIF, an animated sticker), if its sender said so.
    pub animated: Option<bool>,
}

/// Hand-written: its address, its name, its mime type, its preview and the caption stay
/// out of logs.
impl fmt::Debug for ImageInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageInfo")
            .field("source", &self.source)
            .field("caption", &self.caption.is_some())
            .field("dimensions", &self.dimensions)
            .field("size", &self.size)
            .field("mime", &self.mime.is_some())
            .field("sticker", &self.sticker)
            .field("blurhash", &self.blurhash.is_some())
            .field("animated", &self.animated)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub enum ImageSource {
    /// A picture made up by the app itself, for the demo.
    Demo,
    Matrix(Box<MediaRef>),
}

/// Where the Matrix worker finds a picture.
#[derive(Clone)]
pub struct MediaRef {
    pub full: matrix_sdk::ruma::events::room::MediaSource,
    /// A smaller version provided by the sender, with its size in bytes if stated.
    pub thumbnail: Option<(matrix_sdk::ruma::events::room::MediaSource, Option<u64>)>,
}

/// Hand-written: an encrypted source carries the key of the file.
impl std::fmt::Debug for ImageSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Demo => "Demo",
            Self::Matrix(_) => "Matrix",
        })
    }
}

impl ImageInfo {
    /// Whether this picture may be a JPEG that can be DCT-scaled (down to 1/8) during
    /// decoding. Uses the sender's declared MIME type when present, otherwise falls back
    /// to the file extension (returning `false` only for known non-JPEG formats).
    pub fn may_dct_scale(&self) -> bool {
        if let Some(mime) = self.mime.as_deref() {
            let base = mime.split(';').next().unwrap_or(mime).trim();
            return base.eq_ignore_ascii_case("image/jpeg")
                || base.eq_ignore_ascii_case("image/jpg");
        }
        let ext = self
            .name
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase());
        !matches!(
            ext.as_deref(),
            Some("png" | "webp" | "gif" | "bmp" | "svg" | "avif" | "heic" | "heif")
        )
    }

    /// The original file of the picture, for saving. The demo picture has none.
    pub fn attachment(&self) -> Option<Attachment> {
        match &self.source {
            ImageSource::Demo => None,
            ImageSource::Matrix(media) => Some(Attachment {
                key: self.key.clone(),
                name: self.name.clone(),
                size: self.size,
                kind: MediaKind::Picture,
                source: Box::new(media.full.clone()),
                audio: None,
                mime: self.mime.clone(),
                gif_loop: false,
            }),
        }
    }
}
