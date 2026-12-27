//! Process groups: a program and everything it started, ended together.
//!
//! On Unix a child leads its own process group and the group is signalled.
//! Windows has no such signal, so the child is put into a job object, which
//! every process it starts from then on joins as well. It is started paused and
//! runs once it is in there: what it started before that would be in no job,
//! and would outlive the group.
//!
//! No process leaves its job there unless [`let_leave`] allowed it. Allowing it
//! for all would empty them: the programs of Git for Windows, its `sh` first,
//! start every child outside of the job wherever that is allowed.

use std::io;

/// Which group a started program belongs to, for `std`'s and tokio's
/// `Command`.
pub trait GroupCommand {
    /// Start the program as the leader of a group of its own, with no
    /// console window. Pass the started child to [`group_of`] before anything
    /// else: on Windows it does nothing until then.
    fn lead_group(&mut self) -> &mut Self;

    /// Start the program apart from this one's group, with no console window,
    /// for a caller that will not end what it starts.
    fn apart(&mut self) -> &mut Self;

    /// Start the program so that it outlives the group it is started from
    /// (an updater, a relaunched app). On Windows the start fails in a group
    /// that lets none leave ([`let_leave`]).
    fn detach(&mut self) -> &mut Self;
}

impl GroupCommand for std::process::Command {
    fn lead_group(&mut self) -> &mut Self {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            self.process_group(0)
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            self.creation_flags(imp::NEW_GROUP | imp::PAUSED)
        }
    }

    fn apart(&mut self) -> &mut Self {
        #[cfg(unix)]
        {
            self.lead_group()
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            self.creation_flags(imp::NEW_GROUP)
        }
    }

    fn detach(&mut self) -> &mut Self {
        #[cfg(unix)]
        {
            self.lead_group()
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            self.creation_flags(imp::NEW_GROUP | imp::BREAKAWAY)
        }
    }
}

impl GroupCommand for tokio::process::Command {
    fn lead_group(&mut self) -> &mut Self {
        self.as_std_mut().lead_group();
        self
    }

    fn apart(&mut self) -> &mut Self {
        self.as_std_mut().apart();
        self
    }

    fn detach(&mut self) -> &mut Self {
        self.as_std_mut().detach();
        self
    }
}

/// The group of a child started with [`GroupCommand::lead_group`], named by the child's
/// process id. `None` when it has already been reaped. On Windows this is what
/// lets the child run.
pub fn group_of(child: &tokio::process::Child) -> Option<i32> {
    let pid = child.id()?;
    #[cfg(windows)]
    if let Some(handle) = child.raw_handle() {
        imp::let_run(pid, handle);
    }
    i32::try_from(pid).ok() // silent-ok: no platform hands out ids that large
}

/// Like [`group_of`], but applies `limits` to the job before letting the
/// child run so no process can escape or allocate before limits take effect.
#[cfg(windows)]
pub fn group_of_limited(child: &tokio::process::Child, limits: Limits) -> io::Result<Option<i32>> {
    let Some(pid) = child.id() else {
        return Ok(None);
    };
    if let Some(handle) = child.raw_handle() {
        imp::let_run_limited(pid, handle, limits)?;
    }
    Ok(i32::try_from(pid).ok()) // silent-ok: no platform hands out ids that large
}

/// [`group_of`] for a `std` child.
pub fn group_of_std(child: &std::process::Child) -> Option<i32> {
    let pid = child.id();
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle as _;
        imp::let_run(pid, child.as_raw_handle());
    }
    i32::try_from(pid).ok() // silent-ok: no platform hands out ids that large
}

/// Ask the group to end. On Unix it may still clean up (SIGTERM); Windows
/// has no such request for a program without a window, so it ends at once.
/// A group that is already gone is not an error.
pub fn terminate_group(group: i32) -> io::Result<()> {
    imp::end(group, false)
}

/// End the group now. A group that is already gone is not an error.
pub fn kill_group(group: i32) -> io::Result<()> {
    imp::end(group, true)
}

