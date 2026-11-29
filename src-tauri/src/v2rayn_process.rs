use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    #[error("未找到此目录中的 v2rayN.exe。请确认所选目录是正确的 v2rayN 安装目录。")]
    InvalidExecutable,
    #[error("所选目录中的 v2rayN 当前未运行。请先手动打开它。")]
    NotRunning,
    #[error(
        "无法确认或关闭同权限的 v2rayN。启用 TUN 时，可把管理器以与 v2rayN 相同的权限打开，或在 v2rayN 按 F5。"
    )]
    AccessDenied,
    #[error("无法唯一确认 v2rayN 的主窗口。请在 v2rayN 按 F5 重启服务。")]
    WindowUnavailable,
    #[error(
        "v2rayN 未在限时内退出并释放配置。关闭窗口可能只会把它隐藏到托盘。请从托盘打开 v2rayN 并按 F5。"
    )]
    RestartTimeout,
    #[error("Windows 无法确认或关闭选定的 v2rayN 进程。请在 v2rayN 按 F5 重启服务。")]
    ProcessUnavailable,
    #[error("v2rayN 已退出，重新启动失败。请从所选目录手动打开 v2rayN。")]
    StartFailed,
    #[cfg(not(windows))]
    #[error("只有 Windows 支持从此处重新启动 v2rayN。")]
    Unsupported,
}

impl ProcessError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidExecutable => "invalid_executable",
            Self::NotRunning => "not_running",
            Self::AccessDenied => "access_denied",
            Self::WindowUnavailable => "window_unavailable",
            Self::RestartTimeout => "restart_timeout",
            Self::ProcessUnavailable => "process_unavailable",
            Self::StartFailed => "start_failed",
            #[cfg(not(windows))]
            Self::Unsupported => "unsupported",
        }
    }
}

#[cfg(windows)]
pub use windows::restart;

#[cfg(not(windows))]
pub fn restart(_folder: &Path) -> Result<(), ProcessError> {
    Err(ProcessError::Unsupported)
}

