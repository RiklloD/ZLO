//! Which file a path names, and files only the current user may read.
//!
//! Privacy on Unix is a mode (0600, 0700). On Windows a new file takes the
//! access list of its folder, and a user's profile, where ZLO keeps its data
//! and temporary files, is open to that user, the system and administrators
//! only: nothing has to be set there.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// A file's identity on this machine, `volume:number` (`dev:ino` on Unix).
/// Another file put at the same path has another one.
pub fn identity(file: &File) -> io::Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = file.metadata()?;
        Ok(format!("{}:{}", meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        let info = imp::information(file)?;
        let number = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
        Ok(format!("{}:{number}", info.dwVolumeSerialNumber))
    }
}

/// How many names (hard links) the file has.
pub fn links(file: &File) -> io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Ok(file.metadata()?.nlink())
    }
    #[cfg(windows)]
    {
        Ok(u64::from(imp::information(file)?.nNumberOfLinks))
    }
}

/// [`identity`] of what `path` names now, a folder included. A symbolic
/// link counts as itself.
pub fn identity_at(path: &Path) -> io::Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = std::fs::symlink_metadata(path)?;
        Ok(format!("{}:{}", meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        identity(&open_dir(path)?)
    }
}

/// `path` with every link resolved, spelled as people and programs write it.
/// `std::fs::canonicalize` gives Windows paths a `\\\\?\\` prefix that `cmd`, git
/// and node do not take as a working folder and that never compares equal to
/// the path a person typed; it is left out wherever the plain spelling means
/// the same.
pub fn real_path(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    dunce::canonicalize(path)
}

/// [`real_path`] for async callers.
pub async fn real_path_async(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let real = tokio::fs::canonicalize(path).await?;
    Ok(dunce::simplified(&real).to_path_buf())
}

/// `path` as git and other programs print it, spelled as the system does: on
/// Windows they write `C:/x`, which never equals `C:\\x` as text.
pub fn from_program(path: &str) -> PathBuf {
    Path::new(path).components().collect()
}

/// Where an open file or folder is now, every link resolved, spelled as
/// [`real_path`] does. Asked of the handle, so what it says is about the very
/// object that will be read, whatever its path leads to by then.
#[cfg(windows)]
pub fn path_of(file: &File) -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt as _;
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;

    let mut path = vec![0_u16; 512];
    loop {
        // SAFETY: the handle is open; `path` is as long as said. Flags 0 ask
        // for the normalized name with a drive letter.
        let length = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                path.as_mut_ptr(),
                path.len() as u32,
                0,
            )
        } as usize;
        match length {
            0 => return Err(io::Error::last_os_error()),
            // Too short: `length` is what it takes, the final zero included.
            more if more >= path.len() => path.resize(more + 1, 0),
            _ => {
                let full = PathBuf::from(std::ffi::OsString::from_wide(&path[..length]));
                return Ok(dunce::simplified(&full).to_path_buf());
            }
        }
    }
}

/// Open a file or folder to ask about it ([`identity`], [`path_of`]), not to
/// read it, whoever holds it. A link opens as itself.
#[cfg(windows)]
pub fn open_dir(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    OpenOptions::new()
        .access_mode(0)
        .custom_flags(imp::ITSELF | imp::FOLDERS)
        .open(path)
}

/// What a replaced file that is still in use is called until
/// [`sweep_replaced`] can delete it: its name, then this and a number.
const ASIDE: &str = ".zlo-old-";

/// Rename `new` to `dest`, over the file that is there. Windows refuses that
/// for a program that runs, but lets the running file be renamed: it is then
/// set aside in the same folder and `dest` is free. `new` and `dest` are on
/// one volume.
pub fn replace(new: &Path, dest: &Path) -> io::Result<()> {
    let result = std::fs::rename(new, dest);
    #[cfg(windows)]
    if result.is_err() && dest.is_file() {
        let aside = set_aside(dest)?;
        return std::fs::rename(new, dest).inspect_err(|_| {
            if let Err(error) = std::fs::rename(&aside, dest) {
                tracing::debug!(%error, "could not put a replaced file back");
            }
        });
    }
    result
}

