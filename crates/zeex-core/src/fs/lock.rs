use std::fs::{File, TryLockError};
use std::io;

use cap_std::fs::{Dir, OpenOptions};

use super::confined::is_symlink_or_reparse_point;
use super::error::map_io_error;
use crate::ZeexError;

#[derive(Debug)]
pub(crate) struct FileLock {
    pub(super) file: File,
    #[cfg(any(target_os = "android", all(test, target_os = "linux")))]
    _reservation: Option<std::os::unix::net::UnixDatagram>,
}

impl FileLock {
    pub(crate) fn acquire(dir: &Dir, name: &str, path: &str) -> Result<Self, ZeexError> {
        let file = open(dir, name, path, true)?
            .ok_or_else(|| ZeexError::NotFound { path: path.into() })?;
        Self::lock(file).map_err(|error| map_io_error(path, &error))
    }

    pub(super) fn lock(file: File) -> io::Result<Self> {
        match file.lock() {
            Ok(()) => Ok(Self::native(file)),
            #[cfg(target_os = "android")]
            Err(error) if error.kind() == io::ErrorKind::Unsupported => android::wait(file),
            Err(error) => Err(error),
        }
    }

    fn native(file: File) -> Self {
        Self {
            file,
            #[cfg(any(target_os = "android", all(test, target_os = "linux")))]
            _reservation: None,
        }
    }

    pub(crate) fn try_acquire(
        dir: &Dir,
        name: &str,
        path: &str,
        create: bool,
    ) -> Result<Option<Self>, ZeexError> {
        let Some(file) = open(dir, name, path, create)? else {
            return Ok(None);
        };
        match file.try_lock() {
            Ok(()) => Ok(Some(Self::native(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            #[cfg(target_os = "android")]
            Err(TryLockError::Error(error)) if error.kind() == io::ErrorKind::Unsupported => {
                android::try_reserve(file).map_err(|error| map_io_error(path, &error))
            }
            Err(TryLockError::Error(error)) => Err(map_io_error(path, &error)),
        }
    }
}

#[cfg(any(target_os = "android", all(test, target_os = "linux")))]
mod android {
    use std::fs::File;
    use std::io;
    #[cfg(target_os = "android")]
    use std::os::android::net::SocketAddrExt;
    #[cfg(target_os = "linux")]
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};
    use std::time::{Duration, Instant};

    use super::FileLock;

    fn address(file: &File) -> io::Result<SocketAddr> {
        let metadata = file.metadata()?;
        SocketAddr::from_abstract_name(format!("zeex.lock.{}.{}", metadata.dev(), metadata.ino()))
    }

    fn reserve(address: &SocketAddr) -> io::Result<Option<UnixDatagram>> {
        match UnixDatagram::bind_addr(address) {
            Ok(socket) => Ok(Some(socket)),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn try_reserve(file: File) -> io::Result<Option<FileLock>> {
        Ok(reserve(&address(&file)?)?.map(|socket| FileLock {
            file,
            _reservation: Some(socket),
        }))
    }

    pub(super) fn wait(file: File) -> io::Result<FileLock> {
        let address = address(&file)?;
        let start = Instant::now();
        let mut delay = Duration::from_millis(1);
        loop {
            if let Some(socket) = reserve(&address)? {
                return Ok(FileLock {
                    file,
                    _reservation: Some(socket),
                });
            }
            if start.elapsed() >= Duration::from_secs(30) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_millis(50));
        }
    }

    #[test]
    fn reservation_excludes_independent_handles_until_the_owner_closes() -> io::Result<()> {
        let path = std::env::current_exe()?;
        let owner = wait(File::open(&path)?)?;
        assert!(try_reserve(File::open(&path)?)?.is_none());
        drop(File::open(&path)?);
        assert!(try_reserve(File::open(&path)?)?.is_none());
        drop(owner);
        assert!(try_reserve(File::open(path)?)?.is_some());
        Ok(())
    }
}

fn open(
    temp_dir: &Dir,
    lock_file_name: &str,
    reported_path: &str,
    create_if_missing: bool,
) -> Result<Option<File>, ZeexError> {
    match temp_dir.symlink_metadata(lock_file_name) {
        Ok(meta) => {
            if is_symlink_or_reparse_point(&meta) {
                return Err(ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: String::from(
                        "internal lock escapes storage root through symlink or mount",
                    ),
                });
            }
            if !meta.is_file() {
                return Err(ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: String::from("internal lock path is not a regular file"),
                });
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if !create_if_missing {
                return Ok(None);
            }
        }
        Err(error) => return Err(map_io_error(reported_path, &error)),
    }

    let mut options = OpenOptions::new();
    options.read(true).write(true).create(create_if_missing);
    let cap_file = match temp_dir.open_with(lock_file_name, &options) {
        Ok(file) => file,
        Err(error) if !create_if_missing && error.kind() == io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(map_io_error(reported_path, &error)),
    };
    let meta = cap_file
        .metadata()
        .map_err(|error| map_io_error(reported_path, &error))?;
    if is_symlink_or_reparse_point(&meta) || !meta.is_file() {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("internal lock path is not a regular file"),
        });
    }
    Ok(Some(cap_file.into_std()))
}