#[cfg(windows)]
mod windows {
    use super::{Path, ProcessError};
    use std::ffi::OsString;
    use std::fs::{self, OpenOptions};
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::PathBuf;
    use std::process::Command;
    use std::ptr::null_mut;
    use std::thread;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_ELEVATION_REQUIRED, ERROR_INVALID_PARAMETER,
        ERROR_LOCK_VIOLATION, ERROR_NO_MORE_FILES, ERROR_SHARING_VIOLATION, HANDLE, HWND,
        INVALID_HANDLE_VALUE, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
        TOKEN_QUERY, TokenIntegrityLevel,
    };
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GetWindow, GetWindowTextW, GetWindowThreadProcessId, PostMessageW,
        WM_CLOSE,
    };

    const EXECUTABLE: &str = "v2rayN.exe";
    const EXIT_TIMEOUT: Duration = Duration::from_secs(8);

    struct Handle(HANDLE);

    impl Handle {
        fn new(handle: HANDLE) -> io::Result<Self> {
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                Err(io::Error::last_os_error())
            } else {
                Ok(Self(handle))
            }
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: This RAII wrapper owns a valid, non-pseudo Win32 handle.
            unsafe { CloseHandle(self.0) };
        }
    }

    struct Process {
        id: u32,
        handle: Handle,
    }

    pub fn restart(folder: &Path) -> Result<(), ProcessError> {
        let (folder, expected) = portable_executable(folder)?;
        let process = find_process(&expected)?.ok_or(ProcessError::NotRunning)?;
        // SAFETY: GetCurrentProcess returns a borrowed pseudohandle for this process.
        let caller = integrity_level(unsafe { GetCurrentProcess() })?;
        if caller != integrity_level(process.handle.0)? {
            return Err(ProcessError::AccessDenied);
        }

        let window = find_main_window(process.id)?;
        let mut owner = 0;
        // SAFETY: `owner` is writable and process/window handles are valid when found.
        if unsafe { GetWindowThreadProcessId(window, &mut owner) } == 0
            || owner != process.id
            || unsafe { WaitForSingleObject(process.handle.0, 0) } != WAIT_TIMEOUT
        {
            return Err(ProcessError::WindowUnavailable);
        }
        // SAFETY: WM_CLOSE has no pointer parameters and targets the verified main window.
        if unsafe { PostMessageW(window, WM_CLOSE, 0, 0) } == 0 {
            return Err(process_error(io::Error::last_os_error()));
        }

        let deadline = Instant::now() + EXIT_TIMEOUT;
        // SAFETY: The process handle has SYNCHRONIZE access and remains owned.
        match unsafe { WaitForSingleObject(process.handle.0, EXIT_TIMEOUT.as_millis() as u32) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => return Err(ProcessError::RestartTimeout),
            _ => return Err(process_error(io::Error::last_os_error())),
        }
        wait_for_config_release(&folder, deadline)?;

        // A fresh launcher may have started the same installation during shutdown.
        if find_process(&expected)?.is_some() {
            return Ok(());
        }
        let (_, reopened) = portable_executable(&folder)?;
        if expected != reopened {
            return Err(ProcessError::InvalidExecutable);
        }
        Command::new(&expected)
            .current_dir(&folder)
            .spawn()
            .map_err(|error| {
                if is_access_denied(&error) {
                    ProcessError::AccessDenied
                } else {
                    ProcessError::StartFailed
                }
            })?;
        Ok(())
    }

    fn portable_executable(folder: &Path) -> Result<(PathBuf, PathBuf), ProcessError> {
        let folder = fs::canonicalize(folder).map_err(|_| ProcessError::InvalidExecutable)?;
        let executable = fs::canonicalize(folder.join(EXECUTABLE))
            .map_err(|_| ProcessError::InvalidExecutable)?;
        if executable.parent() != Some(&folder)
            || !executable.is_file()
            || !executable
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(EXECUTABLE))
        {
            return Err(ProcessError::InvalidExecutable);
        }
        Ok((folder, executable))
    }

    fn canonical_image_matches(path: &Path, expected: &Path) -> bool {
        fs::canonicalize(path).is_ok_and(|path| path == expected)
    }

    fn find_process(expected: &Path) -> Result<Option<Process>, ProcessError> {
        // SAFETY: A process snapshot takes no pointers, and entry is initialized for Toolhelp.
        let snapshot = Handle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })
            .map_err(process_error)?;
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            // SAFETY: The remaining structure fields are integers and an inline UTF-16 buffer.
            ..unsafe { zeroed() }
        };
        // SAFETY: snapshot is live and entry is writable and sized for the API.
        let mut next = unsafe { Process32FirstW(snapshot.0, &mut entry) };
        let mut found = None;
        let mut denied = false;
        while next != 0 {
            let name_end = entry
                .szExeFile
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = OsString::from_wide(&entry.szExeFile[..name_end]);
            if name.eq_ignore_ascii_case(EXECUTABLE) {
                match open_process(entry.th32ProcessID, expected) {
                    Ok(Some(process)) if found.is_none() => found = Some(process),
                    Ok(Some(_)) => return Err(ProcessError::ProcessUnavailable),
                    Ok(None) => {}
                    Err(error) if is_access_denied(&error) => denied = true,
                    Err(error) if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => {}
                    Err(error) => return Err(process_error(error)),
                }
            }
            // SAFETY: The same live snapshot and writable entry are reused sequentially.
            next = unsafe { Process32NextW(snapshot.0, &mut entry) };
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
            return Err(process_error(error));
        }
        if found.is_none() && denied {
            return Err(ProcessError::AccessDenied);
        }
        Ok(found)
    }

    fn open_process(id: u32, expected: &Path) -> io::Result<Option<Process>> {
        // SAFETY: The ID comes from a Toolhelp snapshot and no elevated access is requested.
        let handle = Handle::new(unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, id)
        })?;
        let mut image = vec![0u16; 32_768];
        let mut length = image.len() as u32;
        // SAFETY: The process handle is valid and both output buffers are writable.
        if unsafe { QueryFullProcessImageNameW(handle.0, 0, image.as_mut_ptr(), &mut length) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let path = PathBuf::from(OsString::from_wide(&image[..length as usize]));
        Ok(canonical_image_matches(&path, expected).then_some(Process { id, handle }))
    }

    fn integrity_level(process: HANDLE) -> Result<u32, ProcessError> {
        let mut token = null_mut();
        // SAFETY: `process` is a live process/pseudohandle and token is writable.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return Err(process_error(io::Error::last_os_error()));
        }
        let token = Handle(token);
        let mut length = 0;
        // SAFETY: A zero-length call reports the required length in the writable output.
        unsafe { GetTokenInformation(token.0, TokenIntegrityLevel, null_mut(), 0, &mut length) };
        if length < size_of::<TOKEN_MANDATORY_LABEL>() as u32 {
            return Err(process_error(io::Error::last_os_error()));
        }
        let mut data = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
        // SAFETY: The aligned backing allocation holds at least `length` writable bytes.
        if unsafe {
            GetTokenInformation(
                token.0,
                TokenIntegrityLevel,
                data.as_mut_ptr().cast(),
                length,
                &mut length,
            )
        } == 0
        {
            return Err(process_error(io::Error::last_os_error()));
        }
        // SAFETY: Successful TokenIntegrityLevel retrieval initialized the label and SID
        // inside `data`, which remains live through SID access.
        unsafe {
            let label = &*data.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
            let count = *GetSidSubAuthorityCount(label.Label.Sid);
            if count == 0 {
                return Err(ProcessError::ProcessUnavailable);
            }
            Ok(*GetSidSubAuthority(label.Label.Sid, u32::from(count - 1)))
        }
    }

    fn find_main_window(expected_id: u32) -> Result<HWND, ProcessError> {
        let mut search = WindowSearch {
            expected_id,
            matches: Vec::new(),
        };
        // SAFETY: EnumWindows invokes the callback synchronously with the pointer to `search`.
        if unsafe {
            EnumWindows(
                Some(window_callback),
                (&mut search as *mut WindowSearch) as LPARAM,
            )
        } == 0
        {
            return Err(process_error(io::Error::last_os_error()));
        }
        match search.matches.as_slice() {
            [window] => Ok(*window),
            _ => Err(ProcessError::WindowUnavailable),
        }
    }

    struct WindowSearch {
        expected_id: u32,
        matches: Vec<HWND>,
    }

    unsafe extern "system" fn window_callback(window: HWND, data: LPARAM) -> i32 {
        // SAFETY: find_main_window supplies a valid exclusive pointer for this synchronous callback.
        let search = unsafe { &mut *(data as *mut WindowSearch) };
        let mut id = 0;
        // SAFETY: EnumWindows supplies the handle, and the output buffer is writable.
        unsafe { GetWindowThreadProcessId(window, &mut id) };
        if id != search.expected_id || !unsafe { GetWindow(window, GW_OWNER) }.is_null() {
            return 1;
        }
        let mut title = [0u16; 128];
        // SAFETY: title is writable and the supplied character capacity matches its length.
        let length = unsafe { GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32) };
        if length > 0
            && String::from_utf16_lossy(&title[..length as usize]).starts_with("v2rayN - ")
        {
            search.matches.push(window);
        }
        1
    }

    fn wait_for_config_release(folder: &Path, deadline: Instant) -> Result<(), ProcessError> {
        let files = [
            folder.join("guiConfigs/guiNDB.db"),
            folder.join("binConfigs/config.json"),
        ];
        for file in files {
            loop {
                match OpenOptions::new().read(true).share_mode(0).open(&file) {
                    Ok(_) => break,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                    Err(error) if share_or_lock_violation(&error) => {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            return Err(ProcessError::RestartTimeout);
                        }
                        thread::sleep(remaining.min(Duration::from_millis(100)));
                    }
                    Err(error) => return Err(process_error(error)),
                }
            }
        }
        Ok(())
    }

    fn share_or_lock_violation(error: &io::Error) -> bool {
        error.raw_os_error().is_some_and(|code| {
            matches!(code as u32, ERROR_LOCK_VIOLATION | ERROR_SHARING_VIOLATION)
        })
    }

    fn is_access_denied(error: &io::Error) -> bool {
        error.raw_os_error().is_some_and(|code| {
            matches!(code as u32, ERROR_ACCESS_DENIED | ERROR_ELEVATION_REQUIRED)
        })
    }

    fn process_error(error: io::Error) -> ProcessError {
        if is_access_denied(&error) {
            ProcessError::AccessDenied
        } else {
            ProcessError::ProcessUnavailable
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn same_executable_name_in_other_installation_is_rejected() {
            let connected = tempfile::tempdir().unwrap();
            let other = tempfile::tempdir().unwrap();
            let connected_image = connected.path().join(EXECUTABLE);
            let other_image = other.path().join(EXECUTABLE);
            fs::write(&connected_image, b"fixture only").unwrap();
            fs::write(&other_image, b"fixture only").unwrap();
            let (_, expected) = portable_executable(connected.path()).unwrap();
            assert!(canonical_image_matches(&connected_image, &expected));
            assert!(!canonical_image_matches(&other_image, &expected));
        }

        #[test]
        fn waits_for_exclusive_config_access_before_relaunch() {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("guiConfigs");
            fs::create_dir(&dir).unwrap();
            let database = dir.join("guiNDB.db");
            fs::write(&database, b"fixture only").unwrap();
            let lock = OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(database)
                .unwrap();
            assert_eq!(
                wait_for_config_release(root.path(), Instant::now())
                    .unwrap_err()
                    .code(),
                "restart_timeout"
            );
            drop(lock);
            assert!(wait_for_config_release(root.path(), Instant::now()).is_ok());
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn missing_portable_executable_is_rejected() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(
            restart(folder.path()).unwrap_err().code(),
            "invalid_executable"
        );
    }
}
