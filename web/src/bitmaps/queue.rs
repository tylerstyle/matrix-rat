//! The pictures of messages that wait to be decoded, and how many are at once: two, or one where
//! the browser cannot make a picture smaller while it decodes it. One that is not wanted any more
//! is taken out or, if it is being decoded already, marked, so that it is thrown away when it
//! comes.

use std::collections::{HashSet, VecDeque};

#[cfg(any(target_family = "wasm", test))]
pub(crate) const MAX_CONCURRENT_DECODES: usize = 2;

/// Reduced decode concurrency when the browser ignores or rejects `ImageBitmapOptions`
/// resize (Safari 16.4–16.6), preventing two unresized full-frame bitmaps from coexisting.
#[cfg(any(target_family = "wasm", test))]
pub(crate) const FALLBACK_CONCURRENT_DECODES: usize = 1;

#[cfg(any(target_family = "wasm", test))]
pub(crate) struct DecodeJob {
    pub id: u64,
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub original: (u32, u32),
    pub target: (u32, u32),
    pub anim_id: Option<u64>,
}

#[cfg(any(target_family = "wasm", test))]
#[derive(Default)]
pub(crate) struct DecodeQueue {
    active: HashSet<u64>,
    cancelled: HashSet<u64>,
    pending: VecDeque<DecodeJob>,
    generation: u64,
    resize_supported: Option<bool>,
}

#[cfg(any(target_family = "wasm", test))]
impl DecodeQueue {
    pub(crate) fn enqueue(&mut self, job: DecodeJob) {
        self.cancelled.remove(&job.id);
        self.pending.push_back(job);
    }

    /// Records whether the browser honours `ImageBitmapOptions` resize. When `false`,
    /// concurrency drops to [`FALLBACK_CONCURRENT_DECODES`] (`1`).
    pub(crate) fn set_resize_supported(&mut self, supported: bool) {
        self.resize_supported = Some(supported);
    }

    fn concurrency_limit(&self) -> usize {
        if self.resize_supported == Some(false) {
            FALLBACK_CONCURRENT_DECODES
        } else {
            MAX_CONCURRENT_DECODES
        }
    }

    pub(crate) fn pop_ready(&mut self) -> Option<(u64, DecodeJob)> {
        if self.active.len() >= self.concurrency_limit() {
            return None;
        }
        let job = self.pending.pop_front()?;
        self.active.insert(job.id);
        Some((self.generation, job))
    }

    pub(crate) fn cancel(&mut self, ids: &[u64]) {
        if ids.is_empty() {
            return;
        }
        if !self.pending.is_empty() {
            self.pending.retain(|job| !ids.contains(&job.id));
        }
        for &id in ids {
            if self.active.contains(&id) {
                self.cancelled.insert(id);
            }
        }
    }

    pub(crate) fn finish_one(&mut self, id: u64) -> bool {
        self.active.remove(&id);
        self.cancelled.remove(&id)
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.cancelled.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitmaps::can_decode_unresized_fallback;

    #[test]
    fn decode_queue_cancel_prunes_pending_and_marks_active() {
        let mut queue = DecodeQueue::default();
        for id in [1, 2, 3, 4] {
            queue.enqueue(DecodeJob {
                id,
                bytes: vec![id as u8],
                mime: "image/png",
                original: (640, 480),
                target: (100, 100),
                anim_id: None,
            });
        }
        // Pop 1 and 2 (active limit = 2).
        let (_, j1) = queue.pop_ready().unwrap();
        let (_, j2) = queue.pop_ready().unwrap();
        assert_eq!((j1.id, j2.id), (1, 2));
        assert!(queue.pop_ready().is_none());

        // Cancel pending job 3 and in-flight job 2.
        queue.cancel(&[2, 3]);
        assert!(queue.finish_one(2)); // was cancelled while active
        assert!(!queue.finish_one(1)); // completed normally

        // Next ready job is 4 (3 was pruned before decode).
        let (gen0, j4) = queue.pop_ready().unwrap();
        assert_eq!(j4.id, 4);
        assert_eq!(
            (
                j4.bytes.as_slice(),
                j4.mime,
                j4.original,
                j4.target,
                j4.anim_id
            ),
            (&[4][..], "image/png", (640, 480), (100, 100), None)
        );
        assert!(queue.pop_ready().is_none());

        // `clear()` drops queued jobs and bumps generation so in-flight completions are ignored.
        queue.enqueue(DecodeJob {
            id: 5,
            bytes: vec![5],
            mime: "image/png",
            original: (640, 480),
            target: (100, 100),
            anim_id: None,
        });
        queue.clear();
        assert_ne!(queue.generation(), gen0);
        assert!(queue.pop_ready().is_none());
    }

    #[test]
    fn unresized_fallback_caps_pixels_and_serializes_queue() {
        // Up to 12 MP is allowed on Safari < 17 unresized fallback; 48 MP and 0 are refused.
        assert!(can_decode_unresized_fallback((4000, 3000)));
        assert!(!can_decode_unresized_fallback((4001, 3000)));
        assert!(!can_decode_unresized_fallback((8064, 6048)));
        assert!(!can_decode_unresized_fallback((0, 100)));
        assert!(!can_decode_unresized_fallback((100, 0)));

        // When resize support is reported false, queue concurrency drops from 2 to 1.
        let mut queue = DecodeQueue::default();
        queue.set_resize_supported(false);
        for id in [10, 11] {
            queue.enqueue(DecodeJob {
                id,
                bytes: vec![id as u8],
                mime: "image/jpeg",
                original: (2000, 1500),
                target: (160, 120),
                anim_id: None,
            });
        }
        let (_, first) = queue.pop_ready().expect("first job starts");
        assert_eq!(first.id, 10);
        assert!(
            queue.pop_ready().is_none(),
            "second fallback decode must wait while first is active"
        );
        assert!(!queue.finish_one(10));
        let (_, second) = queue
            .pop_ready()
            .expect("second starts once first finishes");
        assert_eq!(second.id, 11);
    }
}
