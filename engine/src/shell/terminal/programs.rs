//! The programs that the app runs beside itself (player, recorder, transcription, summary,
//! converting a video) are tasks of the shell: starting one so that the app hears of its end
//! even if it panics, and waiting for them. How a program is started and killed is in
//! `child.rs`.

use std::time::Duration;

use crate::rt;

/// Names mpv's control socket in `dir`, the private folder of sounds, before the player
/// starts: other players get none.
pub(super) fn name_socket(request: &mut crate::audio::Request, dir: &std::path::Path) {
    if request.player.controllable() {
        request.socket = crate::audio::socket_path(dir);
    }
}

/// Waits up to `grace` for `tasks` to end on their own. Returns `false` if any task
/// outlived the grace and had to be aborted (after aborting, drains briefly so drop
/// handlers — such as killing child process groups — run before returning).
pub(super) async fn drain_or_abort(tasks: &mut rt::JoinSet<()>, grace: Duration) -> bool {
    if tasks.is_empty() {
        return true;
    }
    let done = async { while tasks.join_next().await.is_some() {} };
    if rt::timeout(grace, done).await.is_ok() {
        return true;
    }
    tasks.abort_all();
    let aborted = async { while tasks.join_next().await.is_some() {} };
    let _ = rt::timeout(Duration::from_millis(500), aborted).await;
    false
}

/// Runs a shell child task (`audio`, `record`, `textcmd`, `catchup`, `transcode`) with
/// panic recovery so a panic delivers `on_panic()` instead of wedging UI guards.
pub(super) async fn spawn_guarded_shell_child<F, T>(
    label: &'static str,
    work: F,
    news: tokio::sync::mpsc::UnboundedSender<T>,
    on_panic: impl FnOnce() -> T,
) where
    F: std::future::Future<Output = ()>,
{
    crate::reply_guard::run_or_reply_on_panic(label, work, move || {
        let _ = news.send(on_panic());
    })
    .await;
}

/// Creates a transcription WAV temp file off the async UI thread via `spawn_blocking`.
pub(super) fn spawn_wav_temp_file(
    request: crate::app::WavRequest,
    back: tokio::sync::mpsc::UnboundedSender<(
        crate::app::WavRequest,
        std::io::Result<crate::audio::TempAudio>,
    )>,
    wav_tasks: &mut rt::JoinSet<()>,
) {
    wav_tasks.spawn(async move {
        let dir = request.dir.clone();
        let wav = tokio::task::spawn_blocking(move || create_wav_temp_file_sync(&dir))
            .await
            .unwrap_or_else(|_| Err(std::io::Error::other("wav temp file task failed")));
        let _ = back.send((request, wav));
    });
}

#[cfg(test)]
pub(super) static LAST_WAV_THREAD: std::sync::Mutex<Option<std::thread::ThreadId>> =
    std::sync::Mutex::new(None);

fn create_wav_temp_file_sync(dir: &std::path::Path) -> std::io::Result<crate::audio::TempAudio> {
    #[cfg(test)]
    {
        *crate::locks::lock_or_recover(&LAST_WAV_THREAD) = Some(std::thread::current().id());
    }
    crate::audio::TempAudio::create(dir, Some("audio/wav"), &[])
}

/// Reaps completed shell child tasks, logging a sanitized warning if any panicked past
/// its inner guard (for example, during drop).
pub(super) fn reap_shell_join_set(label: &'static str, set: &mut rt::JoinSet<()>) {
    while let Some(res) = set.try_join_next() {
        if let Err(err) = res
            && err.is_panic()
        {
            tracing::warn!(task = label, "shell child task panicked");
        }
    }
}

#[cfg(test)]
mod tests;
