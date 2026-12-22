use super::*;
use windows_sys::Win32::Storage::FileSystem::{
    DISK_SPACE_INFORMATION, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
};

pub(super) const DRIVE_WIDTH: i32 = 200;
pub(super) const DRIVE_HEIGHT: i32 = 44;
const COLORS: [u32; 4] = [
    rgb(123, 184, 250),
    rgb(105, 211, 185),
    rgb(250, 219, 122),
    gray(184),
];
const SOFTWARE: u32 = COLORS[0];
pub(super) const LARGE: u32 = COLORS[1];
pub(super) const OTHER: u32 = COLORS[2];
const FREE_LABEL: u32 = COLORS[3];
const FREE_TRACK: u32 = gray(109);
const RESERVED: u32 = rgb(86, 143, 255);
const CAPACITY_LABELS: [&str; 5] = ["软件", "文件", "预留", "未统计", "可用"];

// Clip a single rounded track so segment widths stay proportional even for tiny shares.
fn meter(p: &Paint, b: RECT, parts: &[(f64, u32)]) {
    let total: f64 = parts.iter().map(|v| v.0).sum();
    if total <= 0. || b.right <= b.left {
        return;
    }
    let mut sum = 0.;
    let mut left = b.left;
    for &(value, ink) in parts {
        sum += value;
        let right = b.left + ((b.right - b.left) as f64 * sum / total).round() as i32;
        if right > left {
            unsafe {
                let saved = SaveDC(p.dc);
                if saved != 0 {
                    IntersectClipRect(p.dc, left, b.top, right, b.bottom);
                    visuals::rounded_rect(p.dc, b, b.bottom - b.top, ink);
                    RestoreDC(p.dc, saved);
                }
            }
        }
        left = right;
    }
}

pub(super) const LIST_WIDTH: i32 = 82;
pub(super) const MAP_WIDTH: i32 = LIST_WIDTH;
const MAP_PAD: i32 = 10;
const MAP_TICK: usize = 0x741;
const MAP_DURATION: f32 = 320.;
const TILE_INSET: i32 = 1;
pub(super) const MODES_WIDTH: i32 = LIST_WIDTH + MAP_WIDTH;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Drive {
    pub letter: char,
    pub total: u64,
    pub free: u64,
    pub reserved: u64,
    pub recycled: Option<u64>,
}

impl Drive {
    fn label(&self) -> String {
        format!("{} 盘：{}", self.letter, bytes(self.total))
    }

    pub(super) fn bin_path(self) -> PathBuf {
        PathBuf::from(format!(r"{}:\$Recycle.Bin", self.letter))
    }

    pub(super) fn confirm_empty(self, hwnd: HWND) -> bool {
        let Some(size) = self.recycled.filter(|&n| n > 0) else {
            return false;
        };
        let prompt = format!(
            "清空 {} 盘的回收站？\n\n将永久删除其中的所有项目（{}），无法从回收站还原。其他磁盘不受影响。",
            self.letter,
            bytes(size)
        );
        message_box(hwnd, &prompt, MB_ICONWARNING | MB_YESNO | MB_DEFBUTTON2) == IDYES
    }

    fn empty_bin_with(
        self,
        query: impl Fn(&[u16]) -> Option<u64>,
        empty: impl FnOnce(&[u16]) -> i32,
    ) -> Result<(), String> {
        // An empty or null root would affect every drive. Derive the root
        // only from the drive captured before opening the confirmation.
        if !self.letter.is_ascii_uppercase() || self.recycled.unwrap_or(0) == 0 {
            return Err("无法确认要清空的回收站".into());
        }
        let root = wide(&format!("{}:\\", self.letter));
        let Some(bytes) = query(&root) else {
            return Err(format!("无法读取 {} 盘的回收站", self.letter));
        };
        if bytes == 0 {
            return Ok(());
        }
        if Some(bytes) != self.recycled {
            return Err("回收站占用已变化，请重新确认".into());
        }
        let hr = empty(&root);
        if hr < 0 {
            return Err(format!("未能清空 {} 盘的回收站（0x{hr:08X}）", self.letter));
        }
        match query(&root) {
            Some(0) => (),
            Some(_) => {
                return Err(format!(
                    "{} 盘的回收站仍有内容，请打开回收站查看",
                    self.letter
                ));
            }
            None => return Err(format!("无法核实 {} 盘的回收站是否已清空", self.letter)),
        }
        Ok(())
    }
}

fn bin_size(root: &[u16]) -> Option<u64> {
    use windows_sys::Win32::UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW};
    let mut bin = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    (unsafe { SHQueryRecycleBinW(root.as_ptr(), &mut bin) } == 0)
        .then_some(bin.i64Size.max(0) as u64)
}

// GetDiskSpaceInformationW is optional on older Windows 10 builds.
// Query allocation units, never infer reserved storage from unreadable paths.
fn reserved_bytes(path: &[u16]) -> u64 {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    type Query = unsafe extern "system" fn(*const u16, *mut DISK_SPACE_INFORMATION) -> i32;
    unsafe {
        let kernel = GetModuleHandleW(windows_sys::core::w!("kernel32.dll"));
        let Some(proc) = GetProcAddress(kernel, c"GetDiskSpaceInformationW".as_ptr().cast()) else {
            return 0;
        };
        let query: Query = std::mem::transmute(proc);
        let mut info = DISK_SPACE_INFORMATION::default();
        if query(path.as_ptr(), &mut info) < 0 {
            return 0;
        }
        info.TotalReservedAllocationUnits
            .saturating_mul(u64::from(info.SectorsPerAllocationUnit))
            .saturating_mul(u64::from(info.BytesPerSector))
    }
}

pub(super) fn drives() -> Vec<Drive> {
    let com = system::shell_apartment();
    let mask = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter_map(|(i, letter)| {
            if mask & (1 << i) == 0 {
                return None;
            }
            let path = wide(&format!("{letter}:\\"));
            let (mut total, mut free) = (0, 0);
            unsafe {
                // Use the same fixed volumes as uninstall metadata. Avoid waking network drives.
                if GetDriveTypeW(path.as_ptr()) != 3
                    || GetDiskFreeSpaceExW(path.as_ptr(), null_mut(), &mut total, &mut free) == 0
                    || total == 0
                {
                    return None;
                }
            }
            // The shell tracks the current user's bin per volume. Reading this
            // total avoids walking an entire recycled tree again after a move.
            let recycled = com.as_ref().ok().and_then(|_| bin_size(&path));
            Some(Drive {
                letter,
                recycled,
                total,
                free: free.min(total),
                reserved: reserved_bytes(&path).min(total.saturating_sub(free)),
            })
        })
        .collect()
}

#[derive(Default)]
pub(super) struct View {
    pub active: Cell<bool>,
    pub pill: motion::Pill,
    pub scope: motion::Pill,
    pub all: Cell<bool>,
    transition: motion::Transition,
    origins: RefCell<HashMap<files::ItemKey, RECT>>,
    pub drive_estimate: Cell<u64>,
    pub backgrounds: RefCell<HashMap<uninstall::Id, Option<visuals::IconBlur>>>,
    bin_background: RefCell<Option<visuals::IconBlur>>,
    pub hot: Cell<Option<usize>>,
    pressed: Cell<Option<usize>>,
    drives: RefCell<Vec<Drive>>,
    pub areas: RefCell<Vec<(usize, RECT)>>,
    frame: RefCell<Option<MapFrame>>,
    pub estimate: Cell<u64>,
    pub known_sizes: Cell<usize>,
}

