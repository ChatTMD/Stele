mod folders;
use super::*;
pub(super) use folders::loose_files;
use std::fs;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE, FILE_ATTRIBUTE_SYSTEM,
    GetCompressedFileSizeW, GetFileInformationByHandle,
};
use windows_sys::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
};

const MIN_BYTES: u64 = 100 * 1024 * 1024;
const LIMIT: usize = 200;
// Keep some runners-up so a late app directory can be removed without
// enumerating the volume again. Only the first LIMIT entries are displayed.
const CANDIDATES: usize = 2 * LIMIT;

fn path_key(p: &Path) -> String {
    p.to_string_lossy().replace('/', r"\").to_lowercase()
}

#[derive(Clone, PartialEq)]
struct FileInfo {
    path: PathBuf,
    bytes: u64,
    system: bool,
    linked: bool,
}
#[derive(Clone, Default)]
struct Results {
    files: Vec<FileInfo>,
    visited: usize,
    skipped: usize,
    done: bool,
    truncated: bool,
}

impl Results {
    fn visible(&self) -> &[FileInfo] {
        &self.files[..self.files.len().min(LIMIT)]
    }

    // Return false when a discarded candidate or another name for the
    // same hard-linked file could be needed to reconstruct the top LIMIT.
    fn restrict(&mut self, prefixes: &[String]) -> bool {
        if prefixes.is_empty() {
            return true;
        }
        let mut removed_link = false;
        self.files.retain(|file| {
            let path = path_key(&file.path);
            let remove = prefixes.iter().any(|prefix| path.starts_with(prefix));
            removed_link |= remove && file.linked;
            !remove
        });
        !removed_link && (!self.truncated || self.files.len() >= LIMIT)
    }
}

struct Scan {
    late_exclusions: Vec<String>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Results>,
}
impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub(super) struct Art {
    icon: Option<uninstall::AppIcon>,
    pub blur: Option<visuals::IconBlur>,
}

impl Art {
    fn new(ext: &str, system: bool) -> Self {
        // Resolve a type icon only. Never pass a scanned path to shell handlers.
        let mut info = SHFILEINFOW::default();
        let mut art = Self {
            icon: None,
            blur: None,
        };
        unsafe {
            if !system
                && SHGetFileInfoW(
                    wide(&format!("file.{ext}")).as_ptr(),
                    windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
                    &mut info,
                    size_of::<SHFILEINFOW>() as u32,
                    SHGFI_ICON | SHGFI_USEFILEATTRIBUTES,
                ) != 0
                && !info.hIcon.is_null()
            {
                art.icon = Some(uninstall::AppIcon::new(info.hIcon));
            }
            art.blur = visuals::IconBlur::new(|dc| {
                fill(
                    dc,
                    rect(0, 0, 16, 16),
                    if system {
                        rgb(108, 76, 41)
                    } else {
                        blend(PANEL, disk::LARGE, 0.30)
                    },
                );
                art.draw(dc, 0, 0, 16, system);
            });
        }
        art
    }

    pub fn draw(&self, dc: HDC, x: i32, y: i32, size: i32, system: bool) {
        if let Some(icon) = &self.icon {
            icon.draw(dc, x, y, size);
        } else if system {
            visuals::glyph(dc, x, y, size, AMBER, Glyph::Privacy);
        } else {
            visuals::glyph(dc, x, y, size, EMPHASIS, Glyph::Document);
        }
    }
}

pub(super) struct Tile {
    pub path: PathBuf,
    pub label: String,
    pub bytes: u64,
    pub system: bool,
    pub art: Option<Rc<Art>>,
}

#[derive(Default)]
struct Cached {
    folders: Option<folders::Breakdown>,
    total: u64,
    excluded: Vec<PathBuf>,
    job: Option<Scan>,
    data: Results,
    watch: Option<file_watch::Watch>,
    changed_at: Option<Instant>,
    selected: Option<PathBuf>,
}

impl Cached {
    fn results(&self, folders: bool) -> Option<&Results> {
        if folders {
            self.folders.as_ref().map(|f| &f.data)
        } else {
            Some(&self.data)
        }
    }

    fn ensure_folders(&mut self, letter: char, hwnd: HWND, ui: &Ui) {
        if self.folders.as_ref().is_some_and(|f| {
            f.estimate != ui.disk.estimate.get() && (f.data.done || f.job.is_some())
        }) {
            self.folders = None;
        }
        if self.folders.is_none() && self.job.is_none() && self.data.done {
            self.folders = Some(folders::Breakdown::start(
                letter,
                hwnd,
                ui,
                self.data.visible().to_vec(),
            ));
        }
    }

    fn begin(&mut self, letter: char, hwnd: HWND) {
        self.folders = None;
        let total = self.total;
        let excluded = self.excluded.clone();
        self.watch = None;
        self.changed_at = None;
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        self.job = Some(Scan {
            late_exclusions: Vec::new(),
            rx,
            cancel: stop.clone(),
        });
        let target = hwnd as usize;
        std::thread::spawn(move || {
            let notify = || unsafe {
                PostMessageW(target as HWND, SEARCH_READY, 0, 0);
            };
            if total < MIN_BYTES {
                let _ = tx.send(Results {
                    done: true,
                    ..Default::default()
                });
            } else {
                scan(
                    PathBuf::from(format!("{letter}:\\")),
                    excluded,
                    stop.clone(),
                    tx,
                    MIN_BYTES,
                    notify,
                );
            }
            if !stop.load(Ordering::Relaxed) {
                notify();
            }
        });
    }

    // App metadata can finish after the user opens Details. A narrower
    // search is a filter on both the existing map and future snapshots.
    fn narrow(&mut self, letter: char, excluded: &[PathBuf]) -> bool {
        if self
            .excluded
            .iter()
            .any(|p| excluded.binary_search(p).is_err())
        {
            return false;
        }
        let added: Vec<_> = excluded
            .iter()
            .filter(|p| self.excluded.binary_search(p).is_err())
            .map(|p| format!("{}\\", path_key(p).trim_end_matches('\\')))
            .collect();
        if !self.data.restrict(&added) && self.job.is_none() {
            return false;
        }
        self.excluded = excluded.to_vec();
        self.folders = None;
        if let Some(job) = &mut self.job {
            job.late_exclusions.extend(added);
        } else {
            self.watch_results(letter);
        }
        true
    }

    // Retain the last complete map during a rescan. Only publish a changed set
    // once, so refreshing does not repeatedly clear and rebuild the picture.
    fn poll(&mut self, letter: char, hwnd: HWND) -> Option<bool> {
        let job = self.job.as_ref()?;
        let mut latest = None;
        let mut ended = false;
        loop {
            match job.rx.try_recv() {
                Ok(result) => {
                    ended = result.done;
                    latest = Some(result);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    ended = true;
                    break;
                }
                Err(_) => break,
            }
        }
        let complete = latest
            .as_mut()
            .is_none_or(|r| r.restrict(&job.late_exclusions));
        if ended {
            self.job.take();
        }
        let Some(result) = latest else {
            return ended.then_some(false);
        };
        if self.data.done && !result.done {
            return None;
        }
        let changed = self.data.visible() != result.visible();
        self.data = result;
        if self.data.done {
            if complete {
                self.watch_results(letter);
            } else {
                self.data.done = false;
                self.begin(letter, hwnd);
            }
        }
        Some(changed)
    }

    fn watch_results(&mut self, letter: char) {
        let files = self.data.visible();
        if self.total >= MIN_BYTES {
            let threshold = if files.len() == LIMIT {
                files[LIMIT - 1].bytes
            } else {
                MIN_BYTES
            };
            self.watch = Some(file_watch::Watch::start(
                PathBuf::from(format!("{letter}:\\")),
                self.excluded.clone(),
                files.iter().map(|f| (f.path.clone(), f.bytes)).collect(),
                threshold,
            ));
        }
    }
}

// Capture only the map and legend before their HWNDs are resized/hidden.
// The file group itself stays live, with crisp labels and hit testing.
pub(super) struct GroupZoom {
    pub from: RECT,
    canvas: RECT,
    image: HBITMAP,
}
impl Drop for GroupZoom {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.image);
        }
    }
}
impl GroupZoom {
    unsafe fn capture(ui: &Ui, hwnd: HWND, from: Option<RECT>) -> Option<Self> {
        let map = ui.control(DISK_MAP);
        let mut b = RECT::default();
        GetWindowRect(map, &mut b);
        let mut pt = POINT {
            x: b.left,
            y: b.top,
        };
        ScreenToClient(hwnd, &mut pt);
        let w = scale(ui.bounds.get().map_right(true), ui.dpi.get()) - pt.x;
        let h = b.bottom - b.top;
        if w <= 0 || h <= 0 || !motion::enabled() {
            return None;
        }
        let src = GetDCEx(hwnd, null_mut(), DCX_CACHE | DCX_WINDOW);
        if src.is_null() {
            return None;
        }
        let mem = CreateCompatibleDC(src);
        let image = CreateCompatibleBitmap(src, w, h);
        let region = if mem.is_null() || image.is_null() {
            None
        } else {
            let old = SelectObject(mem, image);
            let region = if let Some(region) = from {
                (BitBlt(mem, 0, 0, w, h, src, pt.x, pt.y, SRCCOPY) != 0).then_some(region)
            } else {
                // The overview is hidden on the return trip. Render the current drive,
                // scan results and legend off screen, including any resize since entry.
                let dpi = ui.dpi.get();
                let legend = ui.bounds.get().legend_left();
                let map_width = scale(ui.bounds.get().map_right(false), dpi) - pt.x;
                fill(mem, rect(0, 0, w, h), PANEL);
                let areas = ui.disk.areas.take();
                ui.paint_map(
                    map,
                    &Paint { dc: mem, dpi },
                    rect(0, 0, map_width, h),
                    false,
                );
                ui.disk.areas.replace(areas);
                let saved = SaveDC(mem);
                SetViewportOrgEx(mem, scale(legend, dpi) - pt.x, 0, null_mut());
                SendMessageW(
                    ui.control(PROGRAMS),
                    WM_PRINTCLIENT,
                    mem as usize,
                    PRF_CLIENT as isize,
                );
                RestoreDC(mem, saved);
                ui.disk.file_region.get()
            };
            SelectObject(mem, old);
            region
        };
        DeleteDC(mem);
        ReleaseDC(hwnd, src);
        let Some(from) = region else {
            DeleteObject(image);
            return None;
        };
        Some(Self {
            from,
            canvas: rect(0, 0, w, h),
            image,
        })
    }
    pub fn viewport(&self, b: RECT, t: f32) -> RECT {
        let mix = |x: i32, y: i32| x + ((y - x) as f32 * t).round() as i32;
        let r = self.from;
        rect(
            mix(r.left, 0),
            mix(r.top, 0),
            mix(r.right, b.right),
            mix(r.bottom, b.bottom),
        )
    }
    pub unsafe fn draw_surroundings(&self, dc: HDC, b: RECT, to: RECT) {
        let src = CreateCompatibleDC(dc);
        if src.is_null() {
            return;
        }
        let old = SelectObject(src, self.image);
        let previous = SetStretchBltMode(dc, HALFTONE);
        SetBrushOrgEx(dc, 0, 0, null_mut());
        let r = self.from;
        let c = self.canvas;
        // Slide adjacent content out as the viewport reaches each edge.
        let copy = |x, y, w, h, sx, sy| {
            if w > 0 && h > 0 {
                BitBlt(dc, x, y, w, h, src, sx, sy, SRCCOPY);
            }
        };
        copy(0, 0, to.left, b.bottom, r.left - to.left, 0);
        copy(to.right, 0, b.right - to.right, b.bottom, r.right, 0);
        for (y, h, sy) in [
            (0, to.top, r.top - to.top),
            (to.bottom, b.bottom - to.bottom, r.bottom),
        ] {
            if h > 0 && sy >= 0 && sy < c.bottom {
                StretchBlt(
                    dc,
                    to.left,
                    y,
                    to.right - to.left,
                    h,
                    src,
                    r.left,
                    sy,
                    r.right - r.left,
                    h,
                    SRCCOPY,
                );
            }
        }
        SetStretchBltMode(dc, previous);
        SelectObject(src, old);
        DeleteDC(src);
    }
}

