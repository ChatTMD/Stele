//! Additional usage is read-only accounting. It must never provide uninstall targets.
use super::*;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Directory {
    pub path: PathBuf,
    pub drive: char,
    pub bytes: u64,
}

impl App {
    // None requests the combined list total. A disk map always requests one drive.
    pub fn bytes_on(&self, drive: Option<char>) -> Option<u64> {
        let base = self
            .size_bytes
            .filter(|_| drive.is_none() || drive == self.install_drive);
        self.data_dirs
            .iter()
            .filter(|d| drive.is_none_or(|letter| letter == d.drive))
            .fold(base, |sum, d| {
                Some(sum.unwrap_or(0).saturating_add(d.bytes))
            })
    }
    pub fn directories_on(&self, drive: char) -> impl Iterator<Item = &PathBuf> {
        self.folder
            .iter()
            .filter(move |_| self.install_drive == Some(drive))
            .chain(
                self.data_dirs
                    .iter()
                    .filter(move |d| d.drive == drive)
                    .map(|d| &d.path),
            )
    }
}

fn history(key: &Key) -> Vec<PathBuf> {
    let mut buf = vec![0u16; 32768];
    let mut len = (buf.len() * 2) as u32;
    let mut kind = 0;
    let code = unsafe {
        RegQueryValueExW(
            key.0,
            wide("oldCustomDraftPathList").as_ptr(),
            null(),
            &mut kind,
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if code != ERROR_SUCCESS || kind != REG_MULTI_SZ {
        return vec![];
    }
    buf[..len as usize / 2]
        .split(|c| *c == 0)
        .filter(|s| !s.is_empty())
        .filter_map(|s| String::from_utf16(s).ok().map(PathBuf::from))
        .collect()
}

fn config_paths(text: &str) -> impl Iterator<Item = PathBuf> + '_ {
    text.lines().filter_map(|line| {
        let (key, path) = line.split_once('=')?;
        matches!(
            key.trim(),
            "currentCustomDraftPath"
                | "currentCachePath"
                | "prerenderCacheLocation"
                | "customMaterialPath"
                | "customPresetPath"
                | "agencyFileLocation"
                | "remuxFileLocation"
        )
        .then(|| PathBuf::from(path.trim().trim_matches('"').replace(r"\\", r"\")))
    })
}

fn capcut_dirs(product: &str, catalog: &mut portable::Catalog) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let user = PathBuf::from(local).join(product).join("User Data");
        let config = user.join("Config");
        if local_directory(&config, 2) {
            catalog.watch_config(&config);
            let file = config.join("globalSetting");
            if fs::symlink_metadata(&file).is_ok_and(|m| {
                m.is_file() && m.len() < 1024 * 1024 && m.file_attributes() & REPARSE_POINT == 0
            }) && let Ok(text) = fs::read_to_string(file)
            {
                dirs.extend(config_paths(&text));
            }
        }
        for child in [
            "Projects",
            "Cache",
            "Download",
            "Resources",
            "Presets",
            "EMaterial",
            "Cloud files",
        ] {
            dirs.push(user.join(child));
        }
    }
    let history_path = format!(r"Software\Bytedance\{product}\GlobalSettings\History");
    catalog.watch_history(&history_path);
    if let Some(key) = open_key(HKEY_CURRENT_USER, &history_path, KEY_QUERY_VALUE) {
        dirs.push(PathBuf::from(key.text("currentCustomDraftPath")));
        dirs.extend(history(&key));
    }
    dirs
}

fn candidates(app: &App, catalog: &mut portable::Catalog) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let name = app.name.trim();
    if name.contains(['\\', '/', ':']) || name.is_empty() || name.starts_with('.') {
        return dirs;
    }
    if name.eq_ignore_ascii_case("CapCut") || app.id.key.eq_ignore_ascii_case("CapCut") {
        dirs.extend(capcut_dirs("CapCut", catalog));
    } else if matches!(name, "剪映专业版" | "JianyingPro") {
        dirs.extend(capcut_dirs("JianyingPro", catalog));
    }
    for root in ["LOCALAPPDATA", "APPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
    {
        let home = PathBuf::from(root).join(name);
        if !home.is_dir() {
            continue;
        }
        for child in [
            "Cache",
            "Code Cache",
            "GPUCache",
            "Drafts",
            r"User Data\Cache",
        ] {
            dirs.push(home.join(child));
        }
    }
    for subkey in [
        format!(r"Software\{name}"),
        format!(r"Software\{}\{name}", app.publisher),
    ] {
        if let Some(key) = open_key(HKEY_CURRENT_USER, &subkey, KEY_QUERY_VALUE) {
            for field in ["CachePath", "CacheDir", "DraftPath", "DraftDir"] {
                let path = key.text(field);
                if !path.is_empty() {
                    dirs.push(PathBuf::from(path));
                }
            }
        }
    }
    dirs
}

fn overlaps(a: &Path, b: &Path) -> bool {
    within(a, b) || within(b, a)
}

fn eligible(path: &Path) -> bool {
    let dedicated = path.file_name().is_some_and(|name| {
        matches!(
            name.to_string_lossy().to_ascii_lowercase().as_str(),
            "capcut drafts"
                | "capcut materials"
                | "jianyingpro prerender"
                | "jianyingpro presets"
                | "capcut cache"
        )
    });
    let depth = if dedicated { 1 } else { 2 };
    path.components().count() >= depth + 2
        && is_fixed_disk(path)
        && !path.file_name().is_some_and(|name| {
            matches!(
                name.to_string_lossy().to_ascii_lowercase().as_str(),
                "users"
                    | "desktop"
                    | "downloads"
                    | "documents"
                    | "videos"
                    | "pictures"
                    | "appdata"
                    | "local"
                    | "roaming"
                    | "program files"
                    | "programdata"
            )
        })
        && ![
            "USERPROFILE",
            "PUBLIC",
            "LOCALAPPDATA",
            "APPDATA",
            "SystemRoot",
        ]
        .into_iter()
        .filter_map(std::env::var_os)
        .any(|base| within(Path::new(&base), path))
        && local_directory(path, depth)
}

// A refresh triggered by one application must not walk all other caches.
// Never carry measurements across a missing notification or replacement root.
#[derive(Clone, Default)]
pub(crate) struct SizeCache(HashMap<PathBuf, Measurement>);

#[derive(Clone)]
struct Measurement {
    watch: Arc<portable::Watch>,
    identity: Option<(u32, u64)>,
    bytes: Option<u64>,
}

fn directory_id(path: &Path) -> Option<(u32, u64)> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::*;
    let dir = fs::OpenOptions::new()
        .read(true)
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(dir.as_raw_handle(), &mut info) } == 0
        || info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
            != FILE_ATTRIBUTE_DIRECTORY
    {
        return None;
    }
    let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    (index != 0).then_some((info.dwVolumeSerialNumber, index))
}

