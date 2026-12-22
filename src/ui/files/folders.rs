//! Group disk usage not already attributed to applications or individual large files.
use super::*;
use std::collections::HashSet;
use std::os::windows::ffi::OsStringExt;
use std::sync::{Mutex, OnceLock, atomic::AtomicU16};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_BOTH_DIR_INFO,
    FILE_LIST_DIRECTORY, FileIdBothDirectoryInfo, GetFileInformationByHandleEx,
};

pub(super) struct Breakdown {
    pub files: Vec<FileInfo>,
    pub estimate: u64,
}

// Store raw disk allocation separately from displayed logical file lengths.
// App metadata and the top-file cutoff can both change after the walk.
#[derive(Clone, Default)]
pub(super) struct Groups {
    folders: Vec<FileInfo>,
    allocations: HashMap<PathBuf, (usize, u64)>,
}

impl Groups {
    // Allocation owners are stable indices. Empty a removed group in place
    // so that other large files can still be deducted from the right folder.
    pub(super) fn remove(&mut self, path: &Path, file: Option<&FileInfo>, portable: Option<u64>) {
        let mut removed_group = false;
        for group in &mut self.folders {
            if group.path.starts_with(path) {
                group.logical = 0;
                group.bytes = 0;
                removed_group = true;
            }
        }
        if !removed_group {
            // A displayed file can have a different allocation owner when
            // it is hard-linked. Its length belongs to its own path only.
            if let Some(group) = self
                .folders
                .iter_mut()
                .filter(|g| path.starts_with(&g.path))
                .max_by_key(|g| g.path.components().count())
            {
                if let Some(file) = file {
                    group.logical = group.logical.saturating_sub(file.logical);
                } else if let Some(size) = portable {
                    group.logical = group.logical.saturating_sub(size);
                    group.bytes = group.bytes.saturating_sub(size);
                }
            }
            if let Some(&(owner, allocated)) = self.allocations.get(path)
                && !file.is_some_and(|f| f.linked && !path.starts_with(&self.folders[owner].path))
            {
                let group = &mut self.folders[owner];
                group.bytes = group.bytes.saturating_sub(allocated);
            }
        }
        self.allocations.retain(|p, _| !p.starts_with(path));
    }

    pub fn breakdown(&self, letter: char, ui: &Ui, large: &[FileInfo]) -> Breakdown {
        let root = PathBuf::from(format!("{letter}:\\"));
        let mut software = HashMap::new();
        let apps = ui.programs.borrow();
        for app in apps.iter() {
            if app.install_drive == Some(letter)
                && let Some(folder) = &app.folder
            {
                account(&mut software, &root, folder, app.size_bytes.unwrap_or(0));
            }
            for data in app.data_dirs.iter().filter(|d| d.drive == letter) {
                account(&mut software, &root, &data.path, data.bytes);
            }
        }
        Breakdown {
            files: self.remaining(&software, large),
            estimate: ui.disk.drive_estimate.get(),
        }
    }

