//! Freed memory goes back to the system.
//!
//! glibc's malloc works in arenas, about one per thread, and keeps what was
//! freed in each of them: after some work the engine held several times what
//! it used, and the kernel ended it where memory is limited. Fewer arenas hold
//! less, but then threads wait for each other. So the engine keeps the arenas
//! and hands the freed pages back once they add up. The allocators of macOS,
//! Windows and musl do this by themselves.

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) use glibc::give_back_in_background;

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn give_back_in_background() {}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod glibc {
    use std::time::Duration;

    const LOOK_EVERY: Duration = Duration::from_secs(2);
    /// Private memory grown by this much since it was lowest is worth the
    /// 10 to 50 ms of processor time a trim takes. At rest nothing grows.
    const GROWTH_KB: u64 = 64 * 1024;

    /// Starts the thread that looks after it, for as long as the process runs.
    pub(crate) fn give_back_in_background() {
        let thread = std::thread::Builder::new()
            .name("malloc-trim".to_string())
            .spawn(|| {
                let mut keeper = Keeper::default();
                loop {
                    std::thread::sleep(LOOK_EVERY);
                    keeper.look();
                }
            });
        if let Err(error) = thread {
            tracing::debug!(%error, "no thread to give freed memory back");
        }
    }

    #[derive(Default)]
    struct Keeper {
        lowest_kb: u64,
    }

    impl Keeper {
        /// Trims when private memory has grown enough; says whether it did.
        fn look(&mut self) -> bool {
            let Some(now_kb) = private_kb() else {
                return false;
            };
            self.lowest_kb = self.lowest_kb.min(now_kb);
            if now_kb - self.lowest_kb < GROWTH_KB {
                return false;
            }
            // SAFETY: `malloc_trim` takes a number, may be called from any
            // thread, and takes the lock of each arena itself.
            unsafe { libc::malloc_trim(0) };
            self.lowest_kb = private_kb().unwrap_or(now_kb);
            true
        }
    }

    /// Resident memory that belongs to this process alone, without files.
    fn private_kb() -> Option<u64> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = status.lines().find_map(|l| l.strip_prefix("RssAnon:"))?;
        line.split_whitespace().next()?.parse().ok()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Break caught: freed memory staying with malloc. The last block
        /// stays in use, so malloc itself cannot give back what lies before it.
        #[test]
        fn freed_memory_goes_back_once_it_adds_up() {
            const BLOCKS: usize = 48 * 1024;
            let mut keeper = Keeper {
                lowest_kb: private_kb().expect("private memory"),
            };
            assert!(!keeper.look(), "nothing has grown");

            let mut blocks: Vec<Vec<u8>> = (0..BLOCKS).map(|_| vec![1; 4000]).collect();
            let last = blocks.pop();
            drop(blocks);
            let held = private_kb().expect("private memory");
            assert!(keeper.look(), "malloc holds freed blocks of 180 MB");
            let after = private_kb().expect("private memory");

            assert!(
                held > after + 128 * 1024,
                "{held} kB held, {after} kB after"
            );
            assert!(!keeper.look(), "given back, so there is nothing to do");
            assert_eq!(last.map(|block| block.len()), Some(4000));
        }
    }
}