#[derive(Default)]
pub(super) struct Analysis {
    pub folders: Cell<bool>,
    pub zoom: RefCell<Option<GroupZoom>>,
    pub returning: Cell<bool>,
    pub active: Cell<bool>,
    pub stretch: motion::Transition,
    pub origins: RefCell<Vec<RECT>>,
    anchor: Cell<Option<RECT>>,
    cache: RefCell<HashMap<char, Cached>>,
    pub tiles: RefCell<Vec<Tile>>,
    pub total: Cell<u64>,
    pub selected: Cell<Option<usize>>,
    art: RefCell<HashMap<(bool, String), Rc<Art>>>,
    drive: Cell<Option<char>>,
}
impl Analysis {
    pub fn all_bytes(&self) -> f64 {
        self.drive
            .get()
            .and_then(|drive| {
                self.cache
                    .borrow()
                    .get(&drive)
                    .map(|c| c.data.visible().iter().map(|f| f.bytes as f64).sum())
            })
            .unwrap_or(0.)
    }
    pub fn running(&self) -> bool {
        self.drive.get().is_some_and(|d| {
            self.cache.borrow().get(&d).is_some_and(|c| {
                if self.folders.get() {
                    c.folders.as_ref().is_none_or(|f| f.job.is_some())
                } else {
                    c.job.is_some()
                }
            })
        })
    }
}

