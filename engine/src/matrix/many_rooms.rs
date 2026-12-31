//! Tests: thousands of rooms that are alike for the room list, without a time, a stamp and
//! a name of their own. The SDK sorts the list with `eyeball-im-util`, whose copy here
//! (engine/vendor/eyeball-im-util/PATCHES.md) compares such rooms by their place.

use std::cmp::Ordering;

use eyeball_im_util::vector::VectorObserverExt;
use futures::StreamExt;
use matrix_sdk_ui::eyeball_im::{ObservableVector, Vector, VectorDiff};
use matrix_sdk_ui::sync_service::SyncService;

use super::left;
use super::room_list::room_list_entries;

/// Set for the process that lists the rooms.
const CHILD: &str = "MATRIX_RAT_TEST_MANY_ROOMS";
const ROOMS: usize = 1500;
/// The stack of the thread that lists them: what the browser gives the whole page.
const STACK: usize = 1 << 20;

/// Does nothing by itself; the test below runs it in a process of its own, which a stack
/// that overflows ends.
#[test]
fn child_that_lists_many_rooms() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let runtime = crate::runtime::build_runtime(false).unwrap();
    let (client, room_list) = runtime.block_on(async {
        let invited = (0..ROOMS)
            .map(|n| &*Box::leak(format!("!r{n}:localhost").into_boxed_str()))
            .collect();
        let client = left::testing::Server {
            invited,
            ..Default::default()
        }
        .client()
        .await;
        let sync = SyncService::builder(client.clone()).build().await.unwrap();
        let room_list = sync.room_list_service().all_rooms().await.unwrap();
        (client, room_list)
    });
    let alike = client.rooms().iter().all(|room| {
        room.recency_stamp().is_none()
            && room.latest_event_timestamp().is_none()
            && room.cached_display_name() == client.rooms()[0].cached_display_name()
    });
    assert!(alike, "the rooms differ, so this shows nothing");

    let listed = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK)
            .spawn_scoped(scope, || {
                runtime.block_on(async {
                    let mut entries = room_list_entries(&room_list);
                    match entries.next().await.unwrap().remove(0) {
                        VectorDiff::Reset { values } => values.len(),
                        _ => 0,
                    }
                })
            })
            .unwrap()
            .join()
            .unwrap()
    });
    println!("listed: {listed};");
}

#[test]
fn many_rooms_that_are_alike_are_listed_on_a_small_stack() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "matrix::many_rooms::child_that_lists_many_rooms",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && said.contains(&format!("listed: {ROOMS};")),
        "{}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A room as far as the order goes: what it is sorted by, and which one it is.
type Room = (u8, usize);

fn by_key(left: &Room, right: &Room) -> Ordering {
    left.0.cmp(&right.0)
}

/// The rooms sorted, those that are alike in the order they have in `rooms`.
fn in_place(rooms: &Vector<Room>) -> Vec<Room> {
    let mut sorted: Vec<Room> = rooms.iter().copied().collect();
    sorted.sort_by(by_key);
    sorted
}

#[tokio::test]
async fn rooms_that_are_alike_keep_their_order() {
    const FIRST: usize = 200;
    /// Takes in what the sorted stream has ready.
    async fn take_in(
        shown: &mut Vector<Room>,
        sorted: &mut (impl futures::Stream<Item = Vec<VectorDiff<Room>>> + Unpin),
    ) -> bool {
        let mut reset = false;
        while let Some(Some(diffs)) = crate::wakers::next_now(std::pin::Pin::new(sorted)).await {
            for diff in diffs {
                reset |= matches!(diff, VectorDiff::Reset { .. });
                diff.apply(shown);
            }
        }
        reset
    }
    let some = |from: usize, count: usize, key: u8| -> Vector<Room> {
        (from..from + count).map(|n| (key, n)).collect()
    };

    // The first values, of two kinds that take turns.
    let mut rooms = ObservableVector::<Room>::new();
    rooms.append((0..FIRST).map(|n| ((n % 2) as u8, n)).collect());
    let (mut shown, mut sorted) = rooms
        .subscribe()
        .into_values_and_batched_stream()
        .sort_by(by_key);
    assert_eq!(shown.iter().copied().collect::<Vec<_>>(), in_place(&rooms));

    // More at the end, like the last ones.
    rooms.append(some(FIRST, 100, 1));
    assert!(!take_in(&mut shown, &mut sorted).await);
    assert_eq!(shown.iter().copied().collect::<Vec<_>>(), in_place(&rooms));

    // One in between: the others stay as they are, and it is among its like.
    let new = (0, 1000);
    rooms.insert(FIRST / 2, new);
    let before: Vec<Room> = shown.iter().copied().collect();
    assert!(!take_in(&mut shown, &mut sorted).await);
    let others: Vec<Room> = shown.iter().copied().filter(|room| *room != new).collect();
    assert_eq!(others, before);
    assert!(shown.iter().is_sorted_by_key(|room| room.0));

    // More changes at once than the list keeps for a reader: all of it comes anew.
    for n in 0..40 {
        rooms.push_back((n % 2, 2000 + usize::from(n)));
    }
    assert!(take_in(&mut shown, &mut sorted).await, "no reset came");
    assert_eq!(shown.iter().copied().collect::<Vec<_>>(), in_place(&rooms));

    // Into an empty list.
    rooms.clear();
    rooms.append(some(3000, 100, 0));
    take_in(&mut shown, &mut sorted).await;
    assert_eq!(shown.iter().copied().collect::<Vec<_>>(), in_place(&rooms));
}
