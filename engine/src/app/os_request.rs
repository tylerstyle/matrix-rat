//! What the app asks of the desktop or the browser's page: to open a link, to read the clipboard,
//! to notify. The app only puts the request down; the shell (`shell/terminal.rs`, or the page in
//! `web/`) takes it and does it. The other direction is in `shell_hooks.rs`.

/// What `App` asks of the desktop. The shell does it (see `shell::terminal::run`):
/// `App` starts no program and touches no window itself.
#[derive(Clone, PartialEq, Eq)]
pub enum OsRequest {
    /// A link, or a saved file, for the desktop's program for it (`xdg-open`).
    Open(String),
    /// Our window to the front: a desktop notification was clicked. The
    /// `notification_click_command` setting (see `focus`).
    RaiseWindow(String),
    /// The icon files written for desktop notifications go, and so does whatever is
    /// still on its way to be written: the session ended.
    ClearNoticeIcons,
    /// Remove the persisted local crash note (`last-crash.txt` on terminal, `mr.crash_note`
    /// in browser `localStorage`) when the user clears it in `Modal::CrashNote`.
    ClearCrashNote,
    /// Ask the browser for notification permission (emitted from "Allow notifications"
    /// inside a user gesture; ignored by the terminal shell).
    RequestNotificationPermission,
    /// The browser's: subscribe for pushes with the gateway's key (asking for
    /// notifications first where they are not allowed yet, inside the user's gesture),
    /// keeping a subscription made with this key, and answer
    /// `App::on_push_subscribed`. The terminal never gets it.
    PushSubscribe {
        request: u64,
        key: [u8; crate::push::KEY_LEN],
    },
    /// The browser's: drop the subscription for pushes, if there is one, and answer
    /// `App::on_push_unsubscribed` with it. The terminal never gets it.
    PushUnsubscribe { request: u64 },
    /// The browser's: the page goes to this address (a login by the browser, to the
    /// account service). The terminal never gets it.
    Navigate(String),
    /// The browser's: the page loads anew (after a logout, so that its start deletes the
    /// stores the SDK still holds open). The terminal never gets it.
    Reload,
    /// The browser's file picker, inside the user's gesture (Attach, and the avatar
    /// fields): only pictures if `images_only`, several files if `multiple`. What is
    /// chosen comes back through `App::on_files_for`, with the place that `App::file_place`
    /// names as the picker opens; nothing, if the picker is cancelled.
    /// Asked only on [`Platform::Browser`](crate::platform::Platform::Browser): the
    /// terminal takes paths.
    PickFiles { images_only: bool, multiple: bool },
    /// Save a file through the browser (a downloaded attachment or a room archive): the
    /// shell builds a `Blob` of `bytes` with `mime` and triggers a download under `name`
    /// (already cleaned; see `crate::files::safe_name`). Asked only on
    /// [`Platform::Browser`](crate::platform::Platform::Browser): the terminal writes
    /// into its download folder.
    Download {
        name: String,
        mime: String,
        content: crate::files::Content,
    },
    /// [`OsRequest::Download`] of a text that is secret (the recovery key, from the key
    /// backup popup): a `text/plain` file under `name`. The text is wiped from memory
    /// when the request is dropped, once handed to the browser.
    DownloadSecret {
        name: String,
        text: zeroize::Zeroizing<String>,
    },
    /// Read plain text from the browser clipboard (`navigator.clipboard.readText()`)
    /// inside a user gesture (the composer menu's or key bar's "Paste" entry on mobile
    /// browsers that show no native callout over the invisible field). The shell echoes
    /// `id` back via `App::on_clipboard_paste(id, text)` or `App::on_paste_failed(id)`.
    ReadClipboard { id: u64 },
    /// The browser's: ask for the origin's storage estimate
    /// (`navigator.storage.estimate()`) for the doctor opened as `generation`; the shell
    /// answers with `App::on_storage_estimate`. The terminal never gets it.
    EstimateStorage { generation: u64 },
    /// The browser's: tell the waiting service worker to activate the new build and reload
    /// (`service_worker::choose_update`). The terminal never gets it.
    ApplyUpdate,
    /// The browser's: decode compressed message image bytes off wasm linear memory via
    /// `createImageBitmap`, scaled to fit `target`; answered with
    /// [`App::on_browser_image_decoded`](super::App::on_browser_image_decoded). `original` carries
    /// the header-parsed dimensions so browsers lacking `ImageBitmapOptions` resize support (Safari
    /// < 17) can enforce a safe unresized pixel cap before decoding. When `anim_id` is `Some(aid)`,
    /// the compressed `Blob` is also kept in the JS animation store (outside wasm memory)
    /// under the stable per-key `aid` (independent of the still bitmap `id`).
    /// The terminal never gets it.
    DecodeImage {
        id: u64,
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
        target: (u32, u32),
        anim_id: Option<u64>,
    },
    /// The browser's: store already-fetched animated compressed bytes under the stable
    /// per-key `anim_id` in the JS animation store (independent of the still bitmap `id`,
    /// no re-decode of the still frame).
    StoreAnimBlob {
        anim_id: u64,
        bytes: Vec<u8>,
        mime: &'static str,
    },
    /// The browser's: decode and downscale an oversized (`> 512×512`) fallback avatar off
    /// wasm linear memory via `createImageBitmap` + offscreen `<canvas>`; answered with
    /// [`App::on_browser_avatar_scaled`](super::App::on_browser_avatar_scaled). The terminal never
    /// gets it.
    DownscaleAvatar {
        id: u64,
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
        /// `true` crops square for avatars (`96×96`); `false` preserves aspect ratio for
        /// custom emoji (`<= 128×128`).
        crop: bool,
    },
    /// The browser's: sample a small RGBA buffer (`max` ceiling) from a decoded
    /// `ImageBitmap` for half-block rendering; answered with
    /// [`App::on_browser_image_rgba`](super::App::on_browser_image_rgba). The terminal never gets
    /// it.
    SampleBitmapRgba { id: u64, max: (u32, u32) },
    /// The browser's: `.close()` and drop decoded `ImageBitmap`s that were evicted,
    /// replaced, closed, or cleared. The terminal never gets it.
    ReleaseImages(Vec<u64>),
    /// The browser's: get its audio element ready to play, inside this gesture of the
    /// user's (the key or tap that starts a sound). An iPhone lets a page play sound only
    /// from a gesture, and the sound's bytes come later ([`OsRequest::PlayAudio`]).
    /// `voice`: a voice message, for the lock screen's generic words while it loads. The
    /// terminal never gets it.
    UnlockAudio { voice: bool },
    /// The browser's: the sound the element was readied for ([`OsRequest::UnlockAudio`])
    /// will not come (its download was given up or failed, or its bytes showed a kind the
    /// page cannot play). Unless another sound plays there, the element lets its silent
    /// clip go and the lock screen names nothing. The terminal never gets it.
    ReleaseAudio,
    /// The browser's: play `bytes` (a `Blob` of type `mime`; empty: the browser looks) as
    /// sound `id`, in place of any other. What the element does comes back through
    /// [`App::on_audio`](super::App::on_audio). `voice`: a voice message, for the lock screen's
    /// generic words. The terminal never gets it.
    PlayAudio {
        id: u64,
        bytes: Vec<u8>,
        mime: &'static str,
        voice: bool,
        speed: crate::audio::PlaybackSpeed,
    },
    /// The browser's: play an unsent recorded voice-message preview `bytes` (`audio/ogg`)
    /// as sound `id` WITHOUT setting Media Session / lock-screen metadata. The terminal
    /// never gets it.
    PlayVoicePreview {
        id: u64,
        bytes: Vec<u8>,
        mime: &'static str,
        speed: crate::audio::PlaybackSpeed,
    },
    /// The browser's: pause or go on, move, or stop sound `id`. The terminal never gets
    /// it.
    AudioControl {
        id: u64,
        control: crate::audio::Control,
    },
    /// The browser's: unlock its long-lived `<video>` element inside this user gesture so
    /// iOS Safari allows playback with sound once the bytes arrive via
    /// [`OsRequest::PlayVideo`]. The terminal never gets it.
    UnlockVideo,
    /// The browser's: the video prepared by [`OsRequest::UnlockVideo`] will not play
    /// (cancelled, failed, over cap, or unsupported sniffed container); drop any silent
    /// unlock clip unless a newer video plays. The terminal never gets it.
    ReleaseVideo,
    /// The browser's: load `content` into the `<video>` overlay as a `Blob` of static type
    /// `mime` (empty: let the browser probe) for attempt `id` and start playback. Outcomes
    /// come back through [`App::on_video`](super::App::on_video). The terminal never gets it.
    PlayVideo {
        id: u64,
        content: crate::files::Content,
        mime: &'static str,
        gif_loop: bool,
    },
    /// The browser's: save the video already loaded in `<video>` (`Stage::Playing` or
    /// `Stage::TapToPlay`) straight from its existing `Blob` without re-fetching or
    /// re-decrypting. `name` is already cleaned with [`crate::files::safe_name`]. The
    /// terminal never gets it.
    DownloadVideo { name: String },
    /// The browser's: stop playback, clear `<video>` `src`, and revoke its `blob:` URL.
    /// The terminal never gets it.
    CloseVideo,
    /// The browser's: ask for the microphone (only on user action, when the opt-in
    /// setting is on) and record WebM/Opus as recording `id` within `limits`. Answers go
    /// through [`App::on_recording`](super::App::on_recording). The terminal never gets it.
    StartRecording {
        id: u64,
        limits: crate::audio::record::Limits,
    },
    /// The browser's: stop (keep) or cancel (discard) recording `id` and release the
    /// microphone track. The terminal never gets it.
    RecordControl {
        id: u64,
        control: crate::audio::record::RecordControl,
    },
}

