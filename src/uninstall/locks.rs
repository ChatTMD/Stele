//! Find the applications blocking a reviewed file operation. Never shut down
//! a file-based Restart Manager session: its list can grow after confirmation.
use super::*;
use std::os::windows::{
    ffi::OsStrExt,
    fs::OpenOptionsExt,
    io::{FromRawHandle, OwnedHandle},
};
use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_FLAG_OPEN_REPARSE_POINT};
use windows_sys::Win32::System::{
    RemoteDesktop::ProcessIdToSessionId, RestartManager::*, Threading::*,
};

pub(super) fn blocked(path: &Path) -> bool {
    // Request delete access without deleting, modifying, or denying any sharing.
    fs::OpenOptions::new()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .is_err_and(|e| {
            matches!(
                e.raw_os_error().map(|c| c as u32),
                Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
            )
        })
}

struct Session(u32);
impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            RmEndSession(self.0);
        }
    }
}

fn check(code: u32) -> io::Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

impl Session {
    fn start() -> io::Result<Self> {
        let mut key = [0; CCH_RM_SESSION_KEY as usize + 1];
        let mut id = 0;
        check(unsafe { RmStartSession(&mut id, 0, key.as_mut_ptr()) })?;
        Ok(Self(id))
    }

    fn list(&self) -> io::Result<Vec<RM_PROCESS_INFO>> {
        let mut entries = vec![RM_PROCESS_INFO::default(); 8];
        for _ in 0..4 {
            let (mut needed, mut count, mut reason) = (0, entries.len() as u32, 0);
            let code = unsafe {
                RmGetList(
                    self.0,
                    &mut needed,
                    &mut count,
                    entries.as_mut_ptr(),
                    &mut reason,
                )
            };
            if code == ERROR_MORE_DATA {
                entries.resize(needed as usize, RM_PROCESS_INFO::default());
                continue;
            }
            check(code)?;
            entries.truncate(count as usize);
            return Ok(entries);
        }
        Err(io::Error::other("占用程序正在变化，请重试"))
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Application {
    pid: u32,
    started: u64,
    exe: PathBuf,
}

fn timestamp(time: FILETIME) -> u64 {
    (time.dwHighDateTime as u64) << 32 | time.dwLowDateTime as u64
}

fn application(info: &RM_PROCESS_INFO, session: u32) -> Option<Application> {
    let pid = info.Process.dwProcessId;
    if pid <= 4
        || pid == std::process::id()
        || session == 0
        || info.TSSessionId != session
        || ![RmConsole, RmMainWindow, RmOtherWindow, RmUnknownApp].contains(&info.ApplicationType)
        || info.strServiceShortName[0] != 0
    {
        return None;
    }
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let _handle = OwnedHandle::from_raw_handle(process);
        let mut critical = 0;
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        let mut image = [0u16; 1024];
        let mut len = image.len() as u32;
        if IsProcessCritical(process, &mut critical) == 0
            || critical != 0
            || GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) == 0
            || timestamp(created) != timestamp(info.Process.ProcessStartTime)
            || QueryFullProcessImageNameW(process, 0, image.as_mut_ptr(), &mut len) == 0
        {
            return None;
        }
        let exe = PathBuf::from(String::from_utf16(&image[..len as usize]).ok()?);
        let windows = std::env::var_os("SystemRoot")?;
        if within(&exe, Path::new(&windows))
            || exe.file_name()?.eq_ignore_ascii_case("explorer.exe")
        {
            return None;
        }
        Some(Application {
            pid,
            started: timestamp(created),
            exe,
        })
    }
}

#[derive(PartialEq, Eq)]
pub(crate) struct Blockers(Vec<Application>);