// Retain one settled, non-interactive map. Its pixels and hit rectangles
// share the same lifetime and are discarded together on a data change.
struct MapFrame {
    bitmap: HBITMAP,
    key: (i32, i32, i32, Drive, u64),
    areas: Vec<(usize, RECT)>,
}

impl Drop for MapFrame {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.bitmap);
        }
    }
}

impl View {
    pub fn reset_stock_icons(&self) {
        visuals::reset_stock_icons();
        self.bin_background.take();
        self.discard_frame();
    }

    fn recycle_background(
        &self,
        tile: &files::Tile,
    ) -> Option<std::cell::Ref<'_, visuals::IconBlur>> {
        if !tile.is_recycle_bin() {
            return None;
        }
        if self.bin_background.borrow().is_none() {
            // Sample the same Shell icon as the list, over a neutral surface.
            // Resolve it outside the cache borrow since Shell can dispatch messages.
            let blur = unsafe {
                visuals::IconBlur::new(|dc| {
                    fill(dc, rect(0, 0, 16, 16), PANEL);
                    tile.draw_icon(dc, 0, 0, 16, TEXT);
                })
            };
            self.bin_background.replace(blur);
        }
        std::cell::Ref::filter_map(self.bin_background.borrow(), Option::as_ref).ok()
    }

    pub fn discard_frame(&self) {
        self.frame.take();
    }

    pub fn invalidate_map(&self, map: HWND) {
        self.discard_frame();
        motion::reset_colors(map);
    }

    pub fn search_width(&self, l: Layout) -> i32 {
        l.width
            - MODES_WIDTH
            - BUTTON_SPACING
            - if self.active.get() {
                DRIVE_WIDTH + BUTTON_SPACING
            } else {
                0
            }
    }
}

impl Layout {
    pub(super) fn map_left(self) -> i32 {
        self.left() + MAP_PAD
    }

    pub(super) fn map_right(self) -> i32 {
        self.legend_left() - MAP_PAD
    }

    pub(super) fn legend_left(self) -> i32 {
        self.right() - (self.width * 31 / 100).clamp(244, 326)
    }

    fn meter_bounds(self, paint: &Paint) -> RECT {
        let inset = paint.px(TILE_INSET);
        rect(
            paint.px(self.map_left()) + inset,
            paint.px(TABLE_TOP + 29),
            paint.px(self.map_right()) - inset,
            paint.px(TABLE_TOP + 35),
        )
    }
}

pub(super) fn bytes(n: u64) -> String {
    for (bits, unit) in [(40, "TB"), (30, "GB"), (20, "MB"), (10, "KB")] {
        if n >= 1 << bits {
            return format!("{:.1} {unit}", n as f64 / (1u64 << bits) as f64);
        }
    }
    format!("{n} B")
}

// Match the truncated, three significant digits in Explorer's Size field.
pub(super) fn file_size(n: u64) -> String {
    for (bits, unit) in [(40, "TB"), (30, "GB"), (20, "MB"), (10, "KB")] {
        if n >= 1 << bits {
            let whole = n >> bits;
            let precision = if whole < 10 {
                2
            } else if whole < 100 {
                1
            } else {
                0
            };
            let factor = 10u64.pow(precision as u32);
            let truncated = ((u128::from(n) * u128::from(factor)) >> bits) as u64;
            return format!("{:.*} {unit}", precision, truncated as f64 / factor as f64);
        }
    }
    format!("{n} B")
}

pub(super) fn percent(n: f64, total: u64) -> String {
    let p = 100. * n / total as f64;
    if p > 0. && p < 0.1 {
        "<0.1%".into()
    } else {
        format!("{p:.1}%")
    }
}

// Estimates from uninstall records may overlap. Never let them consume free space.
struct Usage {
    apps: f64,
    other: f64,
    factor: f64,
}
impl Usage {
    fn new(d: Drive, estimate: f64) -> Self {
        let used = (d.total - d.free).saturating_sub(d.reserved) as f64;
        let apps = estimate.min(used);
        Self {
            apps,
            other: used - apps,
            factor: if estimate > used { used / estimate } else { 1. },
        }
    }

