//! Starts child processes so that none outlives the call that wanted it.
//!
//! Two things tie a child to us. It leads a process group, which
//! [`ProcessGroup`] kills on drop, and on Linux it asks the kernel to be
//! killed when its parent goes (`PR_SET_PDEATHSIG`; `bwrap` does the same for
//! `--die-with-parent`). "Parent" means the *thread* that started it, and a
//! Tokio worker may retire while the child runs, so every child is started
//! from one thread that lives as long as the program does. On Windows a job
//! object does both.

use std::io;
use std::sync::OnceLock;
use std::sync::mpsc;

use ironclaw_host_os::process::{self, GroupCommand as _};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;

type Job = Box<dyn FnOnce() + Send>;

/// Kills the whole process group when dropped.
#[derive(Debug)]
pub(crate) struct ProcessGroup {
    group: Option<i32>,
}

impl ProcessGroup {
    pub(crate) fn kill(&mut self) {
        if let Some(group) = self.group.take()
            && let Err(error) = process::kill_group(group)
        {
            tracing::debug!(%error, "a script's processes could not be ended");
        }
    }

    /// Hold the program to `timeout` of processor time and to the same
    /// memory as on Unix, where it sets that on itself before it starts.
    #[cfg(windows)]
    pub(crate) fn limit(&self, timeout: std::time::Duration) -> io::Result<()> {
        let Some(group) = self.group else {
            return Ok(()); // silent-ok: it has ended already
        };
        process::limit_group(
            group,
            process::Limits {
                memory: crate::sandbox::ADDRESS_SPACE_BYTES,
                cpu: timeout,
                processes: 1,
            },
        )
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Start `command` as the leader of a new process group.
pub(crate) async fn spawn(mut command: Command) -> io::Result<(Child, ProcessGroup)> {
    command.kill_on_drop(true);
    command.lead_group();
    #[cfg(target_os = "linux")]
    // SAFETY: the closure only calls `prctl`, which is async-signal-safe, and
    // builds an error from `errno` without allocating.
    unsafe {
        command.pre_exec(|| {
            let signal = libc::SIGKILL as libc::c_ulong;
            if libc::prctl(libc::PR_SET_PDEATHSIG, signal) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let runtime = tokio::runtime::Handle::current();
    let (reply, started) = oneshot::channel();
    let job: Job = Box::new(move || {
        let _context = runtime.enter();
        let result = command.spawn().map(|child| {
            let group = ProcessGroup {
                group: process::group_of(&child),
            };
            (child, group)
        });
        // When nobody waits any more, the pair comes back and is dropped,
        // which kills the child.
        drop(reply.send(result));
    });
    starter()?
        .send(job)
        .map_err(|error| io::Error::other(error.to_string()))?;
    started
        .await
        .map_err(|error| io::Error::other(error.to_string()))?
}

/// The thread all children are started from.
fn starter() -> io::Result<mpsc::Sender<Job>> {
    static STARTER: OnceLock<Result<mpsc::Sender<Job>, String>> = OnceLock::new();
    STARTER
        .get_or_init(|| {
            let (jobs, queue) = mpsc::channel::<Job>();
            std::thread::Builder::new()
                .name("script-starter".to_string())
                .spawn(move || {
                    for job in queue {
                        job();
                    }
                })
                .map(|_| jobs)
                .map_err(|error| error.to_string())
        })
        .clone()
        .map_err(io::Error::other)
}
