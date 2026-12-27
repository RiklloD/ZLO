//! A program running on its own pseudo-terminal: bytes in, bytes out, exit
//! status. Escape sequences pass through untouched; reading them is the
//! caller's job, and so is every timeout.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Write};
use std::process::{ExitStatus, Stdio};

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
use nix::libc;
use nix::pty::{OpenptyResult, Winsize, openpty};
use nix::unistd::setsid;
use tokio::io::unix::AsyncFd;
use tokio::process::{Child, Command};

use crate::rpc;

const SIZE: Winsize = Winsize {
    ws_row: 40,
    ws_col: 120,
    ws_xpixel: 0,
    ws_ypixel: 0,
};

/// Output taken in ahead of [`Terminal::read`] while writing or waiting.
/// Past this the program blocks on its own output, as on any terminal.
const PENDING_LIMIT: usize = 1024 * 1024;

/// A child that leads its own session, with the terminal as its controlling
/// terminal. Dropping this kills the child and its process group.
pub(super) struct Terminal {
    child: Child,
    /// The child's process group, until it has been killed.
    group: Option<i32>,
    master: AsyncFd<File>,
    pending: VecDeque<u8>,
}

impl Terminal {
    /// Start `command` on a new 120x40 terminal. Its stdin, stdout and stderr
    /// are replaced; the environment (`TERM` included) stays the caller's.
    ///
    /// `command` must not set `process_group`: a group leader cannot start a
    /// session, so the spawn would fail with `EPERM`. It is good for one
    /// spawn. Needs a Tokio runtime with I/O enabled.
    pub(super) fn spawn(command: &mut Command) -> io::Result<Self> {
        let OpenptyResult { master, slave } = openpty(&SIZE, None)?;
        for fd in [&master, &slave] {
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
        }
        let flags = OFlag::from_bits_retain(fcntl(&master, FcntlArg::F_GETFL)?);
        fcntl(&master, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        // SAFETY: File owns its fd until dropped. We never replace it or close it manually.
        let master = unsafe { AsyncFd::register(File::from(master))? };

        let (stdin, stdout) = (slave.try_clone()?, slave.try_clone()?);
        command
            .stdin(Stdio::from(stdin))
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(slave))
            .kill_on_drop(true);
        // SAFETY: between fork and exec the closure only calls `setsid` and
        // `ioctl` and reads `errno`. It allocates nothing and captures
        // nothing, and stdin is the terminal by the time it runs.
        unsafe {
            command.pre_exec(|| {
                setsid()?;
                Errno::result(libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0))?;
                Ok(())
            });
        }
        let spawned = rpc::start(command);
        // The command still owns our copies of the terminal's far side. While
        // they are open, the end of the output never arrives.
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = spawned?;
        // `setsid` made the child the leader of a group with its own id.
        let group = rpc::group_of(&child)
            .ok_or_else(|| io::Error::other("the terminal's child has no process id"))?;
        Ok(Self {
            child,
            group: Some(group),
            master,
            pending: VecDeque::new(),
        })
    }

    /// Read some output; 0 means every process has let go of the terminal
    /// (or `buf` is empty). Cancel safe.
    pub(super) async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.pending.is_empty() {
            return self.pending.read(buf);
        }
        read_some(&self.master, buf).await
    }

    /// Write all of `buf`, taking in output meanwhile so that a program busy
    /// printing gets to its input. Not cancel safe: part of `buf` may already
    /// have been written.
    pub(super) async fn write_all(&mut self, mut buf: &[u8]) -> io::Result<()> {
        let mut open = true;
        while !buf.is_empty() {
            let absorbing = open && self.pending.len() < PENDING_LIMIT;
            tokio::select! {
                written = write_some(&self.master, buf) => buf = &buf[written?..],
                more = absorb(&self.master, &mut self.pending), if absorbing => open = more?,
            }
        }
        Ok(())
    }

    /// Wait for the child to exit, taking in output meanwhile, then kill what
    /// is left of its process group. Output stays readable afterwards. Cancel
    /// safe, and later calls return the same status.
    pub(super) async fn wait(&mut self) -> io::Result<ExitStatus> {
        let mut open = true;
        let status = loop {
            let absorbing = open && self.pending.len() < PENDING_LIMIT;
            tokio::select! {
                status = self.child.wait() => break status?,
                more = absorb(&self.master, &mut self.pending), if absorbing => open = more?,
            }
        };
        // Now rather than on drop: once the child is reaped and its group is
        // empty, the id can go to an unrelated process.
        self.kill_group();
        Ok(status)
    }

    fn kill_group(&mut self) {
        if let Some(group) = self.group.take() {
            rpc::kill_group(group, "hosted terminal");
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // `kill_on_drop` then has Tokio reap the child.
        self.kill_group();
    }
}

/// One read from the terminal; 0 at the end of the output. Cancel safe.
async fn read_some(master: &AsyncFd<File>, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        let mut guard = master.readable().await?;
        match guard.try_io(|fd| fd.get_ref().read(buf)) {
            // Linux reports a terminal nobody holds open any more as EIO.
            Ok(Err(error)) if error.raw_os_error() == Some(Errno::EIO as i32) => return Ok(0),
            Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted => {}
            Ok(result) => return result,
            Err(_would_block) => {}
        }
    }
}