    // The legend, meter and whole-drive map share the same capacity budget.
    fn parts(&self, d: Drive, file_bytes: f64) -> [(f64, u32); 5] {
        let files = file_bytes.min(self.other);
        [
            (self.apps, SOFTWARE),
            (files, LARGE),
            (d.reserved as f64, RESERVED),
            (self.other - files, OTHER),
            (d.free as f64, FREE_TRACK),
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Capacity {
    Reserved = 2,
    Unaccounted,
    Free,
}

impl Capacity {
    pub fn label(self) -> &'static str {
        CAPACITY_LABELS[self as usize]
    }
    pub fn color(self) -> u32 {
        match self {
            Self::Reserved => RESERVED,
            Self::Unaccounted => OTHER,
            Self::Free => FREE_TRACK,
        }
    }
    pub fn description(self) -> &'static str {
        match self {
            Self::Reserved => "Windows 为系统维护和更新预留的空间",
            Self::Unaccounted => "已用空间中尚未归入软件、文件或系统预留的部分",
            Self::Free => "当前磁盘可用于存放文件和安装软件的剩余空间",
        }
    }
}

fn overview_layout(
    tiles: &[files::Tile],
    parts: &[(f64, u32); 5],
    bounds: RECT,
    rows: &mut Vec<(usize, RECT)>,
) {
    // The three capacity rows already represent exact disk shares. Only
    // software and files may need scaling when estimates overlap.
    let mut totals = [0_f64; 2];
    for tile in tiles.iter().filter(|t| t.capacity.is_none()) {
        totals[usize::from(tile.app.is_none())] += tile.bytes as f64;
    }
    let mut weights = Vec::with_capacity(tiles.len());
    for (i, tile) in tiles.iter().enumerate() {
        let amount = if tile.capacity.is_some() {
            tile.bytes as f64
        } else {
            let group = usize::from(tile.app.is_none());
            tile.bytes as f64 * (parts[group].0 / totals[group].max(1.))
        };
        if amount > 0. {
            weights.push((i, amount));
        }
    }
    weights.sort_by(|a, b| b.1.total_cmp(&a.1));
    divide(&weights, bounds, rows);
}

fn capacity_label(p: &Paint, r: RECT, tile: &files::Tile, ink: u32, total: u64) {
    let pad = p.px(TILE_INSET);
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    if w < p.px(30) || h < p.px(16) {
        return;
    }
    let wide = w >= p.px(145);
    let lines = if !wide && w >= p.px(46) && h >= p.px(51) {
        3
    } else if w >= p.px(46) && h >= p.px(36) {
        2
    } else {
        1
    };
    let step = p.px(if h >= p.px(74) { 22 } else { 16 });
    let top = (r.top + r.bottom - step * lines) / 2;
    let line = |i| {
        rect(
            r.left + pad,
            top + step * i,
            r.right - pad,
            top + step * (i + 1),
        )
    };
    let large = w >= p.px(95) && h >= p.px(70);
    p.text_in(
        line(0),
        &tile.label,
        if large { 14 } else { 12 },
        600,
        ink,
        DT_CENTER,
    );
    if lines > 1 {
        let mut size = bytes(tile.bytes);
        let share = percent(tile.bytes as f64, total);
        let font = if large {
            12
        } else if w >= p.px(62) {
            11
        } else {
            10
        };
        if wide {
            size.push_str(&format!("  /  {share}"));
        }
        p.text_in(line(1), &size, font, 400, ink, DT_CENTER);
        if lines == 3 {
            p.text_in(line(2), &share, font, 400, ink, DT_CENTER);
        }
    }
}

// Split along the long axis at the closest half-weight boundary. Pixel boundaries
// are shared by the two children, including when a tiny region rounds to zero.
fn divide<T: Copy>(items: &[(T, f64)], bounds: RECT, out: &mut Vec<(T, RECT)>) {
    if items.is_empty() || bounds.left >= bounds.right || bounds.top >= bounds.bottom {
        return;
    }
    if items.len() == 1 {
        out.push((items[0].0, bounds));
        return;
    }
    let total: f64 = items.iter().map(|p| p.1).sum();
    let mut first = items[0].1;
    let mut at = 1;
    while at < items.len() - 1 && 2. * first + items[at].1 <= total {
        first += items[at].1;
        at += 1;
    }
    let (mut a, mut b) = (bounds, bounds);
    let (w, h) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
    if w >= h {
        a.right = bounds.left + (first / total * w as f64).round() as i32;
        b.left = a.right;
    } else {
        a.bottom = bounds.top + (first / total * h as f64).round() as i32;
        b.top = a.bottom;
    }
    divide(&items[..at], a, out);
    divide(&items[at..], b, out);
}

impl Ui {
    pub(super) fn drive_option(&self, p: &Paint, b: RECT, index: usize) {
        let Some(d) = self.disk.drives.borrow().get(index).copied() else {
            return;
        };
        let left = b.left + p.px(13);
        let right = b.right - p.px(32);
        let top = (b.top + b.bottom - p.px(DRIVE_HEIGHT)) / 2;
        let line = rect(left, top + p.px(2), right, top + p.px(26));
        let used = (d.total - d.free) as f64;
        p.text_in(line, &d.label(), 12, 500, TEXT, DT_LEFT);
        p.text_in(line, &percent(used, d.total), 11, 500, EMPHASIS, DT_RIGHT);
        meter(
            p,
            rect(left, top + p.px(29), right, top + p.px(35)),
            &[(used, SOFTWARE), (d.free as f64, FREE_TRACK)],
        );
    }

    pub(super) fn current_drive(&self) -> Option<Drive> {
        let index = self.combo_index(DRIVE_SELECT)?;
        self.disk.drives.borrow().get(index).copied()
    }

    pub(super) fn confirm_empty_bin(&self, hwnd: HWND, drive: Drive) {
        use windows_sys::Win32::UI::Shell::{
            SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHEmptyRecycleBinW,
        };
        if !drive.confirm_empty(hwnd)
            || self.work.borrow().is_some()
            || self.force_job.borrow().is_some()
            || self
                .current_drive()
                .is_none_or(|d| d.letter != drive.letter)
        {
            return;
        }
        self.removal_status.set(Some("正在清空回收站…"));
        unsafe { InvalidateRect(hwnd, null(), 0) };
        self.start_work(move || {
            let result = match system::shell_apartment() {
                Ok(_com) => drive.empty_bin_with(bin_size, |root| unsafe {
                    SHEmptyRecycleBinW(
                        null_mut(),
                        root.as_ptr(),
                        SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
                    )
                }),
                Err(code) => Err(format!("无法连接 Windows 回收站（0x{code:08X}）")),
            };
            Work::EmptiedBin(drives(), result)
        });
    }

    pub(super) fn update_drives(&self, hwnd: HWND, drives: Vec<Drive>) -> bool {
        let previous = self.current_drive();
        let combo = self.control(DRIVE_SELECT);
        let changed = !self
            .disk
            .drives
            .borrow()
            .iter()
            .map(|d| (d.letter, d.total))
            .eq(drives.iter().map(|d| (d.letter, d.total)));
        if changed {
            let index = drives
                .iter()
                .position(|d| Some(d.letter) == previous.map(|d| d.letter))
                .or_else(|| drives.iter().position(|d| d.letter == 'C'))
                .unwrap_or(0);
            unsafe {
                SendMessageW(combo, CB_RESETCONTENT, 0, 0);
                for d in &drives {
                    SendMessageW(combo, CB_ADDSTRING, 0, wide(&d.label()).as_ptr() as isize);
                }
                SendMessageW(combo, CB_SETCURSEL, index, 0);
            }
        }
        *self.disk.drives.borrow_mut() = drives;
        let current = self.current_drive();
        if current != previous && !current.is_some_and(|d| self.refresh_bin(hwnd, d)) {
            self.refresh_capacity(hwnd);
        }
        if self.disk.active.get() && current != previous {
            unsafe {
                InvalidateRect(self.control(DISK_MAP), null(), 0);
                InvalidateRect(self.control(PROGRAMS), null(), 0);
                InvalidateRect(hwnd, null(), 0);
            }
        }
        previous.map(|d| d.letter) != current.map(|d| d.letter)
    }

    pub(super) fn disk_list(&self) -> usize {
        if self.files.active.get() {
            FILE_LIST
        } else {
            PROGRAMS
        }
    }

    fn scope_id(&self) -> usize {
        if !self.disk.active.get() || self.disk.all.get() {
            ALL_MODE
        } else if self.files.active.get() {
            FILES_MODE
        } else {
            APPS_MODE
        }
    }

    pub(super) fn reset_scope(&self, hwnd: HWND) {
        let index = SCOPES.iter().position(|&id| id == self.scope_id()).unwrap();
        self.disk.scope.snap(hwnd, SCOPE_TIMER, index);
    }

    pub(super) fn cancel_map_motion(&self) {
        self.disk.origins.borrow_mut().clear();
        unsafe {
            KillTimer(self.control(DISK_MAP), MAP_TICK);
        }
    }

    fn map_key(&self, row: usize) -> Option<files::ItemKey> {
        if self.files.active.get() {
            self.files.tiles.borrow().get(row).map(files::Tile::key)
        } else {
            let i = *self.visible_programs.borrow().get(row)?;
            Some(files::ItemKey::Software(
                self.programs.borrow().get(i)?.id.clone(),
            ))
        }
    }

