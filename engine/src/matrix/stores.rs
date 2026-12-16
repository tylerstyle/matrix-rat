//! What the doctor asks of the stores: how big each of them is, and what the media the
//! SDK has cached for the events it holds comes to. Sizes and counts only: nothing here
//! names a room, an event, a file or a path.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use matrix_sdk::{Client, MediaType};

use super::MatrixEvent;
use crate::doctor::{MediaCacheMetrics, MediaKindUsage, StoreSizes};
use crate::logsafe;

/// Measures the stores and then the cached media, and says each as soon as it knows:
/// the sizes come at once, the media (which reads the cached events of every room) a
/// moment later. A failure is said as `None` and logged by its kind alone.
///
/// Tracks which replies were already sent so a late panic during media measurement never
/// overwrites real `DoctorStoreSizes` with `None` (`Pass 2 L5`).
pub(super) async fn measure_stores(
    client: Client,
    events: crate::matrix::MatrixEventTx,
    generation: u64,
) {
    let client_sizes = client.clone();
    measure_stores_guarded(
        events,
        generation,
        async move {
            match client_sizes.get_store_sizes().await {
                Ok(sizes) => Some(StoreSizes {
                    state: sizes.state_store.map(|n| n as u64),
                    crypto: sizes.crypto_store.map(|n| n as u64),
                    event_cache: sizes.event_cache_store.map(|n| n as u64),
                    media: sizes.media_store.map(|n| n as u64),
                    search_index: sizes.search_index.map(|n| n as u64),
                }),
                Err(err) => {
                    tracing::warn!(why = %logsafe::kind(&err), "could not measure the store sizes");
                    None
                }
            }
        },
        async move {
            match client.media_metrics().await {
                Ok(found) => Some(media_cache_metrics(&found)),
                Err(err) => {
                    tracing::warn!(why = %logsafe::kind(&err), "could not measure the cached media");
                    None
                }
            }
        },
    )
    .await;
}

async fn measure_stores_guarded<FS, FM>(
    events: crate::matrix::MatrixEventTx,
    generation: u64,
    measure_sizes: FS,
    measure_metrics: FM,
) where
    FS: std::future::Future<Output = Option<StoreSizes>>,
    FM: std::future::Future<Output = Option<MediaCacheMetrics>>,
{
    let sizes_sent = Arc::new(AtomicBool::new(false));
    let metrics_sent = Arc::new(AtomicBool::new(false));
    let sizes_sent_fail = Arc::clone(&sizes_sent);
    let metrics_sent_fail = Arc::clone(&metrics_sent);
    let events_fail = events.clone();

    crate::reply_guard::run_or_reply_on_panic(
        "session::measure_stores",
        async move {
            let sizes = measure_sizes.await;
            sizes_sent.store(true, Ordering::Release);
            let _ = events.send(MatrixEvent::DoctorStoreSizes { generation, sizes });
            let metrics = measure_metrics.await;
            metrics_sent.store(true, Ordering::Release);
            let _ = events.send(MatrixEvent::DoctorMediaMetrics {
                generation,
                metrics,
            });
        },
        move || {
            if !sizes_sent_fail.load(Ordering::Acquire) {
                let _ = events_fail.send(MatrixEvent::DoctorStoreSizes {
                    generation,
                    sizes: None,
                });
            }
            if !metrics_sent_fail.load(Ordering::Acquire) {
                let _ = events_fail.send(MatrixEvent::DoctorMediaMetrics {
                    generation,
                    metrics: None,
                });
            }
        },
    )
    .await;
}

/// The SDK's metrics as the doctor shows them.
fn media_cache_metrics(found: &matrix_sdk::MediaMetrics) -> MediaCacheMetrics {
    let mut out = MediaCacheMetrics {
        total_count: found.total.count,
        total_size: found.total.size,
        ..MediaCacheMetrics::default()
    };
    for (kind, usage) in &found.by_type {
        let usage = MediaKindUsage {
            count: usage.count,
            size: usage.size,
        };
        // `MediaType` is `non_exhaustive`: a kind that comes later is only in the totals.
        match kind {
            MediaType::Image => out.images = usage,
            MediaType::Video => out.videos = usage,
            MediaType::Audio => out.audio = usage,
            MediaType::File => out.files = usage,
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pass 2 L5: a late panic during media metrics measurement keeps the already-sent
    /// `DoctorStoreSizes` intact and fills only the missing `DoctorMediaMetrics(None)`,
    /// whereas an early panic fills both with `None`.
    #[tokio::test]
    async fn measure_stores_panic_only_fills_unsent_replies() {
        // 1. Late panic after store sizes were already sent -> must NOT overwrite sizes with None.
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let real_sizes = StoreSizes {
            state: Some(1234),
            ..StoreSizes::default()
        };
        measure_stores_guarded(tx, 9, async move { Some(real_sizes) }, async move {
            panic!("synthetic media_metrics panic");
        })
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::DoctorStoreSizes {
                generation: 9,
                sizes: Some(StoreSizes {
                    state: Some(1234),
                    ..
                }),
            })
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::DoctorMediaMetrics {
                generation: 9,
                metrics: None,
            })
        ));
        assert!(
            rx.try_recv().is_err(),
            "real store sizes must not be overwritten"
        );

        // 2. Early panic before store sizes -> fills both with None.
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        measure_stores_guarded(
            tx,
            10,
            async move {
                panic!("synthetic get_store_sizes panic");
            },
            async move { None },
        )
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::DoctorStoreSizes {
                generation: 10,
                sizes: None,
            })
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::DoctorMediaMetrics {
                generation: 10,
                metrics: None,
            })
        ));
        assert!(rx.try_recv().is_err());
    }
}
