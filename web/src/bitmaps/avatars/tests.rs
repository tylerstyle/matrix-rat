//! One avatar at a time, the bounds of the queue, and what the engine is told of one that failed or
//! took too long.

use std::cell::Cell;
use std::rc::Rc;
use std::task::{Context, Waker};

use super::*;
use crate::bitmaps::DecodeBlobError;

#[test]
fn avatar_downscale_queue_enforces_concurrency_one_caps_and_stale_cancellation() {
    let mut queue: AvatarDownscaleQueue<Vec<u8>> = AvatarDownscaleQueue::default();
    for id in [1, 2, 3] {
        queue
            .enqueue(AvatarDownscaleJob {
                id,
                payload: vec![id as u8; 1024],
                byte_len: 1024,
                original: (1024, 1024),
                crop: true,
            })
            .expect("under cap");
    }
    assert_eq!(queue.pending_len(), 3);
    assert_eq!(queue.pending_bytes(), 3 * 1024);

    // Only 1 job may run at a time even when multiple avatars arrive at once (H1).
    let (gen0, first) = queue.pop_ready().expect("first downscale starts");
    assert_eq!(first.id, 1);
    assert_eq!(queue.pending_len(), 2);
    assert_eq!(queue.pending_bytes(), 2 * 1024);
    assert!(
        queue.pop_ready().is_none(),
        "second avatar downscale must wait until first completes"
    );
    // Clearing bumps generation and drops queued work + byte accounting while keeping
    // `active` locked until the in-flight promise settles.
    queue.clear();
    assert_ne!(queue.generation(), gen0);
    assert_eq!(queue.pending_len(), 0);
    assert_eq!(queue.pending_bytes(), 0);
    queue
        .enqueue(AvatarDownscaleJob {
            id: 4,
            payload: vec![4; 64],
            byte_len: 64,
            original: (96, 96),
            crop: false,
        })
        .unwrap();
    assert!(queue.pop_ready().is_none());
    queue.finish_one(1);
    let (gen1, fourth) = queue.pop_ready().expect("new job starts after finish");
    assert_eq!(gen1, queue.generation());
    assert_eq!(fourth.id, 4);
    assert_eq!(
        (
            fourth.payload.len(),
            fourth.byte_len,
            fourth.original,
            fourth.crop
        ),
        (64, 64, (96, 96), false)
    );
    queue.finish_one(4);

    // N1: Byte cap (4 MiB) rejects overflow and returns rejected ids cleanly.
    let mut by_bytes: AvatarDownscaleQueue<()> = AvatarDownscaleQueue::default();
    let one_mib = 1024 * 1024;
    let mut rejected = Vec::new();
    for id in 1..=10u64 {
        if let Err(rej) = by_bytes.enqueue(AvatarDownscaleJob {
            id,
            payload: (),
            byte_len: one_mib,
            original: (1024, 1024),
            crop: true,
        }) {
            rejected.push(rej);
        }
    }
    assert_eq!(by_bytes.pending_len(), 4);
    assert_eq!(by_bytes.pending_bytes(), MAX_PENDING_AVATAR_BYTES);
    assert_eq!(rejected, vec![5, 6, 7, 8, 9, 10]);

    // N1: Count cap (16 jobs) rejects overflow even for tiny payloads.
    let mut by_count: AvatarDownscaleQueue<()> = AvatarDownscaleQueue::default();
    let mut rejected_count = Vec::new();
    for id in 1..=20u64 {
        if let Err(rej) = by_count.enqueue(AvatarDownscaleJob {
            id,
            payload: (),
            byte_len: 1024,
            original: (96, 96),
            crop: true,
        }) {
            rejected_count.push(rej);
        }
    }
    assert_eq!(by_count.pending_len(), MAX_PENDING_AVATAR_JOBS);
    assert_eq!(rejected_count, vec![17, 18, 19, 20]);

    // N1: Stale/superseded cancellation via `prune` and `pop_ready_matching`.
    by_count.prune(|id| id % 2 == 0);
    assert_eq!(by_count.pending_len(), 8);
    assert_eq!(by_count.pending_bytes(), 8 * 1024);
    // Skip ids < 10 while popping -> skips 2, 4, 6, 8 and pops 10 directly.
    let (_, popped) = by_count
        .pop_ready_matching(|id| id >= 10)
        .expect("job 10 matches");
    assert_eq!(popped.id, 10);
    assert_eq!(by_count.pending_len(), 3); // 12, 14, 16 remain
    assert_eq!(by_count.pending_bytes(), 3 * 1024);
}