    pub(super) fn change_view(&self, hwnd: HWND, id: usize) {
        if let Some(index) = SCOPES.iter().position(|&scope| scope == id) {
            if id == self.scope_id() {
                return;
            }
            let map = self.control(DISK_MAP);
            // Capture the actual intermediate rectangles, including rapid reversals.
            let origins = self
                .disk
                .areas
                .borrow()
                .iter()
                .filter_map(|&(row, r)| Some((self.map_key(row)?, r)))
                .collect::<HashMap<_, _>>();
            unsafe {
                popup_motion::fade_page(hwnd, self.bounds.get(), UNINSTALL_TABLE_Y + LIST_PAD);
            }
            motion::reset_colors(map);
            self.disk.all.set(id == ALL_MODE);
            if id == APPS_MODE {
                self.close_analysis(hwnd);
            } else {
                self.start_analysis(hwnd);
            }
            self.disk.scope.select(hwnd, SCOPE_TIMER, index);
            self.show_page_controls(hwnd);
            self.sync_program_buttons();
            self.disk.transition.value.set(0.);
            self.disk.transition.start(map, MAP_TICK, true);
            if self.disk.transition.value.get() < 1. {
                self.disk.origins.replace(origins);
            } else {
                self.disk.origins.borrow_mut().clear();
            }
            unsafe {
                InvalidateRect(map, null(), 0);
            }
            return;
        }
        if self.disk.active.get() == (id == DISK_MODE) {
            return;
        }
        if id == DISK_MODE {
            self.collect_icons();
        }
        let app = self.selected_program();
        unsafe {
            popup_motion::fade_page(hwnd, self.bounds.get(), TABLE_TOP - 8);
        }
        if self.files.active.get() {
            self.close_analysis(hwnd);
        }
        self.cancel_map_motion();
        motion::reset_colors(self.control(DISK_MAP));
        self.disk.active.set(id == DISK_MODE);
        self.disk.all.set(id == DISK_MODE);
        // The hidden scope control always starts at All, even mid-slide.
        self.reset_scope(hwnd);
        self.disk
            .pill
            .select(hwnd, MODE_TIMER, usize::from(self.disk.active.get()));
        if id == DISK_MODE
            && let Some(letter) = app.as_ref().and_then(|a| a.install_drive)
            && let Some(i) = self
                .disk
                .drives
                .borrow()
                .iter()
                .position(|d| d.letter == letter)
        {
            unsafe {
                SendMessageW(self.control(DRIVE_SELECT), CB_SETCURSEL, i, 0);
            }
        }
        self.arrange_controls(hwnd);
        self.filter_programs(hwnd, app.map(|a| a.id));
        // In Details filter_programs already syncs visibility after binding the drive.
        if id == LIST_MODE {
            self.show_page_controls(hwnd);
        }
    }

    fn usage(&self, d: Drive) -> Usage {
        Usage::new(d, self.disk.drive_estimate.get() as f64)
    }

    pub(super) fn capacity_rows(&self, d: Drive) -> [(Capacity, u64); 3] {
        let parts = self.usage(d).parts(d, self.files.all_bytes());
        [Capacity::Reserved, Capacity::Unaccounted, Capacity::Free]
            .map(|kind| (kind, parts[kind as usize].0 as u64))
    }

    pub(super) fn paint_disk_info(&self, paint: &Paint) {
        let l = self.bounds.get();
        let x = l.left();
        let start_x = l.map_left() + TILE_INSET;
        let width = l.map_right() - TILE_INSET - start_x;
        let Some(d) = self.current_drive() else {
            let status = if self.refresh.borrow().is_some() {
                "正在读取磁盘…"
            } else {
                "未找到可读取的本地磁盘"
            };
            paint.text(
                start_x, TABLE_TOP, width, 42, status, 13, 400, MUTED, DT_LEFT,
            );
            return;
        };
        let u = self.usage(d);
        let total = d.total;
        {
            let reserved = d.reserved > 0;
            let parts = u.parts(d, self.files.all_bytes());
            let count = if reserved { 5 } else { 4 };
            let total_width = if width >= count * 86 + 76 { 76 } else { 0 };
            let available = width - total_width;
            let compact = available < count * 80;
            let font_size = if available < count * 65 {
                10
            } else if compact {
                11
            } else {
                12
            };
            if total_width > 0 {
                paint.text(
                    start_x + available,
                    TABLE_TOP + 3,
                    total_width,
                    22,
                    &bytes(total),
                    font_size,
                    500,
                    TEXT,
                    DT_RIGHT,
                );
            }
            let mut col = 0;
            for (i, &(amount, color)) in parts.iter().enumerate() {
                if i == 2 && !reserved {
                    continue;
                }
                let start = available * col / count;
                col += 1;
                let end = available * col / count;
                let share = if compact {
                    format!("{:.0}%", amount * 100. / total as f64)
                } else {
                    percent(amount, total)
                };
                paint.text(
                    start_x + start,
                    TABLE_TOP + 3,
                    end - start,
                    22,
                    &format!("{} {}", CAPACITY_LABELS[i], share),
                    font_size,
                    500,
                    if i == parts.len() - 1 {
                        FREE_LABEL
                    } else {
                        color
                    },
                    DT_LEFT,
                );
            }
            meter(paint, l.meter_bounds(paint), &parts);
        }
        if self.files.active.get() {
            self.paint_files(paint);
            return;
        }
        let Some(app) = self.selected_program() else {
            return;
        };
        let n = app.bytes_on(Some(d.letter)).unwrap_or(0);
        let portable_note;
        let suffix = if app.portable() {
            portable_note = format!("便携版   /   {}", app.location.display());
            portable_note.as_str()
        } else if !app.data_dirs.is_empty() {
            portable_note = format!(
                "全部磁盘 {}   /   右键查看目录大小",
                bytes(app.bytes_on(None).unwrap_or(0))
            );
            portable_note.as_str()
        } else if u.factor < 1. {
            "估算合计超过已用空间，已按比例折算"
        } else {
            "图中仅显示软件"
        };
        let title = app.name;
        let details = format!(
            "估算 {}   /   占 {} 盘 {}   /   {}",
            bytes(n),
            d.letter,
            percent(n as f64 * u.factor, total),
            suffix
        );
        paint.text(
            x,
            l.detail_top(),
            l.width,
            DETAIL_LINE,
            &title,
            15,
            600,
            TEXT,
            DT_LEFT,
        );
        paint.text(
            x,
            l.detail_top() + DETAIL_LINE,
            l.width,
            DETAIL_LINE,
            &details,
            12,
            400,
            MUTED,
            DT_LEFT,
        );
    }