fn system_path(path: &Path, windows: &Path, attributes: u32) -> bool {
    if attributes & FILE_ATTRIBUTE_SYSTEM != 0 || path.starts_with(windows) {
        return true;
    }
    let mut parts = path.components().skip(2);
    let Some(name) = parts.next() else {
        return false;
    };
    let name = name.as_os_str().to_string_lossy().to_ascii_lowercase();
    matches!(
        name.as_str(),
        "windows"
            | "system volume information"
            | "recovery"
            | "boot"
            | "efi"
            | "windows.old"
            | "$winreagent"
    ) || (parts.next().is_none()
        && matches!(
            name.as_str(),
            "pagefile.sys" | "swapfile.sys" | "hiberfil.sys" | "bootmgr" | "dumpstack.log.tmp"
        ))
}

fn scan(
    root: PathBuf,
    exclude: Vec<PathBuf>,
    stop: Arc<AtomicBool>,
    send: mpsc::Sender<Results>,
    minimum: u64,
    notify: impl Fn() + Sync,
) {
    let windows = system::system_directory()
        .ok()
        .and_then(|p| p.parent().map(Path::to_owned))
        .unwrap_or_else(|| root.join("Windows"));
    let excluded: std::collections::HashSet<_> = exclude.iter().map(|p| path_key(p)).collect();
    // Once outside every possible app path, descend without allocating a
    // lowercase copy of each directory name for an exclusion lookup.
    let ancestors: std::collections::HashSet<_> = exclude
        .iter()
        .flat_map(|path| path.ancestors().skip(1))
        .map(path_key)
        .collect();
    let check_root = ancestors.contains(&path_key(&root));
    // Only directory work and the bounded top results are shared. Directory
    // enumeration and file metadata calls must never hold the queue lock.
    use std::sync::Mutex;
    let results = Mutex::new((
        Results::default(),
        std::collections::HashSet::new(),
        Instant::now(),
        false, // first non-empty snapshot sent
    ));
    let cutoff = std::sync::atomic::AtomicU64::new(minimum);
    uninstall::walk_directories(vec![(root, check_root)], &stop, |(dir, check), children| {
        let mut visited = 0usize;
        let mut skipped = 0usize;
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(entry) = entry else {
                    skipped += 1;
                    continue;
                };
                let Ok(meta) = entry.metadata() else {
                    skipped += 1;
                    continue;
                };
                let attr = meta.file_attributes();
                if attr & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE) != 0 {
                    skipped += 1;
                    continue;
                }
                if meta.is_dir() {
                    let path = entry.path();
                    let check_children = if check {
                        let key = path_key(&path);
                        if excluded.contains(&key) {
                            continue;
                        }
                        ancestors.contains(&key)
                    } else {
                        false
                    };
                    children.push((path, check_children));
                    continue;
                }
                visited += 1;
                if !meta.is_file() || meta.len() < cutoff.load(Ordering::Relaxed) {
                    continue;
                }
                let path = entry.path();
                let mut bytes = meta.len();
                if attr & (FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_SPARSE_FILE) != 0 {
                    use std::os::windows::ffi::OsStrExt;
                    let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
                    let mut high = 0;
                    let low = unsafe { GetCompressedFileSizeW(name.as_ptr(), &mut high) };
                    if low == u32::MAX {
                        skipped += 1;
                        continue;
                    }
                    bytes = (u64::from(high) << 32) | u64::from(low);
                }
                if bytes < cutoff.load(Ordering::Relaxed) {
                    continue;
                }
                // Query identity without requesting file contents. Some locked OS files
                // can only be measured from the directory record.
                let mut identity = None;
                if let Ok(handle) = fs::OpenOptions::new().access_mode(0).read(true).open(&path) {
                    let mut info = BY_HANDLE_FILE_INFORMATION::default();
                    if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } != 0
                        && info.nNumberOfLinks > 1
                    {
                        identity = Some((
                            info.dwVolumeSerialNumber,
                            info.nFileIndexHigh,
                            info.nFileIndexLow,
                        ));
                    }
                }
                let mut lock = results.lock().unwrap();
                let (data, seen, ..) = &mut *lock;
                if identity.is_some_and(|id| !seen.insert(id)) {
                    continue;
                }
                let system = system_path(&path, &windows, attr);
                let i = data.files.partition_point(|item| {
                    item.bytes > bytes || item.bytes == bytes && item.path <= path
                });
                data.files.insert(
                    i,
                    FileInfo {
                        path,
                        bytes,
                        system,
                        linked: identity.is_some(),
                    },
                );
                if data.files.len() >= CANDIDATES {
                    data.truncated = true;
                    data.files.truncate(CANDIDATES);
                    cutoff.store(data.files[CANDIDATES - 1].bytes, Ordering::Relaxed);
                }
            }
        } else {
            skipped += 1;
        }
        {
            let mut lock = results.lock().unwrap();
            let (data, _, last, shown) = &mut *lock;
            data.visited += visited;
            data.skipped += skipped;
            // Don't spend the early update on an empty map. Keep the regular
            // progress cadence for drives with no large files.
            let elapsed = last.elapsed();
            if elapsed >= Duration::from_millis(300)
                || (!*shown && !data.files.is_empty() && elapsed >= Duration::from_millis(32))
            {
                if send.send(data.clone()).is_err() {
                    stop.store(true, Ordering::Relaxed);
                } else {
                    notify();
                }
                *last = Instant::now();
                *shown = !data.files.is_empty();
            }
        }
    });
    if !stop.load(Ordering::Relaxed) {
        let mut data = results.into_inner().unwrap().0;
        data.done = true;
        let _ = send.send(data);
    }
}

impl Ui {
    pub(super) fn other_selected(&self) -> bool {
        self.disk.active.get()
            && !self.disk.zoom.get()
            && self.selected(PROGRAMS) == Some(self.visible_programs.borrow().len())
    }

    fn remember_file(&self) {
        if self.files.folders.get() {
            return;
        }
        if let Some(drive) = self.files.drive.get()
            && let Some(entry) = self.files.cache.borrow_mut().get_mut(&drive)
        {
            entry.selected = self
                .files
                .selected
                .get()
                .and_then(|i| self.files.tiles.borrow().get(i).map(|f| f.path.clone()));
        }
    }

    pub(super) fn return_to_overview(&self, hwnd: HWND) -> bool {
        if self.files.folders.get() || !motion::enabled() || self.files.tiles.borrow().is_empty() {
            return false;
        }
        self.files.returning.set(true);
        self.filter_programs(hwnd, self.selected_program().map(|a| a.id));
        if self.files.zoom.borrow().is_none() {
            let Some(zoom) = (unsafe { GroupZoom::capture(self, hwnd, None) }) else {
                self.files.returning.set(false);
                return false;
            };
            self.files.zoom.replace(Some(zoom));
            self.files.stretch.value.set(1.);
        }
        self.files
            .stretch
            .start(self.control(DISK_MAP), disk::FILE_TICK, false);
        self.files.stretch.value.get() > 0.
    }