impl OsRequest {
    /// Whether the shell still does it where the session ended before it came to it
    /// ([`App::forget_os_requests`](super::App::forget_os_requests)). What the user asked to have,
    /// and what takes something down, is done; what would begin something of a session that is over
    /// is not.
    pub(super) fn outlives_the_session(&self) -> bool {
        match self {
            // The user asked to have it, and it is whole without the session. A recovery key
            // is needed most just then.
            Self::DownloadSecret { .. } | Self::Download { .. } | Self::Open(_) => true,
            // They take down what the session had, or stop it.
            Self::ClearNoticeIcons
            | Self::PushUnsubscribe { .. }
            | Self::ReleaseImages(_)
            | Self::ReleaseAudio
            | Self::ReleaseVideo
            | Self::CloseVideo
            | Self::RecordControl { .. }
            | Self::AudioControl {
                control: crate::audio::Control::Stop,
                ..
            } => true,
            // The app's or the page's, whoever is logged in; to `Navigate` is a login.
            Self::ClearCrashNote
            | Self::ApplyUpdate
            | Self::Reload
            | Self::Navigate(_)
            | Self::RequestNotificationPermission
            | Self::EstimateStorage { .. } => true,
            // The notification that was clicked is of the session: its window has nothing to
            // show for it.
            Self::RaiseWindow(_) => false,
            // It would tell this browser of the account's messages.
            Self::PushSubscribe { .. } => false,
            // They play, or would let the page play.
            Self::UnlockAudio { .. }
            | Self::PlayAudio { .. }
            | Self::PlayVoicePreview { .. }
            | Self::AudioControl {
                control:
                    crate::audio::Control::TogglePause
                    | crate::audio::Control::Seek(_)
                    | crate::audio::Control::SetSpeed(_),
                ..
            }
            | Self::UnlockVideo
            | Self::PlayVideo { .. } => false,
            // It is of the video that closes.
            Self::DownloadVideo { .. } => false,
            // The microphone, files and the clipboard, for a chat or a window that is gone.
            Self::StartRecording { .. } | Self::PickFiles { .. } | Self::ReadClipboard { .. } => {
                false
            }
            // Pictures that nothing shows any more.
            Self::DecodeImage { .. }
            | Self::StoreAnimBlob { .. }
            | Self::DownscaleAvatar { .. }
            | Self::SampleBitmapRgba { .. } => false,
        }
    }
}