    pub(super) unsafe fn draw_disk_row(&self, p: &Paint, id: usize, row: usize, b: RECT) {
        let Some(d) = self.current_drive() else {
            return;
        };
        let visible = self.visible_programs.borrow();
        let programs = self.programs.borrow();
        let y = (b.top + b.bottom - p.px(19)) / 2;
        let files = self.files.tiles.borrow();
        let (name, n, factor) = if id == FILE_LIST {
            let Some(file) = files.get(row) else {
                return;
            };
            if let Some(app) = file.program(&programs) {
                self.draw_program_icon(p, app, p.px(8), y);
                (file.label.as_str(), file.bytes, self.usage(d).factor)
            } else {
                file.draw_icon(p.dc, p.px(8), y, p.px(19), TEXT);
                (file.label.as_str(), file.logical, 1.)
            }
        } else {
            let Some(&i) = visible.get(row) else {
                return;
            };
            let app = &programs[i];
            self.draw_program_icon(p, app, p.px(8), y);
            (
                app.name.as_str(),
                app.bytes_on(Some(d.letter)).unwrap_or(0),
                self.usage(d).factor,
            )
        };
        let end = b.right - p.px(8);
        p.text_in(
            rect(p.px(34), b.top, end - p.px(78), b.bottom),
            name,
            12,
            500,
            TEXT,
            DT_LEFT,
        );
        p.text_in(
            rect(end - p.px(76), b.top, end, (b.top + b.bottom) / 2 + p.px(2)),
            &if id == FILE_LIST {
                files[row].size_label()
            } else {
                bytes(n)
            },
            12,
            400,
            EMPHASIS,
            DT_RIGHT,
        );
        let adjusted = n as f64 * factor;
        p.text_in(
            rect(
                end - p.px(76),
                (b.top + b.bottom) / 2 - p.px(2),
                end,
                b.bottom,
            ),
            &percent(adjusted, d.total),
            11,
            400,
            MUTED,
            DT_RIGHT,
        );
    }

    unsafe fn draw_map(&self, hwnd: HWND, dc: HDC) {
        let dpi = self.dpi.get();
        let files = self.files.active.get();
        let draw = |dc, bounds| self.paint_map(hwnd, &Paint { dc, dpi }, bounds, files);
        let mut b = RECT::default();
        let cacheable = files
            && !self.files.tiles.borrow().is_empty()
            && self.disk.origins.borrow().is_empty()
            && self.disk.hot.get().is_none()
            && self.disk.pressed.get().is_none()
            && self.selected(FILE_LIST).is_none()
            && GetPropW(self.control(FILE_LIST), HOT_ROW).is_null()
            && !motion::running(hwnd);
        if !cacheable || GetClientRect(hwnd, &mut b) == 0 || b.right <= 0 || b.bottom <= 0 {
            paint_buffered(hwnd, dc, draw);
            return;
        }
        let Some(drive) = self.current_drive() else {
            paint_buffered(hwnd, dc, draw);
            return;
        };
        let key = (
            b.right,
            b.bottom,
            dpi,
            drive,
            self.disk.drive_estimate.get(),
        );
        let memory = CreateCompatibleDC(dc);
        if memory.is_null() {
            paint_buffered(hwnd, dc, draw);
            return;
        }
        let cached = self.disk.frame.take().filter(|frame| frame.key == key);
        let bitmap = cached.as_ref().map_or_else(
            || CreateCompatibleBitmap(dc, b.right, b.bottom),
            |f| f.bitmap,
        );
        if bitmap.is_null() {
            DeleteDC(memory);
            paint_buffered(hwnd, dc, draw);
            return;
        }
        let previous = SelectObject(memory, bitmap);
        let frame = if let Some(frame) = cached {
            self.disk.areas.borrow_mut().clone_from(&frame.areas);
            frame
        } else {
            draw(memory, b);
            MapFrame {
                bitmap,
                key,
                areas: self.disk.areas.borrow().clone(),
            }
        };
        BitBlt(dc, 0, 0, b.right, b.bottom, memory, 0, 0, SRCCOPY);
        SelectObject(memory, previous);
        DeleteDC(memory);
        if !motion::running(hwnd) {
            self.disk.frame.replace(Some(frame));
        }
    }

