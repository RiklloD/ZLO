//! What Windows says about the computer: its load, its memory, its disks and
//! who else has an account on it. Unix callers read their system's own files.

use std::io;
use std::path::Path;

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::NetworkManagement::NetManagement::{
    FILTER_NORMAL_ACCOUNT, MAX_PREFERRED_LENGTH, NETSETUP_JOIN_STATUS, NetApiBufferFree,
    NetGetJoinInformation, NetSetupDomainName, NetUserEnum, UF_ACCOUNTDISABLE, USER_INFO_1,
};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::GetSystemTimes;

/// Time all processors together spent since the start: `(busy, total)`, in
/// units of 100 ns.
pub fn cpu_time() -> io::Result<(u64, u64)> {
    const ZERO: FILETIME = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut idle, mut kernel, mut user) = (ZERO, ZERO, ZERO);
    // SAFETY: the three structures outlive the call.
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let count =
        |time: FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    // Kernel time has the idle time in it.
    let total = count(kernel) + count(user);
    Ok((total.saturating_sub(count(idle)), total))
}

/// Physical memory in bytes: `(total, available)`.
pub fn memory() -> io::Result<(u64, u64)> {
    // SAFETY: the structure is plain data for which all zeroes is valid.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `status` says its own size and outlives the call.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((status.ullTotalPhys, status.ullAvailPhys))
}

/// The disk that holds the folder `dir`, in bytes: `(total, available)`, as
/// much as this user may use of it.
pub fn disk(dir: &Path) -> io::Result<(u64, u64)> {
    let dir = crate::wide(dir);
    let (mut available, mut total) = (0, 0);
    // SAFETY: `dir` ends in zero, the numbers outlive the call, and the last
    // one is not asked for.
    let read = unsafe {
        GetDiskFreeSpaceExW(
            dir.as_ptr(),
            &mut available,
            &mut total,
            std::ptr::null_mut(),
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((total, available))
}

/// Who besides this user may sign in to the computer: the enabled local
/// accounts, and a line for the domain it belongs to, whose accounts cannot
/// be counted.
pub fn other_accounts() -> io::Result<Vec<String>> {
    let mut others = Vec::new();
    if let Some(domain) = joined_domain()? {
        others.push(format!("(accounts from {domain})"));
    }
    let own = std::env::var("USERNAME").unwrap_or_default(); // silent-ok: every account then counts as another one
    let mut list: *mut u8 = std::ptr::null_mut();
    let (mut read, mut total, mut resume) = (0, 0, 0);
    // SAFETY: a null server is this computer; the pointers outlive the call,
    // which allocates `list`.
    let status = unsafe {
        NetUserEnum(
            std::ptr::null(),
            1,
            FILTER_NORMAL_ACCOUNT,
            &mut list,
            MAX_PREFERRED_LENGTH,
            &mut read,
            &mut total,
            &mut resume,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    for at in 0..read as usize {
        // SAFETY: the call put `read` entries of level 1 at `list`.
        let account = unsafe { &*list.cast::<USER_INFO_1>().add(at) };
        // SAFETY: the name is a string the system ended with a zero.
        let name = unsafe { text(account.usri1_name) };
        if account.usri1_flags & UF_ACCOUNTDISABLE == 0 && !name.eq_ignore_ascii_case(&own) {
            others.push(name);
        }
    }
    // SAFETY: `list` came from the call above and is not used again.
    unsafe { NetApiBufferFree(list.cast()) };
    Ok(others)
}

/// The domain this computer belongs to, if any.
fn joined_domain() -> io::Result<Option<String>> {
    let mut name: *mut u16 = std::ptr::null_mut();
    let mut kind: NETSETUP_JOIN_STATUS = 0;
    // SAFETY: as in `other_accounts`; the call allocates `name`.
    let status = unsafe { NetGetJoinInformation(std::ptr::null(), &mut name, &mut kind) };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    // SAFETY: the name is a string the system ended with a zero.
    let domain = (kind == NetSetupDomainName).then(|| unsafe { text(name) });
    // SAFETY: `name` came from the call above and is not used again.
    unsafe { NetApiBufferFree(name.cast()) };
    Ok(domain)
}

/// # Safety
/// `at` is null or points at UTF-16 that ends in a zero.
unsafe fn text(at: *const u16) -> String {
    if at.is_null() {
        return String::new();
    }
    let mut length = 0;
    // SAFETY: the caller promises a final zero, and nothing is read past it.
    while unsafe { *at.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: as above.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(at, length) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_computer_says_what_it_has() {
        let (busy, total) = cpu_time().unwrap();
        assert!(busy <= total && total > 0);
        let (total, available) = memory().unwrap();
        assert!(available <= total && available > 0);
        let (total, available) = disk(&std::env::temp_dir()).unwrap();
        assert!(available <= total && total > 0);
        let own = std::env::var("USERNAME").unwrap();
        assert!(!other_accounts().unwrap().contains(&own));
    }
}
