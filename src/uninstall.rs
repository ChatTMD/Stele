use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

use crate::system::{self, wide};

mod locks;
pub(crate) use locks::Blockers;
pub(crate) mod portable;
pub(crate) mod storage;

const ARP: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const REPARSE_POINT: u32 = 0x400;
const REGISTRIES: [(bool, HKEY, u32); 3] = [
    (true, HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
    (true, HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
    (false, HKEY_CURRENT_USER, KEY_WOW64_64KEY),
];

// One-shot notifications are armed before reading, so an install that happens
// during enumeration will trigger the next snapshot as well.
pub struct RegistryWatch {
    keys: Vec<Key>,
    event: HANDLE,
}
impl RegistryWatch {
    pub fn start() -> Option<Self> {
        use windows_sys::Win32::System::Threading::CreateEventW;
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return None;
        }
        let mut watch = Self {
            keys: Vec::new(),
            event,
        };
        for (_, hive, view) in REGISTRIES {
            let (key, subtree, filter) = if let Some(key) = open_key(hive, ARP, KEY_NOTIFY | view) {
                (key, 1, REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET)
            } else {
                let parent = ARP.rsplit_once('\\')?.0;
                (
                    open_key(hive, parent, KEY_NOTIFY | view)?,
                    0,
                    REG_NOTIFY_CHANGE_NAME,
                )
            };
            if unsafe { RegNotifyChangeKeyValue(key.0, subtree, filter, event, 1) } != ERROR_SUCCESS
            {
                return None;
            }
            watch.keys.push(key);
        }
        Some(watch)
    }
    pub fn unchanged(&self) -> bool {
        unsafe {
            windows_sys::Win32::System::Threading::WaitForSingleObject(self.event, 0)
                == WAIT_TIMEOUT
        }
    }
}
impl Drop for RegistryWatch {
    fn drop(&mut self) {
        self.keys.clear();
        unsafe {
            CloseHandle(self.event);
        }
    }
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd, Hash)]
pub struct Id {
    pub machine: bool,
    pub view: u32,
    pub key: String,
}

#[derive(Clone)]
pub struct App {
    pub id: Id,
    pub name: String,
    pub publisher: String,
    pub version: String,
    pub installed: String,
    pub size_bytes: Option<u64>,
    pub data_dirs: Vec<storage::Directory>,
    pub install_drive: Option<char>,
    pub location: PathBuf,
    pub portable_exe: Option<PathBuf>,
    pub folder: Option<PathBuf>,
    pub search_key: String,
    command: String,
    display_icon: String,
    registered_at: FILETIME,
    msi: bool,
}

