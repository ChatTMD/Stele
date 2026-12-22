//! Read-only discovery of self-contained Windows applications. A match is
//! evidence for display and size estimates only, never for deleting a folder.
use super::*;
use std::collections::{HashSet, VecDeque};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

fn key(path: &Path) -> String {
    path.to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_lowercase()
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

// FindFirstChangeNotification handles must be released with FindCloseChangeNotification.
pub(super) struct Watch(usize);

impl Watch {
    pub(super) fn changed(&self) -> bool {
        unsafe { WaitForSingleObject(self.0 as HANDLE, 0) != WAIT_TIMEOUT }
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            FindCloseChangeNotification(self.0 as HANDLE);
        }
    }
}

#[derive(Default)]
pub(crate) struct Catalog {
    pub apps: Vec<App>,
    pub data: std::collections::HashMap<Id, Vec<storage::Directory>>,
    drives: Vec<char>,
    watches: Vec<Watch>,
    pub sizes: storage::SizeCache,
    history: Vec<(usize, usize)>,
    lifetime: Option<std::sync::mpsc::Sender<()>>,
}

impl Drop for Catalog {
    fn drop(&mut self) {
        for (key, event) in self.history.drain(..) {
            unsafe {
                RegCloseKey(key as HKEY);
                CloseHandle(event as HANDLE);
            }
        }
    }
}

impl Catalog {
    pub(super) fn watch_history(&mut self, path: &str) {
        let Some(key) = open_key(HKEY_CURRENT_USER, path, KEY_NOTIFY) else {
            return;
        };
        unsafe {
            let event = windows_sys::Win32::System::Threading::CreateEventW(null(), 1, 0, null());
            if event.is_null() {
                return;
            }
            if RegNotifyChangeKeyValue(key.0, 0, REG_NOTIFY_CHANGE_LAST_SET, event, 1)
                == ERROR_SUCCESS
            {
                self.history.push((key.0 as usize, event as usize));
                std::mem::forget(key);
            } else {
                CloseHandle(event);
            }
        }
    }
    // Windows cancels outstanding directory notifications on worker exit.
    // Block without polling until the UI drops or replaces this catalog.
    pub fn publish(mut self, deliver: impl FnOnce(Self)) {
        let (keep_alive, stopped) = std::sync::mpsc::channel();
        self.lifetime = Some(keep_alive);
        deliver(self);
        let _ = stopped.recv();
    }

    pub fn changed(&self, drives: &[char]) -> bool {
        self.drives != drives
            || self.history.iter().any(|&(_, event)| unsafe {
                WaitForSingleObject(event as HANDLE, 0) != WAIT_TIMEOUT
            })
            || self.watches.iter().any(Watch::changed)
            || self.sizes.changed()
    }

    fn watch(&mut self, path: &Path, app: bool) {
        // Watch only the directory itself. Nested profiles, caches and logs may
        // be written continuously while the application is running.
        let flags = if app {
            FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE
        } else {
            FILE_NOTIFY_CHANGE_DIR_NAME
        };
        let handle = unsafe { FindFirstChangeNotificationW(wide_path(path).as_ptr(), 0, flags) };
        if handle != INVALID_HANDLE_VALUE {
            self.watches.push(Watch(handle as usize));
        }
    }

    pub(super) fn watch_config(&mut self, path: &Path) {
        if let Some(watch) = watch_data(path, false) {
            self.watches.push(watch);
        }
    }
}

pub(super) fn watch_data(path: &Path, subtree: bool) -> Option<Watch> {
    let flags = FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_SIZE
        | if subtree {
            FILE_NOTIFY_CHANGE_ATTRIBUTES
        } else {
            FILE_NOTIFY_CHANGE_LAST_WRITE
        };
    let handle =
        unsafe { FindFirstChangeNotificationW(wide_path(path).as_ptr(), subtree.into(), flags) };
    (handle != INVALID_HANDLE_VALUE).then(|| Watch(handle as usize))
}