    fn remaining(&self, software: &HashMap<String, u64>, large: &[FileInfo]) -> Vec<FileInfo> {
        let mut folders = self.folders.clone();
        for file in large {
            if let Some(&(owner, bytes)) = self.allocations.get(&file.path) {
                folders[owner].bytes = folders[owner].bytes.saturating_sub(bytes);
            }
        }
        folders.retain_mut(|group| {
            if let Some(known) = software.get(&path_key(&group.path)) {
                group.bytes = group.bytes.saturating_sub(*known);
            }
            group.bytes != 0
        });
        folders.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        folders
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
    if system::is_recycle_bin(path) {
        return "回收站".into();
    }
    if loose_files(path) {
        format!("{} / 散文件", name.to_string_lossy())
    } else {
        name.to_string_lossy().into_owned()
    }
}

#[derive(Clone, Copy)]
enum Search {
    Check,
    Include,
    App,
}

// A hard link may be visited first under an excluded application. Charge
// its allocation once, but allow the first eligible name to appear in the list.
struct Allocation {
    owner: usize,
    bytes: u64,
    listed: bool,
}

#[derive(Default)]
struct Totals {
    results: Results,
    groups: Groups,
    large: HashMap<i64, Allocation>,
    // Parallel to results.files only during the walk, bounded by CANDIDATES.
    ranked_ids: Vec<i64>,
}

impl Totals {
    fn candidate(&mut self, id: i64, owner: usize, allocated: u64, file: Option<FileInfo>) {
        let mut unique = true;
        let mut local = Allocation {
            owner,
            bytes: allocated,
            listed: false,
        };
        let charge = if id == 0 {
            &mut local
        } else {
            self.large
                .entry(id)
                .and_modify(|_| unique = false)
                .or_insert(local)
        };
        if unique {
            let group = &mut self.groups.folders[owner];
            group.bytes = group.bytes.saturating_add(allocated);
        }
        // Seeing a second name in the walk is enough to mark a hard link.
        // Either name can be inside an excluded application.
        let items = &mut self.results.files;
        if charge.listed {
            if let Some(i) = self.ranked_ids.iter().position(|&listed| listed == id) {
                items[i].linked = true;
            }
            return;
        }
        let Some(mut file) = file else { return };
        charge.listed = true;
        file.linked |= !unique;
        let (owner, allocated) = (charge.owner, charge.bytes);
        let i = items.partition_point(|item| {
            item.bytes > file.bytes || item.bytes == file.bytes && item.path <= file.path
        });
        if i == CANDIDATES {
            self.results.truncated = true;
            return;
        }
        self.ranked_ids.insert(i, id);
        self.groups
            .allocations
            .insert(file.path.clone(), (owner, allocated));
        items.insert(i, file);
        if items.len() > CANDIDATES {
            self.results.truncated = true;
            self.ranked_ids.pop();
            let removed = items.pop().unwrap();
            self.groups.allocations.remove(&removed.path);
        }
    }
}

fn large_file(
    path: PathBuf,
    windows: &Path,
    attr: u32,
    logical: u64,
    id: &mut i64,
    minimum: u64,
) -> Option<FileInfo> {
    let mut bytes = logical;
    if attr & (FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_SPARSE_FILE) != 0 {
        use std::os::windows::ffi::OsStrExt;
        let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut high = 0;
        let low = unsafe { GetCompressedFileSizeW(name.as_ptr(), &mut high) };
        if low == u32::MAX {
            return None;
        }
        bytes = (u64::from(high) << 32) | u64::from(low);
        if bytes < minimum {
            return None;
        }
    }
    let mut linked = false;
    // Only filesystems without directory IDs need another handle for link identity.
    if *id == 0
        && let Ok(handle) = fs::OpenOptions::new().access_mode(0).read(true).open(&path)
    {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } != 0 {
            linked = info.nNumberOfLinks > 1;
            if linked {
                *id = ((info.nFileIndexHigh as i64) << 32) | info.nFileIndexLow as i64;
            }
        }
    }
    Some(FileInfo {
        system: system_path(&path, windows, attr),
        path,
        bytes,
        logical,
        linked,
    })
}

// NTFS file IDs usually have a dense record number in the low 48 bits.
// Allocate pages only for populated ranges and keep the complete sequence.
// Unusual IDs and reused slots go through an exact set, never a lossy bitmap.
#[derive(Default)]
struct SeenFiles {
    pages: Vec<OnceLock<Box<[AtomicU16; 4096]>>>,
    overflow: [Mutex<HashSet<i64>>; 32],
}

impl SeenFiles {
    fn new() -> Self {
        Self {
            pages: (0..1024).map(|_| OnceLock::new()).collect(),
            ..Self::default()
        }
    }

    fn insert(&self, id: i64) -> bool {
        let index = id as u64 & 0x0000_ffff_ffff_ffff;
        let sequence = (id as u64 >> 48) as u16;
        if sequence != 0
            && let Ok(index) = usize::try_from(index)
            && let Some(page) = self.pages.get(index / 4096)
        {
            let slots = page.get_or_init(|| Box::new([const { AtomicU16::new(0) }; 4096]));
            match slots[index % 4096].compare_exchange(
                0,
                sequence,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(value) if value == sequence => return false,
                _ => {}
            }
        }
        id == 0
            || self.overflow[index as usize % self.overflow.len()]
                .lock()
                .unwrap()
                .insert(id)
    }
}

