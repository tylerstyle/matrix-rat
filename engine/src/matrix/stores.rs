//! What the doctor asks of the stores: how big each of them is, and what the media the
//! SDK has cached for the events it holds comes to. Sizes and counts only: nothing here
//! names a room, an event, a file or a path.

use matrix_sdk::{Client, MediaType};
use tokio::sync::mpsc;

use super::MatrixEvent;
use crate::doctor::{MediaCacheMetrics, MediaKindUsage, StoreSizes};
use crate::logsafe;

/// Measures the stores and then the cached media, and says each as soon as it knows:
/// the sizes come at once, the media (which reads the cached events of every room) a
/// moment later. A failure is said as `None` and logged by its kind alone.
pub(super) async fn measure_stores(
    client: Client,
    events: mpsc::UnboundedSender<MatrixEvent>,
    generation: u64,
) {
    let sizes = match client.get_store_sizes().await {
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
    };
    let _ = events.send(MatrixEvent::DoctorStoreSizes { generation, sizes });
    let metrics = match client.media_metrics().await {
        Ok(found) => Some(media_cache_metrics(&found)),
        Err(err) => {
            tracing::warn!(why = %logsafe::kind(&err), "could not measure the cached media");
            None
        }
    };
    let _ = events.send(MatrixEvent::DoctorMediaMetrics {
        generation,
        metrics,
    });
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