#[test]
fn enqueue_avatar_job_prunes_and_rejects_overflow_before_allocating_payload() {
    use matrix_rat_engine::engine::AvatarScaleError;

    let mut queue: AvatarDownscaleQueue<u32> = AvatarDownscaleQueue::with_limits(2, 200);
    let mut built = 0usize;

    assert_eq!(
        enqueue_avatar_job(
            &mut queue,
            1,
            120,
            (600, 600),
            true,
            |_| true,
            || {
                built += 1;
                Some(1)
            }
        ),
        Ok(())
    );
    assert_eq!(built, 1);

    // Overflowing the byte cap rejects with RetryLater WITHOUT calling `make_payload`.
    assert_eq!(
        enqueue_avatar_job(
            &mut queue,
            2,
            120,
            (600, 600),
            true,
            |_| true,
            || {
                built += 1;
                Some(2)
            }
        ),
        Err(AvatarScaleError::RetryLater)
    );
    assert_eq!(
        built, 1,
        "overflowing avatar job must not allocate payload/Blob"
    );

    // Pruning a stale job before the capacity check admits the new job cleanly.
    assert_eq!(
        enqueue_avatar_job(
            &mut queue,
            3,
            120,
            (600, 600),
            false,
            |id| id != 1,
            || {
                built += 1;
                Some(3)
            }
        ),
        Ok(())
    );
    assert_eq!(built, 2);
    assert_eq!(queue.pending_len(), 1);
    assert_eq!(queue.pending_bytes(), 120);

    // Payload creation failure also maps to RetryLater without leaking queue capacity.
    assert_eq!(
        enqueue_avatar_job(&mut queue, 4, 40, (600, 600), true, |_| true, || None),
        Err(AvatarScaleError::RetryLater)
    );
    assert_eq!(queue.pending_len(), 1);
    assert_eq!(queue.pending_bytes(), 120);
}

#[test]
fn avatar_downscale_timeout_and_typed_decode_errors_map_cleanly() {
    use matrix_rat_engine::engine::AvatarScaleError;

    assert_eq!(
        DecodeBlobError::TimedOut.into_avatar_scale_error(),
        AvatarScaleError::TimedOut
    );
    assert_eq!(
        DecodeBlobError::TransientCanvas.into_avatar_scale_error(),
        AvatarScaleError::RetryLater
    );
    assert_eq!(
        DecodeBlobError::TooLarge.into_avatar_scale_error(),
        AvatarScaleError::Failed
    );
    assert_eq!(
        DecodeBlobError::Damaged.into_avatar_scale_error(),
        AvatarScaleError::Failed
    );
    assert_eq!(
        DecodeBlobError::Failed.into_avatar_scale_error(),
        AvatarScaleError::Failed
    );

    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let fired = Rc::new(Cell::new(false));
    let fired_ref = Rc::clone(&fired);
    let mut job = std::pin::pin!(run_avatar_downscale_with_deadline(
        std::future::pending(),
        std::future::poll_fn(move |_cx| {
            if fired_ref.get() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }),
    ));
    assert!(job.as_mut().poll(&mut cx).is_pending());
    fired.set(true);
    assert_eq!(
        job.as_mut().poll(&mut cx),
        Poll::Ready(Err(AvatarScaleError::TimedOut))
    );
}