#[cfg(test)]
pub(crate) fn sample_app(name: &str, drive: char, size: Option<u64>) -> App {
    App {
        id: Id {
            machine: false,
            view: 0,
            key: name.into(),
        },
        name: name.into(),
        publisher: String::new(),
        version: String::new(),
        installed: String::new(),
        size_bytes: size,
        data_dirs: Vec::new(),
        install_drive: Some(drive),
        location: PathBuf::new(),
        portable_exe: None,
        folder: None,
        search_key: name.to_lowercase(),
        command: String::new(),
        display_icon: String::new(),
        registered_at: FILETIME::default(),
        msi: false,
    }
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

impl Id {
    fn hive(&self) -> HKEY {
        if self.machine {
            HKEY_LOCAL_MACHINE
        } else {
            HKEY_CURRENT_USER
        }
    }

    fn path(&self) -> String {
        format!(r"{ARP}\{}", self.key)
    }

    fn stable_key(&self) -> String {
        format!("{}:{}:{}", self.machine, self.view, self.key)
    }
}

fn open_key(root: HKEY, path: &str, access: u32) -> Option<Key> {
    let mut key = null_mut();
    let result = unsafe { RegOpenKeyExW(root, wide(path).as_ptr(), 0, access, &mut key) };
    (result == ERROR_SUCCESS).then(|| Key(key))
}

impl Key {
    fn text(&self, name: &str) -> String {
        let name = wide(name);
        let mut kind = 0;
        let mut size = 0;
        let code = unsafe {
            RegQueryValueExW(
                self.0,
                name.as_ptr(),
                null(),
                &mut kind,
                null_mut(),
                &mut size,
            )
        };
        if code != ERROR_SUCCESS || !matches!(kind, REG_SZ | REG_EXPAND_SZ) || size > 65536 {
            return String::new();
        }
        let mut buffer = vec![0u16; size.div_ceil(2) as usize + 1];
        let code = unsafe {
            RegQueryValueExW(
                self.0,
                name.as_ptr(),
                null(),
                &mut kind,
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if code != ERROR_SUCCESS || !matches!(kind, REG_SZ | REG_EXPAND_SZ) {
            return String::new();
        }
        let len = buffer
            .iter()
            .position(|&ch| ch == 0)
            .unwrap_or(buffer.len());
        let value = String::from_utf16_lossy(&buffer[..len]);
        if kind == REG_EXPAND_SZ {
            expand(&value)
        } else {
            value
        }
    }

    fn dword(&self, name: &str) -> Option<u32> {
        let mut value = 0u32;
        let mut kind = 0;
        let mut len = 4;
        let code = unsafe {
            RegQueryValueExW(
                self.0,
                wide(name).as_ptr(),
                null(),
                &mut kind,
                (&mut value as *mut u32).cast(),
                &mut len,
            )
        };
        (code == ERROR_SUCCESS && kind == REG_DWORD && len == 4).then_some(value)
    }

    fn last_write_time(&self) -> FILETIME {
        let mut time = FILETIME::default();
        unsafe {
            RegQueryInfoKeyW(
                self.0,
                null_mut(),
                null_mut(),
                null(),
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut time,
            );
        }
        time
    }
}

fn expand(text: &str) -> String {
    let input = wide(text);
    let length = unsafe { ExpandEnvironmentStringsW(input.as_ptr(), null_mut(), 0) };
    if !(1..=32768).contains(&length) {
        return text.to_owned();
    }
    let mut output = vec![0; length as usize];
    let count = unsafe { ExpandEnvironmentStringsW(input.as_ptr(), output.as_mut_ptr(), length) };
    if count == 0 || count > length {
        return text.to_owned();
    }
    String::from_utf16_lossy(&output[..count as usize - 1])
}

fn read(id: Id) -> Option<App> {
    let key = open_key(id.hive(), &id.path(), KEY_QUERY_VALUE | id.view)?;
    let name = key.text("DisplayName");
    if name.is_empty()
        || key.dword("SystemComponent") == Some(1)
        || !key.text("ParentKeyName").is_empty()
    {
        return None;
    }
    let publisher = key.text("Publisher");
    Some(App {
        id,
        search_key: format!("{name}\0{publisher}").to_lowercase(),
        folder: None,
        name,
        publisher,
        version: key.text("DisplayVersion"),
        installed: normalized_date(&key.text("InstallDate"))
            .or_else(|| normalized_date(&key.dword("InstallDate")?.to_string()))
            .unwrap_or_default(),
        size_bytes: key
            .dword("EstimatedSize")
            .filter(|&size| size > 0)
            .map(|size| u64::from(size) * 1024),
        install_drive: None,
        data_dirs: Vec::new(),
        location: PathBuf::from(key.text("InstallLocation").trim().trim_matches('"')),
        portable_exe: None,
        command: key.text("UninstallString"),
        display_icon: key.text("DisplayIcon"),
        registered_at: key.last_write_time(),
        msi: key.dword("WindowsInstaller") == Some(1),
    })
}

// Only transfer ownership of extracted Win32 handles. Rasterization and
// all GDI+ resources stay on the UI thread, even when the window closes.
pub struct IconHandle(usize);
impl Drop for IconHandle {
    fn drop(&mut self) {
        unsafe {
            DestroyIcon(self.0 as HICON);
        }
    }
}

pub struct AppIcon(
    IconHandle,
    std::cell::OnceCell<Option<crate::visuals::IconImage>>,
);
impl From<IconHandle> for AppIcon {
    fn from(handle: IconHandle) -> Self {
        Self(handle, std::cell::OnceCell::new())
    }
}

impl IconHandle {
    pub fn from_owned(handle: HICON) -> Self {
        Self(handle as usize)
    }
}

impl AppIcon {
    pub fn draw(&self, dc: windows_sys::Win32::Graphics::Gdi::HDC, x: i32, y: i32, size: i32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DrawIconEx};
        let handle = self.0.0 as HICON;
        if !self
            .1
            .get_or_init(|| crate::visuals::IconImage::new(handle))
            .as_ref()
            .is_some_and(|image| image.draw(dc, x, y, size))
        {
            unsafe {
                DrawIconEx(dc, x, y, handle, size, size, 0, null_mut(), DI_NORMAL);
            }
        }
    }
}

fn parse_icon(value: &str) -> (&str, i32) {
    let value = value.trim().trim_start_matches('@').trim();
    if let Some((path, index)) = value.rsplit_once(',')
        && let Ok(index) = index.trim().parse()
    {
        return (path.trim().trim_matches('"'), index);
    }
    (value.trim_matches('"'), 0)
}

pub(crate) fn extract_icon(path: &Path, index: i32, size: i32) -> Option<AppIcon> {
    extract_handle(path, index, size).map(Into::into)
}

fn extract_handle(path: &Path, index: i32, size: i32) -> Option<IconHandle> {
    use std::os::windows::ffi::OsStrExt;
    if !path.is_absolute()
        || !matches!(path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
        || !path.extension().is_some_and(|ext| {
            ["exe", "ico", "dll", "icl", "cpl", "mun"]
                .iter()
                .any(|kind| ext.eq_ignore_ascii_case(kind))
        })
        || !path.is_file()
    {
        return None;
    }
    let file: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut handle = null_mut();
    unsafe {
        SHDefExtractIconW(
            file.as_ptr(),
            index,
            0,
            &mut handle,
            null_mut(),
            if size <= 32 { 32 } else { 48 },
        );
    }
    (!handle.is_null()).then(|| IconHandle(handle as usize))
}

impl App {
    pub fn portable(&self) -> bool {
        self.portable_exe.is_some()
    }

    pub fn load_icon(&self, size: i32) -> Option<IconHandle> {
        if let Some(exe) = self.portable_exe.as_deref() {
            return extract_handle(exe, 0, size);
        }
        let (file, index) = parse_icon(&self.display_icon);
        if let Some(icon) = extract_handle(Path::new(&expand(file)), index, size) {
            return Some(icon);
        }
        if self.location.is_absolute()
            && matches!(self.location.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
        {
            let product = label(&self.name);
            let mut executables = fs::read_dir(&self.location)
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|entry| {
                    entry
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
                        && entry
                            .file_stem()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| {
                                let name = label(name);
                                name.len() >= 3
                                    && (product == name || product.contains(&name))
                                    && !name.contains("uninstall")
                                    && !name.starts_with("unins")
                            })
                })
                .collect::<Vec<_>>();
            executables.sort_by_key(|path| {
                std::cmp::Reverse(path.file_stem().map_or(0, |stem| stem.len()))
            });
            if let Some(icon) = executables
                .iter()
                .find_map(|path| extract_handle(path, 0, size))
            {
                return Some(icon);
            }
        }
        None
    }
}

pub fn installed() -> Vec<App> {
    let mut apps = Vec::new();
    let mut seen = BTreeSet::new();
    for (machine, hive, view) in REGISTRIES {
        let Some(key) = open_key(hive, ARP, KEY_ENUMERATE_SUB_KEYS | view) else {
            continue;
        };
        for index in 0.. {
            let mut name = [0u16; 256];
            let mut count = name.len() as u32;
            let code = unsafe {
                RegEnumKeyExW(
                    key.0,
                    index,
                    name.as_mut_ptr(),
                    &mut count,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            if code == ERROR_NO_MORE_ITEMS {
                break;
            }
            if code != ERROR_SUCCESS {
                continue;
            }
            let id = Id {
                machine,
                view,
                key: String::from_utf16_lossy(&name[..count as usize]),
            };
            if let Some(app) = read(id) {
                let key = (
                    app.id.machine,
                    app.id.key.clone(),
                    app.name.clone(),
                    app.command.clone(),
                    app.location.clone(),
                );
                if seen.insert(key) {
                    apps.push(app);
                }
            }
        }
    }
    apps.sort_by_cached_key(|app| app.name.to_lowercase());
    apps
}

pub fn registrations(apps: &[App]) -> Vec<(Id, u32, u32)> {
    apps.iter()
        .filter(|app| !app.portable())
        .map(|app| {
            (
                app.id.clone(),
                app.registered_at.dwHighDateTime,
                app.registered_at.dwLowDateTime,
            )
        })
        .collect()
}

pub fn installed_with_metadata() -> Vec<App> {
    let mut apps = installed();
    enrich_metadata(&mut apps);
    apps
}

pub fn enrich_metadata(apps: &mut [App]) {
    let roots = roots();
    let traces = traces();
    let chunk = apps.len().div_ceil(scan_workers()).max(1);
    std::thread::scope(|scope| {
        for group in apps.chunks_mut(chunk) {
            let roots = &roots;
            scope.spawn(move || {
                for app in group {
                    if let Some(sdk) = dotnet_sdk_directory(app) {
                        // The bundle estimate includes shared runtimes and packs.
                        // Measure only this SDK version via the normal size pass.
                        app.folder = Some(sdk);
                        app.size_bytes = None;
                    } else {
                        app.folder = metadata_directory(app, roots);
                    }
                    app.install_drive = app.folder.as_deref().and_then(disk_letter);
                }
            });
        }
    });
    // A folder is exclusive only if no other candidate equals or descends from it.
    let mut owners = std::collections::HashMap::new();
    for path in apps.iter().filter_map(|a| a.folder.as_deref()) {
        for ancestor in path.ancestors() {
            *owners
                .entry(ancestor.to_string_lossy().to_ascii_lowercase())
                .or_insert(0usize) += 1;
        }
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut sizes = Vec::new();
    for app in apps.iter_mut() {
        let folder = app
            .folder
            .as_deref()
            .filter(|p| owners.get(&p.to_string_lossy().to_ascii_lowercase()) == Some(&1));
        if app.installed.is_empty() || app.msi {
            let record = &traces[app.id.stable_key()];
            let tracked = record["installed"]
                .as_str()
                .filter(|_| record["name"].as_str() == Some(&app.name))
                .and_then(normalized_date);
            let inferred = application_package_folder(app)
                .as_deref()
                .or(folder)
                .and_then(creation_date);
            // MSI can rewrite InstallDate on repair. Use an older exclusive
            // installation directory if we can establish its ownership.
            let date = tracked.or_else(|| match (app.installed.is_empty(), inferred) {
                (true, date) => date.or_else(|| local_date(app.registered_at)),
                (false, Some(date)) if date < app.installed => Some(date),
                _ => None,
            });
            if let Some(date) = date {
                app.installed = date;
            }
        }
        if app.size_bytes.is_none()
            && let Some(path) = folder
        {
            sizes.push((path, &mut app.size_bytes));
        }
    }
    let totals = directory_sizes(
        sizes.iter().map(|(path, _)| *path),
        deadline,
        Duration::from_millis(750),
    );
    for ((_, size), total) in sizes.into_iter().zip(totals) {
        *size = total;
    }
}

fn scan_workers() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

// Workers share subdirectories, not entire trees. A single large cache can
// keep the pool busy even when all the other application sizes are complete.
pub(crate) fn walk_directories<T: Send>(
    full_drive: bool,
    mut roots: Vec<T>,
    stop: &std::sync::atomic::AtomicBool,
    visit: impl Fn(T, &mut Vec<T>) + Sync,
) {
    use std::sync::{Condvar, Mutex, atomic::Ordering};
    if roots.is_empty() {
        return;
    }
    roots.reverse();
    let queue = Mutex::new((roots, 0usize));
    let ready = Condvar::new();
    let run = |extra| {
        if extra {
            // Let the first frame and background app sizing run without saturating
            // the machine. Finish or cancel a short walk without waiting for the ramp.
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
            };
            unsafe {
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            let delay = Duration::from_millis(150);
            let _waiting = ready
                .wait_timeout_while(queue.lock().unwrap(), delay, |state| {
                    (!state.0.is_empty() || state.1 != 0) && !stop.load(Ordering::Relaxed)
                })
                .unwrap();
        }
        let mut children = Vec::new();
        loop {
            let task = {
                let mut state = queue.lock().unwrap();
                while state.0.is_empty() && state.1 != 0 && !stop.load(Ordering::Relaxed) {
                    state = ready.wait(state).unwrap();
                }
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let Some(task) = state.0.pop() else {
                    return;
                };
                state.1 += 1;
                task
            };
            visit(task, &mut children);
            let mut state = queue.lock().unwrap();
            state.1 -= 1;
            let wake = state.0.is_empty() && (!children.is_empty() || state.1 == 0);
            state.0.append(&mut children);
            if wake || stop.load(Ordering::Relaxed) {
                ready.notify_all();
            }
        }
    };
    std::thread::scope(|scope| {
        let workers = if full_drive {
            std::thread::available_parallelism().map_or(1, |n| n.get().min(12))
        } else {
            scan_workers()
        };
        for i in 1..workers {
            scope.spawn(move || run(workers > 8 && i >= 4));
        }
        run(false);
    });
}

fn creation_date(path: &Path) -> Option<String> {
    let ticks = fs::symlink_metadata(path).ok()?.creation_time();
    local_date(FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    })
}

fn application_package_folder(app: &App) -> Option<PathBuf> {
    let args = windows_args(&app.command);
    let package = args.windows(2).find_map(|pair| {
        (pair[0].eq_ignore_ascii_case("--uninstall-app")
            && pair[1].eq_ignore_ascii_case(&app.id.key))
        .then_some(pair[1].as_str())
    })?;
    let (icon, _) = parse_icon(&app.display_icon);
    let icon = PathBuf::from(expand(icon));
    let folder = icon.parent()?;
    (local_file_hint(&icon).is_some()
        && icon.file_stem()?.to_str()?.eq_ignore_ascii_case(package)
        && folder.file_name()?.to_str()?.eq_ignore_ascii_case(package)
        && local_directory(folder, 2))
    .then(|| folder.to_owned())
}

fn normalized_date(value: &str) -> Option<String> {
    let value = value.trim();
    let digits = match value.as_bytes() {
        [_, _, _, _, a, _, _, b, _, _] if matches!(a, b'-' | b'/') && a == b => {
            value.replace(['-', '/'], "")
        }
        [_, _, _, _, _, _, _, _] => value.to_owned(),
        _ => return None,
    };
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let date = SYSTEMTIME {
        wYear: digits[..4].parse().ok()?,
        wMonth: digits[4..6].parse().ok()?,
        wDay: digits[6..].parse().ok()?,
        ..Default::default()
    };
    let mut file_time = FILETIME::default();
    if date.wYear < 1995 || unsafe { SystemTimeToFileTime(&date, &mut file_time) } == 0 {
        return None;
    }
    let text = format!("{}-{}-{}", &digits[..4], &digits[4..6], &digits[6..]);
    (text <= system::Date::today().iso()).then_some(text)
}

fn local_date(time: FILETIME) -> Option<String> {
    let mut utc = SYSTEMTIME::default();
    let mut date = SYSTEMTIME::default();
    if unsafe { FileTimeToSystemTime(&time, &mut utc) } == 0
        || unsafe { SystemTimeToTzSpecificLocalTimeEx(null(), &utc, &mut date) } == 0
    {
        return None;
    }
    normalized_date(&format!(
        "{:04}{:02}{:02}",
        date.wYear, date.wMonth, date.wDay
    ))
}

fn sdk_identity(app: &App) -> Option<(&str, &str)> {
    if !app.publisher.eq_ignore_ascii_case("Microsoft Corporation") {
        return None;
    }
    let (version, arch) = app
        .name
        .strip_prefix("Microsoft .NET SDK ")?
        .strip_suffix(')')?
        .rsplit_once(" (")?;
    semver::Version::parse(version).ok()?;
    matches!(arch, "x64" | "x86" | "arm64").then_some((version, arch))
}

fn dotnet_sdk_directory(app: &App) -> Option<PathBuf> {
    let (version, arch) = sdk_identity(app)?;
    let key = format!(r"SOFTWARE\dotnet\Setup\InstalledVersions\{arch}");
    let registry = [KEY_WOW64_32KEY, KEY_WOW64_64KEY]
        .into_iter()
        .filter_map(|view| {
            let root = open_key(HKEY_LOCAL_MACHINE, &key, KEY_QUERY_VALUE | view)?;
            Some(PathBuf::from(root.text("InstallLocation")))
        });
    let default = match arch {
        "x86" => Some("ProgramFiles(x86)"),
        "x64" if cfg!(target_arch = "x86_64") => Some("ProgramFiles"),
        "arm64" if cfg!(target_arch = "aarch64") => Some("ProgramFiles"),
        _ => None,
    }
    .and_then(std::env::var_os)
    .map(|base| PathBuf::from(base).join("dotnet"));
    registry
        .chain(default)
        .map(|root| root.join("sdk").join(version))
        .find(|path| {
            is_fixed_disk(path)
                && local_directory(path, 3)
                && local_file_hint(&path.join("dotnet.dll")).is_some()
        })
}

// An installer and its cached icon can share a directory named after the
// uninstall key. That directory does not contain the installed program.
fn package_cache(path: &Path) -> bool {
    path.ancestors().any(|p| {
        p.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("Package Cache"))
            && p.parent()
                .and_then(Path::file_name)
                .is_some_and(|n| n.eq_ignore_ascii_case("ProgramData"))
    })
}

impl App {
    pub fn install_location(&self) -> Option<&Path> {
        (self.location.is_absolute() && !package_cache(&self.location)).then_some(&self.location)
    }
}

fn metadata_directory(app: &App, roots: &[PathBuf]) -> Option<PathBuf> {
    let suitable = |path: &Path| {
        let name = path
            .file_name()
            .and_then(|part| part.to_str())
            .unwrap_or_default();
        let reserved = [
            "Desktop",
            "Documents",
            "Downloads",
            "AppData",
            "Users",
            "ProgramData",
            "Programs",
            "Program Files",
            "Program Files (x86)",
            "Temp",
        ];
        is_fixed_disk(path)
            && !package_cache(path)
            && !roots.iter().any(|root| same_path(root, path))
            && !reserved.iter().any(|part| name.eq_ignore_ascii_case(part))
            && local_directory(path, 1)
    };
    if suitable(&app.location) {
        return Some(app.location.clone());
    }

    let (icon, _) = parse_icon(&app.display_icon);
    let icon = PathBuf::from(expand(icon));
    let command = expand(app.command.trim());
    let uninstaller = if let Some(quoted) = command.strip_prefix('"') {
        quoted.split_once('"').map(|(path, _)| PathBuf::from(path))
    } else {
        command
            .to_ascii_lowercase()
            .find(".exe")
            .map(|end| PathBuf::from(&command[..end + 4]))
    };
    let name = label(&app.name);
    let key = label(&app.id.key);
    // An icon in a launcher cache says where the shortcut lives. Use only
    // executable icon sources as installation evidence.
    let icon = local_file_hint(&icon);
    let uninstaller = uninstaller.as_deref().and_then(executable_hint);
    [icon, uninstaller]
        .into_iter()
        .flatten()
        .find_map(|file| {
            let executable = has_exe_extension(file);
            file.parent()?
                .ancestors()
                .take(4)
                .find(|path| {
                    let leaf = path
                        .file_name()
                        .and_then(|part| part.to_str())
                        .map(label)
                        .unwrap_or_default();
                    let matches = matches_name(app, path)
                        || (leaf.chars().count() >= 4 && name.starts_with(&leaf))
                        || (executable && registry_key_matches_folder(&key, &leaf));
                    matches && suitable(path)
                })
                .map(Path::to_path_buf)
        })
        .or_else(|| {
            let main = icon.filter(|path| has_exe_extension(path))?;
            let installer = uninstaller?;
            let folder = main.parent()?;
            let binary = main.file_stem()?.to_str()?;
            let binary = label(binary);
            (installer
                .parent()
                .is_some_and(|other| same_path(folder, other))
                && !same_path(main, installer)
                && !is_generic_uninstaller(&binary)
                && suitable(folder))
            .then(|| folder.to_path_buf())
        })
}

fn executable_hint(path: &Path) -> Option<&Path> {
    has_exe_extension(path)
        .then(|| local_file_hint(path))
        .flatten()
}

fn has_exe_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

fn local_file_hint(path: &Path) -> Option<&Path> {
    (path.is_absolute()
        && is_fixed_disk(path)
        && fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.file_attributes() & REPARSE_POINT == 0))
    .then_some(path)
}

fn disk_letter(path: &Path) -> Option<char> {
    if let Some(Component::Prefix(prefix)) = path.components().next()
        && let Prefix::Disk(letter) = prefix.kind()
    {
        Some(char::from(letter).to_ascii_uppercase())
    } else {
        None
    }
}

fn is_fixed_disk(path: &Path) -> bool {
    disk_letter(path).is_some_and(|letter| {
        let drive = [letter as u16, b':' as u16, b'\\' as u16, 0];
        unsafe { GetDriveTypeW(drive.as_ptr()) == 3 }
    })
}

fn registry_key_matches_folder(key: &str, folder: &str) -> bool {
    folder.chars().count() >= 4
        && key.strip_prefix(folder).is_some_and(|suffix| {
            matches!(
                suffix,
                "" | "x64" | "x86" | "64bit" | "32bit" | "ms" | "msi" | "uninstall"
            )
        })
}

fn is_generic_uninstaller(binary: &str) -> bool {
    binary.starts_with("unins") || matches!(binary, "setup" | "msiexec" | "update" | "updater")
}

fn directory_sizes<'a>(
    paths: impl Iterator<Item = &'a Path>,
    deadline: Instant,
    budget: Duration,
) -> Vec<Option<u64>> {
    use std::sync::{Mutex, atomic::AtomicBool};
    let jobs: Vec<_> = paths
        .enumerate()
        .map(|(index, path)| (index, path.to_owned(), None))
        .collect();
    let totals: Vec<_> = (0..jobs.len()).map(|_| Mutex::new(Some(0u64))).collect();
    walk_directories(
        false,
        jobs,
        &AtomicBool::new(false),
        |(index, dir, expires), children| {
            let limit = expires.unwrap_or_else(|| deadline.min(Instant::now() + budget));
            let bytes = (|| {
                if Instant::now() >= limit {
                    return None;
                }
                let mut bytes = 0u64;
                for entry in fs::read_dir(dir).ok()? {
                    if Instant::now() >= limit {
                        return None;
                    }
                    let entry = entry.ok()?;
                    let meta = entry.metadata().ok()?;
                    if meta.file_attributes() & REPARSE_POINT != 0 {
                        continue;
                    }
                    if meta.is_dir() {
                        children.push((index, entry.path(), Some(limit)));
                    } else if meta.is_file() {
                        bytes = bytes.checked_add(meta.len())?;
                    }
                }
                Some(bytes)
            })();
            // Never report a partial total if any subtree failed or timed out.
            let mut sum = totals[index].lock().unwrap();
            *sum = sum.and_then(|value| value.checked_add(bytes?));
        },
    );
    totals
        .into_iter()
        .map(|t| t.into_inner().unwrap().filter(|&n| n > 0))
        .collect()
}

impl App {
    pub fn has_uninstaller(&self) -> bool {
        !self.command.is_empty()
    }

    pub fn run_uninstaller(&self) -> io::Result<()> {
        if self.portable() {
            return Err(io::Error::other("便携软件没有注册卸载程序"));
        }
        let current = read(self.id.clone())
            .filter(|app| app.fingerprint() == self.fingerprint())
            .ok_or_else(|| io::Error::other("软件信息已变化，请重新核对"))?;
        let command = current.command.trim();
        let args = windows_args(command);
        let exe = args
            .first()
            .ok_or_else(|| io::Error::other("找不到卸载程序"))?;
        if exe.eq_ignore_ascii_case("msiexec.exe")
            || exe.eq_ignore_ascii_case("msiexec")
            || Path::new(exe)
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("msiexec.exe"))
        {
            let product = args
                .iter()
                .skip(1)
                .find_map(|arg| {
                    let guid = arg
                        .trim_start_matches(['/', '-'])
                        .trim_start_matches(['i', 'I', 'x', 'X']);
                    valid_product_code(guid).then_some(guid)
                })
                .ok_or_else(|| io::Error::other("找不到 MSI 产品编号"))?;
            let path = system::system_directory()
                .map_err(|code| io::Error::from_raw_os_error(code as i32))?;
            Command::new(path.join("msiexec.exe"))
                .args(["/x", product])
                .spawn()?;
            return Ok(());
        }
        let (path, args) = if command.starts_with('"') || Path::new(exe).is_file() {
            (PathBuf::from(exe), args.into_iter().skip(1).collect())
        } else {
            let lower = command.to_ascii_lowercase();
            let found = lower.match_indices(".exe").find_map(|(at, _)| {
                let end = at + 4;
                let path = PathBuf::from(&command[..end]);
                path.is_file()
                    .then(|| (path, windows_args(command[end..].trim_start())))
            });
            found.ok_or_else(|| io::Error::other("找不到卸载程序"))?
        };
        spawn_registered(&path, &args)
    }

    pub fn fingerprint(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        self.id.hash(&mut hash);
        self.name.hash(&mut hash);
        self.publisher.hash(&mut hash);
        self.version.hash(&mut hash);
        self.location.hash(&mut hash);
        self.command.hash(&mut hash);
        hash.finish()
    }
}