    pub(super) fn close_analysis(&self, hwnd: HWND) {
        self.files.returning.set(false);
        self.remember_file();
        self.files.active.set(false);
        self.files.folders.set(false);
        self.label(FILE_ANALYZE, "大文件夹");
        self.files.zoom.take();
        self.files.stretch.reset();
        let keep = self
            .files
            .drive
            .get()
            .and_then(|d| self.files.cache.borrow().get(&d)?.selected.clone());
        self.filter_files(hwnd, keep.as_deref());
        self.sync_scope(hwnd);
        self.disk.hot.set(None);
        self.disk.areas.borrow_mut().clear();
        self.arrange_controls(hwnd);
    }

    fn excluded_folders(&self) -> Vec<PathBuf> {
        let programs = self.programs.borrow();
        let Some(d) = self.current_drive() else {
            return Vec::new();
        };
        let mut folders = programs
            .iter()
            .filter(|a| a.bytes_on(Some(d.letter)).unwrap_or(0) > 0)
            .flat_map(|app| app.directories_on(d.letter).cloned())
            .collect::<Vec<_>>();
        folders.sort_unstable();
        folders.dedup();
        folders
    }

    pub(super) fn sync_analysis(&self, hwnd: HWND) {
        let current = self.current_drive();
        let changed = current.is_none_or(|d| {
            self.files.drive.get() != Some(d.letter)
                || self
                    .files
                    .cache
                    .borrow()
                    .get(&d.letter)
                    .is_none_or(|entry| {
                        entry.total != d.total || entry.excluded != self.excluded_folders()
                    })
        });
        if changed {
            self.prepare_analysis(hwnd, self.files.active.get(), false);
        }
    }

    pub(super) fn start_analysis(&self, hwnd: HWND) {
        self.open_breakdown(hwnd, false);
    }

    pub(super) fn open_breakdown(&self, hwnd: HWND, folders: bool) {
        let switching = self.files.active.get() && folders != self.files.folders.get();
        self.remember_file();
        self.files.folders.set(folders);
        self.label(FILE_ANALYZE, if folders { "大文件" } else { "大文件夹" });
        if switching {
            self.files.zoom.take();
            self.files.returning.set(false);
            self.files.selected.set(None);
            self.files.tiles.borrow_mut().clear();
            self.disk.areas.borrow_mut().clear();
            self.files.stretch.reset();
        }
        self.prepare_analysis(hwnd, true, false);
        if switching {
            self.filter_files(hwnd, None);
        }
    }

    fn prepare_analysis(&self, hwnd: HWND, open: bool, force: bool) {
        let Some(d) = self.current_drive() else {
            self.files.drive.set(None);
            self.files.tiles.borrow_mut().clear();
            self.files.total.set(0);
            self.close_analysis(hwnd);
            self.show_page_controls(hwnd);
            return;
        };
        self.remember_file();
        let drive_changed = self.files.drive.get() != Some(d.letter);
        let enter = open && (!self.files.active.get() || drive_changed);
        if drive_changed {
            self.files.returning.set(false);
            self.files.tiles.borrow_mut().clear();
            self.disk.areas.borrow_mut().clear();
        }
        if enter {
            let origin = if !drive_changed && !self.disk.zoom.get() {
                if self.files.folders.get() {
                    let other = self.visible_programs.borrow().len();
                    self.disk
                        .areas
                        .borrow()
                        .iter()
                        .find(|(row, _)| *row == other)
                        .map(|(_, r)| *r)
                } else {
                    self.disk.file_region.get()
                }
            } else {
                None
            };
            self.files.zoom.replace(
                origin.and_then(|region| unsafe { GroupZoom::capture(self, hwnd, Some(region)) }),
            );
            self.files.anchor.set(origin);
            unsafe {
                popup_motion::cancel_page(hwnd);
            }
            self.files.active.set(true);
            self.sync_scope(hwnd);
            self.arrange_controls(hwnd);
        }
        self.files.drive.set(Some(d.letter));
        let excluded = self.excluded_folders();
        let mut cache = self.files.cache.borrow_mut();
        let entry = cache.entry(d.letter).or_default();
        if entry.total != d.total {
            *entry = Cached::default();
        }
        let changed = entry.excluded != excluded;
        let stale = entry.job.is_none()
            && (!entry.data.done || entry.watch.as_ref().is_some_and(file_watch::Watch::dirty));
        if force || stale || (changed && !entry.narrow(d.letter, &excluded)) {
            entry.total = d.total;
            entry.excluded = excluded;
            entry.begin(d.letter, hwnd);
        }
        if self.files.folders.get() {
            entry.ensure_folders(d.letter, hwnd, self);
        }
        let selected = entry.selected.clone();
        drop(cache);
        self.label(
            FILE_STOP,
            if self.files.running() {
                "停止分析"
            } else {
                "重新分析"
            },
        );
        if enter || drive_changed || changed || (self.files.folders.get() && (stale || force)) {
            self.update_file_tiles(hwnd, selected.as_deref(), enter);
        }
        if enter {
            self.show_page_controls(hwnd);
            unsafe {
                SetFocus(self.control(DISK_MAP));
            }
        }
    }

    pub(super) fn path_removed(&self, hwnd: HWND, path: &Path) {
        let mut refresh = false;
        for (&letter, entry) in self.files.cache.borrow_mut().iter_mut() {
            if !path.starts_with(format!("{letter}:\\")) {
                continue;
            }
            entry.job.take();
            entry.watch.take();
            entry.folders = None;
            entry.data.files.retain(|f| !f.path.starts_with(path));
            entry.data.done = false;
            refresh = self.files.drive.get() == Some(letter);
        }
        if refresh && self.disk.active.get() {
            self.filter_files(hwnd, None);
            self.prepare_analysis(hwnd, self.files.active.get(), true);
        }
    }