/// What a whole group may use, set on its job. Windows' counterpart of the
/// resource limits a Unix child sets on itself before it starts.
#[cfg(windows)]
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Bytes each process may commit.
    pub memory: u64,
    /// Processor time each process may use.
    pub cpu: std::time::Duration,
    /// Processes that may run at once, the leader included.
    pub processes: u32,
}

/// Hold the group to `limits`, and end it when this program ends, however
/// it ends.
#[cfg(windows)]
pub fn limit_group(group: i32, limits: Limits) -> io::Result<()> {
    imp::limit(group, limits)
}

/// Let programs of the group be started outside of it with
/// [`GroupCommand::detach`]. Only for a group that runs no shell.
#[cfg(windows)]
pub fn let_leave(group: i32) -> io::Result<()> {
    imp::let_leave(group)
}

/// The program file process `pid` runs, read from the system: `None` for a
/// process that is gone or that this user may not ask about, and on macOS.
/// Linux appends ` (deleted)` once that file was replaced; for Windows see
/// [`crate::file::before_replaced`].
pub fn program_of(pid: u32) -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        imp::program_of(pid).ok() // silent-ok: gone or not ours, as documented
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok() // silent-ok: gone or not ours, as documented
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

/// Keep this process's own input and output from children that were given
/// others. Windows hands a child every handle marked as inheritable, not just
/// the three it was started with: a backend started in the background would
/// hold the pipe of whoever reads what this program prints, who would then
/// wait for as long as the backend runs. A child that is meant to share them
/// still does. Call it once, first thing.
#[cfg(windows)]
pub fn keep_own_output() {
    imp::keep_own_output();
}

/// The processes that run now. Windows only: elsewhere `/proc` or `ps` say it.
#[cfg(windows)]
pub fn all() -> io::Result<Vec<u32>> {
    imp::all()
}

/// Whether process `pid` is running. A process of another user counts.
pub fn is_running(pid: u32) -> bool {
    imp::is_running(pid)
}

#[cfg(unix)]
mod imp {
    use std::io;