    pub(super) unsafe fn paint_map(&self, hwnd: HWND, p: &Paint, b: RECT, files: bool) {
        fill(p.dc, b, PANEL);
        let mut areas = self.disk.areas.borrow_mut();
        areas.clear();
        let Some(d) = self.current_drive() else {
            return;
        };
        let u = self.usage(d);
        let tiles = self.files.tiles.borrow();
        let visible = self.visible_programs.borrow();
        let programs = self.programs.borrow();
        let origins = self.disk.origins.borrow();
        let animate = |target: RECT, from: Option<RECT>| {
            if origins.is_empty() {
                return target;
            }
            let t = self.disk.transition.value.get();
            let mix = |a: i32, b: i32| a + ((b - a) as f32 * t).round() as i32;
            let cx = (target.left + target.right) / 2;
            let cy = (target.top + target.bottom) / 2;
            let from = from.unwrap_or(rect(cx, cy, cx, cy));
            rect(
                mix(from.left, target.left),
                mix(from.top, target.top),
                mix(from.right, target.right),
                mix(from.bottom, target.bottom),
            )
        };
        if files && self.files.whole_drive() {
            let parts = u.parts(d, self.files.all_bytes());
            overview_layout(&tiles, &parts, b, &mut areas);
        } else if files {
            let mut weights = tiles
                .iter()
                .enumerate()
                .map(|(i, f)| (i, f.bytes as f64))
                .collect::<Vec<_>>();
            weights.sort_by(|a, b| b.1.total_cmp(&a.1));
            divide(&weights, b, &mut areas);
            if areas.is_empty() {
                let message = if self.files.running() {
                    "正在分析文件和文件夹…"
                } else {
                    if self.disk.all.get() {
                        "未找到匹配的项目"
                    } else {
                        "未找到匹配的文件或文件夹"
                    }
                };
                p.text_in(b, message, 14, 400, MUTED, DT_CENTER);
                return;
            }
        } else {
            let weights: Vec<_> = visible
                .iter()
                .enumerate()
                .map(|(row, &i)| {
                    (
                        row,
                        programs[i].bytes_on(Some(d.letter)).unwrap_or(0) as f64,
                    )
                })
                .filter(|p| p.1 > 0.)
                .collect();
            divide(&weights, b, &mut areas);
            if areas.is_empty() {
                p.text_in(b, "当前磁盘没有匹配的软件", 14, 400, MUTED, DT_CENTER);
            }
        }
        if !origins.is_empty() {
            for (row, target) in areas.iter_mut() {
                let Some(key) = self.map_key(*row) else {
                    continue;
                };
                *target = animate(*target, origins.get(&key).copied());
            }
        }
        let list = self.disk_list();
        let selected = self.selected(list);
        let total = d.total;
        let legend = (GetPropW(self.control(list), HOT_ROW) as usize).checked_sub(1);
        let pressed = self.disk.pressed.get();
        for &(row, mut r) in areas.iter() {
            if r.left >= r.right || r.top >= r.bottom {
                continue;
            }
            let tile = if files { tiles.get(row) } else { None };
            let file = tile.filter(|t| t.app.is_none());
            let app = if files {
                tile.and_then(|t| t.program(&programs))
            } else {
                visible.get(row).map(|&i| &programs[i])
            };
            let bin = file.and_then(|tile| self.disk.recycle_background(tile));
            let (label, n, bg) = if let Some(f) = file {
                (
                    f.label.as_str(),
                    f.logical,
                    if let Some(kind) = f.capacity {
                        kind.color()
                    } else if let Some(blur) = &bin {
                        blur.center_color()
                    } else if f.folder {
                        if f.system {
                            blend(PANEL, AMBER, 0.25)
                        } else {
                            blend(PANEL, OTHER, 0.19)
                        }
                    } else {
                        blend(PANEL, LARGE, 0.34)
                    },
                )
            } else if let Some(app) = app {
                (
                    app.name.as_str(),
                    app.bytes_on(Some(d.letter)).unwrap_or(0),
                    blend(PANEL, SOFTWARE, 0.34),
                )
            } else {
                continue;
            };
            let hot = self.disk.hot.get() == Some(row) || legend == Some(row);
            let down = hot && pressed == Some(row);
            let slot = row as u64
                | if self.disk.all.get() {
                    1 << 34
                } else if files {
                    1 << 32
                } else {
                    0
                };
            let target = if down {
                gray(155)
            } else if selected == Some(row) {
                if hot { TEXT } else { PRIMARY }
            } else if hot {
                blend(bg, TEXT, 0.22)
            } else {
                bg
            };
            let color = motion::color(hwnd, slot, target, down);
            let mut text = if (color & 255) >= 144 { BG } else { TEXT };
            let shortest = (r.right - r.left).min(r.bottom - r.top);
            if shortest < p.px(8) {
                fill(p.dc, r, color);
                continue;
            }
            let pad = p.px(TILE_INSET);
            InflateRect(&mut r, -pad, -pad);
            let diameter = if shortest < p.px(25) { 5 } else { CORNER };
            if let Some(tile) = file.filter(|f| f.capacity.is_some()) {
                p.solid(r, diameter, color);
                capacity_label(p, r, tile, text, total);
                continue;
            }
            let mut backgrounds = self.disk.backgrounds.borrow_mut();
            let blur = if let Some(blur) = bin.as_deref() {
                Some(blur)
            } else if let Some(file) = file {
                file.art.as_ref().and_then(|a| a.get()?.blur.as_ref())
            } else if let Some(app) = app {
                backgrounds
                    .entry(app.id.clone())
                    .or_insert_with(|| {
                        visuals::IconBlur::new(|dc| {
                            fill(dc, rect(0, 0, 16, 16), blend(PANEL, SOFTWARE, 0.27));
                            self.draw_sized_icon(&Paint { dc, dpi: 96 }, app, 0, 0, 16);
                        })
                    })
                    .as_ref()
            } else {
                None
            };
            if let Some(blur) = blur {
                text = TEXT;
                let level = match (selected == Some(row), hot) {
                    (true, true) => 58,
                    (true, false) => 42,
                    (false, true) => 26,
                    _ => 0,
                };
                let light = motion::color(hwnd, (2 << 32) | slot, gray(level), down) as u8;
                if selected == Some(row) && shortest >= p.px(14) {
                    p.solid(r, diameter, if file.is_some() { LARGE } else { SOFTWARE });
                    InflateRect(&mut r, -pad, -pad);
                }
                blur.draw(p.dc, r, p.px(diameter) / 2, light);
            } else {
                p.solid(r, diameter, color);
            }
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
            // Keep the filename readable when the prefix would consume the tile.
            let label = if w < p.px(128) && file.is_some_and(|f| f.system) {
                label.strip_prefix("系统 / ").unwrap_or(label)
            } else {
                label
            };
            let large = h >= p.px(78) && w >= p.px(100);
            let mut second = h >= p.px(46) && w >= p.px(67);
            let mut baseline = cy - if second { p.px(11) } else { 0 };
            if file.is_some() || app.is_some() {
                let draw_icon = |x, y, size| {
                    if let Some(file) = file {
                        file.draw_icon(p.dc, x, y, size, text);
                    } else if let Some(app) = app {
                        self.draw_sized_icon(p, app, x, y, size);
                    }
                };
                let icon = p.px(19).min(w.min(h) - p.px(2));
                if icon < p.px(12) {
                    continue;
                }
                let show_name = w >= p.px(42) && h >= p.px(44);
                if !show_name {
                    if w >= p.px(62) && h >= p.px(21) {
                        let x = r.left + p.px(4);
                        draw_icon(x, cy - icon / 2, icon);
                        p.text_in(
                            rect(x + icon + p.px(4), r.top, r.right - p.px(3), r.bottom),
                            label,
                            11,
                            500,
                            text,
                            DT_LEFT,
                        );
                    } else {
                        draw_icon(cx - icon / 2, cy - icon / 2, icon);
                    }
                    continue;
                }
                second = w >= p.px(56) && h >= p.px(67);
                let icon_y = cy - if second { p.px(31) } else { p.px(20) };
                draw_icon(cx - icon / 2, icon_y, icon);
                baseline = icon_y + p.px(31);
            }
            let line = |y| {
                rect(
                    r.left + p.px(4),
                    y - p.px(11),
                    r.right - p.px(4),
                    y + p.px(11),
                )
            };
            p.text_in(
                line(baseline),
                label,
                if large { 14 } else { 12 },
                600,
                text,
                DT_CENTER,
            );
            if second {
                let mut detail = file.map_or_else(|| bytes(n), files::Tile::size_label);
                if w >= p.px(154) {
                    detail.push_str(&format!(
                        "  /  {}",
                        percent(n as f64 * if app.is_some() { u.factor } else { 1. }, total)
                    ));
                }
                p.text_in(
                    line(baseline + p.px(22)),
                    &detail,
                    if w < p.px(66) { 11 } else { 12 },
                    400,
                    text,
                    DT_CENTER,
                );
            }
        }
    }
}

pub(super) unsafe extern "system" fn map_proc(
    hwnd: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    let ui = &*(data as *const Ui);
    let hit = || {
        ui.disk
            .areas
            .borrow()
            .iter()
            .rev()
            .find(|(_, r)| PtInRect(r, message_point(l)) != 0)
            .map(|a| a.0)
    };
    // A button held outside the map must not turn hover into an instant press.
    match message {
        WM_LBUTTONDOWN => ui.disk.pressed.set(hit()),
        WM_LBUTTONUP | WM_MOUSELEAVE | WM_SHOWWINDOW | WM_CANCELMODE | WM_CAPTURECHANGED => {
            ui.disk.pressed.set(None)
        }
        _ => {}
    }
    match message {
        WM_TIMER if w == MAP_TICK => {
            ui.disk.transition.advance(hwnd, MAP_TICK, MAP_DURATION);
            if ui.disk.transition.value.get() >= 1. {
                ui.disk.origins.borrow_mut().clear();
            }
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT | WM_PRINTCLIENT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = if message == WM_PAINT {
                BeginPaint(hwnd, &mut ps)
            } else {
                w as HDC
            };
            ui.draw_map(hwnd, dc);
            if message == WM_PAINT {
                EndPaint(hwnd, &ps);
            }
            0
        }
        WM_MOUSEMOVE | WM_MOUSELEAVE | WM_LBUTTONUP => {
            let hot = if message == WM_MOUSELEAVE {
                None
            } else {
                hit()
            };
            if ui.disk.hot.replace(hot) != hot || message == WM_LBUTTONUP {
                if hot.is_some() {
                    TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    });
                }
                InvalidateRect(hwnd, null(), 0);
                InvalidateRect(ui.control(ui.disk_list()), null(), 0);
                InvalidateRect(GetParent(hwnd), null(), 0);
            }
            0
        }
        WM_LBUTTONDBLCLK if ui.files.active.get() => {
            let bin = hit().filter(|&row| {
                ui.files
                    .tiles
                    .borrow()
                    .get(row)
                    .is_some_and(files::Tile::is_recycle_bin)
            });
            if let Some(row) = bin {
                SendMessageW(ui.control(FILE_LIST), LB_SETCURSEL, row, 0);
                ui.file_command(GetParent(hwnd), FILE_LIST, LBN_DBLCLK);
            }
            0
        }
        WM_LBUTTONDOWN if hit().is_none() => {
            ui.clear_selection(GetParent(hwnd));
            0
        }
        WM_RBUTTONUP if hit().is_none() => {
            ui.clear_selection(GetParent(hwnd));
            let mut point = message_point(l);
            ClientToScreen(hwnd, &mut point);
            ui.drive_menu(GetParent(hwnd), point);
            0
        }
        WM_LBUTTONDOWN | WM_RBUTTONUP => {
            if let Some(row) = hit() {
                let id = ui.disk_list();
                let list = ui.control(id);
                SetFocus(list);
                SendMessageW(list, LB_SETCURSEL, row, 0);
                let parent = GetParent(hwnd);
                ui.command(parent, id, LBN_SELCHANGE);
                if message == WM_RBUTTONUP {
                    let mut point = message_point(l);
                    ClientToScreen(hwnd, &mut point);
                    if id == FILE_LIST {
                        ui.file_menu(parent, point, row);
                    } else {
                        ui.program_menu(parent, point);
                    }
                }
            }
            0
        }
        WM_MOUSEWHEEL => SendMessageW(ui.control(ui.disk_list()), message, w, l),
        _ => DefSubclassProc(hwnd, message, w, l),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_bin_only_targets_the_reviewed_drive() {
        let drive = Drive {
            letter: 'D',
            total: 100,
            free: 55,
            reserved: 0,
            recycled: Some(12),
        };
        let size = Cell::new(12);
        let query = |root: &[u16]| {
            assert_eq!(root, wide(r"D:\"));
            Some(size.get())
        };
        let refuse = |_: &[u16]| -> i32 { panic!("unexpected empty operation") };
        assert!(
            Drive {
                letter: '\0',
                ..drive
            }
            .empty_bin_with(query, refuse)
            .is_err()
        );
        assert!(drive.empty_bin_with(|_| None, refuse).is_err());
        assert!(drive.empty_bin_with(|_| Some(13), refuse).is_err());
        assert!(drive.empty_bin_with(query, |_| -1).is_err());
        assert!(drive.empty_bin_with(query, |_| 0).is_err());
        drive
            .empty_bin_with(query, |root| {
                assert_eq!(root, wide(r"D:\"));
                size.set(0);
                0
            })
            .unwrap();
        assert_eq!(size.get(), 0);
        drive.empty_bin_with(query, refuse).unwrap();
    }

    impl Ui {
        pub(in crate::ui) unsafe fn check_capacity_refresh(&self, hwnd: HWND) {
            let list = self.control(FILE_LIST);
            let mut drives = self.disk.drives.borrow().clone();
            SendMessageW(list, LB_SETCURSEL, 0, 0);
            self.command(hwnd, FILE_LIST, LBN_SELCHANGE);
            assert_eq!(self.files.tiles.borrow()[0].capacity, Some(Capacity::Free));
            for free in [34, 12, 35] {
                drives[0].free = free;
                self.update_drives(hwnd, drives.clone());
                let tiles = self.files.tiles.borrow();
                let selected = &tiles[self.selected(FILE_LIST).unwrap()];
                assert_eq!(selected.capacity, Some(Capacity::Free));
                assert_eq!(selected.bytes, free);
                assert_eq!(tiles.iter().map(|t| t.bytes).sum::<u64>(), 100);
                assert!(tiles.windows(2).all(|p| p[0].logical >= p[1].logical));
            }
        }

        pub(in crate::ui) unsafe fn check_free_tracks(&self) {
            let dc = CreateCompatibleDC(null_mut());
            let paint = Paint {
                dc,
                dpi: self.dpi.get(),
            };
            let bar = self.bounds.get().meter_bounds(&paint);
            let bitmap = CreateBitmap(
                bar.right,
                bar.bottom + paint.px(DRIVE_HEIGHT),
                1,
                32,
                null(),
            );
            let old = SelectObject(dc, bitmap);
            self.paint_disk_info(&paint);
            let option = rect(
                0,
                bar.bottom,
                paint.px(DRIVE_WIDTH),
                bar.bottom + paint.px(DRIVE_HEIGHT),
            );
            self.drive_option(&paint, option, self.combo_index(DRIVE_SELECT).unwrap());
            let overview = GetPixel(dc, bar.right - paint.px(10), bar.top + paint.px(3));
            let dropdown = GetPixel(dc, option.right - paint.px(42), option.top + paint.px(32));
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            assert_eq!(overview, dropdown);
            assert_eq!(dropdown, FREE_TRACK);
        }

        pub(in crate::ui) unsafe fn check_map_motion(&self) {
            if motion::enabled() {
                let map = self.control(DISK_MAP);
                assert!(!self.disk.origins.borrow().is_empty());
                std::thread::sleep(Duration::from_millis(90));
                SendMessageW(map, WM_TIMER, MAP_TICK, 0);
                UpdateWindow(map);
                assert!((0.0..1.0).contains(&self.disk.transition.value.get()));
            }
        }

        pub(in crate::ui) unsafe fn finish_map_motion(&self) {
            let map = self.control(DISK_MAP);
            if motion::enabled() {
                std::thread::sleep(Duration::from_millis(MAP_DURATION as u64 + 10));
                SendMessageW(map, WM_TIMER, MAP_TICK, 0);
                SendMessageW(GetParent(map), WM_TIMER, SCOPE_TIMER, 0);
            }
            UpdateWindow(map);
        }

        pub(in crate::ui) unsafe fn check_disk_alignment(&self, hwnd: HWND) {
            let bounds = |id| {
                let mut b = RECT::default();
                GetWindowRect(self.control(id), &mut b);
                MapWindowPoints(null_mut(), hwnd, (&mut b as *mut RECT).cast(), 2);
                b
            };
            let map = bounds(DISK_MAP);
            let list = bounds(self.disk_list());
            let [all, apps, files] = SCOPES.map(bounds);
            let paint = Paint {
                dc: null_mut(),
                dpi: self.dpi.get(),
            };
            let bar = self.bounds.get().meter_bounds(&paint);
            assert_eq!(bar.left, map.left + paint.px(TILE_INSET));
            assert_eq!(bar.right, map.right - paint.px(TILE_INSET));
            assert_eq!((all.left, files.right), (list.left, list.right));
            assert_eq!(all.right, apps.left);
            assert_eq!(apps.right, files.left);
            assert!(map.right < list.left);
        }

        pub(in crate::ui) unsafe fn test_disk_hover(&self) {
            let map = self.control(DISK_MAP);
            let list = self.control(PROGRAMS);
            UpdateWindow(map);
            let tile = |i| {
                self.disk
                    .areas
                    .borrow()
                    .iter()
                    .find(|(row, _)| *row == i)
                    .unwrap()
                    .1
            };
            let beta = tile(1);
            let dpi = self.dpi.get();
            let inset = scale(8, dpi);
            let dc = CreateCompatibleDC(null_mut());
            let mut bounds = RECT::default();
            GetClientRect(map, &mut bounds);
            let bitmap = CreateBitmap(bounds.right, bounds.bottom, 1, 32, null());
            let old = SelectObject(dc, bitmap);
            let sample = || {
                SendMessageW(map, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
                let surface = GetPixel(dc, beta.left + inset, beta.top + inset);
                let height = SendMessageW(list, LB_GETITEMHEIGHT, 0, 0) as i32;
                SendMessageW(list, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
                let legend = GetPixel(dc, scale(4, dpi), height + height / 2);
                (surface & 255, legend & 255)
            };
            let tick = |duration| {
                std::thread::sleep(duration);
                for control in [map, list] {
                    SendMessageW(control, WM_TIMER, motion::TICK, 0);
                }
                sample()
            };
            let base = sample();
            SendMessageW(
                map,
                WM_MOUSEMOVE,
                0,
                pack_point(POINT {
                    x: beta.left + inset,
                    y: beta.top + inset,
                }),
            );
            if motion::enabled() {
                assert_eq!(sample(), base);
                let mid = tick(motion::DURATION / 2);
                let bright = tick(motion::DURATION / 2);
                assert!(
                    base.0 < mid.0 && mid.0 < bright.0,
                    "{base:?} {mid:?} {bright:?}"
                );
                assert!(
                    base.1 < mid.1 && mid.1 < bright.1,
                    "{base:?} {mid:?} {bright:?}"
                );
                SendMessageW(map, WM_MOUSELEAVE, 0, 0);
                assert_eq!(sample(), bright);
                let fading = tick(motion::DURATION / 2);
                assert!(base.0 < fading.0 && fading.0 < bright.0);
                assert_eq!(tick(motion::DURATION / 2), base);
            } else {
                SendMessageW(map, WM_MOUSELEAVE, 0, 0);
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
        }
    }
    #[test]
    fn capacity_capsule_has_exact_boundaries_at_multiple_dpis() {
        let _graphics = GraphicsLibrary::start();
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let bitmap = CreateBitmap(460, 64, 1, 32, null());
            let old = SelectObject(dc, bitmap);
            for dpi in [96, 120, 144, 168, 192] {
                let paint = Paint { dc, dpi };
                fill(dc, rect(0, 0, 460, 64), PANEL);
                let b = paint.bounds(5, 5, 200, 6);
                meter(
                    &paint,
                    b,
                    &[
                        (10., SOFTWARE),
                        (25., LARGE),
                        (40., OTHER),
                        (25., FREE_TRACK),
                    ],
                );
                for (x, expected) in [
                    (12, SOFTWARE),
                    (24, SOFTWARE),
                    (25, LARGE),
                    (74, LARGE),
                    (75, OTHER),
                    (154, OTHER),
                    (155, FREE_TRACK),
                    (199, FREE_TRACK),
                ] {
                    let pixel = GetPixel(dc, b.left + paint.px(x - 5), b.top + paint.px(3));
                    assert_eq!(pixel, expected, "DPI {dpi}, x {x}");
                }
                assert_ne!(GetPixel(dc, b.left, b.top), SOFTWARE);
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
        }
    }

    #[test]
    fn disk_segments_preserve_space_and_clip_overestimates() {
        let d = Drive {
            letter: 'C',
            total: 100,
            free: 25,
            reserved: 0,
            recycled: None,
        };
        let with_reserve = Usage::new(Drive { reserved: 10, ..d }, 25.);
        assert_eq!((with_reserve.apps, with_reserve.other), (25., 40.));
        for (estimate, apps, other) in [(0., 0., 75.), (25., 25., 50.), (150., 75., 0.)] {
            let u = Usage::new(d, estimate);
            assert_eq!((u.apps, u.other), (apps, other));
            assert_eq!(estimate * u.factor + u.other + d.free as f64, 100.);
        }
    }
    #[test]
    fn file_sizes_preserve_explorer_precision() {
        assert_eq!(file_size(2_680_748_567), "2.49 GB");
        assert_eq!(file_size(2_685_177_856), "2.50 GB");
        assert_eq!(file_size(123), "123 B");
    }

    #[test]
    fn whole_drive_accounts_for_every_pixel_with_selectable_capacity_rows() {
        let d = Drive {
            letter: 'C',
            total: 1000,
            free: 320,
            reserved: 19,
            recycled: None,
        };
        let app = uninstall::sample_app("App", 'C', Some(65));
        let tile = |bytes, app| files::Tile {
            capacity: None,
            app,
            path: PathBuf::new(),
            label: String::new(),
            bytes,
            logical: bytes,
            system: false,
            folder: false,
            art: None,
        };
        let tiles = [
            files::Tile::capacity(Capacity::Free, 320),
            tile(300, None),
            tile(184, None),
            files::Tile::capacity(Capacity::Unaccounted, 112),
            tile(65, Some((0, app.id))),
            files::Tile::capacity(Capacity::Reserved, 19),
        ];
        let parts = Usage::new(d, 65.).parts(d, 484.);
        assert_eq!(parts.map(|p| p.0), [65., 484., 19., 112., 320.]);
        let mut rows = vec![];
        overview_layout(&tiles, &parts, rect(0, 0, 1000, 1000), &mut rows);
        assert_eq!(rows.len(), tiles.len());
        let area = |r: RECT| (r.right - r.left) * (r.bottom - r.top);
        let mut sum = 0;
        for (i, r) in rows {
            sum += area(r);
            assert!((area(r) - tiles[i].bytes as i32 * 1000).abs() <= 1500);
        }
        assert_eq!(sum, 1_000_000);
        let capped = Usage::new(d, 65.).parts(d, 1200.);
        assert_eq!(capped.map(|p| p.0), [65., 596., 19., 0., 320.]);
        let empty = Drive {
            free: 1000,
            reserved: 0,
            ..d
        };
        let parts = Usage::new(empty, 0.).parts(empty, 0.);
        let mut rows = vec![];
        overview_layout(
            &[files::Tile::capacity(Capacity::Free, 1000)],
            &parts,
            rect(0, 0, 1000, 1000),
            &mut rows,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(area(rows[0].1), 1_000_000);
    }

    #[test]
    fn tiles_cover_the_canvas_without_overlap() {
        for (w, h) in [(400, 300), (200, 400), (301, 151), (1, 1)] {
            let mut regions = vec![];
            divide(
                &[(0, 50.), (1, 30.), (2, 15.), (3, 5.)],
                rect(0, 0, w, h),
                &mut regions,
            );
            let mut sum = 0;
            for &(i, a) in &regions {
                let area = (a.right - a.left) * (a.bottom - a.top);
                sum += area;
                assert!((area * 100 - w * h * [50, 30, 15, 5][i]).abs() <= 100 * (w + h));
                for &(j, b) in &regions {
                    assert!(
                        i == j
                            || a.right <= b.left
                            || b.right <= a.left
                            || a.bottom <= b.top
                            || b.bottom <= a.top
                    );
                }
            }
            assert_eq!(sum, w * h);
        }
    }
}
