//! Port of `internal/core/link_windows.go` (piece 7).

use std::{
    ffi::OsString,
    fs::{self, File},
    io,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Component, Path, PathBuf, Prefix},
    ptr,
};

use windows_sys::Win32::{
    Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT,
    },
    System::IO::DeviceIoControl,
};

pub fn platform_canonical_existing_path(name: impl AsRef<Path>) -> io::Result<PathBuf> {
    let path = fs::canonicalize(name)?;
    let mut parts = path.components();
    let root = match parts.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(drive) => PathBuf::from(format!("{}:\\", char::from(drive))),
            Prefix::VerbatimUNC(server, share) => {
                let mut root = OsString::from(r"\\");
                root.push(server);
                root.push(r"\");
                root.push(share);
                root.push(r"\");
                PathBuf::from(root)
            }
            _ => return Ok(path),
        },
        _ => return Ok(path),
    };
    Ok(root.join(
        parts
            .filter(|part| *part != Component::RootDir)
            .collect::<PathBuf>(),
    ))
}

pub fn platform_link_dir(target: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    let target = platform_canonical_existing_path(target)?;
    let link = link.as_ref();
    let data = junction_buffer(&target)?;
    fs::create_dir(link)?;
    let result = set_junction(link, &data);
    if result.is_err() {
        let _ = fs::remove_dir(link);
    }
    result
}

fn set_junction(link: &Path, data: &[u8]) -> io::Result<()> {
    let file = File::options()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(link)?;
    let mut returned = 0;
    let result = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            0x000900a4,
            data.as_ptr().cast(),
            data.len() as u32,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn junction_buffer(target: &Path) -> io::Result<Vec<u8>> {
    let printed: Vec<u16> = target.as_os_str().encode_wide().collect();
    if printed.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in junction target",
        ));
    }
    let (prefix, name) = if printed.starts_with(&[92, 92]) {
        (r"\??\UNC\", &printed[2..])
    } else {
        (r"\??\", printed.as_slice())
    };
    let substitute: Vec<u16> = prefix.encode_utf16().chain(name.iter().copied()).collect();
    let size = 16 + 2 * (substitute.len() + printed.len() + 2);
    if size > 16 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "junction target exceeds Windows reparse buffer limit",
        ));
    }
    let mut data = Vec::with_capacity(size);
    data.extend(0xa0000003u32.to_le_bytes());
    data.extend(((size - 8) as u16).to_le_bytes());
    data.extend([0; 4]);
    data.extend(((substitute.len() * 2) as u16).to_le_bytes());
    data.extend((((substitute.len() + 1) * 2) as u16).to_le_bytes());
    data.extend(((printed.len() * 2) as u16).to_le_bytes());
    for segment in [&substitute, &printed] {
        data.extend(segment.iter().chain(&[0]).flat_map(|u| u.to_le_bytes()));
    }
    Ok(data)
}

pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    fn key(path: &Path) -> Option<(u32, u32, u32)> {
        let f = File::open(path).ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let success = unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) };
        (success != 0).then_some((
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        ))
    }
    key(a).is_some_and(|a| key(b) == Some(a))
}