fn local_roots(drives: &[char]) -> Vec<(PathBuf, usize)> {
    let com = system::shell_apartment();
    let mut roots = Vec::new();
    for id in [CSIDL_DESKTOPDIRECTORY, CSIDL_COMMON_DESKTOPDIRECTORY] {
        if com.is_err() {
            break;
        }
        let mut path = [0; 260];
        if unsafe { SHGetFolderPathW(null_mut(), id as i32, null_mut(), 0, path.as_mut_ptr()) } == 0
        {
            let n = path.iter().position(|v| *v == 0).unwrap_or(path.len());
            roots.push((PathBuf::from(OsString::from_wide(&path[..n])), 5));
        }
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let home = PathBuf::from(profile);
        for folder in [
            "Downloads",
            "Applications",
            "PortableApps",
            "Tools",
            "Apps",
            "软件",
            "工具",
        ] {
            roots.push((home.join(folder), 4));
        }
    }
    roots.retain(|(p, _)| disk_letter(p).is_some_and(|d| drives.contains(&d)));
    roots.extend(drives.iter().map(|d| (PathBuf::from(format!("{d}:\\")), 2)));
    roots
}

pub(crate) fn discover(drives: Vec<char>, registered: Vec<PathBuf>) -> Catalog {
    let roots = local_roots(&drives);
    let mut catalog = scan(roots, &registered);
    catalog.drives = drives;
    catalog
}

pub(crate) fn registered_paths(apps: &[App]) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for app in apps.iter().filter(|a| !a.portable()) {
        if let Some(folder) = &app.folder {
            paths.push(folder.clone());
        }
        if app.location.is_absolute() {
            paths.push(app.location.clone());
        }
        let icon = PathBuf::from(expand(parse_icon(&app.display_icon).0));
        if icon.is_absolute() && has_exe_extension(&icon) {
            paths.push(icon);
        }
        if let Some(exe) = windows_args(&app.command).first() {
            let exe = PathBuf::from(expand(exe));
            if exe.is_absolute() && has_exe_extension(&exe) {
                paths.push(exe);
            }
        }
    }
    paths
}

fn skip_dir(name: &str) -> bool {
    name.starts_with(['.', '$'])
        || matches!(
            name,
            "windows"
                | "windows.old"
                | "windowsapps"
                | "programdata"
                | "program files"
                | "program files (x86)"
                | "users"
                | "system volume information"
                | "recovery"
                | "appdata"
                | "perflogs"
                | "boot"
                | "efi"
                | "msocache"
                | "temp"
                | "cache"
                | "user data"
                | "profiles"
                | "runtimes"
                | "site-packages"
                | "lib"
                | "libs"
                | "resources"
                | "node_modules"
                | "target"
                | "obj"
                | "debug"
                | "release"
                | "packages"
                | "installer"
                | "installers"
                | "redist"
                | "drivers"
                | "plugins"
                | "logs"
                | "uninstall"
                | "updater"
                | "crashpad"
                | "steamapps"
        )
}

fn auxiliary(stem: &str) -> bool {
    let lower = stem.to_ascii_lowercase();
    lower.starts_with("unins")
        || lower.starts_with("setup")
        || lower.starts_with("vc_redist")
        || [
            "installer",
            "helper",
            "update",
            "updater",
            "crashpad",
            "crashreport",
            "uninstall",
            "_proxy",
            "-proxy",
            "_setup",
            "-setup",
        ]
        .iter()
        .any(|s| lower.contains(s))
        || matches!(
            lower.as_str(),
            "install"
                | "remove"
                | "maintenancetool"
                | "squirrel"
                | "notification_helper"
                | "elevate"
                | "7za"
                | "ffmpeg"
                | "ffprobe"
        )
}

