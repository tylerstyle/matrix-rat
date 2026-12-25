//! How much freed memory the program keeps. glibc gives a thread that allocates a pool
//! ("arena") of its own, up to eight for every processor core, and what is freed in a pool
//! mostly stays there. A start that has much to do (the first sync, the history, the search
//! index) runs on dozens of threads for a moment, and each left a pool behind.

/// The most memory pools glibc may make: the main one and one more. A minute after a start
/// with work to do on an account with 200 rooms the program held 139 to 258 MB with glibc's
/// own limit (20 pools), another amount each time, and 100 to 147 MB with two, for the same
/// processor time and the same speed of typing (2026-12-25, on 20 threads). With one pool
/// the highest point was 20 MB lower still, but what stayed was the same, and every thread
/// would wait for the same lock.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const POOLS: libc::c_int = 2;

/// Limits the memory pools to [`POOLS`]. The first thing `main` does: a pool that is there
/// stays, and once glibc has made a few it no longer looks at the limit. Whoever set a
/// number for them (see [`set_by_user`]) keeps it. Done here and not with the environment
/// variable, which the programs started from here (the editor, a player) would inherit.
///
/// Other C libraries and systems have no such pools, or no such limit: nothing happens there.
pub fn limit_pools() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        if set_by_user(
            std::env::var_os("MALLOC_ARENA_MAX").as_deref(),
            std::env::var_os("GLIBC_TUNABLES").as_deref(),
        ) {
            return;
        }
        // SAFETY: `mallopt` takes two plain numbers, locks what it changes itself, and may
        // be called at any time. If it refuses (0), everything stays as glibc has it, which
        // costs memory and nothing else.
        let _taken = unsafe { libc::mallopt(libc::M_ARENA_MAX, POOLS) };
    }
}

/// Whether the environment already says how many pools there may be: `MALLOC_ARENA_MAX`, or
/// `glibc.malloc.arena_max` among the `GLIBC_TUNABLES` (`name=value`, separated by colons).
/// glibc passes over what is no number, so that counts as not said. It passes over 0 as
/// well, but a 0 is meant: no limit but glibc's own, which is then left alone.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn set_by_user(arena_max: Option<&std::ffi::OsStr>, tunables: Option<&std::ffi::OsStr>) -> bool {
    // As glibc reads it: blanks and a sign may come first. What follows the digits is not
    // looked at: older versions of glibc take "4x" as 4.
    let number = |value: &[u8]| {
        let value = value.trim_ascii_start();
        let digits = value
            .strip_prefix(b"+")
            .or_else(|| value.strip_prefix(b"-"))
            .unwrap_or(value);
        digits.first().is_some_and(u8::is_ascii_digit)
    };
    arena_max.is_some_and(|value| number(value.as_encoded_bytes()))
        || tunables.is_some_and(|all| {
            all.as_encoded_bytes()
                .split(|&byte| byte == b':')
                .filter_map(|entry| entry.strip_prefix(b"glibc.malloc.arena_max="))
                .any(number)
        })
}