    pub(super) fn end(group: i32, now: bool) -> io::Result<()> {
        // 0 and 1 would name the caller's own group and every process.
        if group <= 1 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let signal = if now { libc::SIGKILL } else { libc::SIGTERM };
        // SAFETY: `killpg` takes no pointers; `group` is above 1.
        if unsafe { libc::killpg(group, signal) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ESRCH) => Ok(()),
            _ => Err(error),
        }
    }

    pub(super) fn is_running(pid: u32) -> bool {
        let Ok(pid) = i32::try_from(pid) else {
            return false; // silent-ok: not an id this system hands out
        };
        if pid <= 0 {
            return false;
        }
        // SAFETY: signal 0 only asks whether the process exists.
        (unsafe { libc::kill(pid, 0) }) == 0
            || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, WAIT_TIMEOUT};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED,
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };

    pub(super) const NEW_GROUP: u32 = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    pub(super) const BREAKAWAY: u32 = CREATE_BREAKAWAY_FROM_JOB;
    pub(super) const PAUSED: u32 = CREATE_SUSPENDED;

    /// The job of each group that has not been ended, by its leader's id.
    static JOBS: Mutex<Option<HashMap<u32, OwnedHandle>>> = Mutex::new(None);

    fn jobs() -> MutexGuard<'static, Option<HashMap<u32, OwnedHandle>>> {
        JOBS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Track a child that was started [`PAUSED`], then let it run.
    pub(super) fn let_run(pid: u32, handle: RawHandle) {
        if !track(pid, handle) {
            return;
        }
        if let Err(error) = resume(pid) {
            // Paused for good, it would keep whoever waits for it waiting.
            tracing::debug!(%error, pid, "a started program could not be let run");
            // SAFETY: `handle` is the open handle of a child of this process.
            unsafe { TerminateProcess(handle, 1) };
        }
    }

    /// Put a paused child into a limited job before resuming it. If creating
    /// the job, applying limits, or resuming fails, terminate the paused child
    /// and return the error.
    pub(super) fn let_run_limited(
        pid: u32,
        handle: RawHandle,
        limits: super::Limits,
    ) -> io::Result<()> {
        let job = match new_job(handle) {
            Ok(job) => job,
            Err(error) => {
                // SAFETY: `handle` is the open handle of a paused child of this process.
                unsafe { TerminateProcess(handle, 1) };
                return Err(error);
            }
        };
        let wanted = build_extended_limits(limits);
        if let Err(error) = set_limits(&job, &wanted) {
            // SAFETY: `handle` is the open handle of a paused child of this process.
            unsafe { TerminateProcess(handle, 1) };
            return Err(error);
        }
        {
            let mut jobs = jobs();
            let jobs = jobs.get_or_insert_default();
            jobs.retain(|_, existing| !is_empty(existing));
            jobs.insert(pid, job);
        }
        if let Err(error) = resume(pid) {
            tracing::debug!(%error, pid, "a limited program could not be let run");
            // SAFETY: `handle` is the open handle of a child of this process.
            unsafe { TerminateProcess(handle, 1) };
            let _ = end(i32::try_from(pid).unwrap_or(-1), true);
            return Err(error);
        }
        Ok(())
    }

    /// Let the threads of `pid` run. One that is not paused is left as it is.
    fn resume(pid: u32) -> io::Result<()> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        };
        use windows_sys::Win32::System::Threading::{
            OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
        };
        // SAFETY: takes no pointers; the result is checked.
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a handle this function just opened and owns.
        let threads = unsafe { OwnedHandle::from_raw_handle(raw) };
        // SAFETY: the structure is plain data for which all zeroes is valid.
        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut resumed = Err(io::Error::from(io::ErrorKind::NotFound));
        // SAFETY: the handle is open and `entry` says its own size.
        let mut more = unsafe { Thread32First(threads.as_raw_handle(), &mut entry) };
        while more != 0 {
            if entry.th32OwnerProcessID == pid {
                // SAFETY: takes no pointers; the result is checked.
                let raw = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                if raw.is_null() {
                    return Err(io::Error::last_os_error());
                }
                // SAFETY: `raw` is a handle this function just opened and owns.
                let thread = unsafe { OwnedHandle::from_raw_handle(raw) };
                // SAFETY: the handle is open.
                if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                    return Err(io::Error::last_os_error());
                }
                resumed = Ok(());
            }
            // SAFETY: as above.
            more = unsafe { Thread32Next(threads.as_raw_handle(), &mut entry) };
        }
        resumed
    }

    /// Put the process behind `handle` into a job of its own; `false` when
    /// `pid` is in one already. Failing leaves [`end`] to end the process alone.
    fn track(pid: u32, handle: RawHandle) -> bool {
        let mut jobs = jobs();
        let jobs = jobs.get_or_insert_default();
        // A leader that ended leaves its id free for another process: its job
        // is replaced, unless something it started still runs in there.
        if let Some(job) = jobs.get(&pid)
            && holds(job, handle)
        {
            return false;
        }
        // Ended groups nobody asked to end would pile up otherwise.
        jobs.retain(|_, job| !is_empty(job));
        if let Ok(job) = new_job(handle) {
            jobs.insert(pid, job);
        }
        true
    }

    fn new_job(process: RawHandle) -> io::Result<OwnedHandle> {
        // SAFETY: null attributes and name are allowed; the result is checked.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a job handle this function just created and owns.
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        // SAFETY: both handles are open for the duration of the call.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    pub(super) fn keep_own_output() {
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
        use windows_sys::Win32::System::Console::{
            GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: neither call takes a pointer. A handle that is missing
            // or not one of the kernel's is refused, and then none is passed on.
            unsafe { SetHandleInformation(GetStdHandle(which), HANDLE_FLAG_INHERIT, 0) };
        }
    }

    fn build_extended_limits(limits: super::Limits) -> JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
        use windows_sys::Win32::System::JobObjects::{
            JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
            JOB_OBJECT_LIMIT_PROCESS_TIME,
        };
        // SAFETY: the structure is plain data for which all zeroes is valid.
        let mut wanted: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        wanted.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
            | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_PROCESS_TIME;
        wanted.BasicLimitInformation.ActiveProcessLimit = limits.processes;
        // In units of 100 ns.
        wanted.BasicLimitInformation.PerProcessUserTimeLimit =
            i64::try_from(limits.cpu.as_nanos() / 100).unwrap_or(i64::MAX);
        wanted.ProcessMemoryLimit = usize::try_from(limits.memory).unwrap_or(usize::MAX);
        wanted
    }

    pub(super) fn limit(group: i32, limits: super::Limits) -> io::Result<()> {
        let wanted = build_extended_limits(limits);
        limit_job(group, &wanted)
    }

    pub(super) fn let_leave(group: i32) -> io::Result<()> {
        use windows_sys::Win32::System::JobObjects::QueryInformationJobObject;
        let jobs = jobs();
        let job = u32::try_from(group)
            .ok() // silent-ok: the error below says it
            .and_then(|pid| jobs.as_ref()?.get(&pid))
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        // Preserve any flags already set on this job (e.g. KILL_ON_JOB_CLOSE).
        // SAFETY: the structure is plain data for which all zeroes is valid.
        let mut wanted: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open and `wanted` is valid for its size.
        let queried = unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                std::ptr::from_mut(&mut wanted).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        if queried == 0 {
            return Err(io::Error::last_os_error());
        }
        wanted.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        set_limits(job, &wanted)
    }

    fn limit_job(group: i32, limits: &JOBOBJECT_EXTENDED_LIMIT_INFORMATION) -> io::Result<()> {
        let jobs = jobs();
        let job = u32::try_from(group)
            .ok() // silent-ok: the error below says it
            .and_then(|pid| jobs.as_ref()?.get(&pid))
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        set_limits(job, limits)
    }

    fn set_limits(
        job: &OwnedHandle,
        limits: &JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    ) -> io::Result<()> {
        // SAFETY: the pointer and size describe `limits`, alive for the call.
        let set = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn holds(job: &OwnedHandle, process: RawHandle) -> bool {
        let mut inside = 0;
        // SAFETY: both handles are open and `inside` outlives the call.
        let asked = unsafe {
            windows_sys::Win32::System::JobObjects::IsProcessInJob(
                process,
                job.as_raw_handle(),
                &mut inside,
            )
        };
        asked != 0 && inside != 0
    }

    fn is_empty(job: &OwnedHandle) -> bool {
        use windows_sys::Win32::System::JobObjects::{
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
            QueryInformationJobObject,
        };
        // SAFETY: the structure is plain data for which all zeroes is valid.
        let mut counts: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the pointer and size describe `counts`, alive for the call.
        let read = unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                std::ptr::from_mut(&mut counts).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        read != 0 && counts.ActiveProcesses == 0
    }

    pub(super) fn end(group: i32, _now: bool) -> io::Result<()> {
        let Ok(pid) = u32::try_from(group) else {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        };
        // Taken out, so a later process with the same id is never meant.
        let job = jobs().as_mut().and_then(|jobs| jobs.remove(&pid));
        let Some(job) = job else {
            return Ok(()); // silent-ok: ended before, or never one of ours
        };
        // SAFETY: `job` is an open job handle owned by this function.
        if unsafe { TerminateJobObject(job.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn open(pid: u32, access: u32) -> io::Result<OwnedHandle> {
        // SAFETY: takes no pointers; the result is checked.
        let raw = unsafe { OpenProcess(access, 0, pid) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a process handle this function just opened and owns.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    pub(super) fn program_of(pid: u32) -> io::Result<std::path::PathBuf> {
        use std::os::windows::ffi::OsStringExt as _;
        use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;
        let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        // The longest path Windows has.
        let mut path = vec![0_u16; 32_768];
        let mut length = path.len() as u32;
        // SAFETY: the handle is open; `path` is as long as `length` says.
        let asked = unsafe {
            QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut length)
        };
        if asked == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(std::ffi::OsString::from_wide(&path[..length as usize]).into())
    }

    pub(super) fn all() -> io::Result<Vec<u32>> {
        use windows_sys::Win32::System::ProcessStatus::EnumProcesses;
        let mut ids = vec![0_u32; 1024];
        loop {
            let room = (ids.len() * size_of::<u32>()) as u32;
            let mut used = 0;
            // SAFETY: `ids` is `room` bytes long.
            if unsafe { EnumProcesses(ids.as_mut_ptr(), room, &mut used) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if used < room {
                ids.truncate(used as usize / size_of::<u32>());
                return Ok(ids);
            }
            // Full: there may be more.
            ids.resize(ids.len() * 2, 0);
        }
    }

    pub(super) fn is_running(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        match open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE) {
            // The id lives on while somebody holds a handle to the ended process.
            // SAFETY: the handle is open; a zero timeout does not block.
            Ok(process) => {
                (unsafe { WaitForSingleObject(process.as_raw_handle(), 0) }) == WAIT_TIMEOUT
            }
            Err(error) => error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32),
        }
    }

    /// Put a running process, known only by its id, into a group of its own
    /// and terminate it. Falls back to `TerminateProcess` if job assignment
    /// fails so `kill_process` never silently succeeds without killing `pid`.
    pub(super) fn kill_adopted(pid: u32) -> io::Result<()> {
        let process = open(
            pid,
            PROCESS_SET_QUOTA | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
        )?;
        match new_job(process.as_raw_handle()) {
            Ok(job) => {
                // SAFETY: `job` is an open job handle owned by this function.
                if unsafe { TerminateJobObject(job.as_raw_handle(), 1) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            }
            Err(_) => {
                // SAFETY: `process` is an open handle with PROCESS_TERMINATE.
                if unsafe { TerminateProcess(process.as_raw_handle(), 1) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            }
        }
    }
}

/// End process `pid` now, and on Windows what it starts from here on. For a
/// process another program started, known only by its id.
pub fn kill_process(pid: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        let pid = i32::try_from(pid)
            .ok()
            .filter(|pid| *pid > 1)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: `kill` takes no pointers; `pid` names one process.
        if unsafe { libc::kill(pid, libc::SIGKILL) } == 0 {
            return Ok(());
        }
        Err(io::Error::last_os_error())
    }
    #[cfg(windows)]
    {
        imp::kill_adopted(pid)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Stdio;
    use std::time::Duration;

    use super::*;

    /// A shell that starts a second one in the background, which writes
    /// `mark` after a second, and then waits itself.
    fn family(mark: &Path) -> tokio::process::Command {
        let mark = mark.display();
        #[cfg(unix)]
        let mut command = {
            let mut c = tokio::process::Command::new("sh");
            c.arg("-c")
                .arg(format!("(sleep 1; : > '{mark}') & sleep 30"));
            c
        };
        #[cfg(windows)]
        let mut command = {
            let mut c = tokio::process::Command::new("cmd");
            // `raw_arg`: cmd reads its line itself, quotes included.
            c.raw_arg(format!(
                "/D /S /C \"start /b cmd /D /C \"ping -n 2 127.0.0.1 >nul & echo x> \"{mark}\"\" & ping -n 30 127.0.0.1 >nul\""
            ));
            c
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
    }

    #[tokio::test]
    async fn ending_a_group_ends_what_its_leader_started() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("survived");
        let mut child = family(&mark).lead_group().spawn().unwrap();
        // However late the group is named, as on a busy computer: nothing the
        // leader started is outside of it.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let group = group_of(&child).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(is_running(child.id().unwrap()));

        kill_group(group).unwrap();
        child.wait().await.unwrap();
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(!mark.exists(), "the background process was not ended");
        kill_group(group).expect("ending an ended group is no error");
    }

    /// The same for what the shell starts, which on Windows leaves its job if
    /// it may. The output ends once nobody is left to write to it.
    #[tokio::test]
    async fn ending_a_group_ends_what_a_shell_started() {
        use crate::shell::{self, Script as _};
        use tokio::io::AsyncReadExt as _;
        let mut child = tokio::process::Command::new(shell::program().unwrap())
            .script("sleep 60 & echo started; wait")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .lead_group()
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let group = group_of(&child).unwrap();
        let mut output = child.stdout.take().unwrap();
        let mut started = [0; 8];
        output.read_exact(&mut started).await.unwrap();
        assert_eq!(&started, b"started\n");
        kill_group(group).unwrap();
        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(20), output.read_to_end(&mut rest))
            .await
            .expect("the background process was not ended")
            .unwrap();
        child.wait().await.unwrap();
    }

    /// Only a group that says so lets one go.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_program_leaves_a_group_only_where_it_may() {
        const TRIES: &str = "ZLO_TEST_TRIES_TO_LEAVE";
        if std::env::var_os(TRIES).is_some() {
            // The group is told what it may before this goes on.
            std::io::stdin().read_line(&mut String::new()).unwrap();
            let left = std::process::Command::new("cmd")
                .args(["/D", "/C", "exit"])
                .detach()
                .spawn();
            std::process::exit(if left.is_ok() { 40 } else { 41 });
        }
        for (may, code) in [(true, 40), (false, 41)] {
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("process::tests::a_program_leaves_a_group_only_where_it_may")
                .env(TRIES, "1")
                .stdin(Stdio::piped())
                .lead_group()
                .spawn()
                .unwrap();
            let group = group_of(&child).unwrap();
            if may {
                let_leave(group).unwrap();
            }
            drop(child.stdin.take());
            assert_eq!(child.wait().await.unwrap().code(), Some(code));
        }
    }

    /// Whoever reads what a program prints is done when it ends, whatever it
    /// left running. The program is this test, started once more.
    #[cfg(windows)]
    #[test]
    fn a_child_in_the_background_does_not_hold_this_programs_output() {
        const LEAVES_ONE: &str = "ZLO_TEST_LEAVES_ONE";
        if std::env::var_os(LEAVES_ONE).is_some() {
            keep_own_output();
            std::process::Command::new("ping")
                .args(["-n", "30", "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            return;
        }
        let begun = std::time::Instant::now();
        let read = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("process::tests::a_child_in_the_background_does_not_hold_this_programs_output")
            .env(LEAVES_ONE, "1")
            .output()
            .unwrap();
        assert!(read.status.success());
        assert!(begun.elapsed() < Duration::from_secs(15), "it waited");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_limited_group_starts_no_further_process() {
        let mut command = tokio::process::Command::new("cmd");
        // The pause gives the test the time to set the limit.
        command.raw_arg("/D /C \"set /p x= & ping -n 1 127.0.0.1 >nul && exit 0 || exit 7\"");
        let mut child = command.stdin(Stdio::piped()).lead_group().spawn().unwrap();
        let group = group_of(&child).unwrap();
        limit_group(
            group,
            Limits {
                memory: 1 << 30,
                cpu: Duration::from_secs(10),
                processes: 1,
            },
        )
        .unwrap();
        drop(child.stdin.take());
        assert_ne!(child.wait().await.unwrap().code(), Some(0));
        kill_group(group).unwrap();
    }

    /// Without the kill the background process does write: the test above
    /// would pass for the wrong reason otherwise.
    #[tokio::test]
    async fn a_group_left_alone_finishes_its_work() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("survived");
        let child = family(&mark).lead_group().spawn().unwrap();
        let group = group_of(&child).unwrap();
        for _ in 0..100 {
            if mark.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(mark.exists());
        kill_group(group).unwrap();
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn a_process_says_what_program_it_runs() {
        let own = program_of(std::process::id()).unwrap();
        let own = crate::file::real_path(own).unwrap();
        let expected = crate::file::real_path(std::env::current_exe().unwrap()).unwrap();
        assert_eq!(own, expected);
        assert_eq!(program_of(0), None);
        #[cfg(windows)]
        assert!(all().unwrap().contains(&std::process::id()));
    }

    #[test]
    fn a_running_process_is_told_from_an_ended_one() {
        assert!(is_running(std::process::id()));
        assert!(!is_running(0));
        let mut child = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/D", "/C", "exit"])
                .spawn()
        } else {
            std::process::Command::new("true").spawn()
        }
        .unwrap();
        child.wait().unwrap();
        // The child is still held here, so its id cannot have been given away.
        assert!(!is_running(child.id()));
    }
}