impl SizeCache {
    pub(super) fn changed(&self) -> bool {
        self.0.values().any(|entry| entry.watch.changed())
    }

    fn measure(&mut self, paths: &[&Path], previous: &Self, budget: Duration) -> Vec<Option<u64>> {
        let mut results = vec![None; paths.len()];
        let mut pending = Vec::new();
        for (i, &path) in paths.iter().enumerate() {
            // Arm this worker's watch before consulting the previous one, so
            // changes during handover still trigger a subsequent refresh.
            if let Some(watch) = portable::watch_data(path, true) {
                let identity = directory_id(path);
                let bytes = previous
                    .0
                    .get(path)
                    .filter(|old| {
                        identity.is_some() && identity == old.identity && !old.watch.changed()
                    })
                    .and_then(|old| old.bytes);
                self.0.insert(
                    path.to_owned(),
                    Measurement {
                        watch: Arc::new(watch),
                        identity,
                        bytes,
                    },
                );
                results[i] = bytes;
            }
            if results[i].is_none() {
                pending.push(i);
            }
        }
        let sizes = directory_sizes(
            pending.iter().map(|&i| paths[i]),
            Instant::now() + budget,
            budget,
        );
        for (i, size) in pending.into_iter().zip(sizes) {
            results[i] = size;
            if let Some(entry) = self.0.get_mut(paths[i]) {
                entry.bytes = size;
            }
        }
        results
    }
}

