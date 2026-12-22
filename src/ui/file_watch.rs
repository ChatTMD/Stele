//! A drive with cached results has one cancellable directory subscription.
//! Changes to unrelated small files should not start a new full-volume scan.
use super::*;
use std::fs::{self, File};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::*;

#[derive(Default)]
pub(super) struct Watch {
    stop: Arc<AtomicBool>,
    dirty: Arc<AtomicBool>,
    unavailable: Arc<AtomicBool>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

impl Watch {
    pub fn dirty(&self) -> bool {
        self.dirty.load(Ordering::Relaxed)
    }
    pub fn unavailable(&self) -> bool {
        self.unavailable.load(Ordering::Relaxed)
    }

    pub fn start(
        root: PathBuf,
        exclude: Vec<PathBuf>,
        files: Vec<(PathBuf, u64)>,
        threshold: u64,
    ) -> Self {
        let watch = Self::default();
        let stop = watch.stop.clone();
        let dirty = watch.dirty.clone();
        let unavailable = watch.unavailable.clone();
        std::thread::spawn(move || {
            let Ok(dir) = fs::OpenOptions::new()
                .read(true)
                .access_mode(FILE_LIST_DIRECTORY)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED)
                .open(&root)
            else {
                unavailable.store(true, Ordering::Relaxed);
                return;
            };
            let tracked: HashMap<_, _> = files.iter().map(|(p, size)| (key(p), *size)).collect();
            let excluded: std::collections::HashSet<_> = exclude.iter().map(|p| key(p)).collect();
            let relevant = |path: &Path, action: u32| {
                // A recycle move also generates a rename under the bin. Its
                // size is refreshed separately, including when the bin is emptied.
                if path
                    .strip_prefix(&root)
                    .ok()
                    .and_then(|p| p.iter().next())
                    .is_some_and(|name| name.eq_ignore_ascii_case("$Recycle.Bin"))
                {
                    return false;
                }
                let name = key(path);
                if matches!(action, FILE_ACTION_REMOVED | FILE_ACTION_RENAMED_OLD_NAME) {
                    return tracked.contains_key(&name)
                        || tracked
                            .keys()
                            .any(|k| k.strip_prefix(&name).is_some_and(|s| s.starts_with('\\')));
                }
                let Ok(meta) = fs::symlink_metadata(path) else {
                    return tracked.contains_key(&name);
                };
                if meta.file_attributes() & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE)
                    != 0
                {
                    return tracked.contains_key(&name);
                }
                if meta.is_dir() {
                    return action == FILE_ACTION_RENAMED_NEW_NAME
                        && !path.ancestors().any(|p| excluded.contains(&key(p)));
                }
                if let Some(size) = tracked.get(&name) {
                    return meta.len() != *size
                        || meta.file_attributes()
                            & (FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_COMPRESSED)
                            != 0;
                }
                meta.len() >= threshold && !path.ancestors().any(|p| excluded.contains(&key(p)))
            };
            let mut buffer = vec![0u32; 16384];
            let mut first = true;
            while !stop.load(Ordering::Relaxed) {
                let mut request = OVERLAPPED::default();
                // This private directory handle has only one in-flight read. The
                // buffer and OVERLAPPED stay alive until completion or cancellation.
                let ok = unsafe {
                    ReadDirectoryChangesW(
                        dir.as_raw_handle(),
                        buffer.as_mut_ptr().cast(),
                        std::mem::size_of_val(buffer.as_slice()) as u32,
                        1,
                        FILE_NOTIFY_CHANGE_FILE_NAME
                            | FILE_NOTIFY_CHANGE_DIR_NAME
                            | FILE_NOTIFY_CHANGE_SIZE
                            | FILE_NOTIFY_CHANGE_ATTRIBUTES,
                        null_mut(),
                        &mut request,
                        None,
                    )
                };
                if ok == 0 {
                    unavailable.store(true, Ordering::Relaxed);
                    break;
                }
                if first {
                    first = false;
                    // A listed file may have disappeared while the scan was finishing.
                    if files.iter().any(|(p, size)| {
                        fs::symlink_metadata(p).map_or_else(
                            |e| e.kind() == std::io::ErrorKind::NotFound,
                            |m| {
                                m.file_attributes()
                                    & (FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_SPARSE_FILE)
                                    == 0
                                    && m.len() != *size
                            },
                        )
                    }) {
                        cancel(&dir, &mut request);
                        dirty.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                let mut bytes = 0;
                loop {
                    if unsafe {
                        GetOverlappedResultEx(dir.as_raw_handle(), &request, &mut bytes, 500, 0)
                    } != 0
                    {
                        break;
                    }
                    if unsafe { GetLastError() } != WAIT_TIMEOUT {
                        unavailable.store(true, Ordering::Relaxed);
                        return;
                    }
                    if stop.load(Ordering::Relaxed) {
                        cancel(&dir, &mut request);
                        return;
                    }
                }
                let mut offset = 0usize;
                // A zero-length completion means the OS notification buffer overflowed.
                if bytes == 0 {
                    dirty.store(true, Ordering::Relaxed);
                    break;
                }
                while offset + 12 <= bytes as usize {
                    let words = &buffer[offset / 4..];
                    let next = words[0] as usize;
                    let len = words[2] as usize;
                    if offset + 12 + len > bytes as usize {
                        break;
                    }
                    let name = unsafe {
                        std::slice::from_raw_parts(words[3..].as_ptr().cast::<u16>(), len / 2)
                    };
                    let path = root.join(std::ffi::OsString::from_wide(name));
                    if relevant(&path, words[1]) {
                        dirty.store(true, Ordering::Relaxed);
                        return;
                    }
                    if next == 0 {
                        break;
                    }
                    offset += next;
                }
            }
        });
        watch
    }
}

fn cancel(dir: &File, request: &mut OVERLAPPED) {
    unsafe {
        CancelIoEx(dir.as_raw_handle(), request);
        let mut n = 0;
        GetOverlappedResult(dir.as_raw_handle(), request, &mut n, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_small_changes_and_recycle_destinations_but_detects_external_deletion() {
        let root = std::env::temp_dir().join(format!("stele-change-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let big = root.join("big.bin");
        let small = root.join("small.bin");
        let bin = root.join("$Recycle.Bin");
        fs::create_dir(&bin).unwrap();
        fs::write(&big, [1; 64]).unwrap();
        let watch = Watch::start(root.clone(), vec![], vec![(big.clone(), 64)], 32);
        std::thread::sleep(Duration::from_millis(100));
        fs::write(&small, [1; 4]).unwrap();
        fs::write(bin.join("incoming.bin"), [1; 64]).unwrap();
        fs::rename(bin.join("incoming.bin"), bin.join("recycled.bin")).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let before = watch.dirty();
        fs::remove_file(&small).unwrap();
        fs::remove_file(&big).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !watch.dirty() && !watch.unavailable() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let changed = watch.dirty();
        drop(watch);
        fs::remove_file(bin.join("recycled.bin")).unwrap();
        fs::remove_dir(bin).unwrap();
        fs::remove_dir(root).unwrap();
        assert!(!before);
        assert!(
            changed,
            "deleting a displayed file must invalidate the cache"
        );
    }
}