/// Rename `file` to a free name beside it.
#[cfg(windows)]
fn set_aside(file: &Path) -> io::Result<PathBuf> {
    let mut last = io::Error::from(io::ErrorKind::AlreadyExists);
    for number in 0..100 {
        let mut name = file.as_os_str().to_owned();
        name.push(format!("{ASIDE}{number}"));
        let aside = PathBuf::from(name);
        if aside.exists() {
            continue;
        }
        match std::fs::rename(file, &aside) {
            Ok(()) => return Ok(aside),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// The path a program was started from, when `path` is what [`replace`]
/// renamed it to.
pub fn before_replaced(path: &Path) -> Option<PathBuf> {
    let (name, number) = path.file_name()?.to_str()?.rsplit_once(ASIDE)?;
    let set_aside = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
    set_aside.then(|| path.with_file_name(name))
}

/// Delete what [`replace`] set aside in `dir` and nothing runs any more.
pub fn sweep_replaced(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return; // silent-ok: no folder, nothing left in it
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        if before_replaced(&path).is_some()
            && let Err(error) = std::fs::remove_file(&path)
        {
            tracing::debug!(%error, path = %path.display(), "a replaced file is still in use");
        }
    }
}

/// Make `link` lead to the folder `target`. A symbolic link; on Windows a
/// junction, which unlike a symbolic link needs no special right there.
pub fn link_dir(target: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        junction::create(target, link)
    }
}

/// Remove a link [`link_dir`] made, never what it leads to.
pub fn unlink_dir(link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::remove_file(link)
    }
    #[cfg(windows)]
    {
        // A junction is a folder to Windows; removing it leaves its target.
        if !std::fs::symlink_metadata(link)?.file_type().is_symlink() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        std::fs::remove_dir(link)
    }
}

/// Whether the folder is on a disk of this computer, which no other one can
/// have mounted at the same time.
#[cfg(windows)]
pub fn on_own_disk(dir: &Path) -> io::Result<bool> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumePathNameW};
    /// `DRIVE_FIXED`.
    const FIXED: u32 = 3;

    let path = crate::wide(real_path(dir)?);
    let mut volume = vec![0_u16; path.len().max(260)];
    // SAFETY: `path` ends in zero; `volume` is as long as said.
    let found =
        unsafe { GetVolumePathNameW(path.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) };
    if found == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call above ended `volume` with a zero.
    Ok(unsafe { GetDriveTypeW(volume.as_ptr()) } == FIXED)
}

/// Open options that do not follow a symbolic link at the last step and do
/// not wait on a pipe. On Windows a link opens as itself, so the caller
/// still checks that it holds a regular file.
pub fn no_follow(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.custom_flags(imp::ITSELF)
    }
}

/// Files these options create are the user's alone.
pub fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
}

/// Make an existing file the user's alone.
pub fn make_private(path: &Path) -> io::Result<()> {
    set_mode(path, 0o600)
}

/// Make an existing folder the user's alone.
pub fn make_dir_private(path: &Path) -> io::Result<()> {
    set_mode(path, 0o700)
}