#[cfg(all(test, target_os = "linux", target_env = "gnu"))]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    /// Tells [`child_that_counts_its_pools`] that it is the child, and what to do.
    const CHILD: &str = "MR_HEAP_CHILD";
    /// Threads of the child that hold memory at the same time: more than any limit here.
    const THREADS: usize = 16;

    #[test]
    fn a_number_of_pools_the_user_set_is_found_and_nothing_else_is_taken_for_one() {
        let set = |arena_max: Option<&str>, tunables: Option<&str>| {
            set_by_user(arena_max.map(OsStr::new), tunables.map(OsStr::new))
        };
        assert!(!set(None, None));
        // The variable alone.
        for value in ["1", "2", "64", " 4", "+4", "0x10", "4x", "0"] {
            assert!(set(Some(value), None), "{value:?}");
        }
        for value in ["", " ", "-", "two", "x4", "=4"] {
            assert!(!set(Some(value), None), "{value:?}");
        }
        // The tunables: only the entry of this name, wherever it stands.
        for value in [
            "glibc.malloc.arena_max=4",
            "glibc.malloc.check=1:glibc.malloc.arena_max=4",
            "glibc.malloc.arena_max=4:glibc.malloc.check=1",
            "::glibc.malloc.arena_max=0:",
        ] {
            assert!(set(None, Some(value)), "{value:?}");
        }
        for value in [
            "",
            ":",
            "glibc.malloc.check=1",
            "glibc.malloc.arena_max",
            "glibc.malloc.arena_max=",
            "glibc.malloc.arena_max=two",
            "glibc.malloc.arena_test=4",
            "my.glibc.malloc.arena_max=4",
            "MALLOC_ARENA_MAX=4",
        ] {
            assert!(!set(None, Some(value)), "{value:?}");
        }
        // Either is enough, and garbage in one does not hide the other.
        assert!(set(Some("two"), Some("glibc.malloc.arena_max=4")));
        assert!(set(Some("4"), Some("glibc.malloc.arena_max=two")));
        // Not even text.
        let garbage = OsStr::from_bytes(b"\xff\xfe=\xff:=4");
        assert!(!set_by_user(Some(garbage), Some(garbage)));
    }

    /// The pools glibc has made in this process, as it reports them itself.
    fn pools() -> usize {
        unsafe extern "C" {
            // Missing in `libc` for glibc (0.2.191). From glibc's `malloc.h`.
            fn malloc_info(options: libc::c_int, stream: *mut libc::FILE) -> libc::c_int;
        }
        let mut text: *mut libc::c_char = std::ptr::null_mut();
        let mut length: libc::size_t = 0;
        // SAFETY: the stream is checked before it is used and closed once; closing it sets
        // `text` and `length` to a buffer of ours, which is copied and freed once.
        let report = unsafe {
            let stream = libc::open_memstream(&raw mut text, &raw mut length);
            assert!(!stream.is_null());
            let told = malloc_info(0, stream);
            assert_eq!((told, libc::fclose(stream)), (0, 0));
            assert!(!text.is_null());
            let report = std::slice::from_raw_parts(text.cast::<u8>(), length).to_vec();
            libc::free(text.cast());
            report
        };
        String::from_utf8(report)
            .unwrap()
            .matches("<heap nr=")
            .count()
    }

    /// Does nothing by itself; the test below runs it in a process of its own, whose pools
    /// no other test has made.
    #[test]
    fn child_that_counts_its_pools() {
        let Some(what) = std::env::var_os(CHILD) else {
            return;
        };
        if what == "limit" {
            limit_pools();
        }
        let all_hold_some = std::sync::Barrier::new(THREADS);
        std::thread::scope(|scope| {
            for _ in 0..THREADS {
                scope.spawn(|| {
                    let held = std::hint::black_box(vec![1_u8; 5_000]);
                    all_hold_some.wait();
                    drop(held);
                });
            }
        });
        println!("pools: {};", pools());
    }

    #[test]
    fn many_threads_share_two_memory_pools_unless_the_user_set_another_number() {
        let pools_of_a_child = |what: &str, environment: &[(&str, &str)]| -> usize {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "heap::tests::child_that_counts_its_pools"])
                .args(["--nocapture", "--test-threads=1"])
                .env_remove("MALLOC_ARENA_MAX")
                .env_remove("GLIBC_TUNABLES")
                .envs(environment.iter().copied())
                .env(CHILD, what)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let text = String::from_utf8(output.stdout).unwrap();
            let (_, count) = text.split_once("pools: ").unwrap();
            count.split_once(';').unwrap().0.parse().unwrap()
        };
        // The counter sees them: without the limit there is about one for each thread.
        let unlimited = pools_of_a_child("leave", &[]);
        assert!(unlimited > 4, "{unlimited}");
        assert_eq!(pools_of_a_child("limit", &[]), 2);
        // What is no number is no choice.
        assert_eq!(pools_of_a_child("limit", &[("MALLOC_ARENA_MAX", "")]), 2);
        // The user's own number stays, in either form. (That would hold here even if we set
        // ours: the harness has a thread of its own before we are called, and glibc settles
        // on a number it was given with the first pool it makes. `main` has no such thread;
        // there it hangs on `set_by_user` alone, which the test above goes through.)
        assert_eq!(pools_of_a_child("limit", &[("MALLOC_ARENA_MAX", "4")]), 4);
        assert_eq!(
            pools_of_a_child("limit", &[("GLIBC_TUNABLES", "glibc.malloc.arena_max=4")]),
            4
        );
        // And 0 is glibc's own limit, which it has not settled yet: 2 here if we set ours.
        let own = pools_of_a_child("limit", &[("MALLOC_ARENA_MAX", "0")]);
        assert!(own > 4, "{own}");
    }
}