    pub(super) fn poll_analysis(&self, hwnd: HWND) {
        if unsafe { !GetCapture().is_null() } {
            return;
        }
        if self.files.zoom.borrow().is_some() {
            return;
        }
        let active = self.files.drive.get();
        let mut update = None;
        let mut stale = false;
        for (&letter, entry) in self.files.cache.borrow_mut().iter_mut() {
            let result = entry.poll(letter, hwnd);
            if Some(letter) != active {
                continue;
            }
            update = if self.files.folders.get() {
                entry.ensure_folders(letter, hwnd, self);
                entry
                    .folders
                    .as_mut()
                    .and_then(folders::Breakdown::poll)
                    .or(result.map(|_| false))
            } else {
                result
            };
            if entry.watch.as_ref().is_some_and(file_watch::Watch::dirty) {
                stale = entry.changed_at.get_or_insert_with(Instant::now).elapsed()
                    >= Duration::from_millis(650);
            }
        }
        if self.page.get() != UNINSTALL || !self.disk.active.get() || active.is_none() {
            if update == Some(true) {
                // Rebind cached results when returning after a background scan.
                self.files.drive.set(None);
            }
            return;
        }
        if self.current_drive().map(|d| d.letter) != active || stale {
            self.prepare_analysis(hwnd, self.files.active.get(), stale);
            return;
        }
        if let Some(changed) = update {
            if !self.files.running() {
                self.label(FILE_STOP, "重新分析");
            }
            if changed {
                let selected = self
                    .files
                    .selected
                    .get()
                    .and_then(|i| self.files.tiles.borrow().get(i).map(|f| f.path.clone()));
                self.filter_files(hwnd, selected.as_deref());
            } else {
                unsafe {
                    InvalidateRect(hwnd, null(), 0);
                    if self.files.tiles.borrow().is_empty() {
                        InvalidateRect(self.control(DISK_MAP), null(), 0);
                    }
                }
            }
        }
    }

    fn filter_files(&self, hwnd: HWND, keep: Option<&Path>) {
        self.update_file_tiles(hwnd, keep, false);
    }