// A matching directory, a companion shortcut, or an explicit portable marker
// identifies the primary executable. Size alone cannot identify a program.
fn choose(
    folder: &Path,
    executables: Vec<PathBuf>,
    companions: &HashSet<String>,
    runtime: bool,
) -> Option<PathBuf> {
    let leaf = label(folder.file_name()?.to_str()?);
    let parent = folder
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(label);
    let mut ranked = Vec::new();
    for exe in executables {
        let Some(stem) = exe.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if auxiliary(stem) {
            continue;
        }
        let name = label(stem);
        if name.is_empty() {
            continue;
        }
        let matches = |part: &str| {
            part == name
                || (name.chars().count() >= 3
                    && part.strip_prefix(&name).is_some_and(|suffix| {
                        [
                            "win", "portable", "x64", "x86", "amd64", "arm64", "64bit", "32bit",
                            "绿色", "便携",
                        ]
                        .iter()
                        .any(|s| suffix.starts_with(*s))
                            || suffix.starts_with(|c: char| c.is_ascii_digit())
                    }))
        };
        let score = if matches(&leaf) {
            5
        } else if matches!(leaf.as_str(), "application" | "app" | "bin")
            && parent.as_deref().is_some_and(matches)
        {
            4
        } else if companions.contains(&name) {
            3
        } else if name.ends_with("portable") || leaf.ends_with("portable") {
            2
        } else if runtime && !matches!(leaf.as_str(), "bin" | "lib" | "tools" | "resources") {
            1
        } else {
            continue;
        };
        ranked.push((score, exe));
    }
    ranked.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    let (score, exe) = ranked.first()?;
    if ranked.get(1).is_some_and(|(next, _)| next == score) {
        return None;
    }
    let mut kind = 0;
    (unsafe { GetBinaryTypeW(wide_path(exe).as_ptr(), &mut kind) } != 0 && matches!(kind, 0 | 6))
        .then(|| exe.clone())
}

