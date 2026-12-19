//! On-demand breakdown of the yellow part of the volume. No changes to the
//! quick large-file scan and no file contents or executable icons are read.
use super::*;
use std::collections::HashSet;
use std::os::windows::ffi::OsStringExt;
use std::sync::Mutex;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_BOTH_DIR_INFO,
    FILE_LIST_DIRECTORY, FileIdBothDirectoryInfo, GetFileInformationByHandleEx,
};

#[derive(Default)]
pub(super) struct Breakdown {
    pub data: Results,
    pub job: Option<Scan>,
    pub estimate: u64,
}

impl Breakdown {
    pub fn start(letter: char, hwnd: HWND, ui: &Ui, large: Vec<FileInfo>) -> Self {
        let root = PathBuf::from(format!("{letter}:\\"));
        let mut software = HashMap::new();
        let apps = ui.programs.borrow();
        for &index in ui.visible_programs.borrow().iter() {
            let app = &apps[index];
            if app.install_drive == Some(letter)
                && let Some(folder) = &app.folder
            {
                account(&mut software, &root, folder, app.size_bytes.unwrap_or(0));
            }
            for data in app.data_dirs.iter().filter(|d| d.drive == letter) {
                account(&mut software, &root, &data.path, data.bytes);
            }
        }
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let job = Scan {
            rx,
            cancel: stop.clone(),
            late_exclusions: Vec::new(),
        };
        let target = hwnd as usize;
        std::thread::spawn(move || {
            analyze(root, &software, &large, &stop, |data| {
                if tx.send(data).is_ok() {
                    unsafe {
                        PostMessageW(target as HWND, SEARCH_READY, 0, 0);
                    }
                }
            });
        });
        Self {
            job: Some(job),
            estimate: ui.disk.estimate.get(),
            ..Default::default()
        }
    }

    pub fn poll(&mut self) -> Option<bool> {
        let job = self.job.as_ref()?;
        let mut latest = None;
        loop {
            match job.rx.try_recv() {
                Ok(data) => latest = Some(data),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.job.take();
                    if latest.is_none() {
                        return Some(false);
                    }
                    break;
                }
            }
        }
        let data = latest?;
        if data.done {
            self.job.take();
        }
        let changed = self.data.files != data.files;
        self.data = data;
        Some(changed)
    }
}

// Only split known containers. Once a program/project owns a directory,
// everything below it stays together, even a nested "Programs" or "Data".
fn container(relative: &Path) -> bool {
    let key = path_key(relative);
    let parts: Vec<_> = key.split('\\').collect();
    matches!(
        parts.as_slice(),
        [""] | ["program files"
            | "program files (x86)"
            | "programdata"
            | "programs"
            | "program"
            | "tools"
            | "portable"
            | "apps"
            | "software"
            | "软件"
            | "程序"
            | "工具"
            | "应用程序"
            | "应用"
            | "games"
            | "游戏"
            | "users"]
            | [
                "program files" | "program files (x86)",
                "common files" | "windowsapps"
            ]
            | ["users", _]
            | ["users", _, "appdata" | "desktop"]
            | ["users", _, "appdata", "local" | "locallow" | "roaming"]
            | ["users", _, "appdata", "local", "programs" | "packages"]
    )
}

// Roll up the software estimates using the same boundaries as the walk.
// Excluding entire install trees would also hide unreported caches and data.
fn account(software: &mut HashMap<String, u64>, root: &Path, folder: &Path, bytes: u64) {
    let mut group = root.to_owned();
    let mut relative = PathBuf::new();
    for part in folder.components().skip(root.components().count()) {
        relative.push(part);
        group.push(part);
        if !container(&relative) {
            let value = software.entry(path_key(&group)).or_default();
            *value = value.saturating_add(bytes);
            return;
        }
    }
}

pub(in crate::ui) fn loose_files(path: &Path) -> bool {
    container(&path.components().skip(2).collect::<PathBuf>())
}

fn system_folder(path: &Path, windows: &Path, attributes: u32) -> bool {
    if system_path(path, windows, attributes) {
        return true;
    }
    let key = path_key(&path.components().skip(2).collect::<PathBuf>());
    let parts = key.split('\\').collect::<Vec<_>>();
    match parts.as_slice() {
        [
            "$recycle.bin" | "$windows.~bt" | "$windows.~ws" | "windowsapps" | "perflogs",
            ..,
        ]
        | [
            "program files" | "program files (x86)",
            "windowsapps" | "windows defender" | "windows nt",
            ..,
        ]
        | [
            "programdata",
            "microsoft" | "packages" | "package cache",
            ..,
        ]
        | [
            "users",
            _,
            "appdata",
            "local" | "roaming",
            "microsoft" | "connecteddevicesplatform",
            ..,
        ] => true,
        ["users", _, "appdata", "local", "packages", package, ..] => {
            package.starts_with("microsoft.windows.") || package.starts_with("microsoftwindows.")
        }
        _ => false,
    }
}