/// Make an existing file one that can be run (0755). Windows goes by the
/// file's extension.
pub fn make_executable(path: &Path) -> io::Result<()> {
    set_mode(path, 0o755)
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(path: &Path, _mode: u32) -> io::Result<()> {
    // Reports a missing file, as setting its mode would.
    std::fs::symlink_metadata(path).map(drop)
}

#[cfg(windows)]
mod imp {
    use std::fs::File;
    use std::io;
    use std::os::windows::io::AsRawHandle as _;

    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        GetFileInformationByHandle,
    };

    pub(super) const ITSELF: u32 = FILE_FLAG_OPEN_REPARSE_POINT;
    pub(super) const FOLDERS: u32 = FILE_FLAG_BACKUP_SEMANTICS;

    pub(super) fn information(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
        // SAFETY: the structure is plain data for which all zeroes is valid.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open and `info` outlives the call.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_a_program_printed_equals_the_systems_own() {
        let dir = tempfile::tempdir().unwrap();
        let own = dir.path().join("a").join("b");
        let printed = own.to_str().unwrap().replace('\\', "/");
        assert_eq!(from_program(&printed).as_os_str(), own.as_os_str());
    }

    #[test]
    fn a_running_program_is_replaced_and_what_is_left_of_it_swept() {
        let dir = tempfile::tempdir().unwrap();
        let system =
            |unix: &str, windows: &str| PathBuf::from(if cfg!(windows) { windows } else { unix });
        let program = dir.path().join("wait.exe");
        let source = system("/bin/sleep", r"C:\Windows\System32\PING.EXE");
        std::fs::copy(real_path(source).unwrap(), &program).unwrap();
        let mut command = std::process::Command::new(&program);
        if cfg!(windows) {
            command.args(["-n", "60", "127.0.0.1"]);
        } else {
            command.arg("60");
        }
        let mut running = command.stdout(std::process::Stdio::null()).spawn().unwrap();
        let new = dir.path().join("new");
        std::fs::write(&new, "new").unwrap();

        replace(&new, &program).unwrap();
        assert_eq!(std::fs::read(&program).unwrap(), b"new");
        assert!(running.try_wait().unwrap().is_none(), "it runs on");

        running.kill().unwrap();
        running.wait().unwrap();
        // Windows lets go of the file a moment after the process ended.
        for _ in 0..50 {
            sweep_replaced(dir.path());
            if std::fs::read_dir(dir.path()).unwrap().count() == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert_eq!(left, [program]);
    }

    #[test]
    fn a_replaced_programs_name_tells_what_it_was() {
        assert_eq!(
            before_replaced(Path::new("/a/zlo-backend.exe.zlo-old-3")),
            Some(PathBuf::from("/a/zlo-backend.exe"))
        );
        assert_eq!(before_replaced(Path::new("/a/zlo-backend.exe")), None);
        assert_eq!(before_replaced(Path::new("/a/notes.zlo-old-")), None);
    }

    #[test]
    fn another_file_at_the_same_path_is_another_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        std::fs::write(&path, "1").unwrap();
        let first = File::open(&path).unwrap();
        assert_eq!(identity(&first).unwrap(), identity_at(&path).unwrap());
        assert_eq!(links(&first).unwrap(), 1);

        std::fs::hard_link(&path, dir.path().join("b")).unwrap();
        assert_eq!(links(&first).unwrap(), 2);
        assert_eq!(
            identity_at(&dir.path().join("b")).unwrap(),
            identity_at(&path).unwrap()
        );

        let other = dir.path().join("other");
        std::fs::write(&other, "2").unwrap();
        std::fs::rename(&other, &path).unwrap();
        assert_ne!(identity(&first).unwrap(), identity_at(&path).unwrap());
    }

    #[test]
    fn a_folder_has_an_identity_and_a_missing_one_has_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_ne!(
            identity_at(dir.path()).unwrap(),
            identity_at(dir.path().parent().unwrap()).unwrap()
        );
        assert!(identity_at(&dir.path().join("none")).is_err());
        assert!(make_private(&dir.path().join("none")).is_err());
    }

    #[tokio::test]
    async fn a_real_path_is_spelled_plainly() {
        let dir = tempfile::tempdir().unwrap();
        let real = real_path(dir.path()).unwrap();
        assert!(
            !real.to_string_lossy().starts_with(r"\\?\"),
            "{}",
            real.display()
        );
        assert_eq!(real_path_async(dir.path()).await.unwrap(), real);
        assert!(real_path(dir.path().join("none")).is_err());
    }

    #[test]
    fn a_folder_link_leads_to_its_folder_and_goes_without_it() {
        let dir = tempfile::tempdir().unwrap();
        let target = real_path(dir.path()).unwrap().join("target");
        let link = dir.path().join("link");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("kept"), "1").unwrap();
        link_dir(&target, &link).unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(real_path(&link).unwrap(), target);
        assert!(link.join("kept").is_file());
        unlink_dir(&link).unwrap();
        assert!(!link.exists());
        assert!(target.join("kept").is_file());
        assert!(unlink_dir(&target).is_err(), "a folder is no link");
    }

    #[cfg(unix)]
    #[test]
    fn a_private_file_is_the_users_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");
        private(OpenOptions::new().write(true).create_new(true))
            .open(&path)
            .unwrap();
        let mode = || std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(), 0o600);
        make_executable(&path).unwrap();
        assert_eq!(mode(), 0o755);
        make_private(&path).unwrap();
        assert_eq!(mode(), 0o600);
        make_dir_private(dir.path()).unwrap();
    }
}