fn valid_product_code(text: &str) -> bool {
    text.len() == 38
        && text.starts_with('{')
        && text.ends_with('}')
        && text[1..37].bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn spawn_registered(path: &Path, args: &[String]) -> io::Result<()> {
    if !path.is_absolute()
        || !path.is_file()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(io::Error::other("卸载器不是本机可执行文件"));
    }
    match Command::new(path).args(args).spawn() {
        Ok(_) => Ok(()),
        Err(error) if error.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED as i32) => {
            let _com = system::shell_apartment()
                .map_err(|code| io::Error::from_raw_os_error(code as i32))?;
            let parameters = args
                .iter()
                .map(|arg| quote_arg(arg))
                .collect::<Vec<_>>()
                .join(" ");
            let result = unsafe {
                ShellExecuteW(
                    null_mut(),
                    wide("runas").as_ptr(),
                    wide(&path.to_string_lossy()).as_ptr(),
                    wide(&parameters).as_ptr(),
                    null(),
                    windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
                )
            };
            if result as usize > 32 {
                Ok(())
            } else {
                Err(io::Error::other("无法以管理员权限启动程序"))
            }
        }
        Err(error) => Err(error),
    }
}

fn quote_arg(arg: &str) -> String {
    let mut quoted = String::from("\"");
    let mut slashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            slashes += 1;
        } else {
            let count = if ch == '"' { slashes * 2 + 1 } else { slashes };
            quoted.extend(std::iter::repeat_n('\\', count));
            quoted.push(ch);
            slashes = 0;
        }
    }
    quoted.extend(std::iter::repeat_n('\\', slashes * 2));
    quoted.push('"');
    quoted
}