fn scan(roots: Vec<(PathBuf, usize)>, registered: &[PathBuf]) -> Catalog {
    let mut result = Catalog::default();
    let mut visited = HashSet::new();
    let mut blocked = HashSet::new();
    let mut shared = HashSet::new();
    for path in registered {
        if path.parent().is_none() {
            continue;
        }
        blocked.insert(key(path));
        shared.extend(path.ancestors().skip(1).map(key));
    }
    let mut todo = VecDeque::new();
    for (path, depth) in roots {
        if fs::symlink_metadata(&path).is_ok_and(|m| {
            m.is_dir() && m.file_attributes() & (REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE) == 0
        }) {
            result.watch(&path, false);
            todo.push_back((path, depth, true));
        }
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    'discovery: while let Some((dir, depth, container)) = todo.pop_front() {
        if Instant::now() >= deadline || visited.len() >= 6000 {
            break;
        }
        let id = key(&dir);
        if !visited.insert(id.clone()) || dir.ancestors().any(|p| blocked.contains(&key(p))) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children = Vec::new();
        let mut exes = Vec::new();
        let mut companions = HashSet::new();
        let mut runtime = false;
        let mut installed = false;
        for entry in entries.flatten() {
            if Instant::now() >= deadline {
                break 'discovery;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if meta.file_attributes()
                & (REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_SYSTEM)
                != 0
            {
                continue;
            }
            if meta.is_dir() {
                if depth == 0 || meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0 {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if skip_dir(&name) {
                    continue;
                }
                let group = matches!(
                    name.as_str(),
                    "apps"
                        | "portable"
                        | "portableapps"
                        | "software"
                        | "tools"
                        | "软件"
                        | "工具"
                        | "绿色软件"
                        | "便携软件"
                );
                if (dir.parent().is_none() || group || container) && result.watches.len() < 256 {
                    result.watch(&entry.path(), false);
                }
                children.push((
                    entry.path(),
                    if group { depth.max(4) } else { depth - 1 },
                    group,
                ));
            } else if !container && meta.is_file() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if name.ends_with(".exe") {
                    installed |= name.starts_with("unins");
                    exes.push(entry.path());
                } else if name.ends_with(".dll") || name.ends_with(".runtimeconfig.json") {
                    runtime = true;
                } else if let Some(name) = name
                    .strip_suffix(".lnk")
                    .or_else(|| name.strip_suffix(".png"))
                    .or_else(|| name.strip_suffix(".ico"))
                {
                    companions.insert(label(
                        name.trim_end_matches(" - 快捷方式")
                            .trim_end_matches(" - shortcut"),
                    ));
                }
            }
        }
        if !installed
            && !shared.contains(&id)
            && !exes.is_empty()
            && let Some(exe) = choose(&dir, exes, &companions, runtime)
        {
            let name = exe
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            result.watch(&dir, true);
            result.apps.push(App {
                id: Id {
                    machine: false,
                    view: 0,
                    key: format!("portable:{}", key(&exe)),
                },
                search_key: format!("{name}\0便携版\0{}", dir.display()).to_lowercase(),
                name,
                publisher: String::new(),
                version: String::new(),
                installed: String::new(),
                size_bytes: None,
                data_dirs: Vec::new(),
                install_drive: disk_letter(&dir),
                location: dir.clone(),
                folder: Some(dir),
                portable_exe: Some(exe),
                command: String::new(),
                display_icon: String::new(),
                registered_at: FILETIME::default(),
                msi: false,
            });
        } else if !installed {
            todo.extend(children);
        }
    }
    let sizes = directory_sizes(
        result.apps.iter().map(|app| app.location.as_path()),
        deadline,
        Duration::from_secs(1),
    );
    for (app, size) in result.apps.iter_mut().zip(sizes) {
        app.size_bytes = size;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_primary_executables_sizes_exclusions_and_changes() {
        let root = std::env::temp_dir().join(format!(
            "stele-portable-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let v2 = root.join("v2rayN-windows-64");
        let desktop = root.join("桌面");
        let chrome = desktop.join(r"Google\Google\Chrome\Application");
        let registered = root.join("Registered");
        let invalid = root.join("Fake");
        let installed = root.join("Installed");
        let helper = root.join("Helper");
        for dir in [&v2, &chrome, &registered, &invalid, &installed, &helper] {
            fs::create_dir_all(dir).unwrap();
        }
        let source = system::system_directory().unwrap().join("cmd.exe");
        let size = fs::metadata(&source).unwrap().len();
        // Copy a real Windows PE for header verification. Never execute the fixture.
        for (dir, file) in [
            (&v2, "v2rayN.exe"),
            (&v2, "AmazTool.exe"),
            (&chrome, "chrome.exe"),
            (&chrome, "chrome_proxy.exe"),
            (&registered, "Registered.exe"),
            (&installed, "Installed.exe"),
            (&installed, "unins000.exe"),
            (&helper, "Helper.exe"),
        ] {
            fs::copy(&source, dir.join(file)).unwrap();
        }
        fs::write(v2.join("v2rayN.png"), [0; 40]).unwrap();
        fs::write(invalid.join("Fake.exe"), b"not a binary").unwrap();
        fs::create_dir(chrome.join("146.0.7680.80")).unwrap();
        fs::write(chrome.join(r"146.0.7680.80\chrome.dll"), [0; 300]).unwrap();
        let roots = vec![(root.clone(), 2), (desktop, 5)];
        let mut reg = sample_app("Registered", 'C', None);
        reg.location = registered;
        let excluded = registered_paths(&[reg]);
        let (send, receive) = std::sync::mpsc::channel();
        let inputs = roots.clone();
        let paths = excluded.clone();
        let worker = std::thread::spawn(move || {
            scan(inputs, &paths).publish(|value| send.send(value).unwrap());
        });
        let catalog = receive.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(catalog.apps.len(), 2);
        assert!(registrations(&catalog.apps).is_empty());
        for app in &catalog.apps {
            assert!(app.portable() && !app.has_uninstaller());
            assert!(force_paths(app, true).is_empty());
            assert!(app.search_key.contains("便携"));
            assert_eq!(app.install_drive, disk_letter(&root));
            match app.name.as_str() {
                "v2rayN" => {
                    assert_eq!(app.location, v2);
                    assert_eq!(app.size_bytes, Some(2 * size + 40));
                }
                "chrome" => {
                    assert_eq!(app.location, chrome);
                    assert_eq!(app.size_bytes, Some(2 * size + 300));
                }
                other => panic!("unexpected app {other}"),
            }
        }
        fs::write(root.join("unrelated.txt"), b"new").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(!worker.is_finished());
        assert!(!catalog.changed(&[]));
        fs::remove_file(chrome.join("chrome.exe")).unwrap();
        for _ in 0..50 {
            if catalog.changed(&[]) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(catalog.changed(&[]));
        drop(catalog);
        worker.join().unwrap();
        let catalog = scan(roots, &excluded);
        assert_eq!(catalog.apps.len(), 1);
        assert_eq!(catalog.apps[0].name, "v2rayN");
        drop(catalog);
        fs::remove_dir_all(root).unwrap();
    }
}
