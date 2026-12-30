//! What the doctor asks of the stores: how big each of them is, and what the media the
//! SDK has cached for the events it holds comes to. Sizes and counts only: nothing here
//! names a room, an event, a file or a path.

use matrix_sdk::{Client, MediaType};

use super::MatrixEvent;
use super::answer::answer;
use crate::doctor::{MediaCacheMetrics, MediaKindUsage, StoreSizes};
use crate::logsafe;

/// Measures the stores and then the cached media, and says each as soon as it knows:
/// the sizes come at once, the media (which reads the cached events of every room) a
/// moment later. A failure is said as `None` and logged by its kind alone.
pub(super) async fn measure_stores(
    client: Client,
    events: crate::matrix::MatrixEventTx,
    generation: u64,
) {
    let client_sizes = client.clone();
    tell_both(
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

/// Two answers, one after the other: what becomes of the one is nothing to the other.
async fn tell_both(
    events: crate::matrix::MatrixEventTx,
    generation: u64,
    measure_sizes: impl Future<Output = Option<StoreSizes>>,
    measure_metrics: impl Future<Output = Option<MediaCacheMetrics>>,
) {
    answer(
        "session::measure_stores",
        events.clone(),
        |sizes| MatrixEvent::DoctorStoreSizes { generation, sizes },
        None,
        measure_sizes,
    )
    .await;
    answer(
        "session::measure_media",
        events,
        |metrics| MatrixEvent::DoctorMediaMetrics {
            generation,
            metrics,
        },
        None,
        measure_metrics,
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

    /// A panic while the media is measured leaves the sizes alone that were told before it, and
    /// one while the sizes are measured does not stop the media from being measured.
    #[tokio::test]
    async fn a_panic_costs_only_the_answer_it_happened_in() {
        // 1. Late panic after store sizes were already sent -> must NOT overwrite sizes with None.
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let real_sizes = StoreSizes {
            state: Some(1234),
            ..StoreSizes::default()
        };
        tell_both(tx, 9, async move { Some(real_sizes) }, async move {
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

        // 2. A panic before the sizes are known: the media is told all the same.
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let measured = MediaCacheMetrics {
            total_count: 3,
            ..MediaCacheMetrics::default()
        };
        tell_both(
            tx,
            10,
            async move {
                panic!("synthetic get_store_sizes panic");
            },
            async move { Some(measured) },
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
                metrics: Some(MediaCacheMetrics { total_count: 3, .. }),
            })
        ));
        assert!(rx.try_recv().is_err());
    }
}