fn windows_args(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    unsafe {
        let mut count = 0;
        let args = CommandLineToArgvW(wide(text).as_ptr(), &mut count);
        if args.is_null() {
            return Vec::new();
        }
        let result = (0..count as usize)
            .map(|index| {
                let arg = *args.add(index);
                let len = (0..).take_while(|&i| *arg.add(i) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(arg, len))
            })
            .collect();
        LocalFree(args.cast());
        result
    }
}

pub fn launch_installer(path: &Path) -> io::Result<()> {
    if path
        .extension()
        .is_some_and(|value| value.eq_ignore_ascii_case("msi"))
    {
        let system =
            system::system_directory().map_err(|err| io::Error::from_raw_os_error(err as i32))?;
        Command::new(system.join("msiexec.exe"))
            .arg("/i")
            .arg(path)
            .spawn()?;
        return Ok(());
    }
    spawn_registered(path, &[])
}

pub struct Snapshot {
    apps: BTreeSet<Id>,
    folders: BTreeSet<PathBuf>,
}

fn roots() -> Vec<PathBuf> {
    let mut paths: Vec<_> = [
        "ProgramFiles",
        "ProgramW6432",
        "ProgramFiles(x86)",
        "LOCALAPPDATA",
        "APPDATA",
        "ProgramData",
    ]
    .into_iter()
    .filter_map(std::env::var_os)
    .map(PathBuf::from)
    .collect();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        paths.push(PathBuf::from(local).join("Programs"));
    }
    paths.sort_unstable();
    paths.dedup();
    paths
}

