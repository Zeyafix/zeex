use std::io;

use crate::contracts::ZeexError;

pub(crate) fn map_io_error(path: &str, error: &io::Error) -> ZeexError {
    match error.kind() {
        io::ErrorKind::NotFound => ZeexError::NotFound {
            path: path.to_owned(),
        },
        io::ErrorKind::AlreadyExists => ZeexError::AlreadyExists {
            path: path.to_owned(),
        },
        io::ErrorKind::PermissionDenied => ZeexError::PermissionDenied {
            path: path.to_owned(),
        },
        io::ErrorKind::InvalidInput
        | io::ErrorKind::NotADirectory
        | io::ErrorKind::IsADirectory => ZeexError::InvalidPath {
            path: path.to_owned(),
            reason: error.to_string(),
        },
        _ => ZeexError::Internal {
            detail: format!("{path}: {error}"),
        },
    }
}

pub(crate) fn is_cross_device_error(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::CrossesDevices {
        return true;
    }

    #[cfg(unix)]
    {
        error.raw_os_error() == Some(18)
    }

    #[cfg(windows)]
    {
        error.raw_os_error() == Some(17)
    }

    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}
