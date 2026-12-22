mod folders;
use super::*;
pub(super) use folders::loose_files;
use folders::scan;
use std::cell::OnceCell;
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
    // Non-overlapping map contribution and full length are different for
    // folders, sparse files and compressed files.
    bytes: u64,
    logical: u64,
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
    groups: Option<Arc<folders::Groups>>,
}

impl Results {
    fn visible(&self) -> &[FileInfo] {
        &self.files[..self.files.len().min(LIMIT)]
    }

    fn remove(&mut self, path: &Path, portable: Option<u64>) {
        if let Some(groups) = &mut self.groups {
            let file = self.files.iter().find(|f| f.path == path);
            Arc::make_mut(groups).remove(path, file, portable);
        }
        self.files.retain(|f| !f.path.starts_with(path));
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
    // Snapshots already queued before a recycle must not bring it back.
    removed: Vec<(PathBuf, Option<u64>)>,
    late_exclusions: Vec<String>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Results>,
}
impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

type ArtSlot = Rc<OnceCell<Art>>;

pub(super) struct Art {
    icon: Option<uninstall::AppIcon>,
    pub blur: Option<visuals::IconBlur>,
}

// Shell handlers can block for hundreds of milliseconds. Look up each type
// once on a worker, and only transfer the owned HICON back to the UI.
struct TypeIcons {
    request: mpsc::Sender<String>,
    ready: Receiver<(String, Option<uninstall::IconHandle>)>,
}

impl TypeIcons {
    fn start() -> Self {
        let (request, queue) = mpsc::channel::<String>();
        let (tx, ready) = mpsc::channel();
        std::thread::spawn(move || unsafe {
            let Ok(_com) = system::shell_apartment() else {
                return;
            };
            for ext in queue {
                let mut info = SHFILEINFOW::default();
                // Only pass a synthetic type name, never the scanned file path.
                let icon = (SHGetFileInfoW(
                    wide(&format!("file.{ext}")).as_ptr(),
                    windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
                    &mut info,
                    size_of::<SHFILEINFOW>() as u32,
                    SHGFI_ICON | SHGFI_USEFILEATTRIBUTES,
                ) != 0
                    && !info.hIcon.is_null())
                .then(|| uninstall::IconHandle::from_owned(info.hIcon));
                if tx.send((ext, icon)).is_err() {
                    break;
                }
            }
        });
        Self { request, ready }
    }
}

impl Art {
    fn new(icon: Option<uninstall::IconHandle>, system: bool) -> Self {
        let mut art = Self {
            icon: icon.map(Into::into),
            blur: None,
        };
        unsafe {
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

#[derive(Clone, Eq, PartialEq, Hash)]
pub(super) enum ItemKey {
    Software(uninstall::Id),
    Capacity(disk::Capacity),
    Path(PathBuf),
}

pub(super) struct Tile {
    pub capacity: Option<disk::Capacity>,
    pub app: Option<(usize, uninstall::Id)>,
    pub path: PathBuf,
    pub label: String,
    pub bytes: u64,
    pub logical: u64,
    pub system: bool,
    pub folder: bool,
    pub art: Option<ArtSlot>,
}

impl Tile {
    pub fn capacity(kind: disk::Capacity, bytes: u64) -> Self {
        Self {
            capacity: Some(kind),
            app: None,
            path: PathBuf::new(),
            label: kind.label().into(),
            bytes,
            logical: bytes,
            system: false,
            folder: false,
            art: None,
        }
    }

    pub fn size_label(&self) -> String {
        if self.app.is_some() || self.capacity.is_some() {
            disk::bytes(self.logical)
        } else {
            disk::file_size(self.logical)
        }
    }

    pub fn key(&self) -> ItemKey {
        if let Some(kind) = self.capacity {
            return ItemKey::Capacity(kind);
        }
        match &self.app {
            Some((_, id)) => ItemKey::Software(id.clone()),
            None => ItemKey::Path(self.path.clone()),
        }
    }

    pub fn program<'a>(&self, programs: &'a [uninstall::App]) -> Option<&'a uninstall::App> {
        let (index, id) = self.app.as_ref()?;
        programs.get(*index).filter(|a| a.id == *id)
    }

    pub fn draw_icon(&self, dc: HDC, x: i32, y: i32, size: i32, text: u32) {
        if let Some(kind) = self.capacity {
            let pad = size / 8;
            visuals::rounded_rect(
                dc,
                rect(x + pad, y + pad, x + size - pad, y + size - pad),
                size / 2,
                kind.color(),
            );
        } else if let Some(art) = &self.art {
            if let Some(art) = art.get() {
                art.draw(dc, x, y, size, self.system);
            } else {
                visuals::glyph(dc, x, y, size, text, Glyph::Document);
            }
        } else {
            let color = if text == BG {
                BG
            } else if self.system {
                AMBER
            } else {
                disk::OTHER
            };
            visuals::glyph(
                dc,
                x,
                y,
                size,
                color,
                if self.is_recycle_bin() {
                    Glyph::RecycleBin
                } else if self.system && !self.folder {
                    Glyph::Privacy
                } else {
                    Glyph::Folder
                },
            );
        }
    }

    pub fn is_recycle_bin(&self) -> bool {
        self.folder && self.system && system::is_recycle_bin(&self.path)
    }
}

#[derive(Default)]
struct Cached {
    recycled: Option<FileInfo>,
    folders: Option<folders::Breakdown>,
    total: u64,
    excluded: Vec<PathBuf>,
    job: Option<Scan>,
    data: Results,
    watch: Option<file_watch::Watch>,
    changed_at: Option<Instant>,
    selected: Option<ItemKey>,
}

impl Cached {
    // The groups already discount the visible files and known software sizes.
    fn entries(&self) -> impl Iterator<Item = (&FileInfo, bool)> {
        let files = self.data.visible().iter().map(|f| (f, false));
        let folders = self
            .folders
            .iter()
            .flat_map(|f| &f.files)
            .map(|f| (f, true));
        files
            .chain(folders)
            .chain(self.recycled.iter().map(|f| (f, true)))
    }

    fn update_bin(&mut self, drive: disk::Drive) -> bool {
        let Some(bytes) = drive.recycled else {
            return false;
        };
        if self.recycled.as_ref().map_or(0, |f| f.bytes) == bytes {
            return false;
        }
        self.recycled = (bytes > 0).then(|| FileInfo {
            path: drive.bin_path(),
            bytes,
            logical: bytes,
            system: true,
            linked: false,
        });
        true
    }