pub(super) fn scan(
    root: PathBuf,
    exclude: Vec<PathBuf>,
    stop: Arc<AtomicBool>,
    send: mpsc::Sender<Results>,
    minimum: u64,
    notify: Option<impl Fn() + Sync>,
) {
    let windows = system::system_directory()
        .ok()
        .and_then(|p| p.parent().map(Path::to_owned))
        .unwrap_or_else(|| root.join("Windows"));
    let excluded: HashSet<_> = exclude.iter().map(|p| path_key(p)).collect();
    let ancestors: HashSet<_> = exclude
        .iter()
        .flat_map(|p| p.ancestors().skip(1))
        .map(path_key)
        .collect();
    let totals = Mutex::new((Totals::default(), Instant::now(), false));
    let seen = SeenFiles::new();
    uninstall::walk_directories(
        true,
        vec![(root.clone(), None::<usize>, Search::Check, 0)],
        &stop,
        |(dir, parent, search, attributes), children| {
            let split = parent.is_none() && container(dir.strip_prefix(&root).unwrap_or(&dir));
            let owner = parent.unwrap_or_else(|| {
                let group = FileInfo {
                    system: system_folder(&dir, &windows, attributes),
                    path: dir.clone(),
                    bytes: 0,
                    logical: 0,
                    linked: false,
                };
                let mut guard = totals.lock().unwrap();
                let folders = &mut guard.0.groups.folders;
                folders.push(group);
                folders.len() - 1
            });
            let mut bytes = 0u64;
            let mut logical_sum = 0u64;
            let mut visited = 0;
            let mut skipped = 0;
            let ok = enumerate(&dir, &stop, |attr, mut id, size, logical, name| {
                if attr & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE) != 0 {
                    skipped += 1;
                    return;
                }
                let path = || dir.join(std::ffi::OsString::from_wide(name));
                if attr & FILE_ATTRIBUTE_DIRECTORY != 0 {
                    let path = path();
                    if dir == root
                        && path
                            .file_name()
                            .is_some_and(|n| n.eq_ignore_ascii_case("$Recycle.Bin"))
                    {
                        return;
                    }
                    let next = match search {
                        Search::Check => {
                            let key = path_key(&path);
                            if excluded.contains(&key) {
                                Search::App
                            } else if ancestors.contains(&key) {
                                Search::Check
                            } else {
                                Search::Include
                            }
                        }
                        other => other,
                    };
                    children.push((path, (!split).then_some(owner), next, attr));
                    return;
                }
                visited += 1;
                // Explorer's Size counts every directory entry, including hard
                // links and files that get their own tile in the overview.
                logical_sum = logical_sum.saturating_add(logical);
                if logical >= minimum {
                    let file = if matches!(search, Search::App) {
                        None
                    } else {
                        large_file(path(), &windows, attr, logical, &mut id, minimum)
                    };
                    totals.lock().unwrap().0.candidate(id, owner, size, file);
                } else if size > 0 && seen.insert(id) {
                    bytes = bytes.saturating_add(size);
                }
            });
            let mut guard = totals.lock().unwrap();
            let (data, last, shown) = &mut *guard;
            let group = &mut data.groups.folders[owner];
            group.bytes = group.bytes.saturating_add(bytes);
            group.logical = group.logical.saturating_add(logical_sum);
            data.results.visited += visited;
            data.results.skipped += skipped + usize::from(!ok);
            let Some(notify) = &notify else { return };
            // Let the initial capacity map paint before rebinding the list.
            let elapsed = last.elapsed();
            if elapsed >= Duration::from_millis(300)
                || (!*shown
                    && !data.results.files.is_empty()
                    && elapsed >= Duration::from_millis(120))
            {
                if send.send(data.results.clone()).is_err() {
                    stop.store(true, Ordering::Relaxed);
                } else {
                    notify();
                }
                *last = Instant::now();
                *shown = !data.results.files.is_empty();
            }
        },
    );
    if !stop.load(Ordering::Relaxed) {
        let mut data = totals.into_inner().unwrap().0;
        data.results.done = true;
        data.results.groups = Some(Arc::new(data.groups));
        let _ = send.send(data.results);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_ids_preserve_sequences_overflow_and_missing_ids() {
        let seen = SeenFiles::new();
        assert!(seen.insert(0) && seen.insert(0));
        let ids = [
            1_i64 << 48 | 7,
            2_i64 << 48 | 7,
            7,
            -1,
            1_i64 << 48 | 1 << 44 | 7,
            1_i64 << 48 | 4095,
            1_i64 << 48 | 4096,
        ];
        std::thread::scope(|scope| {
            let jobs: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| ids.map(|id| seen.insert(id))))
                .collect();
            let mut counts = [0; 7];
            for job in jobs {
                for (count, first) in counts.iter_mut().zip(job.join().unwrap()) {
                    *count += usize::from(first);
                }
            }
            assert_eq!(counts, [1; 7]);
        });
    }

    #[test]
    fn directory_batches_reach_the_last_record_without_duplicates() {
        let root = std::env::temp_dir().join(format!(
            "stele-batches-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let names: Vec<_> = (0..360)
            .map(|i| format!("文件-{i:04}-mixed-name.bin"))
            .collect();
        for name in &names {
            fs::File::create(root.join(name)).unwrap();
        }
        let mut found = Vec::new();
        let ok = enumerate(&root, &AtomicBool::new(false), |_, _, _, _, name| {
            found.push(String::from_utf16(name).unwrap());
        });
        for name in &names {
            fs::remove_file(root.join(name)).unwrap();
        }
        fs::remove_dir(&root).unwrap();
        found.sort_unstable();
        assert!(ok);
        assert_eq!(found, names);
    }

    fn item(name: &str, bytes: u64) -> FileInfo {
        FileInfo {
            path: PathBuf::from(name),
            bytes,
            logical: bytes,
            system: false,
            linked: false,
        }
    }

    #[test]
    fn removing_a_file_then_its_folder_keeps_sibling_totals() {
        let mut totals = Totals::default();
        totals.groups.folders = vec![item(r"C:\Data", 50), item(r"C:\Data2", 60)];
        totals.candidate(1, 0, 4096, Some(item(r"C:\Data\big", 3000)));
        totals.candidate(2, 0, 8192, Some(item(r"C:\Data\more", 6000)));
        totals.candidate(3, 1, 4096, Some(item(r"C:\Data2\keep", 3500)));
        totals.groups.folders[0].logical += 9000;
        totals.groups.folders[1].logical += 3500;
        let mut data = totals.results;
        data.groups = Some(Arc::new(totals.groups));
        data.remove(Path::new(r"C:\Data\big"), None);
        let remaining = data
            .groups
            .as_ref()
            .unwrap()
            .remaining(&HashMap::new(), data.visible());
        assert_eq!((remaining[1].bytes, remaining[1].logical), (50, 6050));
        data.remove(Path::new(r"C:\Data"), None);
        let groups = data.groups.as_ref().unwrap();
        let remaining = groups.remaining(&HashMap::new(), data.visible());
        assert_eq!(remaining.len(), 1);
        assert_eq!((remaining[0].bytes, remaining[0].logical), (60, 3560));
        assert_eq!(groups.allocations.len(), 1);
        assert_eq!(data.files.len(), 1);
        assert_eq!(data.files[0].path, Path::new(r"C:\Data2\keep"));
    }

    #[test]
    fn allocation_follows_the_first_link_even_if_an_app_owns_it() {
        let mut totals = Totals::default();
        totals.groups.folders = vec![item("App", 30), item("Downloads", 12)];
        // Stored size differs from the displayed length. The excluded name
        // arrives first, then two eligible names point at the same file.
        totals.candidate(42, 0, 4096, None);
        totals.candidate(42, 1, 4096, Some(item("Downloads/a", 3000)));
        assert!(totals.results.files[0].linked);
        totals.candidate(42, 1, 4096, Some(item("Downloads/b", 3000)));
        assert_eq!(totals.results.files.len(), 1);
        let remaining = totals
            .groups
            .remaining(&HashMap::new(), totals.results.visible());
        assert_eq!(
            remaining.iter().map(|f| f.bytes).collect::<Vec<_>>(),
            [30, 12]
        );
        let restored = totals.groups.remaining(&HashMap::new(), &[]);
        assert_eq!(restored[0].bytes, 4126);
    }

    #[test]
    fn excluded_alias_after_a_visible_name_marks_the_original_link() {
        let mut totals = Totals::default();
        totals.groups.folders = vec![item("Data", 0), item("App", 0)];
        totals.candidate(7, 0, 4096, Some(item("Data/file", 1000)));
        assert!(!totals.results.files[0].linked);
        totals.candidate(7, 1, 4096, None);
        assert!(totals.results.files[0].linked);
        assert_eq!(totals.groups.folders[0].bytes, 4096);
        assert_eq!(totals.groups.folders[1].bytes, 0);
    }

    #[test]
    fn only_visible_candidates_are_deducted_after_a_late_exclusion() {
        let mut totals = Totals::default();
        totals.groups.folders.push(item("Data", 0));
        for i in 0..=CANDIDATES {
            let file = item(&format!(r"C:\{i}\file.bin"), i as u64 + 1);
            totals.candidate(i as i64 + 1, 0, 4096, Some(file));
        }
        assert_eq!(totals.groups.allocations.len(), CANDIDATES);
        assert_eq!(totals.ranked_ids.len(), CANDIDATES);
        totals.candidate(1, 0, 4096, None); // already evicted
        assert!(totals.results.files.iter().all(|f| !f.linked));
        totals.candidate(2, 0, 4096, None);
        assert!(totals.results.files.last().unwrap().linked);
        let before = totals
            .groups
            .remaining(&HashMap::new(), totals.results.visible());
        assert_eq!(before[0].bytes, (CANDIDATES + 1 - LIMIT) as u64 * 4096);
        assert!(totals.results.restrict(&[format!("c:\\{CANDIDATES}\\")]));
        let after = totals
            .groups
            .remaining(&HashMap::new(), totals.results.visible());
        assert_eq!(after[0].bytes, before[0].bytes);
    }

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
            logical: 65536,
            system: false,
            linked: false,
        };
        let (tx, rx) = mpsc::channel();
        let mut software = HashMap::new();
        account(&mut software, &root, &ignored, 65536);
        account(&mut software, &root, &sub, 32768);
        scan(
            root.clone(),
            vec![ignored.clone()],
            Arc::new(AtomicBool::new(false)),
            tx,
            65536,
            None::<fn()>,
        );
        let result = rx.try_iter().last().unwrap();
        assert_eq!(result.files.len(), 4);
        assert!(result.files.iter().all(|f| !f.path.starts_with(&ignored)));
        let groups = result.groups.as_ref().unwrap();
        let remaining = groups.remaining(&software, &[big]);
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
        assert_eq!(remaining.len(), 2);
        assert_eq!(remaining[0].path, program);
        assert_eq!(remaining[0].logical, (3 + u64::from(links)) * 65536);
        assert_eq!(remaining[1].logical, 65536);
        assert_eq!(remaining[1].path, local);
        assert!(remaining[1].bytes > 0);
        assert_eq!(remaining[0].bytes + 32768, 2 * remaining[1].bytes);
        assert_eq!(name(&program), "Studio");
        assert_eq!(name(&local), "Editor");
    }
}

// The directory record supplies both the file ID and allocated size without
// opening each file. An aligned scratch buffer is reused by each worker.
fn enumerate(
    dir: &Path,
    stop: &AtomicBool,
    mut visit: impl FnMut(u32, i64, u64, u64, &[u16]),
) -> bool {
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
        // Most directories have only a few records. Grow the next request
        // only for a nearly full batch, and always query through EOF.
        let full = std::mem::size_of_val(buffer.as_slice());
        let mut capacity = 8192;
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
                    visit(meta.file_attributes(), 0, meta.len(), meta.len(), &name);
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
                    visit(
                        record.FileAttributes,
                        record.FileId,
                        size,
                        record.EndOfFile.max(0) as u64,
                        name,
                    );
                }
                if record.NextEntryOffset == 0 {
                    capacity = if offset + start + bytes + 1024 >= capacity {
                        full
                    } else {
                        4096
                    };
                    break;
                }
                offset += record.NextEntryOffset as usize;
            }
        }
        true
    })
}