pub(crate) fn populate(apps: &[App], catalog: &mut portable::Catalog, previous: &SizeCache) {
    let mut paths = HashMap::<Id, Vec<PathBuf>>::new();
    for app in apps.iter().filter(|a| !a.portable()) {
        let mut candidates = candidates(app, catalog);
        candidates.sort_by_key(|p| p.components().count());
        let mut unique = Vec::<PathBuf>::new();
        for path in candidates {
            if !eligible(&path)
                || unique.iter().any(|p| within(&path, p))
                || apps
                    .iter()
                    .filter(|a| !a.portable())
                    .chain(catalog.apps.iter())
                    .filter_map(|a| a.folder.as_deref())
                    .any(|p| overlaps(p, &path))
            {
                continue;
            }
            unique.push(path);
        }
        if !unique.is_empty() {
            paths.insert(app.id.clone(), unique);
        }
    }
    let mut jobs = Vec::new();
    for (id, dirs) in &paths {
        for dir in dirs {
            if paths
                .iter()
                .any(|(other, list)| other != id && list.iter().any(|p| overlaps(dir, p)))
            {
                continue;
            }
            jobs.push((id, dir));
        }
    }
    let dirs: Vec<_> = jobs.iter().map(|(_, path)| path.as_path()).collect();
    let sizes = catalog
        .sizes
        .measure(&dirs, previous, Duration::from_secs(8));
    for ((id, path), size) in jobs.into_iter().zip(sizes) {
        if let Some(bytes) = size {
            catalog.data.entry(id.clone()).or_default().push(Directory {
                path: path.clone(),
                drive: disk_letter(path).unwrap(),
                bytes,
            });
        }
    }
    for entries in catalog.data.values_mut() {
        entries.sort_by(|a, b| a.path.cmp(&b.path));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cached_sizes_require_live_watches_and_matching_directories() {
        let root = std::env::temp_dir().join(format!(
            "stele-size-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let a = root.join("a");
        let b = root.join("b");
        let nested = a.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir(&b).unwrap();
        fs::write(nested.join("x"), [0; 35]).unwrap();
        fs::write(b.join("y"), [0; 91]).unwrap();
        {
            let paths = [a.as_path(), b.as_path()];
            let mut original = SizeCache::default();
            let budget = Duration::from_secs(2);
            let expected = [Some(35), Some(91)];
            assert_eq!(
                original.measure(&paths, &SizeCache::default(), budget),
                expected
            );
            // A zero deadline cannot produce a fresh measurement.
            let mut unchanged = SizeCache::default();
            assert_eq!(
                unchanged.measure(&paths, &original, Duration::ZERO),
                expected
            );
            fs::write(nested.join("extra"), [0; 19]).unwrap();
            for _ in 0..100 {
                if unchanged.changed() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(unchanged.changed());
            assert_eq!(
                SizeCache::default().measure(&paths, &unchanged, Duration::ZERO),
                [None, Some(91)]
            );
            let mut refreshed = SizeCache::default();
            assert_eq!(
                refreshed.measure(&paths, &unchanged, budget),
                [Some(54), Some(91)]
            );
            // A replaced directory or a missing watch must force a fresh count.
            refreshed.0.get_mut(&a).unwrap().identity = directory_id(&b);
            refreshed.0.remove(&b);
            assert_eq!(
                SizeCache::default().measure(&paths, &refreshed, Duration::ZERO),
                [None, None]
            );
        }
        fs::remove_file(nested.join("extra")).unwrap();
        fs::remove_file(nested.join("x")).unwrap();
        fs::remove_file(b.join("y")).unwrap();
        for path in [nested, a, b, root] {
            fs::remove_dir(path).unwrap();
        }
    }

    #[test]
    fn totals_do_not_cross_drive_boundaries() {
        let mut app = sample_app("Demo", 'D', Some(100));
        let paths:Vec<_>=config_paths("currentCustomDraftPath=F:\\\\Demo\\\\Drafts\ncurrentCachePath=D:\\\\Demo\\\\Cache\nscreenRecordLocation=C:\\\\Videos\n").collect();
        assert_eq!(
            paths,
            [
                PathBuf::from(r"F:\Demo\Drafts"),
                PathBuf::from(r"D:\Demo\Cache")
            ]
        );
        assert!(overlaps(&paths[0], Path::new(r"f:\demo\drafts\child")));
        assert!(!overlaps(&paths[0], Path::new(r"F:\Demo\Drafts2")));
        app.data_dirs = paths
            .into_iter()
            .enumerate()
            .map(|(i, path)| Directory {
                drive: disk_letter(&path).unwrap(),
                path,
                bytes: 10 + i as u64,
            })
            .collect();
        assert_eq!(app.bytes_on(None), Some(121));
        assert_eq!(app.bytes_on(Some('D')), Some(111));
        assert_eq!(app.bytes_on(Some('F')), Some(10));
        assert_eq!(app.bytes_on(Some('C')), None);
        assert_eq!(app.directories_on('F').count(), 1);
        assert!(force_paths(&app, false).is_empty());
    }
}
