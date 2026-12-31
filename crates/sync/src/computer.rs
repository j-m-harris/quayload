//! Everything on this computer's side that differs between Linux and Windows.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

fn variable(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Where the app keeps its settings.
pub fn settings_folder() -> Option<PathBuf> {
    let base = variable("XDG_CONFIG_HOME").or_else(|| match cfg!(windows) {
        true => variable("APPDATA"),
        false => Some(variable("HOME")?.join(".config")),
    })?;
    Some(base.join("quayload"))
}

/// Where the app keeps what it remembers about phones.
pub(crate) fn state_folder() -> Result<PathBuf> {
    let base = variable("XDG_STATE_HOME").or_else(|| match cfg!(windows) {
        true => variable("LOCALAPPDATA"),
        false => Some(variable("HOME")?.join(".local/state")),
    });
    let missing = match cfg!(windows) {
        true => "LOCALAPPDATA isn't set",
        false => "HOME isn't set",
    };
    Ok(base.context(missing)?.join("quayload"))
}

/// The full path, in the form people know. Windows otherwise puts `\\?\` in front.
pub(crate) fn full_path(path: &Path) -> std::io::Result<PathBuf> {
    let full = path.canonicalize()?;
    if cfg!(windows)
        && let Some(rest) = full.to_str().and_then(|full| full.strip_prefix(r"\\?\"))
    {
        return Ok(match rest.strip_prefix(r"UNC\") {
            Some(share) => PathBuf::from(format!(r"\\{share}")),
            None => PathBuf::from(rest),
        });
    }
    Ok(full)
}

/// A relative path with `/` between its parts, as on the phone. `None` if it isn't Unicode.
pub(crate) fn with_slashes(relative: &Path) -> Option<String> {
    let relative = relative.to_str()?;
    Some(match cfg!(windows) {
        true => relative.replace('\\', "/"),
        false => relative.to_owned(),
    })
}

/// Whether the system itself marks this as hidden. Names that start with a dot are a separate matter.
#[cfg(windows)]
pub(crate) fn is_marked_hidden(entry: &std::fs::DirEntry) -> std::io::Result<bool> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
    Ok(entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
}

#[cfg(not(windows))]
pub(crate) fn is_marked_hidden(_: &std::fs::DirEntry) -> std::io::Result<bool> {
    Ok(false)
}

/// Whether a phone path, relative to some folder, can also be a path on this computer.
///
/// Windows gives some names another meaning. `a:b` is a hidden part of the file `a`, `..\a` is in another folder and
/// `a.` is the file `a`.
pub(crate) fn can_hold(path: &str) -> bool {
    !cfg!(windows) || path.split('/').all(is_windows_name)
}

fn is_windows_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    let stem = stem.trim_end_matches(' ').to_uppercase();
    let numbered = |device| {
        stem.strip_prefix(device).is_some_and(|number| {
            let mut number = number.chars();
            let digit = number.next();
            number.next().is_none()
                && digit.is_some_and(|c| c.is_ascii_digit() || "¹²³".contains(c))
        })
    };
    let is_device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered("COM")
        || numbered("LPT");
    !is_device
        && !name.is_empty()
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|c| c.is_control() || r#"\:*?"<>|"#.contains(c))
}

/// Bytes that can still be written to the disk that holds `folder`.
#[cfg(windows)]
pub(crate) fn free_space(folder: &Path) -> std::io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let folder: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: `folder` ends with a zero, and both it and `free` outlive the call. The other two may be null.
    let worked = unsafe {
        GetDiskFreeSpaceExW(
            folder.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    match worked {
        0 => Err(std::io::Error::last_os_error()),
        _ => Ok(free),
    }
}

#[cfg(not(windows))]
pub(crate) fn free_space(folder: &Path) -> std::io::Result<u64> {
    let disk = rustix::fs::statvfs(folder)?;
    Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
}

/// Whether Windows' own phone driver has a phone on USB.
///
/// Windows lists memory cards and USB drives as portable devices too, but under `SWD\WPDBUSENUM`.
#[cfg(windows)]
pub(crate) fn has_portable_device() -> bool {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW,
        CM_Get_Device_Interface_ListW, CR_SUCCESS,
    };
    use windows_sys::core::GUID;
    const PORTABLE_DEVICES: GUID = GUID::from_u128(0x6ac27878_a6fa_4155_ba85_f98f491d4f33);
    let mut length = 0;
    // SAFETY: the pointers outlive the call, and a null device means every device.
    let sized = unsafe {
        CM_Get_Device_Interface_List_SizeW(
            &mut length,
            &PORTABLE_DEVICES,
            std::ptr::null(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    if sized != CR_SUCCESS {
        return false;
    }
    let mut list = vec![0u16; length as usize];
    // SAFETY: as above, and `list` has room for `length` characters.
    let listed = unsafe {
        CM_Get_Device_Interface_ListW(
            &PORTABLE_DEVICES,
            std::ptr::null(),
            list.as_mut_ptr(),
            length,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    listed == CR_SUCCESS && list.split(|c| *c == 0).any(is_usb)
}

#[cfg(windows)]
fn is_usb(interface: &[u16]) -> bool {
    String::from_utf16_lossy(interface)
        .to_ascii_lowercase()
        .starts_with(r"\\?\usb#")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_windows_would_misread_are_refused() {
        for name in [
            "a.mp3",
            "Señal 1.mp3",
            ".nomedia",
            "Console",
            "COM",
            "COM10",
            "a.con",
            "a b",
        ] {
            assert!(is_windows_name(name), "{name}");
        }
        for name in [
            "",
            ".",
            "..",
            "a:b",
            r"..\a",
            "C:a",
            "what?.mp3",
            "a.",
            "a ",
            "con",
            "NUL.txt",
            "com1.mp3",
            "LPT¹",
            "aux .txt",
            "a\u{1}",
        ] {
            assert!(!is_windows_name(name), "{name}");
        }
        assert_eq!(can_hold("music/what?/a.mp3"), !cfg!(windows));
        assert!(can_hold("music/a.mp3"));
    }

    #[test]
    fn free_space_is_read() {
        let folder = tempfile::tempdir().unwrap();
        assert!(free_space(folder.path()).unwrap() > 0);
        assert!(free_space(&folder.path().join("missing")).is_err());
    }

    #[test]
    fn full_paths_look_ordinary() {
        let folder = tempfile::tempdir().unwrap();
        let full = full_path(folder.path()).unwrap();
        assert!(full.is_absolute() && full.is_dir());
        assert!(!full.to_str().unwrap().starts_with(r"\\?\"));
    }

    #[cfg(windows)]
    #[test]
    fn drives_are_not_phones() {
        let wide = |text: &str| text.encode_utf16().collect::<Vec<_>>();
        assert!(is_usb(&wide(r"\\?\USB#VID_18D1&PID_4EE1#1#{6ac27878}")));
        assert!(!is_usb(&wide(
            r"\\?\SWD#WPDBUSENUM#_??_USBSTOR#Disk#{6ac27878}"
        )));
        assert!(!is_usb(&[]));
        // It must at least not fail, whatever is connected.
        has_portable_device();
    }
}