    fn remove(&mut self, letter: char, path: &Path, portable: Option<u64>) {
        self.data.remove(path, portable);
        self.folders = None;
        self.excluded.retain(|folder| !folder.starts_with(path));
        if matches!(&self.selected, Some(ItemKey::Path(p)) if p.starts_with(path)) {
            self.selected = None;
        }
        if let Some(job) = &mut self.job {
            job.removed.push((path.to_owned(), portable));
        } else if self.data.done {
            // Discard the notification for the move we just accounted for.
            self.watch_results(letter);
        }
    }

    fn running(&self) -> bool {
        self.job.is_some()
    }

    fn ensure_folders(&mut self, letter: char, ui: &Ui) -> bool {
        let Some(groups) = self.data.groups.as_ref() else {
            return false;
        };
        if self
            .folders
            .as_ref()
            .is_some_and(|f| f.estimate == ui.disk.drive_estimate.get())
        {
            return false;
        }
        self.folders = Some(groups.breakdown(letter, ui, self.data.visible()));
        true
    }

    fn begin(&mut self, letter: char, hwnd: HWND) {
        let total = self.total;
        // A rescan retains the complete previous map. Only its final result
        // can replace that map, so don't allocate or post discarded snapshots.
        let show_progress = self.data.groups.is_none();
        let excluded = self.excluded.clone();
        self.watch = None;
        self.changed_at = None;
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        self.job = Some(Scan {
            removed: Vec::new(),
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
                #[cfg(test)]
                let walk_start = Instant::now();
                scan(
                    PathBuf::from(format!("{letter}:\\")),
                    excluded,
                    stop.clone(),
                    tx,
                    MIN_BYTES,
                    show_progress.then_some(notify),
                );
                #[cfg(test)]
                if std::env::var_os("STELE_BENCH_OPEN").is_some() {
                    eprintln!("directory walk {:?}", walk_start.elapsed());
                }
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
        if let Some(result) = &mut latest {
            for (path, portable) in &job.removed {
                result.remove(path, *portable);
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
        let changed = self.data.visible() != result.visible() || result.groups.is_some();
        self.folders = None;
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
        self.changed_at = None;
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

#[derive(Default)]
pub(super) struct Analysis {
    pub active: Cell<bool>,
    cache: RefCell<HashMap<char, Cached>>,
    pub tiles: RefCell<Vec<Tile>>,
    binding: RefCell<Option<(char, bool, String)>>,
    pub total: Cell<u64>,
    art: RefCell<HashMap<(bool, String), ArtSlot>>,
    icons: OnceCell<TypeIcons>,
    drive: Cell<Option<char>>,
}
impl Analysis {
    fn file_art(&self, file: &FileInfo) -> ArtSlot {
        let ext = if file.system {
            String::new()
        } else {
            file.path
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase()
        };
        self.art
            .borrow_mut()
            .entry((file.system, ext))
            .or_insert_with_key(|(system, ext)| {
                if *system {
                    return Rc::new(OnceCell::from(Art::new(None, true)));
                }
                let icons = self.icons.get_or_init(TypeIcons::start);
                let _ = icons.request.send(ext.clone());
                Rc::new(OnceCell::new())
            })
            .clone()
    }

    // Drain in batches with scan notifications and the UI timer. Each tile
    // shares its type slot, so this never changes the list or its selection.
    fn collect_file_icons(&self) -> bool {
        let Some(icons) = self.icons.get() else {
            return false;
        };
        let art = self.art.borrow();
        let mut changed = false;
        for (ext, icon) in icons.ready.try_iter() {
            if let Some(slot) = art.get(&(false, ext)) {
                changed |= slot.set(Art::new(icon, false)).is_ok();
            }
        }
        changed
    }

    pub fn whole_drive(&self) -> bool {
        self.active.get()
            && self
                .binding
                .borrow()
                .as_ref()
                .is_some_and(|(_, all, query)| *all && query.is_empty())
    }

    pub fn metadata_changed(&self) {
        self.binding.take();
        for entry in self.cache.borrow_mut().values_mut() {
            if entry.data.groups.is_some() {
                entry.folders = None;
            }
        }
    }

    pub fn all_bytes(&self) -> f64 {
        self.drive
            .get()
            .and_then(|drive| {
                self.cache
                    .borrow()
                    .get(&drive)
                    .map(|c| c.entries().map(|(f, _)| f.bytes as f64).sum())
            })
            .unwrap_or(0.)
    }
    pub fn running(&self) -> bool {
        self.drive
            .get()
            .is_some_and(|d| self.cache.borrow().get(&d).is_some_and(Cached::running))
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

impl Ui {
    fn selected_tile_key(&self) -> Option<ItemKey> {
        self.files
            .tiles
            .borrow()
            .get(self.selected(FILE_LIST)?)
            .map(Tile::key)
    }

    fn remember_file(&self) {
        if self.files.active.get()
            && let Some(drive) = self.files.drive.get()
            && let Some(entry) = self.files.cache.borrow_mut().get_mut(&drive)
        {
            entry.selected = self.selected_tile_key();
        }
    }

    pub(super) fn close_analysis(&self, hwnd: HWND) {
        self.remember_file();
        self.files.active.set(false);
        self.disk.hot.set(None);
        self.disk.areas.borrow_mut().clear();
        unsafe {
            InvalidateRect(self.control(DISK_MAP), null(), 0);
            InvalidateRect(hwnd, null(), 0);
        }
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
                        entry.total != d.total
                            || entry.excluded != self.excluded_folders()
                            || (entry.data.groups.is_some() && entry.folders.is_none())
                    })
        });
        if changed || (self.disk.all.get() && !self.files.active.get()) {
            self.prepare_analysis(hwnd, self.disk.all.get() || self.files.active.get(), false);
        } else if self.disk.all.get() {
            self.filter_files(hwnd, self.selected_tile_key().as_ref());
        }
    }

    pub(super) fn start_analysis(&self, hwnd: HWND) {
        self.prepare_analysis(hwnd, true, false);
    }

    fn prepare_analysis(&self, hwnd: HWND, open: bool, force: bool) {
        let Some(d) = self.current_drive() else {
            self.files.drive.set(None);
            self.files.binding.take();
            self.files.tiles.borrow_mut().clear();
            self.files.total.set(0);
            self.close_analysis(hwnd);
            self.reset_scope(hwnd);
            self.show_page_controls(hwnd);
            return;
        };
        self.remember_file();
        let drive_changed = self.files.drive.get() != Some(d.letter);
        let enter = open && (!self.files.active.get() || drive_changed);
        if drive_changed {
            self.cancel_map_motion();
            self.files.binding.take();
            self.files.tiles.borrow_mut().clear();
            self.disk.hot.set(None);
            self.disk.areas.borrow_mut().clear();
        }
        if enter {
            self.files.active.set(true);
        }
        self.files.drive.set(Some(d.letter));
        let excluded = self.excluded_folders();
        let mut cache = self.files.cache.borrow_mut();
        let entry = cache.entry(d.letter).or_default();
        if entry.total != d.total {
            *entry = Cached::default();
        }
        let bin_changed = entry.update_bin(d);
        let changed = entry.excluded != excluded;
        let stale = entry.job.is_none()
            && (!entry.data.done
                || (self.removal_status.get().is_none()
                    && entry.watch.as_ref().is_some_and(file_watch::Watch::dirty)));
        if force || stale || (changed && !entry.narrow(d.letter, &excluded)) {
            entry.total = d.total;
            entry.excluded = excluded;
            entry.begin(d.letter, hwnd);
        }
        let regrouped = entry.ensure_folders(d.letter, self) || bin_changed;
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
        if changed || stale || force || regrouped {
            self.files.binding.take();
        }
        if open || drive_changed || changed || stale || force || regrouped {
            self.filter_files(hwnd, selected.as_ref());
        }
        if enter {
            self.show_page_controls(hwnd);
            unsafe {
                SetFocus(self.control(DISK_MAP));
            }
        }
    }

    pub(super) fn refresh_bin(&self, hwnd: HWND, drive: disk::Drive) -> bool {
        if self.files.drive.get() != Some(drive.letter)
            || !self
                .files
                .cache
                .borrow_mut()
                .get_mut(&drive.letter)
                .is_some_and(|entry| entry.update_bin(drive))
        {
            return false;
        }
        if self.files.binding.take().is_some() {
            let list = self.control(FILE_LIST);
            let selected = self.selected_tile_key();
            let row = self.selected(FILE_LIST);
            let offset = unsafe { SendMessageW(list, scroll::POSITION, 0, 0) };
            self.filter_files(hwnd, selected.as_ref());
            self.restore_after_removal(
                FILE_LIST,
                row,
                offset,
                self.selected_tile_key() != selected,
            );
        }
        true
    }

    pub(super) fn path_removed(&self, hwnd: HWND, path: &Path, drives: Vec<disk::Drive>) {
        let active = self.files.drive.get();
        let selected = self.selected_tile_key();
        let list_id = self.disk_list();
        let old_row = self.selected(list_id);
        let list = self.control(list_id);
        let offset = unsafe { SendMessageW(list, scroll::POSITION, 0, 0) };
        let previous = self.selected_program().map(|a| a.id);
        let portable = self
            .programs
            .borrow()
            .iter()
            .find(|app| app.portable() && app.location == path)
            .map(|app| app.size_bytes.unwrap_or(0));
        let mut current = false;
        for (&letter, entry) in self.files.cache.borrow_mut().iter_mut() {
            if !path.starts_with(format!("{letter}:\\")) {
                continue;
            }
            entry.remove(letter, path, portable);
            current = active == Some(letter);
        }
        if current || portable.is_some() {
            self.files.binding.take();
        }
        let drive_changed = self.update_drives(hwnd, drives);
        if portable.is_some() {
            self.portable_job.take();
            self.programs
                .borrow_mut()
                .retain(|app| !app.portable() || app.location != path);
        }
        if portable.is_some() || drive_changed {
            self.filter_programs(hwnd, previous.clone());
        }
        if current
            && !drive_changed
            && let Some(letter) = active
        {
            if let Some(entry) = self.files.cache.borrow_mut().get_mut(&letter) {
                entry.ensure_folders(letter, self);
            }
            self.filter_files(hwnd, selected.as_ref());
        }
        if !drive_changed && (current || portable.is_some()) && self.disk_list() == list_id {
            // If the selected row disappeared, keep its neighbour and the
            // previous pixel offset, even when the search has no matches.
            let lost = if list_id == FILE_LIST {
                self.selected_tile_key() != selected
            } else {
                self.selected_program().map(|app| app.id) != previous
            };
            self.restore_after_removal(list_id, old_row, offset, lost);
        }
    }

    fn restore_after_removal(
        &self,
        list_id: usize,
        old_row: Option<usize>,
        offset: isize,
        lost: bool,
    ) {
        let list = self.control(list_id);
        unsafe {
            let count = SendMessageW(list, LB_GETCOUNT, 0, 0);
            if lost
                && count > 0
                && let Some(row) = old_row
            {
                SendMessageW(list, LB_SETCURSEL, row.min(count as usize - 1), 0);
            }
            SendMessageW(list, scroll::SEEK, 0, offset);
        }
        self.sync_program_buttons();
    }

    pub(super) fn poll_analysis(&self, hwnd: HWND) {
        if unsafe { !GetCapture().is_null() } {
            return;
        }
        if self.files.collect_file_icons() {
            self.disk.discard_frame();
            if self.files.active.get() {
                unsafe {
                    InvalidateRect(self.control(DISK_MAP), null(), 0);
                    InvalidateRect(self.control(FILE_LIST), null(), 0);
                }
            }
        }
        let active = self.files.drive.get();
        let mut update = None;
        let mut stale = false;
        for (&letter, entry) in self.files.cache.borrow_mut().iter_mut() {
            let result = entry.poll(letter, hwnd);
            if Some(letter) != active {
                continue;
            }
            let regrouped = self.disk.active.get()
                && self.page.get() == UNINSTALL
                && entry.ensure_folders(letter, self);
            update = if regrouped { Some(true) } else { result };
            if update == Some(true) {
                self.files.binding.take();
            }
            if self.removal_status.get().is_none()
                && entry.watch.as_ref().is_some_and(file_watch::Watch::dirty)
            {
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
            self.label(
                FILE_STOP,
                if self.files.running() {
                    "停止分析"
                } else {
                    "重新分析"
                },
            );
            if changed {
                let selected = self.selected_tile_key();
                self.filter_files(hwnd, selected.as_ref());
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

    // Free space changes independently of the scanner. Refresh the amounts
    // without resetting the native list unless the ordering actually changes.
    pub(super) fn refresh_capacity(&self, hwnd: HWND) {
        if !self
            .files
            .binding
            .borrow()
            .as_ref()
            .is_some_and(|(_, all, _)| *all)
        {
            return;
        }
        let Some(drive) = self.current_drive().filter(|d| {
            self.files.active.get()
                && Some(d.letter) == self.files.drive.get()
                && self.disk.all.get()
        }) else {
            self.files.binding.take();
            return;
        };
        let rows = self.capacity_rows(drive);
        let mut tiles = self.files.tiles.borrow_mut();
        let query = self.files.binding.borrow();
        let text = &query.as_ref().unwrap().2;
        let mut rebind = false;
        for (kind, bytes) in rows {
            let match_row = tiles.iter_mut().find(|t| t.capacity == Some(kind));
            let show = bytes > 0 && kind.label().contains(text);
            if show != match_row.is_some() {
                rebind = true;
                break;
            }
            if let Some(tile) = match_row {
                tile.bytes = bytes;
                tile.logical = bytes;
            }
        }
        drop(query);
        rebind |= tiles
            .windows(2)
            .any(|pair| pair[0].logical < pair[1].logical);
        self.files
            .total
            .set(tiles.iter().map(|t| t.bytes).fold(0, u64::saturating_add));
        drop(tiles);
        if rebind {
            self.files.binding.take();
            self.filter_files(hwnd, self.selected_tile_key().as_ref());
        } else {
            unsafe {
                InvalidateRect(self.control(FILE_LIST), null(), 0);
            }
        }
    }

    fn filter_files(&self, hwnd: HWND, keep: Option<&ItemKey>) {
        unsafe {
            InvalidateRect(hwnd, null(), 0);
        }
        if !self.files.active.get() {
            return;
        }
        let text = window_text(self.control(FILE_SEARCH)).trim().to_lowercase();
        let Some(drive) = self.files.drive.get() else {
            return;
        };
        let key = (drive, self.disk.all.get(), text);
        // The hidden native list retains its items, scroll offset and selection.
        if self.files.binding.borrow().as_ref() == Some(&key)
            && self.selected_tile_key().as_ref() == keep
        {
            return;
        }
        #[cfg(test)]
        let start = Instant::now();
        let mut tiles = Vec::new();
        let cache = self.files.cache.borrow();
        let Some(entry) = cache.get(&drive) else {
            return;
        };
        let text = &key.2;
        for (file, folder) in entry.entries() {
            if !text.is_empty()
                && !(file.system && text == "系统")
                && !(folder && system::is_recycle_bin(&file.path) && "回收站".contains(text))
                && !file.path.to_string_lossy().to_lowercase().contains(text)
            {
                continue;
            }
            let art = (!folder).then(|| self.files.file_art(file));
            let name = if folder {
                folders::name(&file.path)
            } else {
                file.path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            };
            tiles.push(Tile {
                capacity: None,
                app: None,
                path: file.path.clone(),
                label: if file.system {
                    format!("系统 / {name}")
                } else {
                    name
                },
                bytes: file.bytes,
                logical: file.logical,
                system: file.system,
                folder,
                art,
            });
        }
        drop(cache);
        if self.disk.all.get()
            && let Some(drive) = self.current_drive()
        {
            for (kind, bytes) in self.capacity_rows(drive) {
                if bytes > 0 && kind.label().contains(text) {
                    tiles.push(Tile::capacity(kind, bytes));
                }
            }
            for (index, app) in self.programs.borrow().iter().enumerate() {
                let Some(bytes) = app.bytes_on(Some(drive.letter)).filter(|&n| n > 0) else {
                    continue;
                };
                if !text.is_empty() && !app.search_key.contains(text) {
                    continue;
                }
                let path = app
                    .directories_on(drive.letter)
                    .next()
                    .map(PathBuf::as_path)
                    .or_else(|| app.install_location())
                    .unwrap_or_else(|| Path::new(""));
                tiles.push(Tile {
                    capacity: None,
                    app: Some((index, app.id.clone())),
                    path: path.to_owned(),
                    label: app.name.clone(),
                    bytes,
                    logical: bytes,
                    system: false,
                    folder: false,
                    art: None,
                });
            }
        }
        tiles.sort_by(|a, b| {
            b.logical
                .cmp(&a.logical)
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.path.cmp(&b.path))
        });
        self.files
            .total
            .set(tiles.iter().map(|f| f.bytes).fold(0, u64::saturating_add));
        let selected = keep.and_then(|key| {
            tiles.iter().position(|t| match (key, &t.app) {
                (ItemKey::Software(id), Some((_, other))) => id == other,
                (ItemKey::Capacity(kind), None) => t.capacity == Some(*kind),
                (ItemKey::Path(path), None) => t.capacity.is_none() && path == &t.path,
                _ => false,
            })
        });
        let labels: Vec<_> = tiles.iter().map(|t| t.label.clone()).collect();
        self.files.binding.replace(Some(key));
        self.disk.invalidate_map(self.control(DISK_MAP));
        *self.files.tiles.borrow_mut() = tiles;
        #[cfg(test)]
        let prepare = start.elapsed();
        self.replace_list(FILE_LIST, &labels, selected);
        #[cfg(test)]
        if std::env::var_os("STELE_BENCH_OPEN").is_some() {
            eprintln!(
                "{} tiles prepared {prepare:?}, list {:?}",
                labels.len(),
                start.elapsed() - prepare
            );
        }
        self.sync_program_buttons();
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
            FILE_LIST if notification == LBN_SELCHANGE => {
                self.cleared.set(false);
                self.sync_program_buttons();
                unsafe {
                    InvalidateRect(self.control(DISK_MAP), null(), 0);
                }
            }
            FILE_LIST if notification == LBN_DBLCLK => {
                if self.selected_program().is_some() {
                    self.command(hwnd, STANDARD, 0);
                    return;
                }
                let item = self.selected(FILE_LIST).and_then(|i| {
                    self.files
                        .tiles
                        .borrow()
                        .get(i)
                        .filter(|t| t.capacity.is_none())
                        .map(|t| (t.path.clone(), t.folder))
                });
                if let Some((path, folder)) = item {
                    if folder {
                        self.open_folder(hwnd, &path);
                    } else {
                        self.select_file(hwnd, &path);
                    }
                }
            }
            FILE_STOP if notification == 0 => {
                if self.files.running() {
                    if let Some(drive) = self.files.drive.get()
                        && let Some(entry) = self.files.cache.borrow_mut().get_mut(&drive)
                    {
                        if entry.job.take().is_some() {
                            entry.data.done = false;
                        }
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
        let data = &entry.data;
        let tiles = self.files.tiles.borrow();
        let count = tiles.len();
        let capacity = if self.files.whole_drive() {
            format!("总容量 {}", disk::bytes(entry.total))
        } else {
            disk::bytes(self.files.total.get())
        };
        if let Some(f) = self
            .disk
            .hot
            .get()
            .or_else(|| self.selected(FILE_LIST))
            .and_then(|i| tiles.get(i))
        {
            p.text(
                x,
                l.detail_top(),
                l.width - 296,
                DETAIL_LINE,
                &f.label,
                15,
                600,
                if f.system { AMBER } else { TEXT },
                DT_LEFT,
            );
            p.text(
                x + l.width - 296,
                l.detail_top(),
                296,
                DETAIL_LINE,
                &if f.logical != f.bytes {
                    format!(
                        "大小 {}   /   图中计入 {}",
                        f.size_label(),
                        disk::bytes(f.bytes)
                    )
                } else {
                    format!(
                        "{}   /   {}",
                        f.size_label(),
                        disk::percent(f.bytes as f64, entry.total)
                    )
                },
                13,
                500,
                EMPHASIS,
                DT_RIGHT,
            );
            p.text(
                x,
                l.detail_top() + DETAIL_LINE,
                l.width,
                DETAIL_LINE,
                &f.capacity.map_or_else(
                    || {
                        if f.is_recycle_bin() {
                            "仅统计当前磁盘，双击打开所有磁盘的回收站".into()
                        } else {
                            f.path.to_string_lossy()
                        }
                    },
                    |kind| kind.description().into(),
                ),
                12,
                400,
                MUTED,
                DT_LEFT | DT_PATH_ELLIPSIS,
            );
        }
        let status = if let Some(removing) = self.removal_status.get() {
            removing
        } else if entry.job.is_some() {
            "正在分析文件和文件夹"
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
            l.width - ACTION_WIDTH - BUTTON_SPACING,
            CONTROL_HEIGHT,
            &format!(
                "{status}   /   {count} 项   /   {capacity}   /   跳过 {}",
                data.skipped
            ),
            12,
            400,
            EMPHASIS,
            DT_LEFT,
        );
    }

    #[cfg(test)]
    pub(super) unsafe fn test_file_results(&self, hwnd: HWND) {
        assert!(!self.files.active.get());
        assert!(self.files.running());
        let mut cache = self.files.cache.borrow_mut();
        let entry = cache.get_mut(&'C').unwrap();
        entry.job.take();
        self.files.binding.take();
        entry.data.done = true;
        entry.data.files = vec![FileInfo {
            path: PathBuf::from(r"C:\Windows\system.bin"),
            bytes: 9,
            logical: 9,
            system: true,
            linked: false,
        }];
        entry.folders = Some(folders::Breakdown {
            estimate: self.disk.drive_estimate.get(),
            files: vec![FileInfo {
                path: PathBuf::from(r"C:\data\sample"),
                bytes: 3,
                logical: 3,
                system: false,
                linked: false,
            }],
        });
        drop(cache);
        self.filter_files(hwnd, None);
        UpdateWindow(self.control(DISK_MAP));
    }

    #[cfg(test)]
    pub(super) unsafe fn test_overview(&self, hwnd: HWND) {
        let map = self.control(DISK_MAP);
        let list = self.control(FILE_LIST);
        UpdateWindow(map);
        self.change_view(hwnd, ALL_MODE);
        self.check_map_motion();
        assert_eq!(SendMessageW(list, LB_GETCOUNT, 0, 0), 7);
        assert_eq!(
            self.files
                .tiles
                .borrow()
                .iter()
                .map(|t| t.bytes)
                .collect::<Vec<_>>(),
            [35, 30, 15, 9, 6, 3, 2]
        );
        self.finish_map_motion();
        assert_eq!(self.disk.areas.borrow().len(), 7);
        for (row, kind) in [
            (0, disk::Capacity::Free),
            (4, disk::Capacity::Unaccounted),
            (6, disk::Capacity::Reserved),
        ] {
            let tile = self
                .disk
                .areas
                .borrow()
                .iter()
                .find(|(i, _)| *i == row)
                .unwrap()
                .1;
            let pos = pack_point(POINT {
                x: (tile.left + tile.right) / 2,
                y: (tile.top + tile.bottom) / 2,
            });
            SendMessageW(map, WM_MOUSEMOVE, 0, pos);
            assert_eq!(self.disk.hot.get(), Some(row));
            SendMessageW(map, WM_LBUTTONDOWN, 0, pos);
            SendMessageW(map, WM_LBUTTONUP, 0, pos);
            assert_eq!(self.selected(FILE_LIST), Some(row));
            assert!(self.selected_tile_key() == Some(ItemKey::Capacity(kind)));
            assert!(self.selected_program().is_none());
            self.command(hwnd, FILE_LIST, LBN_DBLCLK);
            self.file_menu(hwnd, POINT::default(), row);
            assert!(self.pending_alerts.borrow().is_empty());
        }
        SendMessageW(map, WM_MOUSELEAVE, 0, 0);
        self.check_capacity_refresh(hwnd);
        SetWindowTextW(self.control(FILE_SEARCH), wide("可用").as_ptr());
        assert_eq!(SendMessageW(list, LB_GETCOUNT, 0, 0), 1);
        assert_eq!(
            self.files.tiles.borrow()[0].capacity,
            Some(disk::Capacity::Free)
        );
        SetWindowTextW(self.control(FILE_SEARCH), wide("").as_ptr());
        SendMessageW(list, LB_SETCURSEL, 2, 0);
        self.command(hwnd, FILE_LIST, LBN_SELCHANGE);
        assert_eq!(self.selected_program().unwrap().name, "Beta");
        assert_eq!(IsWindowEnabled(self.control(FORCE)), 0);
        SendMessageW(list, LB_SETCURSEL, 5, 0);
        self.command(hwnd, FILE_LIST, LBN_SELCHANGE);
        assert!(self.selected_program().is_none());
        assert!(self.files.tiles.borrow()[5].folder);
        SetWindowTextW(self.control(FILE_SEARCH), wide("Beta").as_ptr());
        assert_eq!(SendMessageW(list, LB_GETCOUNT, 0, 0), 1);
        SetWindowTextW(self.control(FILE_SEARCH), wide("").as_ptr());
        self.test_cached_removal(hwnd);
    }

    #[cfg(test)]
    unsafe fn test_cached_removal(&self, hwnd: HWND) {
        let list = self.control(FILE_LIST);
        let search = self.control(FILE_SEARCH);
        let saved = self.files.cache.borrow_mut().remove(&'C').unwrap();
        let mut entry = Cached {
            total: 100,
            data: Results {
                done: true,
                visited: 1234,
                ..Default::default()
            },
            ..Default::default()
        };
        for n in 0..80 {
            entry.data.files.push(FileInfo {
                path: PathBuf::from(format!(r"C:\fixture\{n:02}.bin")),
                bytes: 1,
                logical: 1,
                system: false,
                linked: false,
            });
        }
        self.files.cache.borrow_mut().insert('C', entry);
        SetWindowTextW(search, wide("fixture").as_ptr());
        SendMessageW(list, LB_SETCURSEL, 41, 0);
        self.command(hwnd, FILE_LIST, LBN_SELCHANGE);
        let offset = SendMessageW(list, LB_GETITEMHEIGHT, 0, 0) * 37 + 3;
        SendMessageW(list, scroll::SEEK, 0, offset);
        SendMessageW(hwnd, WM_THEMECHANGED, 0, 0);
        UpdateWindow(list);
        UpdateWindow(self.control(DISK_MAP));
        assert_eq!(self.selected(FILE_LIST), Some(41));
        assert_eq!(SendMessageW(list, scroll::POSITION, 0, 0), offset);
        assert!(!self.files.running());
        let saved_drives = vec![
            self.current_drive().unwrap(),
            disk::Drive {
                letter: 'D',
                total: 100,
                free: 20,
                reserved: 0,
                recycled: None,
            },
        ];
        for n in 41..=42 {
            let path = PathBuf::from(format!(r"C:\fixture\{n:02}.bin"));
            assert_eq!(self.files.tiles.borrow()[41].path, path);
            let mut drives = saved_drives.clone();
            drives[0].recycled = Some(n - 40);
            self.finish_work(hwnd, Work::RemovedPath(path, Ok(drives)));
            self.poll_analysis(hwnd);
            UpdateWindow(self.control(DISK_MAP));
            assert_eq!(window_text(search), "fixture");
            assert_eq!(self.selected(FILE_LIST), Some(41));
            assert_eq!(SendMessageW(list, scroll::POSITION, 0, 0), offset);
            let cache = self.files.cache.borrow();
            let current = &cache[&'C'];
            assert!(current.data.done && current.job.is_none());
            assert_eq!(current.data.visited, 1234);
            assert_eq!(current.recycled.as_ref().unwrap().bytes, n - 40);
        }
        assert_eq!(self.files.tiles.borrow().len(), 78);
        SetWindowTextW(search, wide("回收站").as_ptr());
        assert_eq!(self.files.tiles.borrow().len(), 1);
        assert!(self.files.tiles.borrow()[0].is_recycle_bin());
        let map = self.control(DISK_MAP);
        UpdateWindow(map);
        let tile = self.disk.areas.borrow()[0].1;
        // Sample away from the glyph and text. The bin uses its icon texture
        // instead of the uniform amber background of protected directories.
        let dc = GetDC(map);
        let y = tile.top + (tile.bottom - tile.top) / 4;
        let samples =
            [1, 3, 7, 9].map(|x| GetPixel(dc, tile.left + (tile.right - tile.left) * x / 10, y));
        ReleaseDC(map, dc);
        assert!(
            samples
                .iter()
                .any(|&c| c != CLR_INVALID && c != blend(PANEL, AMBER, 0.25))
        );
        assert_eq!(menu::test_folder_menu(map, tile), None);
        if std::env::var_os("STELE_TEST_OPEN_BIN").is_some() {
            let point = pack_point(POINT {
                x: (tile.left + tile.right) / 2,
                y: (tile.top + tile.bottom) / 2,
            });
            SendMessageW(map, WM_LBUTTONDBLCLK, 0, point);
            SendMessageW(list, WM_LBUTTONDBLCLK, 0, pack_point(POINT { x: 8, y: 8 }));
            assert!(self.pending_alerts.borrow().is_empty());
        }
        // Simulate the completion only. Never empty the user's actual bin.
        let mut emptied = saved_drives.clone();
        emptied[0].recycled = Some(0);
        emptied[0].free += 2;
        self.finish_work(hwnd, Work::EmptiedBin(emptied, Ok(())));
        assert!(self.files.tiles.borrow().is_empty());
        assert_eq!(window_text(search), "回收站");
        assert!(!self.files.running());
        assert_eq!(self.current_drive().unwrap().free, saved_drives[0].free + 2);
        self.files.cache.borrow_mut().insert('C', saved);
        self.update_drives(hwnd, saved_drives);
        SetWindowTextW(search, wide("").as_ptr());
    }

    #[cfg(test)]
    pub(super) unsafe fn test_file_map(&self) {
        let map = self.control(DISK_MAP);
        let list = self.control(FILE_LIST);
        assert_eq!(SendMessageW(list, LB_GETCOUNT, 0, 0), 2);
        assert!(self.files.tiles.borrow()[1].folder);
        assert!(!self.files.tiles.borrow()[0].folder);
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
        assert_eq!(self.selected(FILE_LIST), Some(1));
        SendMessageW(list, WM_LBUTTONDOWN, 0, pack_point(POINT { x: 6, y: 6 }));
        assert_eq!(self.selected(FILE_LIST), Some(0));
        let search = self.control(FILE_SEARCH);
        SetWindowTextW(search, wide("系统").as_ptr());
        UpdateWindow(map);
        assert_eq!(self.disk.areas.borrow().len(), 1);
        assert!(self.files.tiles.borrow()[0].system);
        assert_eq!(SendMessageW(list, LB_GETCOUNT, 0, 0), 1);
        SetWindowTextW(search, wide("no-match").as_ptr());
        UpdateWindow(map);
        assert!(self.disk.areas.borrow().is_empty());
        assert_eq!(SendMessageW(list, LB_GETCOUNT, 0, 0), 0);
        SetWindowTextW(search, wide("").as_ptr());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_type_icons_arrive_once_without_rebinding_tiles() {
        let _graphics = GraphicsLibrary::start();
        let files = Analysis::default();
        let (request, queue) = mpsc::channel();
        let (tx, ready) = mpsc::channel();
        assert!(files.icons.set(TypeIcons { request, ready }).is_ok());
        let first = files.file_art(&sample(r"C:\a.TXT"));
        let second = files.file_art(&sample(r"D:\b.txt"));
        assert!(Rc::ptr_eq(&first, &second));
        assert!(first.get().is_none());
        assert_eq!(queue.try_recv().unwrap(), "txt");
        assert!(queue.try_recv().is_err());
        assert!(!files.collect_file_icons());
        tx.send(("txt".into(), None)).unwrap();
        assert!(files.collect_file_icons());
        assert!(second.get().is_some());
        assert!(!files.collect_file_icons());
    }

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
            if std::env::var_os("STELE_BENCH_OPEN").is_some() {
                let command = start.elapsed();
                let icons = ui.program_icons.borrow().len();
                UpdateWindow(ui.control(DISK_MAP));
                let map = start.elapsed();
                RedrawWindow(hwnd, null(), null_mut(), RDW_UPDATENOW | RDW_ALLCHILDREN);
                eprintln!(
                    "open: command {command:?}, map {map:?}, painted {:?}, icons {} -> {}",
                    start.elapsed(),
                    icons,
                    ui.program_icons.borrow().len()
                );
            }
            // Measure the default All view before exercising individual filters.
            let mut peak = Duration::ZERO;
            let mut first = true;
            let mut jobs = Vec::new();
            let mut first_complete = true;
            loop {
                let frame = Instant::now();
                pump();
                peak = peak.max(frame.elapsed());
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
                if first && !ui.disk.areas.borrow().is_empty() {
                    first = false;
                    eprintln!(
                        "first map {:?} files {}",
                        start.elapsed(),
                        entry.data.visible().len()
                    );
                }
                if entry.data.done && entry.job.is_none() && first_complete {
                    first_complete = false;
                    eprintln!("scan finished {:?}, peak pump {peak:?}", start.elapsed());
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
                SendMessageW(ui.control(FILES_MODE), BM_CLICK, 0, 0);
                ui.finish_map_motion();
                let map = ui.control(DISK_MAP);
                UpdateWindow(map);
                let start = Instant::now();
                assert!(ui.files.active.get());
                while ui.files.running() {
                    assert!(start.elapsed().as_secs() < 90);
                    pump();
                }
                // Flush pending parent and child paints after the last scan snapshot.
                RedrawWindow(
                    hwnd,
                    null(),
                    null_mut(),
                    RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW,
                );
                let groups = ui.files.tiles.borrow().len();
                let d = ui.current_drive().unwrap();
                let apps = ui.disk.drive_estimate.get();
                eprintln!(
                    "apps={} reserve={} unattributed={} folders={}",
                    disk::bytes(apps),
                    disk::bytes(d.reserved),
                    disk::bytes(
                        (d.total - d.free)
                            .saturating_sub(d.reserved)
                            .saturating_sub(apps)
                            .saturating_sub(ui.files.all_bytes() as u64)
                    ),
                    ui.files.tiles.borrow().iter().filter(|f| f.folder).count()
                );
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
                    "final redraw {:?} / {groups} groups / {} / system {} / {} skipped",
                    start.elapsed(),
                    disk::bytes(size),
                    disk::bytes(system),
                    ui.files.cache.borrow()[&letter].data.skipped
                );
                assert!(groups > 0 && size > 0);
                assert_ne!(IsWindowVisible(ui.control(FILE_LIST)), 0);
                assert_eq!(
                    SendMessageW(ui.control(FILE_LIST), LB_GETCOUNT, 0, 0) as usize,
                    groups
                );
                assert!(
                    ui.files
                        .tiles
                        .borrow()
                        .windows(2)
                        .all(|pair| pair[0].logical >= pair[1].logical)
                );
                assert!(ui.files.tiles.borrow().iter().any(|f| f.folder));
                let tile = ui
                    .disk
                    .areas
                    .borrow()
                    .first()
                    .expect("last scan must draw the map")
                    .1;
                let deletion = menu::test_folder_menu(map, tile);
                if ui.files.tiles.borrow()[0].is_recycle_bin() {
                    assert_eq!(deletion, None);
                } else if ui.files.tiles.borrow()[0].system {
                    assert_eq!(deletion, Some(false));
                } else {
                    assert!(deletion.is_some());
                }
                let search = ui.control(FILE_SEARCH);
                SetWindowTextW(search, wide("no-match<folder>").as_ptr());
                assert!(ui.files.tiles.borrow().is_empty());
                SetWindowTextW(search, wide("").as_ptr());
                assert_eq!(ui.files.total.get(), size);
                SendMessageW(ui.control(APPS_MODE), BM_CLICK, 0, 0);
                assert!(!ui.files.active.get());
                SendMessageW(ui.control(FILES_MODE), BM_CLICK, 0, 0);
                assert!(!ui.files.running());
                assert_eq!(ui.files.total.get(), size);
                SendMessageW(ui.control(ALL_MODE), BM_CLICK, 0, 0);
                ui.finish_map_motion();
                let tiles = ui.files.tiles.borrow();
                let apps = tiles.iter().filter(|t| t.app.is_some()).count();
                let capacity = ui.capacity_rows(ui.current_drive().unwrap());
                let extra = capacity.iter().filter(|(_, bytes)| *bytes > 0).count();
                for (kind, bytes) in capacity {
                    assert_eq!(
                        tiles
                            .iter()
                            .find(|t| t.capacity == Some(kind))
                            .map(|t| t.bytes),
                        (bytes > 0).then_some(bytes)
                    );
                }
                assert_eq!(tiles.len(), groups + apps + extra);
                assert_eq!(
                    tiles.len(),
                    SendMessageW(ui.control(FILE_LIST), LB_GETCOUNT, 0, 0) as usize
                );
                assert!(tiles.windows(2).all(|p| p[0].logical >= p[1].logical));
                assert_eq!(
                    ui.files.total.get(),
                    size + ui.disk.drive_estimate.get()
                        + capacity.iter().map(|(_, n)| n).sum::<u64>()
                );
                eprintln!(
                    "overview: {} rows including {apps} apps, {}",
                    tiles.len(),
                    disk::bytes(ui.files.total.get())
                );
            }
            if std::env::var_os("STELE_BENCH_RESCAN").is_some() {
                let old = ui.files.cache.borrow()[&letter]
                    .data
                    .groups
                    .clone()
                    .unwrap();
                SendMessageW(ui.control(FILE_STOP), BM_CLICK, 0, 0);
                let cancel = ui.files.cache.borrow()[&letter]
                    .job
                    .as_ref()
                    .unwrap()
                    .cancel
                    .clone();
                SendMessageW(ui.control(FILE_STOP), BM_CLICK, 0, 0);
                assert!(cancel.load(Ordering::Relaxed) && !ui.files.running());
                SendMessageW(ui.control(FILE_STOP), BM_CLICK, 0, 0);
                let restarted = ui.files.cache.borrow()[&letter]
                    .job
                    .as_ref()
                    .unwrap()
                    .cancel
                    .clone();
                SendMessageW(ui.control(LIST_MODE), BM_CLICK, 0, 0);
                ui.clear_selection(hwnd);
                SendMessageW(ui.control(DISK_MODE), BM_CLICK, 0, 0);
                assert!(!restarted.load(Ordering::Relaxed));
                let started = Instant::now();
                while ui.files.running() {
                    assert!(started.elapsed().as_secs() < 90);
                    let cache = ui.files.cache.borrow();
                    let entry = &cache[&letter];
                    assert!(
                        entry
                            .data
                            .groups
                            .as_ref()
                            .is_some_and(|g| Arc::ptr_eq(g, &old))
                    );
                    drop(cache);
                    pump();
                }
                let cache = ui.files.cache.borrow();
                let entry = &cache[&letter];
                assert!(entry.data.done && !Arc::ptr_eq(&old, entry.data.groups.as_ref().unwrap()));
                assert!(entry.folders.is_some());
                assert_eq!(
                    ui.files
                        .tiles
                        .borrow()
                        .iter()
                        .filter(|t| t.app.is_none() && t.capacity.is_none())
                        .map(|t| t.bytes)
                        .sum::<u64>(),
                    entry.entries().map(|(f, _)| f.bytes).sum::<u64>()
                );
                eprintln!(
                    "rescan after cancellation and mode reversal {:?}",
                    started.elapsed()
                );
            }
            if std::env::var_os("STELE_BENCH_SWITCH").is_some() {
                for id in [LIST_MODE, DISK_MODE].into_iter().cycle().take(12) {
                    let settle = Instant::now();
                    while settle.elapsed() < Duration::from_millis(350) {
                        pump();
                    }
                    ui.clear_selection(hwnd);
                    let t = Instant::now();
                    SendMessageW(ui.control(id), BM_CLICK, 0, 0);
                    let command = t.elapsed();
                    RedrawWindow(
                        hwnd,
                        null(),
                        null_mut(),
                        RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW,
                    );
                    let paint = t.elapsed();
                    let mut peak = Duration::ZERO;
                    while t.elapsed() < Duration::from_millis(300) {
                        let frame = Instant::now();
                        pump();
                        peak = peak.max(frame.elapsed());
                    }
                    eprintln!(
                        "{} command {:?}, painted {:?}, peak pump {:?}",
                        if id == LIST_MODE { "list" } else { "detail" },
                        command,
                        paint,
                        peak
                    );
                    assert_eq!(ui.disk.active.get(), id == DISK_MODE);
                    if id == DISK_MODE {
                        assert!(!ui.disk.areas.borrow().is_empty());
                        assert!(
                            ui.disk
                                .areas
                                .borrow()
                                .iter()
                                .all(|(row, _)| *row < ui.files.tiles.borrow().len())
                        );
                    }
                    assert!(!ui.files.running());
                }
            }
            SendMessageW(ui.control(LIST_MODE), BM_CLICK, 0, 0);
            ui.clear_selection(hwnd);
            SendMessageW(ui.control(DISK_MODE), BM_CLICK, 0, 0);
            assert_eq!(ui.files.drive.get(), Some(letter));
            assert!(!ui.files.running());
            if std::env::var_os("STELE_BENCH_REMOVAL").is_some() {
                // Feed only a completion event to the UI. No filesystem operation.
                let target = ui
                    .files
                    .tiles
                    .borrow()
                    .iter()
                    .find(|t| t.folder && !t.system && !loose_files(&t.path))
                    .unwrap()
                    .path
                    .clone();
                let visited = ui.files.cache.borrow()[&letter].data.visited;
                let drives = disk::drives();
                let start = Instant::now();
                ui.finish_work(hwnd, Work::RemovedPath(target.clone(), Ok(drives)));
                UpdateWindow(ui.control(DISK_MAP));
                let elapsed = start.elapsed();
                while start.elapsed() < Duration::from_millis(1250) {
                    pump();
                    assert!(!ui.files.running(), "unexpected scan after removal");
                }
                let cache = ui.files.cache.borrow();
                let entry = &cache[&letter];
                assert!(entry.data.done && entry.data.visited == visited);
                assert!(entry.data.groups.is_some() && entry.watch.is_some());
                assert!(
                    ui.files
                        .tiles
                        .borrow()
                        .iter()
                        .all(|t| !t.path.starts_with(&target))
                );
                eprintln!("simulated removal + map paint {elapsed:?}; no new scan");
            }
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
        let mut refresh = Vec::new();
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
            uninstall::storage::populate(&input, &mut catalog, &Default::default());
            extra.push(start.elapsed());
            let start = Instant::now();
            let mut next = uninstall::portable::Catalog::default();
            next.apps = catalog.apps.clone();
            uninstall::storage::populate(&input, &mut next, &catalog.sizes);
            refresh.push(start.elapsed());
            // Unchanged measurements must be identical after rediscovery.
            if !catalog.changed(&drives) && !next.changed(&[]) {
                assert!(catalog.data == next.data);
            }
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
                None::<fn()>,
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
        refresh.sort();
        eprintln!("app data refresh {:?}", refresh[3]);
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
                None::<fn()>,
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
            logical: MIN_BYTES,
            system: false,
            linked: false,
        }
    }

    #[test]
    fn in_flight_removal_survives_queued_results_without_restarting() {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut cached = Cached {
            job: Some(Scan {
                removed: Vec::new(),
                rx,
                cancel: cancel.clone(),
                late_exclusions: Vec::new(),
            }),
            data: Results {
                files: (0..=LIMIT)
                    .map(|n| sample(format!(r"C:\{n}\big")))
                    .collect(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut queued = cached.data.clone();
        queued.done = true;
        tx.send(queued).unwrap();
        cached.remove('C', Path::new(r"C:\1"), None);
        assert!(!cancel.load(Ordering::Relaxed));
        assert_eq!(cached.data.visible().len(), LIMIT);
        cached.poll('C', null_mut());
        assert!(cached.data.done && !cached.running());
        assert_eq!(cached.data.files.len(), LIMIT);
        assert_eq!(cached.data.files[1].path, Path::new(r"C:\2\big"));
    }

    #[test]
    fn late_app_folders_filter_existing_and_queued_maps_without_restarting() {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut cached = Cached {
            job: Some(Scan {
                removed: Vec::new(),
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
            None::<fn()>,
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