fn folders() -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    for root in roots() {
        for first in child_dirs(&root) {
            paths.extend(child_dirs(&first));
            paths.insert(first);
        }
    }
    paths
}

fn child_dirs(path: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let meta = entry.metadata().ok()?;
            (meta.is_dir() && meta.file_attributes() & REPARSE_POINT == 0).then(|| entry.path())
        })
}

impl Snapshot {
    pub fn capture() -> Self {
        Self {
            apps: installed().into_iter().map(|app| app.id).collect(),
            folders: folders(),
        }
    }

    pub fn finish(self, apps: &[App]) -> io::Result<usize> {
        let after = folders();
        let added: Vec<_> = after.difference(&self.folders).cloned().collect();
        let mut trace = traces();
        let new: Vec<_> = apps
            .iter()
            .filter(|app| !self.apps.contains(&app.id))
            .collect();
        for app in &new {
            let paths: Vec<_> = added
                .iter()
                .filter(|path| {
                    residue_allowed(app, path)
                        && new
                            .iter()
                            .filter(|other| residue_allowed(other, path))
                            .count()
                            == 1
                })
                .filter_map(|path| path.to_str())
                .collect();
            trace[app.id.stable_key()] = json::object! { "name": app.name.as_str(), "paths": paths, "installed": system::Date::today().iso() };
        }
        if !new.is_empty() {
            let path = trace_file().ok_or_else(|| io::Error::other("找不到本地应用数据目录"))?;
            fs::create_dir_all(path.parent().unwrap())?;
            let tmp = path.with_extension("tmp");
            fs::write(&tmp, trace.dump())?;
            fs::rename(tmp, path)?;
        }
        Ok(new.len())
    }
}

fn trace_file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Stele\installation-traces.json"))
}

fn traces() -> json::JsonValue {
    trace_file()
        .and_then(|path| fs::read_to_string(path).ok())
        .and_then(|text| json::parse(&text).ok())
        .filter(json::JsonValue::is_object)
        .unwrap_or_else(|| json::object! {})
}

