use super::*;
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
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
const OTHER: u32 = COLORS[2];
const FREE: u32 = COLORS[3];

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
pub(super) const ZOOM_TICK: usize = 0x741;
pub(super) const FILE_TICK: usize = 0x742;
// File hit targets in the overview do not share indices with the app legend.
pub(super) const FILE_ROW: usize = 1 << 30;
const ZOOM_MS: f32 = 320.;
const MAP_PAD: i32 = 12;
const TILE_INSET: i32 = 1;
pub(super) const MODES_WIDTH: i32 = LIST_WIDTH + MAP_WIDTH;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Drive {
    pub letter: char,
    pub total: u64,
    pub free: u64,
}

pub(super) fn drives() -> Vec<Drive> {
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
            Some(Drive {
                letter,
                total,
                free: free.min(total),
            })
        })
        .collect()
}

#[derive(Default)]
pub(super) struct View {
    pub active: Cell<bool>,
    pub pill: motion::Pill,
    pub scope: motion::Pill,
    pub zoom: Cell<bool>,
    pub stretch: motion::Transition,
    pub backgrounds: RefCell<HashMap<uninstall::Id, Option<visuals::IconBlur>>>,
    pub hot: Cell<Option<usize>>,
    pub file_region: Cell<Option<RECT>>,
    pressed: Cell<Option<usize>>,
    drives: RefCell<Vec<Drive>>,
    pub areas: RefCell<Vec<(usize, RECT)>>,
    pub estimate: Cell<u64>,
    pub known_sizes: Cell<usize>,
}

