//! The Disk check's measure (Doc 10, 10.5): free space on the disk that holds the backups, every 5 minutes. Under
//! 15% free is degraded, which raises the `disk_low` alert; under 5% is down, which also blocks new entries. Backups
//! keep running until the space runs out.

use crate::health::Status;
use std::path::Path;

/// Degraded below this share free, in tenths of a percent.
pub const DEGRADED_BELOW_TENTHS: u64 = 150;
/// Down below this share free, in tenths of a percent.
pub const DOWN_BELOW_TENTHS: u64 = 50;

/// A disk's size and the part of it this account may still use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub free: u64,
    pub total: u64,
}

fn gb(bytes: u64) -> String {
    let tenths = bytes / 100_000_000;
    format!("{}.{} GB", tenths / 10, tenths % 10)
}

/// The check's status for `s`, with the share free and the sizes in its words.
pub fn status(s: Space) -> Status {
    if s.total == 0 {
        return Status::Down("the disk reports no size".into());
    }
    let tenths = u64::try_from(u128::from(s.free) * 1000 / u128::from(s.total)).unwrap_or(1000);
    let words = format!(
        "{}.{}% free ({} of {})",
        tenths / 10,
        tenths % 10,
        gb(s.free),
        gb(s.total)
    );
    if tenths < DOWN_BELOW_TENTHS {
        Status::Down(words)
    } else if tenths < DEGRADED_BELOW_TENTHS {
        Status::Degraded(words)
    } else {
        Status::Healthy
    }
}

/// The root of `path`'s drive, such as `C:\`, which every account may look at, unlike a folder such as
/// `C:\TradingBackup` that only SQL Server and the administrators can open (Doc 11, 11.6).
pub fn root(path: &Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => out.push(c),
            _ => break,
        }
    }
    if out.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        out
    }
}

/// The free space on `path`'s disk. Only Windows is measured; elsewhere this says so.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn space(path: &Path) -> std::io::Result<Space> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = root(path)
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is a NUL-terminated UTF-16 path that lives across the call, and the three out-pointers are
    // to locals of the type the function writes.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Space { free, total })
}

#[cfg(not(windows))]
pub fn space(_path: &Path) -> std::io::Result<Space> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "free space is measured on Windows only",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    #[test]
    fn under_15_percent_is_degraded_and_under_5_is_down() {
        let at = |free| {
            status(Space {
                free,
                total: 1000 * GB,
            })
        };
        assert_eq!(at(150 * GB), Status::Healthy);
        assert_eq!(
            at(149 * GB),
            Status::Degraded("14.9% free (149.0 GB of 1000.0 GB)".into())
        );
        assert_eq!(
            at(50 * GB),
            Status::Degraded("5.0% free (50.0 GB of 1000.0 GB)".into())
        );
        assert_eq!(
            at(49 * GB + 900_000_000),
            Status::Down("4.9% free (49.9 GB of 1000.0 GB)".into())
        );
        assert_eq!(
            at(0),
            Status::Down("0.0% free (0.0 GB of 1000.0 GB)".into())
        );
        assert!(matches!(
            status(Space { free: 0, total: 0 }),
            Status::Down(_)
        ));
        // The largest sizes don't overflow.
        assert_eq!(
            status(Space {
                free: u64::MAX,
                total: u64::MAX
            }),
            Status::Healthy
        );
    }

    #[test]
    fn the_drive_root_is_measured() {
        assert_eq!(root(Path::new("/var/backups")), Path::new("/"));
        assert_eq!(root(Path::new("relative")), Path::new("relative"));
        #[cfg(windows)]
        assert_eq!(root(Path::new(r"C:\TradingBackup\x")), Path::new(r"C:\"));
    }

    // The real call, which only the PC runs (check.ps1's tests): the drive that holds the temporary folder.
    #[cfg(windows)]
    #[test]
    fn a_windows_drive_is_measured() {
        let s = space(&std::env::temp_dir()).unwrap();
        assert!(s.total > 0 && s.free <= s.total, "{s:?}");
    }

    #[cfg(not(windows))]
    #[test]
    fn other_systems_say_they_aren_t_measured() {
        assert_eq!(
            space(Path::new("/")).unwrap_err().kind(),
            std::io::ErrorKind::Unsupported
        );
    }
}