fn label(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn matches_name(app: &App, path: &Path) -> bool {
    let Some(leaf) = path.file_name().and_then(|leaf| leaf.to_str()) else {
        return false;
    };
    let leaf = label(leaf);
    let key = label(&app.name);
    let version = label(&app.version);
    leaf.chars().count() >= 3
        && (leaf == key
            || (!version.is_empty()
                && (leaf == format!("{key}{version}") || key == format!("{leaf}{version}")))
            || key
                .strip_prefix(&leaf)
                .is_some_and(|rest| rest.starts_with(|ch: char| ch.is_ascii_digit())))
}

fn clean_directory(path: &Path) -> bool {
    local_directory(path, 2)
}

fn local_directory(path: &Path, min_depth: usize) -> bool {
    let mut parts = path.components();
    if !matches!(parts.next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
        || parts.next() != Some(Component::RootDir)
        || !parts
            .clone()
            .all(|part| matches!(part, Component::Normal(_)))
        || parts.count() < min_depth
    {
        return false;
    }
    if path.components().any(|part| match part {
        Component::Normal(name) => {
            let name = name.to_string_lossy();
            name.ends_with([' ', '.'])
                || name.contains(':')
                || [
                    "Windows",
                    "System Volume Information",
                    "WinSxS",
                    "$Recycle.Bin",
                    "SteamApps",
                    "Recovery",
                    "WindowsApps",
                    "Common Files",
                ]
                .iter()
                .any(|blocked| name.eq_ignore_ascii_case(blocked))
        }
        _ => false,
    }) {
        return false;
    }
    // Refuse paths reached through junctions, mount points or symlinks, including
    // a reparse point created after the installation was tracked.
    path.ancestors().all(|ancestor| {
        fs::symlink_metadata(ancestor)
            .is_ok_and(|meta| meta.is_dir() && meta.file_attributes() & REPARSE_POINT == 0)
    })
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

fn residue_allowed(app: &App, path: &Path) -> bool {
    path.parent().is_some_and(|parent| {
        roots().iter().any(|root| {
            (same_path(root, parent) || parent.parent().is_some_and(|upper| same_path(root, upper)))
                && !same_path(root, path)
        })
    }) && matches_name(app, path)
        && clean_directory(path)
}

pub fn force_paths(app: &App, include_traces: bool) -> Vec<PathBuf> {
    if app.portable() {
        return Vec::new();
    }
    let mut paths = Vec::new();
    let location = &app.location;
    let on_profile = std::env::var_os("USERPROFILE").is_some_and(|root| location.starts_with(root));
    if matches_name(app, location)
        && clean_directory(location)
        && !roots().iter().any(|root| same_path(root, location))
        && (!on_profile || residue_allowed(app, location))
    {
        paths.push(location.clone());
    }
    if include_traces {
        let trace = traces();
        let record = &trace[app.id.stable_key()];
        if record["name"].as_str() == Some(&app.name) {
            for path in record["paths"]
                .members()
                .filter_map(|entry| entry.as_str())
                .map(PathBuf::from)
            {
                if residue_allowed(app, &path)
                    && !paths
                        .iter()
                        .any(|root| path.starts_with(root) || same_path(root, &path))
                {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

pub fn is_tracked(app: &App) -> bool {
    if app.portable() {
        return false;
    }
    traces()[app.id.stable_key()]["name"].as_str() == Some(&app.name)
}

pub fn force(
    app: &App,
    reviewed: &[PathBuf],
    include_traces: bool,
    parent: HWND,
) -> io::Result<()> {
    if app.portable() {
        return Err(io::Error::other("便携软件不支持强制卸载"));
    }
    let current = read(app.id.clone())
        .filter(|value| value.fingerprint() == app.fingerprint())
        .ok_or_else(|| io::Error::other("软件信息已变化，请重新核对"))?;
    let allowed = force_paths(&current, include_traces);
    if reviewed.iter().any(|path| !allowed.contains(path)) {
        return Err(io::Error::other("清理路径已变化，请重新核对"));
    }
    for path in reviewed {
        recycle(parent, path)?;
    }
    let code = unsafe {
        RegDeleteKeyExW(
            current.id.hive(),
            wide(&current.id.path()).as_ptr(),
            current.id.view,
            0,
        )
    };
    if code == ERROR_SUCCESS || code == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

pub fn start_machine_force(
    parent: HWND,
    app: &App,
    reviewed: &[PathBuf],
) -> Result<system::Handle, u32> {
    let view = app.id.view;
    let key: String = app
        .id
        .key
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let fingerprint = app.fingerprint();
    let paths = paths_fingerprint(reviewed);
    system::launch_elevated(
        parent,
        &format!("--force-remove-machine-app {view} {key} {fingerprint:016x} {paths:016x}"),
    )
}

pub fn force_machine(params: &[OsString]) -> Result<(), u32> {
    let [view, key, identity, reviewed] = params else {
        return Err(ERROR_INVALID_PARAMETER);
    };
    let view: u32 = view
        .to_str()
        .and_then(|view| view.parse().ok())
        .filter(|view| matches!(*view, KEY_WOW64_64KEY | KEY_WOW64_32KEY))
        .ok_or(ERROR_INVALID_PARAMETER)?;
    let key = key
        .to_str()
        .filter(|value| {
            !value.is_empty()
                && value.len().is_multiple_of(2)
                && value.len() <= 2048
                && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .ok_or(ERROR_INVALID_PARAMETER)?;
    let bytes: Vec<u8> = (0..key.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&key[i..i + 2], 16).unwrap())
        .collect();
    let key = String::from_utf8(bytes).map_err(|_| ERROR_INVALID_PARAMETER)?;
    if key.contains(['\\', '/', '\0']) {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let fingerprint = identity
        .to_str()
        .and_then(|hash| u64::from_str_radix(hash, 16).ok())
        .ok_or(ERROR_INVALID_PARAMETER)?;
    let reviewed = reviewed
        .to_str()
        .and_then(|hash| u64::from_str_radix(hash, 16).ok())
        .ok_or(ERROR_INVALID_PARAMETER)?;
    let app = read(Id {
        machine: true,
        view,
        key,
    })
    .filter(|app| app.fingerprint() == fingerprint)
    .ok_or(system::CONFLICT)?;
    let paths = force_paths(&app, false);
    if paths_fingerprint(&paths) != reviewed {
        return Err(system::CONFLICT);
    }
    force(&app, &paths, false, null_mut()).map_err(|error| {
        error
            .raw_os_error()
            .map_or(ERROR_CANNOT_MAKE, |code| code as u32)
    })
}

fn paths_fingerprint(paths: &[PathBuf]) -> u64 {
    let mut hash = DefaultHasher::new();
    paths.hash(&mut hash);
    hash.finish()
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum RemovalKind {
    File,
    // Parent of the selected portable executable.
    Folder,
    // The directory selected in the folder treemap itself.
    Directory,
}

// Never infer a higher-level installation root from a selected file.
#[derive(PartialEq)]
pub(crate) struct Removal {
    kind: RemovalKind,
    source: PathBuf,
    directory_created: u64,
    source_created: u64,
    source_size: u64,
}

fn within(path: &Path, base: &Path) -> bool {
    path.ancestors().any(|p| same_path(p, base))
}

fn protected_tree(folder: &Path, direct: bool) -> bool {
    if !folder.is_absolute() {
        return true;
    }
    // Allow an individual application's data subfolders, never the shared
    // AppData roots or the Windows-managed stores underneath them.
    if folder
        .components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case("AppData"))
        && !["APPDATA", "LOCALAPPDATA"]
            .iter()
            .filter_map(std::env::var_os)
            .any(|root| {
                let Ok(sub) = folder.strip_prefix(root) else {
                    return false;
                };
                let mut parts = sub.components();
                let Some(app) = parts.next() else {
                    return false;
                };
                (direct || parts.next().is_some())
                    && !matches!(
                        app.as_os_str()
                            .to_string_lossy()
                            .to_ascii_lowercase()
                            .as_str(),
                        "microsoft"
                            | "packages"
                            | "programs"
                            | "windows"
                            | "connecteddevicesplatform"
                            | "application data"
                            | "credentials"
                            | "packagescache"
                            | "system"
                    )
            })
    {
        return true;
    }
    if folder.components().any(|part| {
        let n = part.as_os_str().to_string_lossy().to_ascii_lowercase();
        n.starts_with('$')
            || n.contains(['*', '?'])
            || matches!(
                n.as_str(),
                "windows"
                    | "windows.old"
                    | "boot"
                    | "efi"
                    | "recovery"
                    | "program files"
                    | "program files (x86)"
                    | "programdata"
                    | "windowsapps"
                    | "system volume information"
            )
    }) {
        return true;
    }
    false
}

fn protected_folder(folder: &Path, direct: bool) -> bool {
    if folder.parent().is_none() || protected_tree(folder, direct) {
        return true;
    }
    if folder.file_name().is_some_and(|n| {
        matches!(
            n.to_string_lossy().to_ascii_lowercase().as_str(),
            "users"
                | "public"
                | "desktop"
                | "downloads"
                | "documents"
                | "music"
                | "videos"
                | "pictures"
                | "onedrive"
                | "桌面"
                | "下载"
                | "文档"
                | "图片"
                | "视频"
                | "音乐"
                | "软件"
                | "tools"
                | "portableapps"
                | "apps"
        )
    }) {
        return true;
    }
    if std::env::current_exe().is_ok_and(|exe| within(&exe, folder))
        || ["USERPROFILE", "PUBLIC", "OneDrive", "SystemRoot"]
            .into_iter()
            .filter_map(std::env::var_os)
            .any(|p| within(Path::new(&p), folder))
    {
        return true;
    }
    let Ok(_com) = system::shell_apartment() else {
        return true;
    };
    for id in [
        CSIDL_DESKTOPDIRECTORY,
        CSIDL_COMMON_DESKTOPDIRECTORY,
        CSIDL_PERSONAL,
        CSIDL_MYPICTURES,
        CSIDL_MYMUSIC,
        CSIDL_MYVIDEO,
    ] {
        use std::os::windows::ffi::OsStringExt;
        let mut path = [0; 260];
        if unsafe { SHGetFolderPathW(null_mut(), id as i32, null_mut(), 0, path.as_mut_ptr()) } == 0
        {
            let n = path.iter().position(|v| *v == 0).unwrap_or(path.len());
            if within(Path::new(&OsString::from_wide(&path[..n])), folder) {
                return true;
            }
        }
    }
    false
}

impl Removal {
    pub fn review(source: &Path, apps: &[App], kind: RemovalKind) -> Option<Self> {
        let direct = kind == RemovalKind::Directory;
        let folder = if direct { source } else { source.parent()? };
        let single = kind == RemovalKind::File;
        let protected = if single {
            protected_tree(folder, false)
                || std::env::current_exe().is_ok_and(|exe| same_path(&exe, source))
        } else {
            protected_folder(folder, direct)
        };
        let name = source.file_name()?.to_string_lossy();
        if protected
            || !is_fixed_disk(folder)
            || !local_directory(folder, 1)
            || name.contains(['*', '?', ':'])
            || name.ends_with([' ', '.'])
        {
            return None;
        }
        if apps.iter().any(|a| {
            if a.portable_exe.as_deref() == Some(source) {
                return single;
            }
            a.folder
                .iter()
                .chain([&a.location])
                .chain(a.data_dirs.iter().map(|d| &d.path))
                .any(|p| p.is_absolute() && ((!single && within(p, folder)) || within(folder, p)))
        }) {
            return None;
        }
        let file = fs::symlink_metadata(source).ok()?;
        let dir = fs::symlink_metadata(folder).ok()?;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_SYSTEM,
        };
        let valid_type = if direct {
            file.is_dir()
        } else {
            file.is_file()
        };
        if !valid_type
            || (file.file_attributes() | dir.file_attributes())
                & (REPARSE_POINT | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_OFFLINE)
                != 0
        {
            return None;
        }
        Some(Self {
            kind,
            source: source.to_owned(),
            directory_created: dir.creation_time(),
            source_created: file.creation_time(),
            source_size: file.len(),
        })
    }

    pub fn path(&self) -> &Path {
        match self.kind {
            RemovalKind::File | RemovalKind::Directory => &self.source,
            RemovalKind::Folder => self.source.parent().unwrap(),
        }
    }

    pub fn run(&self, parent: HWND, approved: Option<&Blockers>) -> io::Result<Option<Blockers>> {
        let registered = installed();
        let valid = || Self::review(&self.source, &registered, self.kind).as_ref() == Some(self);
        let blocked = inspect_removal(self.path(), self.kind, &valid)?;
        if !blocked.is_empty() {
            let owners = Blockers::find(&blocked)?;
            if approved != Some(&owners) {
                return Ok(Some(owners));
            }
            if !valid() {
                return Err(io::Error::other("待移除的目标已变化，请重新核对"));
            }
            owners.close().map_err(|e| {
                io::Error::other(format!("无法关闭占用程序，请手动退出后重试\n\n{e}"))
            })?;
            // Closing an app can flush files, replace the target or spawn a new owner.
            // Revalidate the whole plan; never carry consent into a second shutdown.
            let remaining = inspect_removal(self.path(), self.kind, &valid)?;
            if let Some(file) = remaining.first() {
                return Err(io::Error::other(format!(
                    "文件仍被占用，请退出相关软件后重试\n\n{}",
                    file.display()
                )));
            }
        }
        send_to_bin(parent, self.path())?;
        Ok(None)
    }
}

fn recycle(parent: HWND, path: &Path) -> io::Result<()> {
    let blocked = inspect_removal(path, RemovalKind::Folder, &|| clean_directory(path))?;
    if let Some(file) = blocked.first() {
        return Err(io::Error::other(format!(
            "请先退出占用此文件的软件\n\n{}",
            file.display()
        )));
    }
    send_to_bin(parent, path)
}

fn inspect_removal(
    path: &Path,
    kind: RemovalKind,
    check: &impl Fn() -> bool,
) -> io::Result<Vec<PathBuf>> {
    if !check() {
        return Err(io::Error::other("待移除的目标已变化，请重新核对"));
    }
    let mut blocked = Vec::new();
    let mut directories = Vec::new();
    if kind == RemovalKind::File {
        if locks::blocked(path) {
            blocked.push(path.to_owned());
        }
    } else {
        directories.push(path.to_path_buf());
    }
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            if meta.file_attributes() & REPARSE_POINT != 0 {
                return Err(io::Error::other("目录含符号链接或联接点，无法安全回收"));
            }
            if meta.is_dir() {
                directories.push(entry.path());
            } else if locks::blocked(&entry.path()) {
                if blocked.len() == 512 {
                    return Err(io::Error::other("被占用的文件过多，请先关闭相关软件再重试"));
                }
                blocked.push(entry.path());
            }
        }
    }
    if !check() {
        return Err(io::Error::other("待移除的目标已变化，请重新核对"));
    }
    Ok(blocked)
}

fn send_to_bin(parent: HWND, path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let _com =
        system::shell_apartment().map_err(|code| io::Error::from_raw_os_error(code as i32))?;
    // The shell takes a double-NUL-terminated path list.
    let units: Vec<_> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut options = SHFILEOPSTRUCTW {
        hwnd: parent,
        wFunc: FO_DELETE,
        pFrom: units.as_ptr(),
        // Stele already confirmed the exact target. Keep the Shell's exception
        // for irreversible deletion if the volume cannot recycle this item.
        fFlags: (FOF_ALLOWUNDO | FOF_NO_UI | FOF_WANTNUKEWARNING | FOF_NO_CONNECTED_ELEMENTS)
            as u16,
        ..unsafe { std::mem::zeroed() }
    };
    let code = unsafe { SHFileOperationW(&mut options) };
    if code == 0 && options.fAnyOperationsAborted == 0 && !path.try_exists()? {
        return Ok(());
    }
    let reason = match code {
        0 | 0x75 | 0x4c7 => "回收已取消或未完成",
        5 => "没有足够的权限移除此项目",
        32 | 33 => "项目仍被占用，请退出相关程序后重试",
        0x79 | 0x81 | 0xce => "文件路径过长",
        0x71a => "Windows 回收请求已取消或超时，请重试",
        _ => "Windows 无法完成回收",
    };
    Err(io::Error::other(format!(
        "{reason}（0x{code:X}）\n\n{}",
        path.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdk_version_identifies_installation_not_cached_bundle() {
        let mut app = sample_app(
            "Microsoft .NET SDK 10.0.404 (x64)",
            'C',
            Some(1236277 * 1024),
        );
        app.publisher = "Microsoft Corporation".into();
        app.location = PathBuf::from(r"C:\ProgramData\Package Cache\{123}");
        assert_eq!(sdk_identity(&app), Some(("10.0.404", "x64")));
        assert!(app.install_location().is_none());
        assert!(package_cache(Path::new(
            r"C:\PROGRAMDATA\Package Cache\{123}\setup.exe"
        )));
        assert!(!package_cache(Path::new(
            r"C:\Program Files\dotnet\sdk\10.0.404"
        )));
        app.name = r"Microsoft .NET SDK ..\Other (x64)".into();
        assert!(sdk_identity(&app).is_none());
    }

    #[test]
    fn directory_totals_are_independent_and_never_partial() {
        let root = std::env::temp_dir().join(format!("stele-size-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let empty = root.join("empty");
        let absent = root.join("absent");
        fs::create_dir(&empty).unwrap();
        for i in 1..=24 {
            let child = root.join(i.to_string());
            fs::create_dir(&child).unwrap();
            fs::write(child.join("sample"), vec![1; i]).unwrap();
        }
        let sample = root.join("12");
        let measure = |deadline| {
            directory_sizes(
                [root.as_path(), &sample, &absent, &empty].into_iter(),
                deadline,
                Duration::from_secs(3),
            )
        };
        let sizes = measure(Instant::now() + Duration::from_secs(3));
        let expired = measure(Instant::now());
        for i in 1..=24 {
            let child = root.join(i.to_string());
            fs::remove_file(child.join("sample")).unwrap();
            fs::remove_dir(child).unwrap();
        }
        fs::remove_dir(empty).unwrap();
        fs::remove_dir(root).unwrap();
        assert_eq!(sizes, [Some(300), Some(12), None, None]);
        assert_eq!(expired, [None; 4]);
    }

    #[test]
    fn app_data_review_protects_shared_roots_and_allows_private_subfolders() {
        for root in ["APPDATA", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(std::env::var_os)
        {
            let root = PathBuf::from(root);
            if !root
                .components()
                .any(|c| c.as_os_str().eq_ignore_ascii_case("AppData"))
            {
                continue;
            }
            assert!(protected_folder(&root.join("ExampleApp"), false));
            assert!(!protected_folder(&root.join("ExampleApp"), true));
            for direct in [false, true] {
                assert!(protected_folder(&root, direct));
                assert!(protected_folder(
                    &root.join(r"Microsoft\Windows\Cache"),
                    direct
                ));
                assert!(protected_folder(
                    &root.join(r"Packages\ExampleApp\Data"),
                    direct
                ));
                assert!(!protected_folder(&root.join(r"ExampleApp\Images"), direct));
            }
        }
    }

    #[test]
    fn folder_removal_binds_the_direct_parent_and_refuses_changed_or_shared_targets() {
        for path in [
            r"C:\",
            r"C:\Windows\System32",
            r"C:\Users\Tester\Desktop",
            r"C:\Users\Tester\Downloads",
            r"C:\ProgramData\Shared",
        ] {
            assert!(protected_folder(Path::new(path), true));
            assert!(protected_folder(Path::new(path), false));
        }
        let folder = std::env::current_dir()
            .unwrap()
            .join(format!("stele-folder-review-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let source = folder.join("sample.bin");
        fs::write(&source, b"sample").unwrap();
        use RemovalKind::{Directory, File, Folder};
        assert_eq!(
            Removal::review(&folder, &[], Directory).unwrap().path(),
            folder
        );
        assert!(Removal::review(&source, &[], Directory).is_none());
        let plan = Removal::review(&source, &[], Folder).unwrap();
        let file = Removal::review(&source, &[], File).unwrap();
        assert_eq!(plan.path(), folder);
        assert_eq!(file.path(), source);
        let mut app = sample_app("Demo", 'C', None);
        app.folder = Some(folder.join("nested"));
        assert!(Removal::review(&folder, std::slice::from_ref(&app), Directory).is_none());
        assert!(Removal::review(&source, std::slice::from_ref(&app), Folder).is_none());
        assert!(Removal::review(&source, &[app], File).as_ref() == Some(&file));
        fs::write(&source, b"changed contents").unwrap();
        assert!(Removal::review(&source, &[], Folder).as_ref() != Some(&plan));
        assert!(Removal::review(&source, &[], File).as_ref() != Some(&file));
        fs::remove_file(&source).unwrap();
        assert!(Removal::review(&source, &[], Folder).is_none());
        assert!(Removal::review(&source, &[], File).is_none());
        fs::remove_dir(&folder).unwrap();
        assert!(Removal::review(&folder, &[], Directory).is_none());
    }

    #[test]
    fn installation_keys_allow_packaging_suffixes_but_not_other_products() {
        assert!(registry_key_matches_folder("i4tools9x64", "i4tools9"));
        assert!(registry_key_matches_folder("androwsms", "androws"));
        assert!(!registry_key_matches_folder("i4tools10x64", "i4tools9"));
        assert!(!registry_key_matches_folder("comkylinread", "androws"));
        assert!(!registry_key_matches_folder("appx64", "app"));
    }

    #[test]
    fn install_dates_are_calendar_dates() {
        for value in ["20240121", "2024-01-21", "2024/01/21"] {
            assert_eq!(normalized_date(value).as_deref(), Some("2024-01-21"));
        }
        for value in ["20230229", "2024-13-01", "2024/01-21", "2999-01-01"] {
            assert!(normalized_date(value).is_none());
        }
    }

    #[test]
    fn uninstall_arguments_survive_shell_launch_quoting() {
        let original = ["", "a b", r#"a\"b"#, r"C:\Program Files\Stele\"];
        let parameters = original
            .iter()
            .map(|arg| quote_arg(arg))
            .collect::<Vec<_>>()
            .join(" ");
        let parsed = windows_args(&format!("installer.exe {parameters}"));
        assert_eq!(&parsed[1..], &original);
    }
}