/// One write of at least a byte. Cancel safe.
async fn write_some(master: &AsyncFd<File>, buf: &[u8]) -> io::Result<usize> {
    loop {
        let mut guard = master.writable().await?;
        match guard.try_io(|fd| fd.get_ref().write(buf)) {
            Ok(Ok(0)) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted => {}
            Ok(result) => return result,
            Err(_would_block) => {}
        }
    }
}

/// Move some output into `pending`; false at its end. Cancel safe.
async fn absorb(master: &AsyncFd<File>, pending: &mut VecDeque<u8>) -> io::Result<bool> {
    let mut chunk = [0u8; 4096];
    let count = read_some(master, &mut chunk).await?;
    pending.extend(&chunk[..count]);
    Ok(count > 0)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use nix::sys::signal::kill;
    use nix::unistd::Pid;

    use super::*;

    const LIMIT: Duration = Duration::from_secs(20);

    fn shell(script: &str) -> Terminal {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        let terminal = Terminal::spawn(&mut command).unwrap();
        // `command` is still alive here in production too: the end of the
        // output must not depend on dropping it. Leak it to prove that.
        std::mem::forget(command);
        terminal
    }

    /// Output up to and including `needle`, or to the end without one.
    async fn output(terminal: &mut Terminal, needle: Option<&str>) -> String {
        let mut seen = Vec::new();
        let mut buf = [0u8; 4096];
        tokio::time::timeout(LIMIT, async {
            loop {
                let count = terminal.read(&mut buf).await.unwrap();
                seen.extend_from_slice(&buf[..count]);
                let text = String::from_utf8_lossy(&seen);
                if count == 0 || needle.is_some_and(|needle| text.contains(needle)) {
                    return text.into_owned();
                }
            }
        })
        .await
        .expect("the output arrives in time")
    }

    async fn exit_code(terminal: &mut Terminal) -> Option<i32> {
        let status = tokio::time::timeout(LIMIT, terminal.wait()).await;
        status.expect("the child exits in time").unwrap().code()
    }

    #[tokio::test]
    async fn the_child_gets_a_sized_controlling_terminal() {
        let mut terminal =
            shell("test -t 0 && test -t 1 && test -t 2 && stty size && : </dev/tty && echo mine");
        let text = output(&mut terminal, None).await;
        assert!(text.contains("40 120"), "{text:?}");
        assert!(text.contains("mine"), "{text:?}");
        assert_eq!(exit_code(&mut terminal).await, Some(0));
    }

    #[tokio::test]
    async fn input_reaches_the_child_and_a_cancelled_wait_loses_nothing() {
        let mut terminal = shell("read line; echo \"got <$line>\"; exit 7");
        let early = tokio::time::timeout(Duration::from_millis(50), terminal.wait()).await;
        assert!(early.is_err(), "the child is still waiting for its line");
        terminal.write_all(b"hello\r").await.unwrap();
        assert_eq!(exit_code(&mut terminal).await, Some(7));
        assert_eq!(exit_code(&mut terminal).await, Some(7));
        let text = output(&mut terminal, None).await;
        assert!(text.contains("got <hello>"), "{text:?}");
    }

    /// The child prints more than the terminal holds before it reads any
    /// input: neither side may block the other.
    #[tokio::test]
    async fn a_long_write_gets_past_a_child_that_is_printing() {
        let mut terminal = shell(
            "stty raw -echo; echo ready; head -c 200000 /dev/zero | tr '\\0' x; \
             head -c 100000 >/dev/null; echo done",
        );
        let mut text = output(&mut terminal, Some("ready")).await;
        let input = vec![b'i'; 100_000];
        tokio::time::timeout(LIMIT, terminal.write_all(&input))
            .await
            .expect("the write finishes in time")
            .unwrap();
        text += &output(&mut terminal, None).await;
        assert_eq!(text.matches('x').count(), 200_000);
        assert!(text.contains("done"));
        assert_eq!(exit_code(&mut terminal).await, Some(0));
    }

    #[tokio::test]
    async fn waiting_does_not_block_on_unread_output() {
        let mut terminal = shell("head -c 200000 /dev/zero | tr '\\0' x; exit 3");
        assert_eq!(exit_code(&mut terminal).await, Some(3));
        let text = output(&mut terminal, None).await;
        assert_eq!(text.matches('x').count(), 200_000);
    }

    #[tokio::test]
    async fn dropping_the_terminal_kills_the_whole_group() {
        // The grandchild ignores the hangup, so only the group kill ends it.
        let mut terminal = shell("trap '' HUP; sleep 300 & echo \"pid=$!;\"; wait");
        let text = output(&mut terminal, Some(";")).await;
        let pid = text.split_once("pid=").unwrap().1;
        let pid = Pid::from_raw(pid.split_once(';').unwrap().0.parse().unwrap());
        kill(pid, None).expect("the grandchild runs");
        drop(terminal);
        tokio::time::timeout(LIMIT, async {
            while kill(pid, None) != Err(Errno::ESRCH) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the grandchild is gone");
    }
}