    fn update_file_tiles(&self, hwnd: HWND, keep: Option<&Path>, entering: bool) {
        // Keep the projected tiles and the overview in sync until close_analysis
        // applies the latest results. A filter change must not restart the return.
        if self.files.returning.get() {
            return;
        }
        let text = if self.files.active.get() {
            window_text(self.control(FILE_SEARCH)).trim().to_lowercase()
        } else {
            String::new()
        };
        let mut tiles = Vec::new();
        let cache = self.files.cache.borrow();
        let Some(entry) = self.files.drive.get().and_then(|d| cache.get(&d)) else {
            return;
        };
        let folders = self.files.folders.get();
        let data = entry.results(folders);
        let candidates = data.map(|data| {
            if folders {
                data.files.as_slice()
            } else {
                data.visible()
            }
        });
        for file in candidates.unwrap_or_default() {
            if tiles.len() == LIMIT {
                break;
            }
            if !text.is_empty()
                && !(file.system && text == "系统")
                && !file.path.to_string_lossy().to_lowercase().contains(&text)
            {
                continue;
            }
            let art = (!folders).then(|| {
                let ext = if file.system {
                    String::new()
                } else {
                    file.path
                        .extension()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_ascii_lowercase()
                };
                self.files
                    .art
                    .borrow_mut()
                    .entry((file.system, ext))
                    .or_insert_with_key(|(system, ext)| Rc::new(Art::new(ext, *system)))
                    .clone()
            });
            let name = if folders {
                folders::name(&file.path)
            } else {
                file.path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            };
            tiles.push(Tile {
                path: file.path.clone(),
                label: if file.system {
                    format!("系统 / {name}")
                } else {
                    name
                },
                bytes: file.bytes,
                system: file.system,
                art,
            });
        }
        let map = self.control(DISK_MAP);
        let mut bounds = RECT::default();
        unsafe {
            GetClientRect(map, &mut bounds);
        }
        if !entering || tiles.is_empty() {
            self.files.zoom.take();
        }
        let start = self.files.anchor.get().unwrap_or_else(|| {
            rect(
                bounds.right / 8,
                bounds.bottom / 8,
                bounds.right * 7 / 8,
                bounds.bottom * 7 / 8,
            )
        });
        if self.files.active.get() && !tiles.is_empty() {
            self.files.anchor.set(None);
            let old = self.files.tiles.borrow();
            let same = old.len() == tiles.len()
                && old
                    .iter()
                    .zip(&tiles)
                    .all(|(a, b)| a.path == b.path && a.bytes == b.bytes);
            if (entering || old.is_empty()) && self.disk.zoom.get() {
                self.files.origins.borrow_mut().clear();
                self.files.stretch.reset();
                self.files.stretch.value.set(1.);
            } else if entering || !same {
                let previous: HashMap<_, _> = self
                    .disk
                    .areas
                    .borrow()
                    .iter()
                    .filter_map(|(i, r)| {
                        let row = if entering {
                            i.checked_sub(disk::FILE_ROW)?
                        } else {
                            *i
                        };
                        old.get(row).map(|t| (&t.path, *r))
                    })
                    .collect();
                let weights: Vec<_> = tiles
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (i, t.bytes as f64))
                    .collect();
                let mut origins = vec![RECT::default(); tiles.len()];
                let mut initial = Vec::new();
                disk::divide(&weights, start, &mut initial);
                for (i, r) in initial {
                    origins[i] = previous.get(&tiles[i].path).copied().unwrap_or(r);
                }
                *self.files.origins.borrow_mut() = origins;
                self.files.stretch.reset();
                self.files.stretch.start(map, disk::FILE_TICK, true);
                if self.files.stretch.value.get() == 1. {
                    self.files.zoom.take();
                }
            }
        }
        self.files.total.set(tiles.iter().map(|f| f.bytes).sum());
        self.files.selected.set(if self.cleared.get() {
            None
        } else {
            keep.and_then(|path| tiles.iter().position(|f| f.path == path))
                .or_else(|| (!tiles.is_empty()).then_some(0))
        });
        *self.files.tiles.borrow_mut() = tiles;
        self.disk.hot.set(None);
        self.disk.areas.borrow_mut().clear();
        unsafe {
            InvalidateRect(self.control(DISK_MAP), null(), 0);
            InvalidateRect(hwnd, null(), 0);
        }
    }
    pub(super) fn file_command(&self, hwnd: HWND, id: usize, notification: u32) {
        match id {
            FILE_SEARCH if notification == EDIT_CHANGED && self.files.active.get() => {
                self.filter_files(hwnd, None)
            }
            FILE_ANALYZE
                if notification == 0 && (self.files.active.get() || self.other_selected()) =>
            {
                self.open_breakdown(hwnd, !self.files.folders.get())
            }
            FILE_STOP if notification == 0 && self.files.folders.get() => {
                let running = self.files.running();
                if let Some(drive) = self.files.drive.get()
                    && let Some(entry) = self.files.cache.borrow_mut().get_mut(&drive)
                {
                    if running {
                        entry.folders.get_or_insert_default().job.take();
                    } else {
                        entry.folders = None;
                        entry.ensure_folders(drive, hwnd, self);
                    }
                }
                self.filter_files(hwnd, None);
                self.label(
                    FILE_STOP,
                    if running {
                        "重新分析"
                    } else {
                        "停止分析"
                    },
                );
            }
            FILE_STOP if notification == 0 => {
                if self.files.running() {
                    if let Some(drive) = self.files.drive.get()
                        && let Some(entry) = self.files.cache.borrow_mut().get_mut(&drive)
                    {
                        entry.job.take();
                        entry.data.done = false;
                    }
                    unsafe {
                        InvalidateRect(self.control(DISK_MAP), null(), 0);
                    }
                    self.label(FILE_STOP, "重新分析");
                } else {
                    self.prepare_analysis(hwnd, true, true);
                }
            }
            _ => {}
        }
        unsafe {
            InvalidateRect(hwnd, null(), 0);
        }
    }
    pub(super) fn paint_files(&self, p: &Paint) {
        let l = self.bounds.get();
        let x = l.left();
        let cache = self.files.cache.borrow();
        let Some(entry) = self.files.drive.get().and_then(|d| cache.get(&d)) else {
            return;
        };
        let folders = self.files.folders.get();
        let data = entry.results(folders).unwrap_or(&entry.data);
        let tiles = self.files.tiles.borrow();
        let count = tiles.len();
        let total = self.files.total.get();
        if let Some(f) = self
            .disk
            .hot
            .get()
            .or(self.files.selected.get())
            .and_then(|i| tiles.get(i))
        {
            p.text(
                x,
                l.footer() - 68,
                l.width - 186,
                26,
                &f.label,
                15,
                600,
                if f.system { AMBER } else { TEXT },
                DT_LEFT,
            );
            p.text(
                x + l.width - 186,
                l.footer() - 68,
                186,
                26,
                &format!(
                    "{}   /   {}",
                    disk::bytes(f.bytes),
                    disk::percent(f.bytes as f64, total)
                ),
                13,
                500,
                EMPHASIS,
                DT_RIGHT,
            );
            p.text(
                x,
                l.footer() - 42,
                l.width,
                22,
                &f.path.to_string_lossy(),
                12,
                400,
                MUTED,
                DT_LEFT | DT_PATH_ELLIPSIS,
            );
        }
        let status = if folders && entry.folders.is_none() {
            "正在核对大文件"
        } else if self.files.running() {
            if data.done { "更新中" } else { "分析中" }
        } else if entry
            .watch
            .as_ref()
            .is_some_and(file_watch::Watch::unavailable)
        {
            "无法监听改动"
        } else if data.done {
            "已完成"
        } else {
            "已停止"
        };
        p.text(
            x,
            l.footer(),
            l.width - 2 * (ACTION_WIDTH + BUTTON_SPACING),
            CONTROL_HEIGHT,
            &if folders {
                let remaining = self.current_drive().map_or(0, |drive| {
                    drive
                        .total
                        .saturating_sub(drive.free)
                        .saturating_sub(self.disk.estimate.get())
                        .saturating_sub(self.files.all_bytes() as u64)
                });
                format!(
                    "{status}   /   显示 {count} 组约 {}   /   其余 {}   /   跳过 {}",
                    disk::bytes(total),
                    disk::bytes(remaining),
                    data.skipped
                )
            } else {
                format!(
                    "{status}   /   {count} 项 / {}   /   已检查 {}   /   跳过 {}",
                    disk::bytes(total),
                    data.visited,
                    data.skipped
                )
            },
            12,
            400,
            EMPHASIS,
            DT_LEFT,
        );
    }

    #[cfg(test)]
    pub(super) unsafe fn test_file_overview(&self, hwnd: HWND) {
        assert!(!self.files.active.get());
        assert!(self.files.running());
        let mut cache = self.files.cache.borrow_mut();
        let entry = cache.get_mut(&'C').unwrap();
        entry.job.take();
        entry.data.done = true;
        entry.data.files = vec![
            FileInfo {
                path: PathBuf::from(r"C:\Windows\system.bin"),
                bytes: 9,
                system: true,
                linked: false,
            },
            FileInfo {
                path: PathBuf::from(r"C:\data\sample.zip"),
                bytes: 3,
                system: false,
                linked: false,
            },
        ];
        drop(cache);
        self.filter_files(hwnd, None);
        UpdateWindow(self.control(DISK_MAP));
    }

    #[cfg(test)]
    pub(super) unsafe fn test_file_map(&self) {
        let map = self.control(DISK_MAP);
        if motion::enabled() {
            std::thread::sleep(Duration::from_millis(120));
            SendMessageW(map, WM_TIMER, disk::FILE_TICK, 0);
            assert!((0.01..0.99).contains(&self.files.stretch.value.get()));
            UpdateWindow(map);
            std::thread::sleep(Duration::from_millis(220));
            SendMessageW(map, WM_TIMER, disk::FILE_TICK, 0);
            assert_eq!(self.files.stretch.value.get(), 1.);
        }
        UpdateWindow(map);
        let areas = self.disk.areas.borrow();
        assert_eq!(areas.len(), 2);
        let a = areas[0].1;
        let b = areas[1].1;
        assert!(((a.right - a.left) - 3 * (b.right - b.left)).abs() <= 2);
        drop(areas);
        let pos = pack_point(POINT {
            x: (b.left + b.right) / 2,
            y: (b.top + b.bottom) / 2,
        });
        SendMessageW(map, WM_MOUSEMOVE, 0, pos);
        assert_eq!(self.disk.hot.get(), Some(1));
        SendMessageW(map, WM_LBUTTONDOWN, 0, pos);
        SendMessageW(map, WM_LBUTTONUP, 0, pos);
        assert_eq!(self.files.selected.get(), Some(1));
        assert!(self.selected_program().is_none());
        let search = self.control(FILE_SEARCH);
        SetWindowTextW(search, wide("系统").as_ptr());
        UpdateWindow(map);
        assert_eq!(self.disk.areas.borrow().len(), 1);
        assert!(self.files.tiles.borrow()[0].system);
        SetWindowTextW(search, wide("no-match").as_ptr());
        UpdateWindow(map);
        assert!(self.disk.areas.borrow().is_empty());
        SetWindowTextW(search, wide("").as_ptr());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "real Details window and read-only drive scan, set STELE_BENCH_DRIVE"]
    fn details_scan_timing() {
        let Ok(letter) = std::env::var("STELE_BENCH_DRIVE") else {
            return;
        };
        let letter = letter.chars().next().unwrap();
        let _graphics = GraphicsLibrary::start();
        let (hwnd, ui) = create_main_window().unwrap();
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let mut msg = MSG::default();
            let pump = || {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
                std::thread::sleep(Duration::from_millis(2));
            };
            let init = Instant::now();
            while ui.current_drive().is_none() && init.elapsed().as_secs() < 10 {
                pump();
            }
            if std::env::var_os("STELE_BENCH_WAIT").is_some() {
                while ui.portable_job.borrow().is_some() && init.elapsed().as_secs() < 30 {
                    pump();
                }
            }
            let index = disk::drives()
                .iter()
                .position(|d| d.letter == letter)
                .unwrap();
            SendMessageW(ui.control(DRIVE_SELECT), CB_SETCURSEL, index, 0);
            ui.clear_selection(hwnd);
            let start = Instant::now();
            SendMessageW(ui.control(DISK_MODE), BM_CLICK, 0, 0);
            let mut first = true;
            let mut jobs = Vec::new();
            let mut first_complete = true;
            loop {
                pump();
                assert!(start.elapsed().as_secs() < 100);
                assert_eq!(ui.files.drive.get(), Some(letter));
                let cache = ui.files.cache.borrow();
                let entry = &cache[&letter];
                if let Some(job) = &entry.job
                    && !jobs.iter().any(|prev| Arc::ptr_eq(prev, &job.cancel))
                {
                    jobs.push(job.cancel.clone());
                    eprintln!(
                        "job {} after {:?} ({} exclusions)",
                        jobs.len(),
                        start.elapsed(),
                        entry.excluded.len()
                    );
                }
                if first
                    && ui
                        .disk
                        .areas
                        .borrow()
                        .iter()
                        .any(|(row, _)| *row >= disk::FILE_ROW)
                {
                    first = false;
                    eprintln!(
                        "first map {:?} files {}",
                        start.elapsed(),
                        entry.data.visible().len()
                    );
                }
                if entry.data.done && entry.job.is_none() && first_complete {
                    first_complete = false;
                    eprintln!("scan finished {:?}", start.elapsed());
                }
                if entry.data.done && entry.job.is_none() && ui.portable_job.borrow().is_none() {
                    eprintln!(
                        "completed {:?}, {} files / {} large / {} skipped / {} bytes",
                        start.elapsed(),
                        entry.data.visited,
                        entry.data.visible().len(),
                        entry.data.skipped,
                        ui.files.total.get()
                    );
                    break;
                }
            }
            if std::env::var_os("STELE_BENCH_FOLDERS").is_some() {
                let map = ui.control(DISK_MAP);
                UpdateWindow(map);
                let other = ui.visible_programs.borrow().len();
                let tile = ui
                    .disk
                    .areas
                    .borrow()
                    .iter()
                    .find(|(row, _)| *row == other)
                    .unwrap()
                    .1;
                let point = pack_point(POINT {
                    x: (tile.left + tile.right) / 2,
                    y: (tile.top + tile.bottom) / 2,
                });
                let start = Instant::now();
                SendMessageW(map, WM_MOUSEMOVE, 0, point);
                SendMessageW(map, WM_LBUTTONDOWN, 0, point);
                SendMessageW(map, WM_LBUTTONUP, 0, point);
                assert!(ui.files.folders.get() && ui.files.active.get());
                while ui.files.running() {
                    assert!(start.elapsed().as_secs() < 90);
                    pump();
                }
                UpdateWindow(map);
                let groups = ui.files.tiles.borrow().len();
                let size = ui.files.total.get();
                let system: u64 = ui
                    .files
                    .tiles
                    .borrow()
                    .iter()
                    .filter(|t| t.system)
                    .map(|t| t.bytes)
                    .sum();
                eprintln!(
                    "folder scan {:?} / {groups} groups / {} / system {} / {} skipped",
                    start.elapsed(),
                    disk::bytes(size),
                    disk::bytes(system),
                    ui.files.cache.borrow()[&letter]
                        .folders
                        .as_ref()
                        .unwrap()
                        .data
                        .skipped
                );
                assert!(groups > 0 && size > 0);
                assert_ne!(IsWindowVisible(ui.control(FILE_ANALYZE)), 0);
                let tile = ui.disk.areas.borrow()[0].1;
                let deletion = menu::test_folder_menu(map, tile);
                assert!(deletion.is_some());
                if ui.files.tiles.borrow()[0].system {
                    assert_eq!(deletion, Some(false));
                }
                let search = ui.control(FILE_SEARCH);
                SetWindowTextW(search, wide("no-match<folder>").as_ptr());
                assert!(ui.files.tiles.borrow().is_empty());
                SetWindowTextW(search, wide("").as_ptr());
                assert_eq!(ui.files.total.get(), size);
                SendMessageW(ui.control(FILE_ANALYZE), BM_CLICK, 0, 0);
                assert!(!ui.files.folders.get() && !ui.files.running());
                SendMessageW(ui.control(FILE_ANALYZE), BM_CLICK, 0, 0);
                assert!(ui.files.folders.get() && !ui.files.running());
                assert_eq!(ui.files.total.get(), size);
                SendMessageW(ui.control(ALL_MODE), BM_CLICK, 0, 0);
                assert!(!ui.files.active.get() && !ui.files.folders.get());
            }
            SendMessageW(ui.control(LIST_MODE), BM_CLICK, 0, 0);
            ui.clear_selection(hwnd);
            SendMessageW(ui.control(DISK_MODE), BM_CLICK, 0, 0);
            assert_eq!(ui.files.drive.get(), Some(letter));
            assert!(!ui.files.running());
            SendMessageW(ui.control(CLOSE), BM_CLICK, 0, 0);
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                assert!(Instant::now() < deadline, "title bar close did not quit");
                if PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) == 0 {
                    std::thread::sleep(Duration::from_millis(2));
                } else if msg.message == WM_QUIT {
                    break;
                } else {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            assert_eq!(IsWindow(hwnd), 0);
        }
    }

    #[test]
    #[ignore = "read-only timings for installed programs and an optional STELE_BENCH_ROOT"]
    fn local_scan_timings() {
        let Some(root) = std::env::var_os("STELE_BENCH_ROOT") else {
            return;
        };
        let apps = uninstall::installed();
        let mut metadata = Vec::new();
        let mut portable = Vec::new();
        let mut extra = Vec::new();
        let drives: Vec<_> = disk::drives().iter().map(|d| d.letter).collect();
        let mut enumeration = Vec::new();
        let mut counts = (0, 0, 0);
        for run in 0..7 {
            let mut input = apps.clone();
            let start = Instant::now();
            uninstall::enrich_metadata(&mut input);
            metadata.push(start.elapsed());
            let start = Instant::now();
            let registered = uninstall::portable::registered_paths(&input);
            let mut catalog = uninstall::portable::discover(drives.clone(), registered);
            portable.push(start.elapsed());
            let start = Instant::now();
            uninstall::storage::populate(&input, &mut catalog);
            extra.push(start.elapsed());
            if run == 6 {
                let mut totals: Vec<_> = catalog
                    .data
                    .values()
                    .flatten()
                    .map(|dir| dir.bytes)
                    .collect();
                totals.sort_unstable();
                eprintln!(
                    "{} app data directories, largest {:?} bytes",
                    totals.len(),
                    totals.last()
                );
            }
            let excluded = input.iter().filter_map(|a| a.folder.clone()).collect();
            let (tx, rx) = mpsc::channel();
            let start = Instant::now();
            scan(
                PathBuf::from(&root),
                excluded,
                Arc::new(AtomicBool::new(false)),
                tx,
                MIN_BYTES,
                || {},
            );
            let result = rx.into_iter().last().unwrap();
            assert!(result.done && result.visited > 0);
            enumeration.push(start.elapsed());
            counts = (
                input.iter().filter(|a| a.size_bytes.is_some()).count(),
                result.visited,
                result.visible().len(),
            );
        }
        metadata.sort();
        enumeration.sort();
        portable.sort();
        extra.sort();
        eprintln!("portable {:?}, app data {:?}", portable[3], extra[3]);
        eprintln!(
            "7-run medians: {} apps ({} sized) {:?}, {} files ({} large) {:?}",
            apps.len(),
            counts.0,
            metadata[3],
            counts.1,
            counts.2,
            enumeration[3]
        );
    }

    #[test]
    #[ignore = "local read-only search timings on a generated directory tree"]
    fn search_timings() {
        let root = std::env::temp_dir().join(format!("stele-timing-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut apps = Vec::new();
        for i in 0..150 {
            let path = root.join(format!("Application-{i}"));
            fs::create_dir(&path).unwrap();
            let mut app = uninstall::sample_app(&format!("Application-{i}"), 'C', None);
            app.location = path.clone();
            apps.push(app);
            for j in 0..4 {
                let folder = path.join(format!("assets-{j}"));
                fs::create_dir(&folder).unwrap();
                for k in 0..8 {
                    fs::write(folder.join(format!("{k}.bin")), [1; 32]).unwrap();
                }
            }
        }
        let mut app_times = Vec::new();
        let mut file_times = Vec::new();
        for _ in 0..7 {
            let mut input = apps.clone();
            let timer = Instant::now();
            uninstall::enrich_metadata(&mut input);
            app_times.push(timer.elapsed());
            assert!(input.iter().all(|a| a.size_bytes == Some(1024)));
            let (tx, rx) = mpsc::channel();
            let timer = Instant::now();
            scan(
                root.clone(),
                Vec::new(),
                Arc::new(AtomicBool::new(false)),
                tx,
                MIN_BYTES,
                || {},
            );
            let result = rx.into_iter().last().unwrap();
            file_times.push(timer.elapsed());
            assert!(result.done && result.visited == 4800);
        }
        app_times.sort();
        file_times.sort();
        eprintln!(
            "median over 7 runs: metadata {:?}, file enumeration {:?}",
            app_times[3], file_times[3]
        );
        for app in apps {
            for j in 0..4 {
                let folder = app.location.join(format!("assets-{j}"));
                for k in 0..8 {
                    fs::remove_file(folder.join(format!("{k}.bin"))).unwrap();
                }
                fs::remove_dir(folder).unwrap();
            }
            fs::remove_dir(app.location).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }

    fn sample(path: impl Into<PathBuf>) -> FileInfo {
        FileInfo {
            path: path.into(),
            bytes: MIN_BYTES,
            system: false,
            linked: false,
        }
    }

    #[test]
    fn late_app_folders_filter_existing_and_queued_maps_without_restarting() {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut cached = Cached {
            job: Some(Scan {
                rx,
                cancel: cancel.clone(),
                late_exclusions: Vec::new(),
            }),
            data: Results {
                files: vec![
                    sample(r"C:\App\cache\large.bin"),
                    sample(r"C:\Apps\keep.zip"),
                ],
                ..Default::default()
            },
            ..Default::default()
        };
        let mut final_map = cached.data.clone();
        final_map.done = true;
        final_map.files.push(sample(r"C:\APP\more.bin"));
        final_map.files.push(sample(r"C:\data\a.zip"));
        tx.send(final_map).unwrap();
        assert!(cached.narrow('C', &[PathBuf::from("C:/app/")]));
        assert!(!cancel.load(Ordering::Relaxed));
        assert_eq!(cached.data.files.len(), 1);
        assert_eq!(cached.poll('C', null_mut()), Some(true));
        assert!(cached.job.is_none() && cached.data.done);
        assert!(cached.data.files == [sample(r"C:\Apps\keep.zip"), sample(r"C:\data\a.zip")]);
        assert!(cached.narrow('C', &[PathBuf::from("C:/app/"), PathBuf::from(r"C:\data")]));
        assert!(cached.data.files == [sample(r"C:\Apps\keep.zip")]);
        assert!(!cached.narrow('C', &[]));
    }

    #[test]
    fn late_filter_promotes_runners_up_and_detects_when_rescan_is_needed() {
        let mut data = Results {
            files: (0..=LIMIT)
                .map(|n| sample(format!(r"C:\{n}\data")))
                .collect(),
            truncated: true,
            ..Default::default()
        };
        assert_eq!(data.visible().len(), LIMIT);
        assert!(data.restrict(&[r"c:\0\".into()]));
        assert_eq!(data.visible().len(), LIMIT);
        assert_eq!(
            data.visible()[LIMIT - 1].path,
            PathBuf::from(format!(r"C:\{LIMIT}\data"))
        );
        assert!(!data.restrict(&[r"c:\1\".into()]));
        data.truncated = false;
        data.files[0].linked = true;
        assert!(!data.restrict(&[r"c:\2\".into()]));
    }

    #[test]
    fn scan_orders_files_and_skips_known_apps() {
        let root = std::env::temp_dir().join(format!(
            "stele-scan-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("app")).unwrap();
        fs::create_dir(root.join("apps")).unwrap();
        fs::create_dir(root.join("apps/nested")).unwrap();
        let files = [
            ("a", 40),
            ("b", 50),
            ("tiny", 1),
            ("app/skip", 60),
            ("apps/nested/skip", 70),
            ("apps/keep", 20),
        ];
        for (name, size) in files {
            fs::write(root.join(name), vec![1; size]).unwrap();
        }
        let (tx, rx) = mpsc::channel();
        scan(
            root.clone(),
            vec![root.join("app"), root.join("APPS/Nested")],
            Arc::new(AtomicBool::new(false)),
            tx,
            10,
            || {},
        );
        let result = rx.into_iter().last().unwrap();
        for (name, _) in files {
            fs::remove_file(root.join(name)).unwrap();
        }
        fs::remove_dir(root.join("app")).unwrap();
        fs::remove_dir(root.join("apps/nested")).unwrap();
        fs::remove_dir(root.join("apps")).unwrap();
        fs::remove_dir(root).unwrap();
        assert!(result.done);
        assert_eq!(
            result.files.iter().map(|f| f.bytes).collect::<Vec<_>>(),
            [50, 40, 20]
        );
    }

    #[test]
    fn system_labels_use_attributes_and_system_locations() {
        let windows = Path::new(r"C:\Windows");
        assert!(system_path(
            Path::new(r"C:\Windows\System32\example.dll"),
            windows,
            0
        ));
        assert!(system_path(Path::new(r"D:\pagefile.sys"), windows, 0));
        let private = Path::new(r"D:\data\pagefile.sys");
        assert!(!system_path(private, windows, 0));
        assert!(system_path(private, windows, FILE_ATTRIBUTE_SYSTEM));
    }
}
