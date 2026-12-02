//! Port of `internal/database/process_identity_windows.go` (piece 9).

use anyhow::Result;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, FILETIME};
use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess};

const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const ERROR_INVALID_PARAMETER: u32 = 87;

pub(crate) fn process_identity(pid: i64) -> Result<String> {
    let Ok(pid) = u32::try_from(pid) else {
        return Ok(String::new());
    };
    // SAFETY: plain Win32 calls on a handle owned and closed here.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            let code = GetLastError();
            if code == ERROR_INVALID_PARAMETER {
                return Ok(String::new());
            }
            return Err(std::io::Error::from_raw_os_error(code as i32).into());
        }
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        let ok = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user);
        let err = std::io::Error::last_os_error();
        CloseHandle(handle);
        if ok == 0 {
            return Err(err.into());
        }
        if exited.dwHighDateTime != 0 || exited.dwLowDateTime != 0 {
            return Ok(String::new());
        }
        Ok(format!(
            "{:08x}{:08x}",
            created.dwHighDateTime, created.dwLowDateTime
        ))
    }
}