/// Hand-written: a link, a file's path or name, its bytes and a command line are the
/// user's.
impl std::fmt::Debug for OsRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Open(_) => "Open",
            Self::RaiseWindow(_) => "RaiseWindow",
            Self::ClearNoticeIcons => "ClearNoticeIcons",
            Self::ClearCrashNote => "ClearCrashNote",
            Self::RequestNotificationPermission => "RequestNotificationPermission",
            Self::PushSubscribe { request, .. } => {
                return write!(f, "PushSubscribe(request {request})");
            }
            Self::PushUnsubscribe { request } => {
                return write!(f, "PushUnsubscribe(request {request})");
            }
            Self::Navigate(_) => "Navigate",
            Self::Reload => "Reload",
            Self::PickFiles {
                images_only,
                multiple,
            } => {
                return f
                    .debug_struct("PickFiles")
                    .field("images_only", images_only)
                    .field("multiple", multiple)
                    .finish();
            }
            Self::Download { content, .. } => {
                return write!(f, "Download({} bytes)", content.size());
            }
            Self::DownloadSecret { .. } => "DownloadSecret",
            Self::ReadClipboard { .. } => "ReadClipboard",
            Self::EstimateStorage { generation } => {
                return write!(f, "EstimateStorage({generation})");
            }
            Self::ApplyUpdate => "ApplyUpdate",
            Self::DecodeImage {
                id,
                bytes,
                mime,
                original,
                target,
                anim_id,
            } => {
                return f
                    .debug_struct("DecodeImage")
                    .field("id", id)
                    .field("bytes_len", &bytes.len())
                    .field("mime", mime)
                    .field("original", original)
                    .field("target", target)
                    .field("anim_id", anim_id)
                    .finish();
            }
            Self::StoreAnimBlob {
                anim_id,
                bytes,
                mime,
            } => {
                return f
                    .debug_struct("StoreAnimBlob")
                    .field("anim_id", anim_id)
                    .field("bytes_len", &bytes.len())
                    .field("mime", mime)
                    .finish();
            }
            Self::DownscaleAvatar {
                id,
                bytes,
                mime,
                original,
                crop,
            } => {
                return f
                    .debug_struct("DownscaleAvatar")
                    .field("id", id)
                    .field("bytes_len", &bytes.len())
                    .field("mime", mime)
                    .field("original", original)
                    .field("crop", crop)
                    .finish();
            }
            Self::SampleBitmapRgba { id, max } => {
                return f
                    .debug_struct("SampleBitmapRgba")
                    .field("id", id)
                    .field("max", max)
                    .finish();
            }
            Self::ReleaseImages(ids) => {
                return f
                    .debug_struct("ReleaseImages")
                    .field("count", &ids.len())
                    .field("ids", ids)
                    .finish();
            }
            Self::UnlockAudio { voice } => {
                return f.debug_struct("UnlockAudio").field("voice", voice).finish();
            }
            Self::ReleaseAudio => "ReleaseAudio",
            Self::PlayAudio {
                id,
                bytes,
                mime,
                voice,
                speed,
            } => {
                return f
                    .debug_struct("PlayAudio")
                    .field("id", id)
                    .field("bytes_len", &bytes.len())
                    .field("mime", mime)
                    .field("voice", voice)
                    .field("speed", speed)
                    .finish();
            }
            Self::PlayVoicePreview {
                id,
                bytes,
                mime,
                speed,
            } => {
                return f
                    .debug_struct("PlayVoicePreview")
                    .field("id", id)
                    .field("bytes_len", &bytes.len())
                    .field("mime", mime)
                    .field("speed", speed)
                    .finish();
            }
            Self::AudioControl { id, control } => {
                return f
                    .debug_struct("AudioControl")
                    .field("id", id)
                    .field("control", control)
                    .finish();
            }
            Self::UnlockVideo => "UnlockVideo",
            Self::ReleaseVideo => "ReleaseVideo",
            Self::PlayVideo {
                id,
                content,
                mime,
                gif_loop,
            } => {
                return f
                    .debug_struct("PlayVideo")
                    .field("id", id)
                    .field("bytes_len", &content.size())
                    .field("mime", mime)
                    .field("gif_loop", gif_loop)
                    .finish();
            }
            Self::DownloadVideo { .. } => "DownloadVideo",
            Self::CloseVideo => "CloseVideo",
            Self::StartRecording { id, .. } => {
                return f
                    .debug_struct("StartRecording")
                    .field("id", id)
                    .finish_non_exhaustive();
            }
            Self::RecordControl { id, control } => {
                return f
                    .debug_struct("RecordControl")
                    .field("id", id)
                    .field("control", control)
                    .finish();
            }
        })
    }
}
