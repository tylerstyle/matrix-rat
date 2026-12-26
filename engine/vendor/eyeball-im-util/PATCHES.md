# Local patches to vendored `eyeball-im-util` (0.11.0)

Vendored from the crates.io release 0.11.0 (`https://codeberg.org/jplatte/eyeball`, commit
`032e8a04a7fdeb7089c5b763c0ef872e70c8f131`, folder `eyeball-im-util`): `src/`, `Cargo.toml` and `CHANGELOG.md`, with
the MPL-2.0 text of the project's repository added in `LICENSE` (the archive on crates.io has none). Its own tests
and their dependencies are left out; what it is patched for is tested in `engine/src/matrix/many_rooms.rs`.

`matrix-sdk-ui` sorts the room list with it. `[patch.crates-io]` in `Cargo.toml` and `fuzz/Cargo.toml` puts this copy
in its place.

**Drop all of this** when a release of `eyeball-im-util` that `matrix-sdk-ui` uses breaks ties itself, or when `imbl`'s
sort no longer goes one call deeper for each equal item (7.1.0, of December 2026, still does): take the two `[patch]`
lines out and see that `many_rooms_that_are_alike_are_listed_on_a_small_stack` stays green. It goes through the SDK's
own room list, so it also fails when an update of the SDK needs another version of this crate and leaves the patch
unused (cargo only warns). `rooms_that_are_alike_keep_their_order` holds the patch itself and goes with it.

## 1. Items that are equal are sorted by their place
- **File:** `src/vector/sort.rs`, the three calls of `sort_by` (first values, `Append`, `Reset`)
- **What:** `compare(left, right)` is followed by `.then(at.cmp(other))`: two items that are equal for the caller are
  compared by their index in the unsorted vector, so no two items are equal for the sort.
- **Why:** `imbl` 7.0.2's `Vector::sort_by` calls itself once more for every item that is equal to the smallest one.
  Between 3000 and 4000 rooms without a time, a stamp and a name of their own ended the browser's page (1 MiB of
  stack), between 3500 and 4000 the terminal app (2 MiB), and again at every start.
- **Also:** equal items now stay in the order they have in the unsorted vector whenever a whole vector is sorted.
  A single item that comes later is put somewhere among its equals, as before.