impl Blockers {
    pub(super) fn find(files: &[PathBuf]) -> io::Result<Self> {
        let session = Session::start()?;
        let names: Vec<Vec<u16>> = files
            .iter()
            .map(|f| f.as_os_str().encode_wide().chain([0]).collect())
            .collect();
        let pointers: Vec<_> = names.iter().map(|w| w.as_ptr()).collect();
        check(unsafe {
            RmRegisterResources(
                session.0,
                pointers.len() as u32,
                pointers.as_ptr(),
                0,
                null(),
                0,
                null(),
            )
        })?;
        let mut current = 0;
        if unsafe { ProcessIdToSessionId(std::process::id(), &mut current) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut apps = Vec::new();
        for entry in session.list()? {
            let Some(app) = application(&entry, current) else {
                return Err(io::Error::other(format!(
                    "文件被系统或无法安全关闭的进程占用（PID {}），请手动关闭后重试",
                    entry.Process.dwProcessId
                )));
            };
            apps.push(app);
        }
        apps.sort();
        apps.dedup();
        if apps.is_empty() {
            return Err(io::Error::other(format!(
                "文件被占用，请关闭相关程序后重试\n\n{}",
                files[0].display()
            )));
        }
        Ok(Self(apps))
    }

    pub fn prompt(&self, target: &Path) -> String {
        let names = self
            .0
            .iter()
            .map(|app| {
                format!(
                    "{}（PID {}）",
                    app.exe.file_name().unwrap_or_default().to_string_lossy(),
                    app.pid
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "以下程序正在占用文件。是否强制关闭这些进程，并重试移到回收站？\n\n{names}\n\n{}\n\n未保存的内容可能丢失。请先保存工作，或取消后自行退出程序。",
            target.display()
        )
    }

    pub(super) fn close(&self) -> io::Result<()> {
        let session = Session::start()?;
        let processes: Vec<_> = self
            .0
            .iter()
            .map(|p| RM_UNIQUE_PROCESS {
                dwProcessId: p.pid,
                ProcessStartTime: FILETIME {
                    dwLowDateTime: p.started as u32,
                    dwHighDateTime: (p.started >> 32) as u32,
                },
            })
            .collect();
        // Only register the confirmed PID/start-time pairs, never filenames,
        // parent apps, descendants, or every process with the same name.
        unsafe {
            check(RmRegisterResources(
                session.0,
                0,
                null(),
                processes.len() as u32,
                processes.as_ptr(),
                0,
                null(),
            ))?;
            check(RmShutdown(session.0, RmForceShutdown as u32, None))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;

    #[test]
    #[ignore = "read-only inspection of file locks under STELE_CHECK_LOCKS"]
    fn inspect_directory_locks() {
        let Some(path) = std::env::var_os("STELE_CHECK_LOCKS").map(PathBuf::from) else {
            return;
        };
        let installed = installed();
        let start = Instant::now();
        let valid = || Removal::review(&path, &installed, RemovalKind::Directory).is_some();
        let files = inspect_removal(&path, RemovalKind::Directory, &valid).unwrap();
        eprintln!("{} locked files after {:?}", files.len(), start.elapsed());
        if !files.is_empty() {
            let owners = Blockers::find(&files).unwrap();
            eprintln!("{} after {:?}", owners.prompt(&path), start.elapsed());
        }
    }

    #[test]
    fn ignores_self_and_protected_processes() {
        let mut info = RM_PROCESS_INFO {
            TSSessionId: 1,
            ..Default::default()
        };
        info.Process.dwProcessId = std::process::id();
        assert!(application(&info, 1).is_none());
        info.Process.dwProcessId = 12345;
        for kind in [RmExplorer, RmService, RmCritical] {
            info.ApplicationType = kind;
            assert!(application(&info, 1).is_none());
        }
        info.ApplicationType = RmMainWindow;
        assert!(application(&info, 2).is_none());
    }

    #[test]
    #[ignore = "helper for the isolated lock test"]
    fn hold_fixture() {
        let Some(path) = std::env::var_os("STELE_TEST_LOCK_FILE") else {
            return;
        };
        let _locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(path)
            .unwrap();
        // EOF also releases the fixture if the parent test fails early.
        std::io::stdin().read_line(&mut String::new()).unwrap();
    }

    #[test]
    #[ignore = "shuts down only the test child and recycles a new temporary directory"]
    fn recycle_locked_fixture() {
        let folder = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
            .join("Temp")
            .join(format!("Stele-recycle-check-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let file = folder.join("测试 文件.tmp");
        fs::write(&file, b"test").unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "uninstall::locks::tests::hold_fixture",
            ])
            .env("STELE_TEST_LOCK_FILE", &file)
            .stdin(std::process::Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let start = Instant::now();
        while !blocked(&file) {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(20));
        }
        let plan = Removal::review(&folder, &[], RemovalKind::Directory).unwrap();
        let mut owners = plan.run(null_mut(), None).unwrap().unwrap();
        assert_eq!(owners.0.len(), 1);
        assert_eq!(owners.0[0].pid, child.id());
        assert!(owners.prompt(&folder).contains(&child.id().to_string()));
        // A stale approval must neither close the child nor recycle the item.
        owners.0[0].started += 1;
        let fresh = plan.run(null_mut(), Some(&owners)).unwrap().unwrap();
        assert!(child.try_wait().unwrap().is_none() && blocked(&file));
        assert_eq!(fresh.0.len(), 1);
        assert_eq!(fresh.0[0].pid, child.id());
        assert!(plan.run(null_mut(), Some(&fresh)).unwrap().is_none());
        assert!(child.try_wait().unwrap().is_some());
        assert!(!folder.exists());
        eprintln!("recycled {} in {:?}", folder.display(), start.elapsed());
    }
}
