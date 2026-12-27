//! Asking a ZLO process to stop in an orderly way.
//!
//! Unix has SIGTERM for that. Windows has nothing a program without a
//! window would hear, so the backend waits for a named event that carries
//! its process id, `Local\zlo-stop-<pid>`, and whoever wants it to stop (the
//! desktop app, `zlo update`) sets it. `Local\` keeps the name to the
//! person's own session, and the event takes the creator's access list, so
//! no other person can set it.

/// The event the process `pid` waits for.
#[cfg(any(windows, test))]
fn event_name(pid: u32) -> String {
    format!(r"Local\zlo-stop-{pid}")
}

/// Ask process `pid` to stop. `false` when it listens for no such request
/// (it is gone, or is no ZLO backend).
pub fn request(pid: u32) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        let pid = i32::try_from(pid)
            .ok()
            .filter(|pid| *pid > 1)
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        // SAFETY: `kill` takes no pointers; `pid` names one process.
        if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
            return Ok(true);
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ESRCH) => Ok(false),
            _ => Err(error),
        }
    }
    #[cfg(windows)]
    {
        imp::set(&event_name(pid))
    }
}

/// [`request`] for a process that listens under a name instead of its id
/// ([`requested_as`]).
#[cfg(windows)]
pub fn request_named(name: &str) -> std::io::Result<bool> {
    imp::set(&format!(r"Local\{name}"))
}

/// Whether a process of this session listens under `name`.
#[cfg(windows)]
pub fn is_listening(name: &str) -> bool {
    imp::open(&format!(r"Local\{name}")).is_ok()
}

/// Resolves when this process was asked to stop through [`request`].
#[cfg(windows)]
pub async fn requested() -> std::io::Result<()> {
    listen(&event_name(std::process::id())).await
}

/// Resolves when this process was asked to stop through [`request_named`].
/// Fails at once when another process has that name already: a name also
/// says that there is only one.
#[cfg(windows)]
pub async fn requested_as(name: &str) -> std::io::Result<()> {
    listen(&format!(r"Local\{name}")).await
}

#[cfg(windows)]
async fn listen(name: &str) -> std::io::Result<()> {
    let event = imp::create(name)?;
    let (told, asked) = tokio::sync::oneshot::channel();
    // A thread of its own: a blocking task would hold up the runtime's end.
    std::thread::Builder::new()
        .name("zlo-stop".into())
        .spawn(move || {
            let waited = imp::wait(&event);
            drop(told.send(waited)); // the process may be stopping already
        })?;
    asked
        .await
        .map_err(|_gone| std::io::Error::other("the stop listener ended"))?
}

#[cfg(windows)]
mod imp {
    use std::io;
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};

    use windows_sys::Win32::Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForSingleObject,
    };

    pub(super) fn create(name: &str) -> io::Result<OwnedHandle> {
        let name = crate::wide(name);
        // Manual reset, not set: once set it stays so.
        // SAFETY: null attributes are allowed and `name` ends in zero.
        let raw = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
        let error = io::Error::last_os_error();
        if raw.is_null() {
            return Err(error);
        }
        // SAFETY: `raw` is an event handle this function just created and owns.
        let event = unsafe { OwnedHandle::from_raw_handle(raw) };
        if error.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) {
            return Err(error);
        }
        Ok(event)
    }

    pub(super) fn open(name: &str) -> io::Result<OwnedHandle> {
        let name = crate::wide(name);
        // SAFETY: `name` ends in zero.
        let raw = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is an event handle this function just opened and owns.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    pub(super) fn set(name: &str) -> io::Result<bool> {
        let event = match open(name) {
            Ok(event) => event,
            Err(error) if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        // SAFETY: the handle is open.
        if unsafe { SetEvent(event.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(true)
    }

    pub(super) fn wait(event: &OwnedHandle) -> io::Result<()> {
        // SAFETY: the handle is open for the whole wait.
        match unsafe { WaitForSingleObject(event.as_raw_handle(), INFINITE) } {
            WAIT_OBJECT_0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_name_carries_the_process_id() {
        // The desktop app builds the same name.
        assert_eq!(super::event_name(4711), r"Local\zlo-stop-4711");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_process_hears_that_it_is_asked_to_stop() {
        let id = std::process::id();
        assert!(!super::request(id).unwrap(), "nobody listens yet");
        let heard = tokio::spawn(super::requested());
        while !super::request(id).unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        tokio::time::timeout(std::time::Duration::from_secs(10), heard)
            .await
            .expect("heard in time")
            .unwrap()
            .unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_name_is_held_by_one_listener() {
        let name = format!("zlo-test-{}", std::process::id());
        assert!(!super::is_listening(&name));
        assert!(!super::request_named(&name).unwrap());
        let held = {
            let name = name.clone();
            tokio::spawn(async move { super::requested_as(&name).await })
        };
        while !super::is_listening(&name) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(super::requested_as(&name).await.is_err(), "it is taken");
        assert!(super::request_named(&name).unwrap());
        held.await.unwrap().unwrap();
    }
}
