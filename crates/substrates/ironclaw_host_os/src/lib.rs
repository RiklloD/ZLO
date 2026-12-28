//! What Unix and Windows do differently, behind one set of names.
//!
//! - [`process`]: start a program in a group of its own, and end that whole
//!   group. A process group on Unix, a job object on Windows.
//! - [`program`]: whether a file can be run, and how a bare name such as
//!   `claude` is found in a folder (`claude.exe`, `claude.cmd` on Windows).
//! - [`shell`]: the POSIX shell that runs a script line.
//! - [`stop`]: asking a ZLO process to stop in an orderly way.
//! - [`battery`]: whether the computer has one.
//! - [`file`]: which file a path names now, and opening files only the
//!   current user can read.
//!
//! It holds mechanism only. What to start, which folders to search and when
//! to end a group belong to the callers.

pub mod battery;
pub mod file;
#[cfg(windows)]
pub mod machine;
#[cfg(windows)]
pub mod power;
pub mod process;
pub mod program;
pub mod shell;
pub mod stop;

/// The name this computer has on the network. `None` when the system gives
/// none.
pub fn host_name() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buffer = [0_u8; 256];
        // SAFETY: the buffer is valid for its full length; gethostname writes
        // at most that many bytes.
        if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } != 0 {
            return None;
        }
        let end = buffer.iter().position(|byte| *byte == 0)?;
        Some(String::from_utf8_lossy(&buffer[..end]).into_owned()).filter(|name| !name.is_empty())
    }
    #[cfg(windows)]
    {
        std::env::var("COMPUTERNAME")
            .ok() // silent-ok: always set by Windows; without it there is no name
            .filter(|name| !name.is_empty())
    }
}

/// The ID Windows gave this computer when it was installed. It
/// identifies the computer: hash it before it leaves this process.
#[cfg(windows)]
pub fn machine_guid() -> std::io::Result<String> {
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
    };

    let key = wide(r"SOFTWARE\Microsoft\Cryptography");
    let name = wide("MachineGuid");
    let mut value = [0_u16; 64];
    let mut bytes = size_of_val(&value) as u32;
    // SAFETY: both names end in zero, `value` and `bytes` describe one live
    // buffer, and the type is not asked for.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            std::ptr::null_mut(),
            value.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status as i32));
    }
    let end = value
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(value.len());
    Ok(String::from_utf16_lossy(&value[..end]))
}

/// `text` as Windows takes it: UTF-16, ended by a zero.
#[cfg(windows)]
pub(crate) fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn this_computer_has_an_id() {
        assert!(super::machine_guid().unwrap().len() >= 32);
    }

    #[test]
    fn this_computer_has_a_name() {
        assert!(super::host_name().is_some_and(|name| !name.contains('\0')));
    }
}