pub(super) fn name(path: &Path) -> String {
    let Some(name) = path.file_name() else {
        return "根目录散文件".into();
    };
    if loose_files(path) {
        format!("{} / 散文件", name.to_string_lossy())
    } else {
        name.to_string_lossy().into_owned()
    }
}

#[derive(Default)]
struct Totals {
    groups: Vec<FileInfo>,
    visited: usize,
    skipped: usize,
}

impl Totals {
    fn snapshot(&self, done: bool, software: &HashMap<String, u64>) -> Results {
        let mut files = self
            .groups
            .iter()
            .cloned()
            .filter_map(|mut group| {
                if let Some(known) = software.get(&path_key(&group.path)) {
                    group.bytes = group.bytes.saturating_sub(*known);
                }
                (group.bytes > 0).then_some(group)
            })
            .collect::<Vec<_>>();
        files.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        Results {
            files,
            visited: self.visited,
            skipped: self.skipped,
            done,
            truncated: false,
        }
    }
}

fn analyze(
    root: PathBuf,
    software: &HashMap<String, u64>,
    large: &[FileInfo],
    stop: &AtomicBool,
    publish: impl Fn(Results) + Sync,
) {
    let windows = system::system_directory()
        .ok()
        .and_then(|p| p.parent().map(Path::to_owned))
        .unwrap_or_else(|| root.join("Windows"));
    let paths: HashSet<_> = large.iter().map(|f| path_key(&f.path)).collect();
    let ancestors: HashSet<_> = large
        .iter()
        .flat_map(|f| f.path.ancestors().skip(1))
        .map(path_key)
        .collect();
    let totals = Mutex::new((Totals::default(), Instant::now()));
    // File IDs are volume-local. Shard the set so unrelated directories
    // can deduplicate hard links without serializing directory reads.
    let seen: [Mutex<HashSet<i64>>; 64] = std::array::from_fn(|_| Mutex::default());
    for f in large.iter().filter(|f| f.linked) {
        if let Ok(handle) = fs::OpenOptions::new()
            .access_mode(0)
            .read(true)
            .open(&f.path)
        {
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } != 0 {
                let id = ((info.nFileIndexHigh as i64) << 32) | info.nFileIndexLow as i64;
                seen[id as usize % seen.len()].lock().unwrap().insert(id);
            }
        }
    }
    uninstall::walk_directories(
        vec![(root.clone(), None::<usize>, true, 0)],
        stop,
        |(dir, owner, check, attributes), children| {
            let split = owner.is_none() && container(dir.strip_prefix(&root).unwrap_or(&dir));
            let mut bytes = 0u64;
            let mut visited = 0;
            let mut skipped = 0;
            let first = children.len();
            let ok = enumerate(&dir, stop, |attr, id, size, name| {
                if attr & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE) != 0 {
                    skipped += 1;
                    return;
                }
                let directory = attr & FILE_ATTRIBUTE_DIRECTORY != 0;
                let mut check_child = false;
                if directory || check {
                    let path = dir.join(std::ffi::OsString::from_wide(name));
                    if check {
                        let key = path_key(&path);
                        if paths.contains(&key) {
                            return;
                        }
                        check_child = ancestors.contains(&key);
                    }
                    if directory {
                        children.push((path, owner, check_child, attr));
                        return;
                    }
                }
                visited += 1;
                if size > 0
                    && (id == 0 || seen[id as usize % seen.len()].lock().unwrap().insert(id))
                {
                    bytes = bytes.saturating_add(size);
                }
            });
            let mut guard = totals.lock().unwrap();
            let (data, last) = &mut *guard;
            data.visited += visited;
            data.skipped += skipped + usize::from(!ok);
            if !split || bytes != 0 {
                let index = owner.unwrap_or_else(|| {
                    data.groups.push(FileInfo {
                        system: system_folder(&dir, &windows, attributes),
                        path: dir,
                        bytes: 0,
                        linked: false,
                    });
                    data.groups.len() - 1
                });
                data.groups[index].bytes = data.groups[index].bytes.saturating_add(bytes);
                if !split && owner.is_none() {
                    for child in &mut children[first..] {
                        child.1 = Some(index);
                    }
                }
            }
            if last.elapsed() >= Duration::from_millis(220) {
                publish(data.snapshot(false, software));
                *last = Instant::now();
            }
        },
    );
    if !stop.load(Ordering::Relaxed) {
        publish(totals.into_inner().unwrap().0.snapshot(true, software));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguish_system_and_loose_groups_from_normal_directories() {
        let windows = Path::new(r"C:\Windows");
        let private = Path::new(r"D:\Tools\Editor");
        assert!(!system_folder(private, windows, 0));
        assert!(system_folder(private, windows, FILE_ATTRIBUTE_SYSTEM));
        assert!(system_folder(windows, windows, 0));
        assert!(system_folder(
            Path::new(r"C:\Users\Tester\AppData\Local\Microsoft"),
            windows,
            0
        ));
        assert!(loose_files(Path::new(r"D:\Tools")));
        assert!(!loose_files(private));
    }

    #[test]
    fn main_folders_own_descendants_without_counting_apps_or_visible_files() {
        let root = std::env::temp_dir().join(format!(
            "stele-groups-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let program = root.join(r"Program Files\Studio");
        let local = root.join(r"Users\Test\AppData\Local\Editor");
        let ignored = root.join(r"Program Files\Installed");
        let sub = program.join(r"version\bin");
        let cache = local.join(r"cache\images");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&ignored).unwrap();
        let files = [
            program.join("a"),
            sub.join("b"),
            cache.join("c"),
            ignored.join("d"),
            sub.join("e"),
        ];
        for file in &files {
            fs::write(file, [1u8; 65536]).unwrap();
        }
        let alias = program.join("alias");
        let links = fs::hard_link(&files[1], &alias).is_ok();
        let big = FileInfo {
            path: files[4].clone(),
            bytes: 65536,
            system: false,
            linked: false,
        };
        let (tx, rx) = mpsc::channel();
        let mut software = HashMap::new();
        account(&mut software, &root, &ignored, 65536);
        account(&mut software, &root, &sub, 32768);
        analyze(
            root.clone(),
            &software,
            &[big],
            &AtomicBool::new(false),
            |data| tx.send(data).unwrap(),
        );
        let result = rx.try_iter().last().unwrap();
        if links {
            fs::remove_file(alias).unwrap();
        }
        for file in files {
            fs::remove_file(file).unwrap();
        }
        for leaf in [&sub, &cache, &root.join(r"Program Files\Installed")] {
            for p in leaf.ancestors().take_while(|p| p != &root) {
                let _ = fs::remove_dir(p);
            }
        }
        fs::remove_dir(root).unwrap();
        assert_eq!(result.skipped, 0);
        assert_eq!(result.files.len(), 2);
        assert_eq!(result.files[0].path, program);
        assert_eq!(result.files[1].path, local);
        assert!(result.files[1].bytes > 0);
        assert_eq!(result.files[0].bytes + 32768, 2 * result.files[1].bytes);
        assert_eq!(name(&program), "Studio");
        assert_eq!(name(&local), "Editor");
    }
}

// The directory record supplies both the file ID and allocated size without
// opening each file. An aligned scratch buffer is reused by each worker.
fn enumerate(dir: &Path, stop: &AtomicBool, mut visit: impl FnMut(u32, i64, u64, &[u16])) -> bool {
    thread_local! { static BUFFER: RefCell<Vec<u64>> = RefCell::new(vec![0; 4096]); }
    let Ok(handle) = fs::OpenOptions::new()
        .read(true)
        .access_mode(FILE_LIST_DIRECTORY)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
    else {
        return false;
    };
    BUFFER.with_borrow_mut(|buffer| {
        let capacity = std::mem::size_of_val(buffer.as_slice());
        let mut first = true;
        while !stop.load(Ordering::Relaxed) {
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    handle.as_raw_handle(),
                    FileIdBothDirectoryInfo,
                    buffer.as_mut_ptr().cast(),
                    capacity as u32,
                )
            };
            if ok == 0 {
                if unsafe { GetLastError() } == ERROR_NO_MORE_FILES {
                    return true;
                }
                if !first {
                    return false;
                }
                // Some volumes do not support file ID directory queries.
                use std::os::windows::ffi::OsStrExt;
                let Ok(entries) = fs::read_dir(dir) else {
                    return false;
                };
                for entry in entries {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(entry) = entry else { return false };
                    let Ok(meta) = entry.metadata() else {
                        return false;
                    };
                    let name = entry.file_name().encode_wide().collect::<Vec<_>>();
                    visit(meta.file_attributes(), 0, meta.len(), &name);
                }
                return true;
            }
            first = false;
            let mut offset = 0usize;
            loop {
                if offset % 8 != 0 || offset + size_of::<FILE_ID_BOTH_DIR_INFO>() > capacity {
                    return false;
                }
                // The record starts on a DWORDLONG boundary and its variable
                // UTF-16 name must fit inside the same buffer.
                let ptr = unsafe { buffer.as_ptr().cast::<u8>().add(offset) };
                let record = unsafe { &*ptr.cast::<FILE_ID_BOTH_DIR_INFO>() };
                let start = std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
                let bytes = record.FileNameLength as usize;
                if bytes % 2 != 0 || offset + start + bytes > capacity {
                    return false;
                }
                let name =
                    unsafe { std::slice::from_raw_parts(ptr.add(start).cast::<u16>(), bytes / 2) };
                if !matches!(name, [46] | [46, 46]) {
                    let size = record.AllocationSize.max(0) as u64;
                    visit(record.FileAttributes, record.FileId, size, name);
                }
                if record.NextEntryOffset == 0 {
                    break;
                }
                offset += record.NextEntryOffset as usize;
            }
        }
        true
    })
}