impl View {
    pub fn reset_zoom(&self) {
        self.zoom.set(false);
        self.stretch.reset();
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

    pub(super) fn map_right(self, files: bool) -> i32 {
        (if files {
            self.right()
        } else {
            self.legend_left()
        }) - MAP_PAD
    }

    pub(super) fn legend_left(self) -> i32 {
        self.right() - (self.width * 38 / 100).clamp(224, 330)
    }

    fn meter_bounds(self, paint: &Paint) -> RECT {
        let inset = paint.px(TILE_INSET);
        rect(
            paint.px(self.map_left()) + inset,
            paint.px(TABLE_TOP + 29),
            paint.px(self.map_right(false)) - inset,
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
        let used = (d.total - d.free) as f64;
        let apps = estimate.min(used);
        Self {
            apps,
            other: used - apps,
            factor: if estimate > used { used / estimate } else { 1. },
        }
    }
}

// Split along the long axis at the closest half-weight boundary. Pixel boundaries
// are shared by the two children, including when a tiny region rounds to zero.
pub(super) fn divide(items: &[(usize, f64)], bounds: RECT, out: &mut Vec<(usize, RECT)>) {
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
        p.text_in(
            line,
            &format!("{} 盘 / {}", d.letter, bytes(d.total)),
            12,
            500,
            TEXT,
            DT_LEFT,
        );
        p.text_in(line, &percent(used, d.total), 11, 500, EMPHASIS, DT_RIGHT);
        meter(
            p,
            rect(left, top + p.px(29), right, top + p.px(35)),
            &[(used, SOFTWARE), (d.free as f64, blend(PANEL, FREE, 0.5))],
        );
    }

    pub(super) fn current_drive(&self) -> Option<Drive> {
        let index = self.combo_index(DRIVE_SELECT)?;
        self.disk.drives.borrow().get(index).copied()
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
                    SendMessageW(
                        combo,
                        CB_ADDSTRING,
                        0,
                        wide(&format!("{} 盘   /   {}", d.letter, bytes(d.total))).as_ptr()
                            as isize,
                    );
                }
                SendMessageW(combo, CB_SETCURSEL, index, 0);
            }
        }
        *self.disk.drives.borrow_mut() = drives;
        let current = self.current_drive();
        if self.disk.active.get() && current != previous {
            unsafe {
                InvalidateRect(self.control(DISK_MAP), null(), 0);
                InvalidateRect(self.control(PROGRAMS), null(), 0);
                InvalidateRect(hwnd, null(), 0);
            }
        }
        previous.map(|d| d.letter) != current.map(|d| d.letter)
    }

    pub(super) fn sync_scope(&self, hwnd: HWND) {
        let index = if self.files.active.get() && !self.files.returning.get() {
            2
        } else {
            usize::from(self.disk.zoom.get())
        };
        self.disk.scope.select(hwnd, SCOPE_TIMER, index);
    }

    pub(super) fn change_view(&self, hwnd: HWND, id: usize) {
        if id == FILES_MODE {
            if self.files.returning.replace(false) {
                self.sync_scope(hwnd);
                self.files
                    .stretch
                    .start(self.control(DISK_MAP), FILE_TICK, true);
            } else if !self.files.active.get() || self.files.folders.get() {
                self.start_analysis(hwnd);
            }
            return;
        }
        let scope = matches!(id, ALL_MODE | APPS_MODE);
        if !scope && self.disk.active.get() == (id == DISK_MODE) {
            return;
        }
        let app = self.selected_program();
        if scope {
            let apps = id == APPS_MODE;
            unsafe {
                popup_motion::cancel_page(hwnd);
            }
            if self.files.active.get() {
                if self.files.returning.get() && !apps {
                    return;
                }
                self.disk.reset_zoom();
                if !apps && self.return_to_overview(hwnd) {
                    return;
                }
                // Software and files are peers. Only the overview has a group to zoom from.
                self.disk.zoom.set(apps);
                self.disk.stretch.value.set(if apps { 1. } else { 0. });
                self.close_analysis(hwnd);
            } else {
                if self.disk.zoom.replace(apps) == apps {
                    return;
                }
                self.disk
                    .stretch
                    .start(self.control(DISK_MAP), ZOOM_TICK, apps);
            }
        } else {
            unsafe {
                popup_motion::fade_page(hwnd, self.bounds.get(), TABLE_TOP - 8);
            }
            if self.files.active.get() {
                self.close_analysis(hwnd);
            }
            self.disk.active.set(id == DISK_MODE);
            self.disk
                .pill
                .select(hwnd, MODE_TIMER, usize::from(self.disk.active.get()));
            self.disk.reset_zoom();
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
        }
        self.arrange_controls(hwnd);
        self.filter_programs(hwnd, app.map(|a| a.id));
        self.show_page_controls(hwnd);
    }

    fn usage(&self, d: Drive) -> Usage {
        Usage::new(d, self.disk.estimate.get() as f64)
    }

    pub(super) fn paint_disk_info(&self, paint: &Paint) {
        let l = self.bounds.get();
        let x = l.left();
        let start_x = l.map_left() + TILE_INSET;
        let width = l.map_right(false) - TILE_INSET - start_x;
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
            let large = self.files.all_bytes().min(u.other);
            let amounts = [u.apps, large, u.other - large, d.free as f64];
            let compact = width < 425;
            let font_size = if width < 292 {
                10
            } else if compact {
                11
            } else {
                12
            };
            let labels = if compact {
                ["软件", "文件", "其余", "可用"]
            } else {
                ["软件", "大文件", "其余", "可用"]
            };
            let total_width = if compact { 60 } else { 76 };
            let legend_width = width - total_width;
            paint.text(
                start_x + legend_width,
                TABLE_TOP + 3,
                total_width,
                22,
                &bytes(total),
                font_size,
                500,
                TEXT,
                DT_RIGHT,
            );
            let mut parts = [(0., 0); 4];
            for i in 0..4 {
                parts[i] = (amounts[i], COLORS[i]);
                let start = legend_width * i as i32 / 4;
                let end = legend_width * (i as i32 + 1) / 4;
                let percent = if compact {
                    format!("{:.0}%", amounts[i] * 100. / total as f64)
                } else {
                    percent(amounts[i], total)
                };
                paint.text(
                    start_x + start,
                    TABLE_TOP + 3,
                    end - start,
                    22,
                    &format!("{} {}", labels[i], percent),
                    font_size,
                    500,
                    COLORS[i],
                    DT_LEFT,
                );
            }
            meter(paint, l.meter_bounds(paint), &parts);
        }
        if self.files.active.get() {
            self.paint_files(paint);
            return;
        }
        if self.selected(PROGRAMS).is_none() {
            return;
        }
        let filtered = !window_text(self.control(QUERY)).trim().is_empty();
        let note = if u.factor < 1. {
            "估算合计超过已用空间，已按比例折算"
        } else if filtered {
            "其他含未匹配的软件及其余已用空间"
        } else {
            "其他含系统、个人文件和未识别的软件"
        };
        let (title, details) = if let Some(app) = self.selected_program() {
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
            } else if self.disk.zoom.get() {
                "图中仅显示软件"
            } else {
                note
            };
            (
                app.name,
                format!(
                    "估算 {}   /   占 {} 盘 {}   /   {}",
                    bytes(n),
                    d.letter,
                    percent(n as f64 * u.factor, total),
                    suffix
                ),
            )
        } else {
            let free = self.selected(PROGRAMS) == Some(self.visible_programs.borrow().len() + 1);
            let (name, n) = if free {
                ("可用", d.free as f64)
            } else {
                ("其他", u.other)
            };
            let detail = if self.visible_programs.borrow().is_empty() {
                if filtered {
                    "当前磁盘没有匹配的软件"
                } else {
                    "当前磁盘没有可统计的软件"
                }
            } else {
                note
            };
            (
                format!("{name}   {}   /   {}", bytes(n as u64), percent(n, total)),
                detail.to_owned(),
            )
        };
        paint.text(
            x,
            l.footer() - 68,
            l.width,
            26,
            &title,
            15,
            600,
            TEXT,
            DT_LEFT,
        );
        paint.text(
            x,
            l.footer() - 42,
            l.width,
            22,
            &details,
            12,
            400,
            MUTED,
            DT_LEFT,
        );
    }

    pub(super) unsafe fn draw_disk_row(&self, p: &Paint, row: usize, b: RECT) {
        let Some(d) = self.current_drive() else {
            return;
        };
        let visible = self.visible_programs.borrow();
        let programs = self.programs.borrow();
        let y = (b.top + b.bottom - p.px(19)) / 2;
        let (name, n) = if let Some(&i) = visible.get(row) {
            let app = &programs[i];
            self.draw_program_icon(p, app, p.px(8), y);
            (app.name.as_str(), app.bytes_on(Some(d.letter)).unwrap_or(0))
        } else {
            let free = row > visible.len();
            p.solid(
                rect(p.px(11), y + p.px(3), p.px(24), y + p.px(16)),
                7,
                if free { FREE } else { OTHER },
            );
            if free {
                ("可用", d.free)
            } else {
                ("其他", self.usage(d).other as u64)
            }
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
            &bytes(n),
            12,
            400,
            EMPHASIS,
            DT_RIGHT,
        );
        let adjusted = if row < visible.len() {
            n as f64 * self.usage(d).factor
        } else {
            n as f64
        };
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

    pub(super) unsafe fn paint_map(&self, hwnd: HWND, p: &Paint, b: RECT, files: bool) {
        fill(p.dc, b, PANEL);
        let mut areas = self.disk.areas.borrow_mut();
        areas.clear();
        let Some(d) = self.current_drive() else {
            return;
        };
        let u = self.usage(d);
        let tiles = self.files.tiles.borrow();
        let large_bytes = if self.files.returning.get() && !files {
            self.files.all_bytes()
        } else {
            self.files.total.get() as f64
        }
        .min(u.other);
        let residual = (u.other - large_bytes).max(0.);
        let visible = self.visible_programs.borrow();
        let programs = self.programs.borrow();
        if files {
            let weights = tiles
                .iter()
                .enumerate()
                .map(|(i, f)| (i, f.bytes as f64))
                .collect::<Vec<_>>();
            divide(&weights, b, &mut areas);
            let t = self.files.stretch.value.get();
            if t < 1.
                && let Some(zoom) = self.files.zoom.borrow().as_ref()
            {
                let region = zoom.viewport(b, t);
                zoom.draw_surroundings(p.dc, b, region);
                project(&mut areas, b, region);
            } else if t < 1. {
                let origins = self.files.origins.borrow();
                for (i, r) in areas.iter_mut() {
                    if let Some(from) = origins.get(*i) {
                        let mix = |x: i32, y: i32| x + ((y - x) as f32 * t).round() as i32;
                        *r = rect(
                            mix(from.left, r.left),
                            mix(from.top, r.top),
                            mix(from.right, r.right),
                            mix(from.bottom, r.bottom),
                        );
                    }
                }
            }
            if areas.is_empty() {
                let message = if self.files.folders.get() {
                    if self.files.running() {
                        "正在汇总文件夹…"
                    } else {
                        "未找到匹配的文件夹"
                    }
                } else if self.files.running() {
                    "正在查找大文件…"
                } else {
                    "未找到匹配的大文件"
                };
                p.text_in(b, message, 14, 400, MUTED, DT_CENTER);
                return;
            }
        } else {
            self.disk.file_region.set(None);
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
            // Keep the app layout stable. The same shared boundaries expand to
            // fill the canvas while the two non-app regions retreat to the edges.
            let remaining = 1. - self.disk.stretch.value.get() as f64;
            let free = d.free as f64;
            let other = u.other;
            let (side, side_size, top, top_size) = if free > other {
                (visible.len() + 1, free, visible.len(), other)
            } else {
                (visible.len(), other, visible.len() + 1, free)
            };
            let x = (b.right as f64 * side_size / d.total as f64 * remaining).round() as i32;
            let y = (b.bottom as f64 * top_size / (top_size + u.apps).max(1.) * remaining).round()
                as i32;
            divide(&weights, b, &mut areas);
            project(&mut areas, b, rect(x, y, b.right, b.bottom));
            areas.retain(|(_, r)| r.left < r.right && r.top < r.bottom);
            if x > 0 {
                areas.push((side, rect(0, 0, x, b.bottom)));
            }
            if y > 0 && x < b.right {
                areas.push((top, rect(x, 0, b.right, y)));
            }
            if large_bytes > 0.
                && let Some(pos) = areas.iter().position(|(row, _)| *row == visible.len())
            {
                let mut region = areas.swap_remove(pos).1;
                let mut rest = region;
                let fraction = large_bytes / u.other;
                let h = region.bottom - region.top;
                region.top = region.bottom - ((h as f64 * fraction).round() as i32).clamp(1, h);
                rest.bottom = region.top;
                self.disk.file_region.set(Some(region));
                if rest.left < rest.right && rest.top < rest.bottom {
                    areas.push((visible.len(), rest));
                }
                // Project the full file layout into its share of the overview. Keeping
                // the split axes identical prevents tiles from crossing as they expand.
                let layout = self.bounds.get();
                let canvas = rect(
                    0,
                    0,
                    p.px(layout.map_right(true)) - p.px(layout.map_left()),
                    b.bottom,
                );
                let weights: Vec<_> = tiles
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (FILE_ROW + i, t.bytes as f64))
                    .collect();
                let first = areas.len();
                divide(&weights, canvas, &mut areas);
                project(&mut areas[first..], canvas, region);
            }
        }
        let selected = if files {
            self.files.selected.get()
        } else {
            self.selected(PROGRAMS)
        };
        let total = if files {
            self.files.total.get()
        } else {
            d.total
        };
        let legend = if files {
            None
        } else {
            (GetPropW(self.control(PROGRAMS), HOT_ROW) as usize).checked_sub(1)
        };
        let pressed = self.disk.pressed.get();
        for &(row, mut r) in areas.iter() {
            if r.left >= r.right || r.top >= r.bottom {
                continue;
            }
            let file = if files {
                tiles.get(row)
            } else {
                row.checked_sub(FILE_ROW).and_then(|i| tiles.get(i))
            };
            let app = if files {
                None
            } else {
                visible.get(row).map(|&i| &programs[i])
            };
            let other = !files && row == visible.len();
            let (label, n, bg) = if let Some(f) = file {
                (
                    f.label.as_str(),
                    f.bytes,
                    if self.files.folders.get() {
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
            } else if other {
                (
                    if self.files.running() {
                        "扫描中…"
                    } else {
                        "其余文件"
                    },
                    residual as u64,
                    OTHER,
                )
            } else {
                ("可用", d.free, FREE)
            };
            let hot = self.disk.hot.get() == Some(row) || legend == Some(row);
            let down = hot && pressed == Some(row);
            let slot = row as u64 | if files { 1 << 32 } else { 0 };
            let space = other || (!files && row == visible.len() + 1);
            let target = if space {
                if down {
                    blend(bg, BG, 0.12)
                } else if hot {
                    blend(bg, TEXT, 0.22)
                } else if selected == Some(row) {
                    blend(bg, TEXT, 0.12)
                } else {
                    bg
                }
            } else if down {
                gray(155)
            } else if selected == Some(row) {
                if hot { TEXT } else { PRIMARY }
            } else if hot {
                blend(bg, TEXT, 0.22)
            } else {
                bg
            };
            let color = motion::color(hwnd, slot, target, down);
            let mut text = if space || (color & 255) >= 144 {
                BG
            } else {
                TEXT
            };
            let shortest = (r.right - r.left).min(r.bottom - r.top);
            if shortest < p.px(8) {
                fill(p.dc, r, color);
                continue;
            }
            let pad = p.px(TILE_INSET);
            InflateRect(&mut r, -pad, -pad);
            let diameter = if shortest < p.px(25) { 5 } else { CORNER };
            let mut backgrounds = self.disk.backgrounds.borrow_mut();
            let blur = if let Some(file) = file {
                file.art.as_ref().and_then(|a| a.blur.as_ref())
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
            let large = h >= p.px(78) && w >= p.px(100);
            let mut second = h >= p.px(46) && w >= p.px(67);
            let mut baseline = cy - if second { p.px(11) } else { 0 };
            if file.is_some() || app.is_some() {
                let draw_icon = |x, y, size| {
                    if let Some(file) = file {
                        if let Some(art) = file.art.as_ref() {
                            art.draw(p.dc, x, y, size, file.system);
                        } else {
                            visuals::glyph(
                                p.dc,
                                x,
                                y,
                                size,
                                if text == BG {
                                    BG
                                } else if file.system {
                                    AMBER
                                } else {
                                    OTHER
                                },
                                if file.system {
                                    Glyph::Privacy
                                } else {
                                    Glyph::Folder
                                },
                            );
                        }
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
                second = w >= p.px(66) && h >= p.px(67);
                let icon_y = cy - if second { p.px(31) } else { p.px(20) };
                draw_icon(cx - icon / 2, icon_y, icon);
                baseline = icon_y + p.px(31);
            } else if other && large && !self.files.running() {
                baseline -= p.px(11);
                p.text_in(
                    rect(r.left, cy + p.px(12), r.right, cy + p.px(34)),
                    "查看大文件夹",
                    12,
                    400,
                    text,
                    DT_CENTER,
                );
            } else if w < p.px(39) || h < p.px(22) {
                continue;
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
                let mut detail = bytes(n);
                if w >= p.px(154) {
                    detail.push_str(&format!(
                        "  /  {}",
                        percent(n as f64 * if app.is_some() { u.factor } else { 1. }, total)
                    ));
                }
                p.text_in(line(baseline + p.px(22)), &detail, 12, 400, text, DT_CENTER);
            }
        }
    }
}

// Use one projection for the entire treemap, including shared tile boundaries.
fn project(areas: &mut [(usize, RECT)], canvas: RECT, region: RECT) {
    let scale = |v: i32, start: i32, end: i32, len: i32| {
        start + (v as f64 * (end - start) as f64 / len.max(1) as f64).round() as i32
    };
    for (_, r) in areas {
        let x = |v| scale(v, region.left, region.right, canvas.right);
        let y = |v| scale(v, region.top, region.bottom, canvas.bottom);
        *r = rect(x(r.left), y(r.top), x(r.right), y(r.bottom));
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
        WM_TIMER if w == FILE_TICK => {
            ui.files.stretch.advance(hwnd, FILE_TICK, ZOOM_MS);
            if ui.files.returning.get() && ui.files.stretch.value.get() <= 0. {
                let parent = GetParent(hwnd);
                ui.close_analysis(parent);
                ui.show_page_controls(parent);
            } else if ui.files.stretch.value.get() >= 1. {
                ui.files.zoom.take();
            }
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_TIMER if w == ZOOM_TICK => {
            ui.disk.stretch.advance(hwnd, ZOOM_TICK, ZOOM_MS);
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
            paint_buffered(hwnd, dc, |dc, b| {
                ui.paint_map(
                    hwnd,
                    &Paint {
                        dc,
                        dpi: ui.dpi.get(),
                    },
                    b,
                    ui.files.active.get(),
                )
            });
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
                if !ui.files.active.get() {
                    InvalidateRect(ui.control(PROGRAMS), null(), 0);
                }
                InvalidateRect(GetParent(hwnd), null(), 0);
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
        WM_LBUTTONDOWN | WM_RBUTTONUP
            if ui.files.active.get() || hit().is_some_and(|row| row >= FILE_ROW) =>
        {
            if let Some(row) = hit() {
                SetFocus(hwnd);
                ui.cleared.set(false);
                let index = row % FILE_ROW;
                ui.files.selected.set(Some(index));
                let parent = GetParent(hwnd);
                if message == WM_RBUTTONUP {
                    let mut point = message_point(l);
                    ClientToScreen(hwnd, &mut point);
                    ui.file_menu(parent, point, index);
                } else if !ui.files.active.get() {
                    ui.start_analysis(parent);
                }
                InvalidateRect(hwnd, null(), 0);
                InvalidateRect(parent, null(), 0);
            }
            0
        }
        WM_LBUTTONDOWN | WM_RBUTTONUP => {
            if let Some(row) = hit()
                && (!ui.disk.zoom.get() || row < ui.visible_programs.borrow().len())
            {
                let list = ui.control(PROGRAMS);
                SetFocus(list);
                SendMessageW(list, LB_SETCURSEL, row, 0);
                let parent = GetParent(hwnd);
                ui.command(parent, PROGRAMS, LBN_SELCHANGE);
                if message == WM_LBUTTONDOWN && ui.other_selected() {
                    ui.open_breakdown(parent, true);
                } else if message == WM_RBUTTONUP {
                    let mut point = message_point(l);
                    ClientToScreen(hwnd, &mut point);
                    ui.program_menu(parent, point);
                }
            }
            0
        }
        WM_MOUSEWHEEL if !ui.files.active.get() => {
            SendMessageW(ui.control(PROGRAMS), message, w, l)
        }
        _ => DefSubclassProc(hwnd, message, w, l),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    impl Ui {
        pub(in crate::ui) unsafe fn check_disk_alignment(&self, hwnd: HWND) {
            let bounds = |id| {
                let mut b = RECT::default();
                GetWindowRect(self.control(id), &mut b);
                MapWindowPoints(null_mut(), hwnd, (&mut b as *mut RECT).cast(), 2);
                b
            };
            let map = bounds(DISK_MAP);
            let list = bounds(PROGRAMS);
            let [all, apps, files] = SCOPES.map(bounds);
            let paint = Paint {
                dc: null_mut(),
                dpi: self.dpi.get(),
            };
            let bar = self.bounds.get().meter_bounds(&paint);
            assert_eq!(bar.left, map.left + paint.px(TILE_INSET));
            assert_eq!(bar.right, map.right - paint.px(TILE_INSET));
            assert_eq!((all.left, files.right), (list.left, list.right));
            assert_eq!((all.right, apps.right), (apps.left, files.left));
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
            let other = tile(2);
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
                let yellow = GetPixel(dc, other.left + inset, other.top + inset);
                let height = SendMessageW(list, LB_GETITEMHEIGHT, 0, 0) as i32;
                SendMessageW(list, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
                let legend = GetPixel(dc, scale(4, dpi), height + height / 2);
                (surface & 255, legend & 255, yellow)
            };
            let tick = |duration| {
                std::thread::sleep(duration);
                for control in [map, list] {
                    SendMessageW(control, WM_TIMER, motion::TICK, 0);
                }
                sample()
            };
            let base = sample();
            assert_eq!(base.2, OTHER);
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
                    &[(10., SOFTWARE), (25., LARGE), (40., OTHER), (25., FREE)],
                );
                for (x, expected) in [
                    (12, SOFTWARE),
                    (24, SOFTWARE),
                    (25, LARGE),
                    (74, LARGE),
                    (75, OTHER),
                    (154, OTHER),
                    (155, FREE),
                    (199, FREE),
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
        };
        for (estimate, apps, other) in [(0., 0., 75.), (25., 25., 50.), (150., 75., 0.)] {
            let u = Usage::new(d, estimate);
            assert_eq!((u.apps, u.other), (apps, other));
            assert_eq!(estimate * u.factor + u.other + d.free as f64, 100.);
        }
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
