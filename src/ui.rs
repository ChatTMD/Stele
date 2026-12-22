#![allow(unsafe_op_in_unsafe_fn)]

mod dialog;
mod disk;
mod dropdown;
mod file_watch;
mod files;
mod frame;
mod menu;
mod motion;
mod popup_motion;
mod scroll;
mod shadow;
mod startup;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::accounts;
use crate::system::{self, Date, PauseState, UpdateChange, wide};
use crate::uninstall::{self, Snapshot};
use crate::update;
use crate::visuals::{self, Glyph, GraphicsLibrary, Portrait};

const SIDEBAR: i32 = 112;
const GUTTER: i32 = 16;
const COMPACT_NAV_ROW: i32 = 44;
const RAIL: i32 = 2 * GUTTER + COMPACT_NAV_ROW;
const NAV_ICON_SIZE: i32 = 24;
const NAV_TOGGLE_ICON: i32 = 20;
const NAV_GAP: i32 = 4;
const NAV_LABEL_HEIGHT: i32 = 20;
const NAV_HEADER: i32 = 44;
const NAV_TOGGLE: i32 = 40;
const NAV_FOOTER: i32 = 44;
const BODY_WIDTH: i32 = 712;
const WIDTH: i32 = 1140;
const TITLE_HEIGHT: i32 = 36;
const HEIGHT: i32 = 752;
const MIN_WIDTH: i32 = 780;
const MIN_HEIGHT: i32 = 396 + TITLE_HEIGHT;
const NAV_ROW: i32 = 68;
const NAV_SLIDE_DURATION: Duration = Duration::from_millis(210);
const NAV_DURATION: Duration = Duration::from_millis(130);
const SIDEBAR_DURATION: Duration = Duration::from_millis(240);
const PAGE_PAD: i32 = GUTTER;
const PAGE_TOP: i32 = TITLE_HEIGHT;
const CONTROL_HEIGHT: i32 = 36;
const ACTION_ICON: i32 = 18;
const ACTION_GAP: i32 = 6;
const ACTION_WIDTH: i32 = 104;
const UPDATE_WIDTH: i32 = 144;
const TRACK_WIDTH: i32 = 176;
const BUTTON_SPACING: i32 = 8;
const FOOTER_BUTTONS: i32 = TRACK_WIDTH + 2 * (ACTION_WIDTH + BUTTON_SPACING);
const CORNER: i32 = 14; // Diameter in logical pixels.
const CARD_TOP: i32 = PAGE_TOP;
const TABLE_TOP: i32 = PAGE_TOP + CONTROL_HEIGHT + 16;
const CARD_CORNER: i32 = 24;
const PAD: i32 = 22;
const GROUP_HEIGHT: i32 = 68;
const DURATION_Y: i32 = CARD_TOP + GROUP_HEIGHT + 24;
const DATE_Y: i32 = DURATION_Y + 60;
const ACTION_Y: i32 = DATE_Y + CONTROL_HEIGHT + 36;
const UNIT_WIDTH: i32 = 78;
const DAYS_WIDTH: i32 = 76;
const DAYS_INSET: i32 = 10;
const ACCOUNT_HEIGHT: i32 = 88;
const PROFILE_LIST_Y: i32 = CARD_TOP + ACCOUNT_HEIGHT + 68;
const PROFILE_LIST_PADDING: i32 = LIST_PAD;
const PROFILE_ROW_HEIGHT: i32 = 40;
const PROFILE_ROW_INSET: i32 = 1;
const PROFILE_COLUMN_GAP: i32 = 12;
const PROFILE_SCROLL_WIDTH: i32 = 17;
const NO_BROWSER_ACCOUNT: &str = "未检测到浏览器登录账户";
const UNINSTALL_TABLE_Y: i32 = TABLE_TOP + 38;
const PROGRAM_ROW_HEIGHT: i32 = 36;
const LIST_PAD: i32 = 6;
const DETAIL_LINE: i32 = 22;
const DETAILS_HEIGHT: i32 = 2 * DETAIL_LINE + 10;
const STYLE: u32 = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
const UNINSTALL: usize = 0;
const SETTINGS: usize = 1;
const DAYS: usize = 2;
const RESUME_UPDATES: usize = 3;
const PAUSE: usize = 4;
const UPDATE_UNIT: usize = 5;
const WINDOWS_ACCOUNT: usize = 6;
const PROFILES: usize = 7;
const QUERY: usize = 8;
const PROGRAMS: usize = 9;
const STANDARD: usize = 10;
const FORCE: usize = 11;
const TRACK: usize = 12;
const PROFILE_SCROLL: usize = 13;
const PROGRAM_SCROLL: usize = 14;
const PRIVACY_TAB: usize = 15;
const TOOL_TREE: usize = 16;
const UPDATES_GROUP: usize = 17;
const MINIMIZE: usize = 18;
const MAXIMIZE: usize = 19;
const CLOSE: usize = 20;
const LIST_MODE: usize = 21;
const DISK_MODE: usize = 22;
const DRIVE_SELECT: usize = 23;
const DISK_MAP: usize = 24;
const FILE_LIST: usize = 25;
const STARTUP: usize = 26;
const START_LIST: usize = 27;
const START_SCROLL: usize = 28;
const START_QUERY: usize = 29;
const START_INVALID: usize = 30;
const START_TOGGLE: usize = 31;
const START_DELETE: usize = 32;
const START_CLEAN: usize = 33;
const FILE_SEARCH: usize = 34;
const APPS_MODE: usize = 35;
const FILE_STOP: usize = 36;
const FILE_SCROLL: usize = 37;
const FILES_MODE: usize = 38;
const ALL_MODE: usize = 39;
const SCOPES: [usize; 3] = [ALL_MODE, APPS_MODE, FILES_MODE];
const OPEN_FOLDER: usize = 100;
const DELETE_FOLDER: usize = 101;
const EMPTY_BIN: usize = 102;
const DELETE_FILE: usize = 103;
const OPEN_FILE: usize = 104;
const CONTROL_COUNT: usize = ALL_MODE + 1;
const UPDATE_UNITS: [&str; 3] = ["天", "月", "年"];
const NAV_TABS: [usize; 4] = [UNINSTALL, STARTUP, SETTINGS, PRIVACY_TAB];
const DISCLOSURES: [usize; 2] = [TOOL_TREE, UPDATES_GROUP];
type NavWeights = [f32; NAV_TABS.len() + DISCLOSURES.len()];
const TIMER: usize = 1;
const NAV_TIMER: usize = 2;
const MODE_TIMER: usize = 3;
const SEARCH_TIMER: usize = 4;
const SEARCH_DURATION: Duration = Duration::from_millis(280);
const SEARCH_INSETS: i32 = CONTROL_HEIGHT + CONTROL_HEIGHT / 2;
const SCOPE_TIMER: usize = 5;
const SEARCH_FIELDS: [usize; 3] = [QUERY, START_QUERY, FILE_SEARCH];
const REFRESH_INTERVAL: Duration = Duration::from_secs(6);
const SEARCH_READY: u32 = WM_APP + 5;
const SHOW_ALERT: u32 = WM_APP + 1;
const BROWSER_ROW_SIGNOUT: u32 = WM_APP + 3;
const PAINT_POPUP_RIM: u32 = WM_APP + 4;
const EDIT_CHANGED: u32 = EN_CHANGE;
const SS_NOTIFY: u32 = 0x100;
const POPUP_OPTION_INSET: i32 = 3;
const POPUP_OPTION_DIAMETER: i32 = CORNER;
const POPUP_OPTION_HEIGHT: i32 = 34;
const UPDATE_UNIT_HEIGHT: i32 =
    CONTROL_HEIGHT + POPUP_OPTION_HEIGHT * UPDATE_UNITS.len() as i32 + 8;
const POPUP_FRAME_DIAMETER: i32 = 24;
const HOT_ROW: *const u16 = windows_sys::core::w!("Stele.HotRow");
const HOVER_PROPERTY: *const u16 = windows_sys::core::w!("Stele.Hover");
const POPUP_PAINT_PENDING: *const u16 = windows_sys::core::w!("Stele.PopupPaintPending");

const BG: u32 = gray(16);
const CANVAS: u32 = gray(23);
const PANEL: u32 = gray(34);
const RAISED: u32 = gray(51);
const BORDER: u32 = gray(48);
const FIELD: u32 = gray(46);
const HOVER: u32 = gray(43);
const SELECTION: u32 = gray(56);
const TEXT: u32 = gray(243);
const MUTED: u32 = gray(169);
const EMPHASIS: u32 = gray(209);
const PRIMARY: u32 = gray(236);
const GREEN: u32 = rgb(157, 215, 181);
const AMBER: u32 = rgb(238, 193, 147);
const DANGER: u32 = rgb(255, 116, 111);

const fn gray(level: u32) -> u32 {
    rgb(level, level, level)
}

const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | g << 8 | b << 16
}

#[derive(Clone, Copy)]
struct Layout {
    sidebar: i32,
    width: i32,
    height: i32,
}

impl Layout {
    fn new(width: i32, height: i32, compact: bool) -> Self {
        Self::with_sidebar(width, height, if compact { RAIL } else { SIDEBAR })
    }

    fn with_sidebar(width: i32, height: i32, sidebar: i32) -> Self {
        Self {
            sidebar,
            width: width - sidebar - 2 * GUTTER,
            height,
        }
    }

    fn openness(self) -> f32 {
        (self.sidebar - RAIL) as f32 / (SIDEBAR - RAIL) as f32
    }
    fn label_opacity(self) -> f32 {
        ((self.openness() - 0.56) / 0.44).clamp(0., 1.)
    }
    fn left(self) -> i32 {
        self.sidebar + GUTTER
    }
    fn right(self) -> i32 {
        self.left() + self.width
    }
    fn bottom(self) -> i32 {
        self.height - PAGE_PAD
    }
    fn footer(self) -> i32 {
        self.bottom() - CONTROL_HEIGHT
    }
    fn detail_top(self) -> i32 {
        self.footer() - DETAILS_HEIGHT + 4
    }
    fn unit_x(self) -> i32 {
        self.right() - PAD - UNIT_WIDTH
    }
    fn days_x(self) -> i32 {
        self.unit_x() - 10 - DAYS_WIDTH
    }
    fn label_height(self) -> i32 {
        (NAV_LABEL_HEIGHT as f32 * self.openness()).round() as i32
    }

    fn nav(self, index: i32) -> (i32, i32, i32, i32) {
        // Reserve the title line even when hidden, and center on the current rail.
        let header = NAV_HEADER + NAV_LABEL_HEIGHT;
        if index == 0 {
            return (
                (self.sidebar - NAV_TOGGLE) / 2,
                header,
                NAV_TOGGLE,
                NAV_TOGGLE,
            );
        }
        let top = header + NAV_TOGGLE + NAV_GAP;
        let available = self.bottom() - NAV_FOOTER - 8 - top;
        let expanded = (available / NAV_TABS.len() as i32).min(NAV_ROW);
        let row = COMPACT_NAV_ROW
            + ((expanded - COMPACT_NAV_ROW) as f32 * self.openness()).round() as i32;
        let width = (self.sidebar - 2 * GUTTER).min(NAV_ROW);
        (
            (self.sidebar - width) / 2,
            top + (index - 1) * row,
            width,
            row,
        )
    }
}

fn nav_target(page: usize, compact: bool, folded: bool) -> NavWeights {
    std::array::from_fn(|i| {
        let active = if i < NAV_TABS.len() {
            NAV_TABS[i] == page
        } else if i == NAV_TABS.len() {
            compact
        } else {
            folded
        };
        if active { 1.0 } else { 0.0 }
    })
}

struct Ui {
    shadow: shadow::Shadow,
    updater: RefCell<update::Updater>,
    dpi: Cell<i32>,
    bounds: Cell<Layout>,
    compact: Cell<bool>,
    folded: Cell<bool>,
    instance: HINSTANCE,
    controls: Cell<[HWND; CONTROL_COUNT]>,
    page: Cell<usize>,
    nav_weights: Cell<NavWeights>,
    nav_motion: Cell<Option<NavMotion>>,
    input_font: Cell<HFONT>,
    list_brush: HBRUSH,
    status: RefCell<system::Status>,
    account: RefCell<accounts::WindowsAccount>,
    profiles: RefCell<Vec<accounts::Profile>>,
    portraits: RefCell<HashMap<PathBuf, Option<Portrait>>>,
    search: motion::Transition,
    search_hot: Cell<bool>,
    files: files::Analysis,
    lists: [scroll::View; 4],
    startup: startup::Page,
    disk: disk::View,
    programs: RefCell<Vec<uninstall::App>>,
    registrations: RefCell<Option<uninstall::RegistryWatch>>,
    portable: RefCell<uninstall::portable::Catalog>,
    portable_job: RefCell<Option<Receiver<uninstall::portable::Catalog>>>,
    metadata_pending: Cell<bool>,
    icon_job: RefCell<Option<Receiver<(uninstall::Id, uninstall::IconHandle)>>>,
    program_icons: RefCell<HashMap<uninstall::Id, Option<uninstall::AppIcon>>>,
    visible_programs: RefCell<Vec<usize>>,
    cleared: Cell<bool>,
    program_labels: RefCell<Vec<String>>,
    refresh: RefCell<Option<Receiver<Refresh>>>,
    next_refresh: Cell<Instant>,
    snapshot: RefCell<Option<Snapshot>>,
    policy_job: RefCell<Option<system::Handle>>,
    pause_edited: Cell<bool>,
    force_job: RefCell<Option<system::Handle>>,
    work: RefCell<Option<Receiver<Work>>>,
    removal_status: Cell<Option<&'static str>>,
    pending_alerts: RefCell<VecDeque<String>>,
    _com: system::ShellApartment,
}

#[derive(Clone, Copy)]
struct NavMotion {
    from: NavWeights,
    to: NavWeights,
    started: Instant,
}

enum Refresh {
    Initial(Vec<uninstall::App>),
    Startup(Result<startup::Report, String>),
    Programs(Option<Vec<uninstall::App>>, Vec<disk::Drive>),
    Accounts(accounts::WindowsAccount, Vec<accounts::Profile>),
}

enum Work {
    Startup(Result<startup::Report, String>),
    Tracking(Snapshot, PathBuf),
    Traced(Vec<uninstall::App>, std::io::Result<usize>),
    Forced(Vec<uninstall::App>, std::io::Result<()>),
    Blocked(uninstall::Removal, uninstall::Blockers),
    RemovedPath(PathBuf, std::io::Result<Vec<disk::Drive>>),
    EmptiedBin(Vec<disk::Drive>, Result<(), String>),
    AccountAction(Result<String, String>),
}

impl Drop for Ui {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.list_brush);
            DeleteObject(self.input_font.get());
        }
    }
}

pub fn show_error(message: &str) {
    message_box(null_mut(), message, MB_ICONERROR);
}

fn message_box(parent: HWND, message: &str, style: u32) -> i32 {
    dialog::show(parent, message, style)
}

// The boxed state must outlive the window that holds its address.
fn create_main_window() -> Result<(HWND, Box<Ui>), u32> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let com = system::shell_apartment()?;
        let instance = GetModuleHandleW(null());
        let class = wide("Stele.MainWindow");
        let icon = LoadIconW(instance, 101usize as *const u16);
        let state = Box::new(Ui {
            shadow: shadow::Shadow::default(),
            updater: RefCell::new(update::Updater::default()),
            dpi: Cell::new(GetDpiForSystem() as i32),
            bounds: Cell::new(Layout::new(WIDTH, HEIGHT, false)),
            compact: Cell::new(false),
            folded: Cell::new(false),
            instance,
            controls: Cell::new([null_mut(); CONTROL_COUNT]),
            page: Cell::new(NAV_TABS[0]),
            nav_weights: Cell::new(nav_target(NAV_TABS[0], false, false)),
            nav_motion: Cell::new(None),
            input_font: Cell::new(null_mut()),
            list_brush: CreateSolidBrush(PANEL),
            status: RefCell::new(system::status()),
            account: RefCell::new(accounts::WindowsAccount::default()),
            profiles: RefCell::new(Vec::new()),
            portraits: RefCell::new(HashMap::new()),
            search: Default::default(),
            search_hot: Cell::new(false),
            files: Default::default(),
            lists: Default::default(),
            startup: startup::Page::default(),
            disk: disk::View::default(),
            programs: RefCell::new(Vec::new()),
            registrations: RefCell::new(None),
            portable: RefCell::default(),
            portable_job: RefCell::new(None),
            metadata_pending: Cell::new(false),
            icon_job: RefCell::new(None),
            program_icons: RefCell::new(HashMap::new()),
            visible_programs: RefCell::new(Vec::new()),
            cleared: Cell::new(false),
            program_labels: RefCell::new(Vec::new()),
            refresh: RefCell::new(None),
            next_refresh: Cell::new(Instant::now()),
            snapshot: RefCell::new(None),
            policy_job: RefCell::new(None),
            pause_edited: Cell::new(false),
            force_job: RefCell::new(None),
            work: RefCell::new(None),
            removal_status: Cell::new(None),
            pending_alerts: RefCell::new(VecDeque::new()),
            _com: com,
        });
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hIcon: if icon.is_null() {
                LoadIconW(null_mut(), IDI_APPLICATION)
            } else {
                icon
            },
            ..zeroed()
        };
        if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(GetLastError());
        }
        let bounds = initial_bounds(state.dpi.get());
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            wide("Stele").as_ptr(),
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            null_mut(),
            null_mut(),
            instance,
            (&*state as *const Ui).cast(),
        );
        if hwnd.is_null() {
            return Err(GetLastError());
        }
        Ok((hwnd, state))
    }
}

pub fn run() -> Result<(), u32> {
    let _graphics = GraphicsLibrary::start();
    let (hwnd, state) = create_main_window()?;
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        let mut message = MSG::default();
        loop {
            let result = GetMessageW(&mut message, null_mut(), 0, 0);
            if result == -1 {
                return Err(GetLastError());
            }
            if result == 0 {
                break;
            }
            if message.message == WM_KEYDOWN
                && message.wParam == VK_RETURN as usize
                && message.hwnd == state.control(DAYS)
            {
                state.command(hwnd, PAUSE, 0);
            } else if IsDialogMessageW(hwnd, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        Ok(())
    }
}

fn outer_rect(dpi: i32, width: i32, height: i32) -> RECT {
    rect(0, 0, scale(width, dpi), scale(height, dpi))
}

fn initial_bounds(dpi: i32) -> RECT {
    let mut bounds = outer_rect(dpi, WIDTH, HEIGHT);
    let mut work = RECT::default();
    if unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0) } != 0
    {
        let margin = scale(2 * GUTTER, dpi);
        bounds.right = bounds
            .right
            .min(work.right - work.left - margin)
            .max(scale(MIN_WIDTH, dpi));
        bounds.bottom = bounds
            .bottom
            .min(work.bottom - work.top - margin)
            .max(scale(MIN_HEIGHT, dpi));
    }
    bounds
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(l as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        return DefWindowProcW(hwnd, message, w, l);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Ui;
    let Some(ui) = ptr.as_ref() else {
        return DefWindowProcW(hwnd, message, w, l);
    };
    match message {
        WM_NCCALCSIZE if w != 0 => WVR_REDRAW as isize,
        WM_NCCALCSIZE => 0,
        WM_NCPAINT => 0,
        WM_NCACTIVATE => 1,
        WM_NCHITTEST => frame::hit_test(hwnd, message_point(l), ui.dpi.get()) as isize,
        WM_CREATE => {
            frame::setup(hwnd);
            ui.dpi.set(GetDpiForWindow(hwnd) as i32);
            if !ui.create_controls(hwnd) {
                return -1;
            }
            frame::round(hwnd);
            ui.layout(hwnd);
            ui.load_page(hwnd);
            SetTimer(hwnd, TIMER, 300, None);
            0
        }
        WM_WINDOWPOSCHANGED => {
            let result = DefWindowProcW(hwnd, message, w, l);
            ui.shadow.sync(hwnd, ui.dpi.get());
            result
        }
        WM_THEMECHANGED | WM_SETTINGCHANGE | WM_SYSCOLORCHANGE => {
            ui.disk.reset_stock_icons();
            RedrawWindow(
                hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_NOERASE | RDW_ALLCHILDREN,
            );
            DefWindowProcW(hwnd, message, w, l)
        }
        WM_DPICHANGED => {
            ui.disk.reset_stock_icons();
            ui.dpi.set((w & 0xffff) as i32);
            ui.icon_job.take();
            ui.program_icons.borrow_mut().clear();
            ui.disk.invalidate_map(ui.control(DISK_MAP));
            ui.startup.icons.borrow_mut().clear();
            let suggested = &*(l as *const RECT);
            SetWindowPos(
                hwnd,
                null_mut(),
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            ui.layout(hwnd);
            ui.shadow.sync(hwnd, ui.dpi.get());
            0
        }
        WM_GETMINMAXINFO => {
            let bounds = outer_rect(ui.dpi.get(), MIN_WIDTH, MIN_HEIGHT);
            let info = &mut *(l as *mut MINMAXINFO);
            info.ptMinTrackSize.x = bounds.right - bounds.left;
            info.ptMinTrackSize.y = bounds.bottom - bounds.top;
            frame::maximize_bounds(hwnd, info);
            0
        }
        WM_SIZING | WM_EXITSIZEMOVE => {
            // Composite the native children as one frame only during a live resize.
            // Leave normal scrolling and animations on their own small buffers.
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let composite = WS_EX_COMPOSITED as isize;
            if message == WM_SIZING && style & composite == 0 {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | composite);
            } else if message == WM_EXITSIZEMOVE && style & composite != 0 {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style & !composite);
                RedrawWindow(
                    hwnd,
                    null(),
                    null_mut(),
                    RDW_INVALIDATE | RDW_NOERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
                );
            }
            DefWindowProcW(hwnd, message, w, l)
        }
        WM_SIZE if w != SIZE_MINIMIZED as usize && !ui.input_font.get().is_null() => {
            popup_motion::cancel_page(hwnd);
            frame::round(hwnd);
            ui.arrange_controls(hwnd);
            if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_COMPOSITED as isize != 0 {
                RedrawWindow(
                    hwnd,
                    null(),
                    null_mut(),
                    RDW_ALLCHILDREN | RDW_UPDATENOW | RDW_NOERASE,
                );
            }
            0
        }
        WM_MOVE | WM_ENTERSIZEMOVE | WM_SIZE => {
            popup_motion::cancel_page(hwnd);
            DefWindowProcW(hwnd, message, w, l)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            ui.clear_selection(hwnd);
            // The edit HWND only covers the text line. Include the padding and
            // search glyph when deciding whether this is an outside click.
            if let Some(edit) = ui.edit_at(message_point(l)) {
                if message == WM_LBUTTONDOWN && IsWindowEnabled(edit) != 0 {
                    SetFocus(edit);
                    return 0;
                }
            } else {
                ui.blur_edit(hwnd);
            }
            DefWindowProcW(hwnd, message, w, l)
        }
        WM_PARENTNOTIFY
            if matches!(
                (w & 0xffff) as u32,
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
            ) =>
        {
            let target = ChildWindowFromPointEx(
                hwnd,
                message_point(l),
                CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT,
            );
            let child = GetDlgCtrlID(target).wrapping_sub(1) as usize;
            if !matches!(
                child,
                PROGRAMS
                    | PROGRAM_SCROLL
                    | DISK_MAP
                    | STANDARD
                    | FORCE
                    | FILE_LIST
                    | FILE_SCROLL
                    | START_LIST
                    | START_SCROLL
                    | START_TOGGLE
                    | START_DELETE
                    | PROFILES
                    | PROFILE_SCROLL
            ) {
                ui.clear_selection(hwnd);
            }
            if ui.edit_at(message_point(l)).is_none() {
                ui.blur_edit(hwnd);
            }
            DefWindowProcW(hwnd, message, w, l)
        }
        WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN | WM_NCMBUTTONDOWN | WM_NCXBUTTONDOWN => {
            ui.clear_selection(hwnd);
            ui.blur_edit(hwnd);
            DefWindowProcW(hwnd, message, w, l)
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            ui.paint(hwnd, dc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_DRAWITEM if l != 0 && (1..=CONTROL_COUNT).contains(&w) => {
            let item = &*(l as *const DRAWITEMSTRUCT);
            // The closed combo is painted as one capsule by combo_proc. Blitting
            // an empty selection buffer here flashes a black box on focus changes.
            if item.CtlType == ODT_BUTTON
                || item.CtlType == ODT_LISTBOX
                || (item.CtlType == ODT_COMBOBOX && item.itemState & ODS_COMBOBOXEDIT != 0)
            {
                InvalidateRect(item.hwndItem, null(), 0);
            } else {
                paint_buffered_rect(item.hDC, item.rcItem, |dc, bounds| {
                    ui.draw_control(
                        w - 1,
                        &DRAWITEMSTRUCT {
                            hDC: dc,
                            rcItem: bounds,
                            ..*item
                        },
                    );
                });
            }
            1
        }
        WM_MEASUREITEM if l != 0 && (w == UPDATE_UNIT + 1 || w == DRIVE_SELECT + 1) => {
            let item = &mut *(l as *mut MEASUREITEMSTRUCT);
            item.itemHeight = scale(
                if w == DRIVE_SELECT + 1 {
                    disk::DRIVE_HEIGHT
                } else {
                    POPUP_OPTION_HEIGHT
                },
                ui.dpi.get(),
            ) as u32;
            1
        }
        WM_CTLCOLORLISTBOX
            if [PROGRAMS, FILE_LIST, PROFILES, START_LIST]
                .iter()
                .any(|&id| l as HWND == ui.control(id)) =>
        {
            SetBkColor(w as HDC, PANEL);
            ui.list_brush as isize
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC
            if [UPDATE_UNIT, DRIVE_SELECT]
                .iter()
                .any(|&id| l as HWND == ui.control(id)) =>
        {
            // The native combo also clears just the selection before WM_DRAWITEM.
            GetStockObject(NULL_BRUSH) as isize
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC
            if [DAYS, QUERY, START_QUERY, FILE_SEARCH]
                .iter()
                .any(|&id| l as HWND == ui.control(id)) =>
        {
            let field = motion::field(
                l as HWND,
                ui.search_hot.get() && l as HWND != ui.control(DAYS),
            );
            SetTextColor(
                w as HDC,
                if message == WM_CTLCOLOREDIT {
                    TEXT
                } else {
                    MUTED
                },
            );
            SetBkColor(w as HDC, field);
            SetDCBrushColor(w as HDC, field);
            GetStockObject(DC_BRUSH) as isize
        }
        WM_CTLCOLORLISTBOX => {
            SetBkColor(w as HDC, FIELD);
            SetDCBrushColor(w as HDC, FIELD);
            GetStockObject(DC_BRUSH) as isize
        }
        WM_COMMAND => {
            let id = w & 0xffff;
            if (1..=CONTROL_COUNT).contains(&id) {
                ui.command(hwnd, id - 1, ((w >> 16) & 0xffff) as u32);
            }
            0
        }
        WM_CONTEXTMENU
            if ui.page.get() == UNINSTALL
                && ui.disk.active.get()
                && SCOPES.iter().any(|&id| ui.control(id) == w as HWND) =>
        {
            let mut point = message_point(l);
            if l == -1 {
                let mut b = RECT::default();
                GetWindowRect(w as HWND, &mut b);
                point = POINT {
                    x: b.left,
                    y: b.bottom,
                };
            }
            ui.drive_menu(hwnd, point);
            0
        }
        WM_CONTEXTMENU
            if [PROGRAMS, FILE_LIST, START_LIST]
                .iter()
                .any(|&id| ui.control(id) == w as HWND) =>
        {
            let id = (GetDlgCtrlID(w as HWND) - 1) as usize;
            ui.list_menu(hwnd, id, l);
            0
        }
        BROWSER_ROW_SIGNOUT if ui.page.get() == PRIVACY_TAB => {
            ui.sign_out_browser(hwnd, w);
            0
        }
        SHOW_ALERT => {
            let alert = ui.pending_alerts.borrow_mut().pop_front();
            if let Some(text) = alert {
                message_box(hwnd, &text, MB_OK | MB_ICONWARNING);
            }
            0
        }
        SEARCH_READY => {
            ui.poll_refresh(hwnd);
            ui.poll_analysis(hwnd);
            0
        }
        WM_TIMER if w == TIMER => {
            ui.poll(hwnd);
            0
        }
        WM_TIMER if w == SEARCH_TIMER => {
            ui.search
                .advance(hwnd, SEARCH_TIMER, SEARCH_DURATION.as_millis() as f32);
            ui.size_search(hwnd);
            0
        }
        WM_MOUSEMOVE | WM_MOUSELEAVE => {
            let over = message == WM_MOUSEMOVE
                && ui
                    .edit_at(message_point(l))
                    .is_some_and(|edit| edit != ui.control(DAYS));
            if ui.search_hot.replace(over) != over {
                if over {
                    TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    });
                }
                InvalidateRect(hwnd, null(), 0);
            }
            DefWindowProcW(hwnd, message, w, l)
        }
        WM_TIMER if w == MODE_TIMER => {
            ui.disk.pill.advance(
                hwnd,
                MODE_TIMER,
                [ui.control(LIST_MODE), ui.control(DISK_MODE)],
            );
            0
        }
        WM_TIMER if w == SCOPE_TIMER => {
            ui.disk
                .scope
                .advance(hwnd, SCOPE_TIMER, SCOPES.map(|id| ui.control(id)));
            0
        }
        WM_TIMER if w == NAV_TIMER => {
            ui.advance_nav(hwnd);
            0
        }
        WM_ACTIVATE if w & 0xffff != 0 => {
            ui.load_page(hwnd);
            0
        }
        WM_CLOSE => {
            if ui.snapshot.borrow().is_some()
                && message_box(
                    hwnd,
                    "安装跟踪进行中。关闭 Stele 会丢弃本次跟踪记录。确定关闭？",
                    MB_ICONQUESTION | MB_YESNO | MB_DEFBUTTON2,
                ) != IDYES
            {
                return 0;
            }
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            ui.shadow.close();
            KillTimer(hwnd, TIMER);
            KillTimer(hwnd, NAV_TIMER);
            KillTimer(hwnd, MODE_TIMER);
            KillTimer(hwnd, SCOPE_TIMER);
            KillTimer(hwnd, SEARCH_TIMER);
            PostQuitMessage(0);
            0
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, message, w, l)
        }
        _ => DefWindowProcW(hwnd, message, w, l),
    }
}

impl Ui {
    fn control(&self, id: usize) -> HWND {
        self.controls.get()[id]
    }

    fn search_width(&self, full: i32) -> i32 {
        CONTROL_HEIGHT + ((full - CONTROL_HEIGHT) as f32 * self.search.value.get()).round() as i32
    }
    fn search_layout(&self) -> Option<(usize, i32)> {
        let layout = self.bounds.get();
        match self.page.get() {
            UNINSTALL => Some((
                if self.files.active.get() {
                    FILE_SEARCH
                } else {
                    QUERY
                },
                self.disk.search_width(layout),
            )),
            STARTUP => Some((
                START_QUERY,
                layout.width - startup::FILTER_WIDTH - BUTTON_SPACING,
            )),
            _ => None,
        }
    }

    unsafe fn size_search(&self, hwnd: HWND) {
        let layout = self.bounds.get();
        let dpi = self.dpi.get();
        let visible = self.search_layout();
        let x = layout.left() + CONTROL_HEIGHT;
        for id in SEARCH_FIELDS {
            let edit = self.control(id);
            if edit.is_null() {
                continue;
            }
            let mut client = RECT::default();
            GetClientRect(edit, &mut client);
            let width = visible
                .filter(|(current, _)| *current == id)
                .map_or(0, |(_, full)| {
                    (self.search_width(full) - SEARCH_INSETS).max(0)
                });
            let width = scale(x + width, dpi) - scale(x, dpi);
            if width != client.right {
                SetWindowPos(
                    edit,
                    null_mut(),
                    0,
                    0,
                    width,
                    client.bottom,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER,
                );
            }
        }
        if let Some((_, full)) = visible {
            let band = rect(
                scale(layout.left(), dpi),
                scale(PAGE_TOP, dpi),
                scale(layout.left() + full, dpi),
                scale(PAGE_TOP + CONTROL_HEIGHT, dpi),
            );
            InvalidateRect(hwnd, &band, 0);
        }
    }

    unsafe fn edit_at(&self, point: POINT) -> Option<HWND> {
        let layout = self.bounds.get();
        let (id, x, y, width) = if let Some((id, width)) = self.search_layout() {
            (id, layout.left(), PAGE_TOP, self.search_width(width))
        } else if self.page.get() == SETTINGS && !self.folded.get() {
            (DAYS, layout.days_x(), DURATION_Y, DAYS_WIDTH)
        } else {
            return None;
        };
        let dpi = self.dpi.get();
        let bounds = rect(
            scale(x, dpi),
            scale(y, dpi),
            scale(x + width, dpi),
            scale(y + CONTROL_HEIGHT, dpi),
        );
        (PtInRect(&bounds, point) != 0).then(|| self.control(id))
    }

    unsafe fn blur_edit(&self, hwnd: HWND) {
        let focused = GetFocus();
        if !focused.is_null()
            && [QUERY, DAYS, START_QUERY, FILE_SEARCH]
                .iter()
                .any(|&id| focused == self.control(id))
        {
            SetFocus(hwnd);
        }
    }

    unsafe fn create_controls(&self, parent: HWND) -> bool {
        let mut controls = [null_mut(); CONTROL_COUNT];
        // Creation order is also the keyboard traversal order.
        for (index, kind, label) in [
            (TOOL_TREE, "BUTTON", "切换侧边栏"),
            (UNINSTALL, "BUTTON", "软件卸载"),
            (STARTUP, "BUTTON", "自启动项"),
            (SETTINGS, "BUTTON", "系统设置"),
            (PRIVACY_TAB, "BUTTON", "隐私与账户"),
            (UPDATES_GROUP, "BUTTON", "Windows 更新"),
            (DAYS, "EDIT", "7"),
            (UPDATE_UNIT, "COMBOBOX", ""),
            (RESUME_UPDATES, "BUTTON", "恢复更新"),
            (PAUSE, "BUTTON", "暂停自动更新"),
            (QUERY, "EDIT", ""),
            (DRIVE_SELECT, "COMBOBOX", ""),
            (LIST_MODE, "BUTTON", "列表"),
            (DISK_MODE, "BUTTON", "详情"),
            (FILE_LIST, "LISTBOX", ""),
            (DISK_MAP, "STATIC", ""),
            (FILE_SEARCH, "EDIT", ""),
            (ALL_MODE, "BUTTON", "全盘"),
            (APPS_MODE, "BUTTON", "软件"),
            (FILES_MODE, "BUTTON", "文件"),
            (FILE_STOP, "BUTTON", "停止分析"),
            (FILE_SCROLL, "STATIC", ""),
            (PROGRAMS, "LISTBOX", ""),
            (PROGRAM_SCROLL, "STATIC", ""),
            (STANDARD, "BUTTON", "常规卸载"),
            (FORCE, "BUTTON", "强制卸载"),
            (TRACK, "BUTTON", "跟踪安装"),
            (START_QUERY, "EDIT", ""),
            (START_INVALID, "BUTTON", "仅看无效"),
            (START_LIST, "LISTBOX", ""),
            (START_SCROLL, "STATIC", ""),
            (START_CLEAN, "BUTTON", "清理无效"),
            (START_TOGGLE, "BUTTON", "禁用"),
            (START_DELETE, "BUTTON", "删除此项"),
            (WINDOWS_ACCOUNT, "BUTTON", "退出账户"),
            (PROFILES, "LISTBOX", ""),
            (PROFILE_SCROLL, "STATIC", ""),
            (MINIMIZE, "BUTTON", "最小化"),
            (MAXIMIZE, "BUTTON", "最大化"),
            (CLOSE, "BUTTON", "关闭"),
        ] {
            let style = match kind {
                "EDIT" if index == DAYS => {
                    ES_NUMBER as u32 | ES_CENTER as u32 | ES_AUTOHSCROLL as u32
                }
                "EDIT" => ES_AUTOHSCROLL as u32,
                "LISTBOX" => {
                    LBS_NOTIFY as u32
                        | LBS_OWNERDRAWFIXED as u32
                        | LBS_HASSTRINGS as u32
                        | LBS_NOINTEGRALHEIGHT as u32
                }
                "STATIC" => SS_NOTIFY,
                "COMBOBOX" => {
                    CBS_DROPDOWNLIST as u32
                        | CBS_OWNERDRAWFIXED as u32
                        | CBS_HASSTRINGS as u32
                        | WS_VSCROLL
                }
                _ => BS_OWNERDRAW as u32,
            };
            let window = CreateWindowExW(
                0,
                wide(kind).as_ptr(),
                wide(label).as_ptr(),
                WS_CHILD
                    | if kind == "STATIC" || (MINIMIZE..=CLOSE).contains(&index) {
                        style
                    } else {
                        WS_TABSTOP | style
                    },
                0,
                0,
                0,
                0,
                parent,
                (index + 1) as HMENU,
                self.instance,
                null(),
            );
            if window.is_null() {
                return false;
            }
            controls[index] = window;
            motion::watch(window, kind == "EDIT");
            if index == DISK_MAP {
                if SetWindowSubclass(
                    window,
                    Some(disk::map_proc),
                    1,
                    self as *const Self as usize,
                ) == 0
                {
                    return false;
                }
            } else if kind == "BUTTON" {
                if SetWindowSubclass(window, Some(button_proc), 1, self as *const Self as usize)
                    == 0
                {
                    return false;
                }
            } else if kind == "COMBOBOX" {
                SetWindowSubclass(window, Some(combo_proc), 1, 0);
                if let Some(list) = combo_list(window) {
                    dropdown::watch(list, window);
                }
            }
        }
        self.controls.set(controls);
        for (list, scroll) in [
            (PROFILES, PROFILE_SCROLL),
            (PROGRAMS, PROGRAM_SCROLL),
            (FILE_LIST, FILE_SCROLL),
            (START_LIST, START_SCROLL),
        ] {
            if SetWindowSubclass(
                controls[list],
                Some(scroll::list_proc),
                2,
                self as *const Self as usize,
            ) == 0
            {
                return false;
            }
            SetWindowSubclass(
                controls[scroll],
                Some(scroll_proc),
                2,
                controls[list] as usize,
            );
        }
        SendMessageW(self.control(DAYS), EM_SETLIMITTEXT, 4, 0);
        let unit = self.control(UPDATE_UNIT);
        for text in UPDATE_UNITS {
            SendMessageW(unit, CB_ADDSTRING, 0, wide(text).as_ptr() as isize);
        }
        SendMessageW(unit, CB_SETCURSEL, 0, 0);
        true
    }

    fn layout(&self, hwnd: HWND) {
        let dpi = self.dpi.get();
        let font = font(13, 400, dpi);
        let previous = self.input_font.replace(font);
        unsafe {
            for control in self.controls.get() {
                SendMessageW(control, WM_SETFONT, font as usize, 0);
            }
            for (id, height) in [
                (PROFILES, PROFILE_ROW_HEIGHT),
                (PROGRAMS, PROGRAM_ROW_HEIGHT),
                (FILE_LIST, PROGRAM_ROW_HEIGHT),
                (START_LIST, PROGRAM_ROW_HEIGHT),
            ] {
                SendMessageW(
                    self.control(id),
                    LB_SETITEMHEIGHT,
                    0,
                    scale(height, dpi) as isize,
                );
            }
            for id in [UPDATE_UNIT, DRIVE_SELECT] {
                SendMessageW(
                    self.control(id),
                    CB_SETITEMHEIGHT,
                    usize::MAX,
                    scale(CONTROL_HEIGHT - 6, dpi) as isize,
                );
                SendMessageW(
                    self.control(id),
                    CB_SETITEMHEIGHT,
                    0,
                    scale(
                        if id == DRIVE_SELECT {
                            disk::DRIVE_HEIGHT
                        } else {
                            POPUP_OPTION_HEIGHT
                        },
                        dpi,
                    ) as isize,
                );
            }
            DeleteObject(previous);
        }
        self.arrange_controls(hwnd);
        self.show_page_controls(hwnd);
        self.sync_policy();
        self.sync_program_buttons();
    }

    fn arrange_controls(&self, hwnd: HWND) {
        let dpi = self.dpi.get();
        let mut client = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut client) } == 0 {
            return;
        }
        let logical = |pixels: i32| (pixels * 96 + dpi / 2) / dpi;
        let fold = self.nav_weights.get()[NAV_TABS.len()];
        let sidebar = SIDEBAR - ((SIDEBAR - RAIL) as f32 * fold).round() as i32;
        let layout = Layout::with_sidebar(
            logical(client.right).max(MIN_WIDTH),
            logical(client.bottom).max(MIN_HEIGHT),
            sidebar,
        );
        self.bounds.set(layout);
        self.label(
            MAXIMIZE,
            if unsafe { IsZoomed(hwnd) } != 0 {
                "还原"
            } else {
                "最大化"
            },
        );
        let left = layout.left();
        let right = layout.right();
        let inner_width = layout.width;
        let full_bottom = layout.bottom();
        let profile_top = PROFILE_LIST_Y + PROFILE_LIST_PADDING;
        let profile_bottom = full_bottom - PROFILE_LIST_PADDING;
        let profile_view_height = scale(profile_bottom, dpi) - scale(profile_top, dpi);
        let visible_profiles = profile_view_height / scale(PROFILE_ROW_HEIGHT, dpi);
        let profile_scroll = if self.profiles.borrow().len() > visible_profiles as usize {
            PROFILE_SCROLL_WIDTH
        } else {
            0
        };
        let footer = layout.footer();
        let list_height = footer - DETAILS_HEIGHT - UNINSTALL_TABLE_Y - LIST_PAD * 2;
        let h = CONTROL_HEIGHT;
        let end = right - PAD;
        let list_left = if self.disk.active.get() {
            layout.legend_left()
        } else {
            left + LIST_PAD
        };
        let list_right = right - 18;
        let list_bounds = (
            list_left,
            UNINSTALL_TABLE_Y + LIST_PAD,
            list_right - list_left,
            list_height,
        );
        let list_scroll = (list_right, UNINSTALL_TABLE_Y + LIST_PAD, 16, list_height);
        let scope_edge = |i: i32| {
            let start = layout.legend_left();
            start + (list_right - start) * i / SCOPES.len() as i32
        };
        let scope = |i| {
            (
                scope_edge(i),
                TABLE_TOP + 4,
                scope_edge(i + 1) - scope_edge(i),
                h,
            )
        };
        let search = (
            left + CONTROL_HEIGHT,
            PAGE_TOP,
            self.disk.search_width(layout),
            h,
        );
        let bounds: [_; CONTROL_COUNT] = [
            layout.nav(1),
            layout.nav(3),
            (
                layout.days_x() + DAYS_INSET,
                DURATION_Y,
                DAYS_WIDTH - 2 * DAYS_INSET,
                h,
            ),
            (
                end - UPDATE_WIDTH - BUTTON_SPACING - ACTION_WIDTH,
                ACTION_Y,
                ACTION_WIDTH,
                h,
            ),
            (end - UPDATE_WIDTH, ACTION_Y, UPDATE_WIDTH, h),
            (layout.unit_x(), DURATION_Y, UNIT_WIDTH, UPDATE_UNIT_HEIGHT),
            (
                end - ACTION_WIDTH,
                CARD_TOP + (ACCOUNT_HEIGHT - h) / 2,
                ACTION_WIDTH,
                h,
            ),
            (
                left + PROFILE_LIST_PADDING,
                profile_top,
                inner_width - 2 * PROFILE_LIST_PADDING - profile_scroll,
                profile_bottom - profile_top,
            ),
            search,
            list_bounds,
            (right - FOOTER_BUTTONS, footer, ACTION_WIDTH, h),
            (
                right - TRACK_WIDTH - BUTTON_SPACING - ACTION_WIDTH,
                footer,
                ACTION_WIDTH,
                h,
            ),
            (right - TRACK_WIDTH, footer, TRACK_WIDTH, h),
            (
                left + inner_width - PROFILE_LIST_PADDING - profile_scroll,
                profile_top,
                profile_scroll,
                profile_bottom - profile_top,
            ),
            list_scroll,
            layout.nav(4),
            layout.nav(0),
            (left + 8, CARD_TOP + 8, inner_width - 16, GROUP_HEIGHT - 16),
            frame::button(right + GUTTER, 3),
            frame::button(right + GUTTER, 2),
            frame::button(right + GUTTER, 1),
            (right - disk::MODES_WIDTH, PAGE_TOP, disk::LIST_WIDTH, h),
            (right - disk::MAP_WIDTH, PAGE_TOP, disk::MAP_WIDTH, h),
            (
                right - disk::MODES_WIDTH - BUTTON_SPACING - disk::DRIVE_WIDTH,
                PAGE_TOP,
                disk::DRIVE_WIDTH,
                CONTROL_HEIGHT + disk::DRIVE_HEIGHT * 8 + 8,
            ),
            (
                layout.map_left(),
                UNINSTALL_TABLE_Y + LIST_PAD,
                layout.map_right() - layout.map_left(),
                list_height - LIST_PAD,
            ),
            list_bounds,
            layout.nav(2),
            (
                left + LIST_PAD,
                UNINSTALL_TABLE_Y + LIST_PAD,
                inner_width - LIST_PAD - 18,
                list_height,
            ),
            (right - 18, UNINSTALL_TABLE_Y + LIST_PAD, 16, list_height),
            (
                left + CONTROL_HEIGHT,
                PAGE_TOP,
                inner_width - startup::FILTER_WIDTH - BUTTON_SPACING,
                h,
            ),
            (
                right - startup::FILTER_WIDTH,
                PAGE_TOP,
                startup::FILTER_WIDTH,
                h,
            ),
            (
                right - 2 * ACTION_WIDTH - BUTTON_SPACING,
                footer,
                ACTION_WIDTH,
                h,
            ),
            (right - ACTION_WIDTH, footer, ACTION_WIDTH, h),
            (
                right - 3 * ACTION_WIDTH - 2 * BUTTON_SPACING,
                footer,
                ACTION_WIDTH,
                h,
            ),
            search,
            scope(1),
            (right - ACTION_WIDTH, footer, ACTION_WIDTH, h),
            list_scroll,
            scope(2),
            scope(0),
        ];
        unsafe {
            let dc = GetDC(hwnd);
            let mut metrics = TEXTMETRICW::default();
            let previous = SelectObject(dc, self.input_font.get());
            let has_metrics = GetTextMetricsW(dc, &mut metrics) != 0;
            SelectObject(dc, previous);
            ReleaseDC(hwnd, dc);
            let mut moves = Vec::with_capacity(CONTROL_COUNT);
            for (id, (x, y, w, h)) in bounds.into_iter().enumerate() {
                let control = self.control(id);
                let mut top = scale(y, dpi);
                let mut height = scale(y + h, dpi) - top;
                if matches!(id, DAYS | QUERY | START_QUERY | FILE_SEARCH) && has_metrics {
                    let line = (metrics.tmHeight + 2).min(height);
                    top += (height - line) / 2;
                    height = line;
                }
                let w = if SEARCH_FIELDS.contains(&id) {
                    if self
                        .search_layout()
                        .is_some_and(|(current, _)| current == id)
                    {
                        (self.search_width(w) - SEARCH_INSETS).max(0)
                    } else {
                        0
                    }
                } else {
                    w
                };
                let left = scale(x, dpi);
                moves.push((control, left, top, scale(x + w, dpi) - left, height));
            }
            let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW;
            let mut batch = BeginDeferWindowPos(moves.len() as i32);
            for &(control, x, y, w, h) in &moves {
                if batch.is_null() {
                    break;
                }
                batch = DeferWindowPos(batch, control, null_mut(), x, y, w, h, flags);
            }
            if batch.is_null() || EndDeferWindowPos(batch) == 0 {
                for (control, x, y, w, h) in moves {
                    SetWindowPos(control, null_mut(), x, y, w, h, flags);
                }
            }
            RedrawWindow(
                hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_NOERASE | RDW_ALLCHILDREN,
            );
        }
    }

    fn show_page_controls(&self, hwnd: HWND) {
        let page = self.page.get();
        let folded = self.folded.get();
        let has_profiles = !self.profiles.borrow().is_empty();
        let updates_paused = matches!(
            self.status.borrow().pause,
            PauseState::Paused { .. } | PauseState::WindowsPaused { .. }
        );
        let files = self.files.active.get();
        let mut changes = Vec::new();
        unsafe {
            for (id, control) in self.controls.get().into_iter().enumerate() {
                let control_page = match id {
                    UPDATES_GROUP | DAYS | RESUME_UPDATES | PAUSE | UPDATE_UNIT => SETTINGS,
                    WINDOWS_ACCOUNT | PROFILES | PROFILE_SCROLL => PRIVACY_TAB,
                    START_LIST..=START_CLEAN => STARTUP,
                    _ => UNINSTALL,
                };
                let hidden = folded && matches!(id, DAYS | RESUME_UPDATES | PAUSE | UPDATE_UNIT);
                let visible = !hidden
                    && match id {
                        FILE_SEARCH | FILE_STOP | FILE_LIST | FILE_SCROLL => files,
                        STANDARD | FORCE => !files,
                        PROGRAMS | PROGRAM_SCROLL | QUERY | TRACK => !files,
                        _ => true,
                    }
                    && ((MINIMIZE..=CLOSE).contains(&id)
                        || id == TOOL_TREE
                        || NAV_TABS.contains(&id)
                        || page == control_page)
                    && (!matches!(
                        id,
                        DRIVE_SELECT | DISK_MAP | ALL_MODE | APPS_MODE | FILES_MODE
                    ) || self.disk.active.get())
                    && (!matches!(id, PROFILES | PROFILE_SCROLL) || has_profiles)
                    && (id != RESUME_UPDATES || updates_paused);
                let was_visible = GetWindowLongPtrW(control, GWL_STYLE) as u32 & WS_VISIBLE != 0;
                if visible != was_visible {
                    let visibility = if visible {
                        SWP_SHOWWINDOW
                    } else {
                        SWP_HIDEWINDOW
                    };
                    let flags = SWP_NOMOVE
                        | SWP_NOSIZE
                        | SWP_NOZORDER
                        | SWP_NOACTIVATE
                        | SWP_NOREDRAW
                        | visibility;
                    changes.push((control, flags));
                }
            }
            if !changes.is_empty() {
                let mut batch = BeginDeferWindowPos(changes.len() as i32);
                for &(control, flags) in &changes {
                    if batch.is_null() {
                        break;
                    }
                    batch = DeferWindowPos(batch, control, null_mut(), 0, 0, 0, 0, flags);
                }
                if batch.is_null() || EndDeferWindowPos(batch) == 0 {
                    for (control, flags) in changes {
                        SetWindowPos(control, null_mut(), 0, 0, 0, 0, flags);
                    }
                }
            }
            RedrawWindow(
                hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_NOERASE | RDW_ALLCHILDREN,
            );
        }
    }

    fn replace_list(&self, id: usize, items: &[String], selected: Option<usize>) {
        let list = self.control(id);
        unsafe {
            let top = SendMessageW(list, scroll::POSITION, 0, 0);
            // WM_SETREDRAW(TRUE) also makes a hidden list visible.
            let visible = GetWindowLongPtrW(list, GWL_STYLE) as u32 & WS_VISIBLE != 0;
            if visible {
                SendMessageW(list, WM_SETREDRAW, 0, 0);
            }
            SendMessageW(list, LB_RESETCONTENT, 0, 0);
            for item in items {
                SendMessageW(list, LB_ADDSTRING, 0, wide(item).as_ptr() as isize);
            }
            if !items.is_empty()
                && !(matches!(id, PROGRAMS | FILE_LIST) && self.cleared.get() && selected.is_none())
            {
                SendMessageW(list, LB_SETCURSEL, selected.unwrap_or(0), 0);
                if selected.is_some() {
                    SendMessageW(list, scroll::SEEK, 0, top);
                }
            }
            if visible {
                SendMessageW(list, WM_SETREDRAW, 1, 0);
            }
            InvalidateRect(list, null(), 0);
        }
    }

    fn combo_index(&self, id: usize) -> Option<usize> {
        usize::try_from(unsafe { SendMessageW(self.control(id), CB_GETCURSEL, 0, 0) }).ok()
    }

    fn selected(&self, id: usize) -> Option<usize> {
        let index = unsafe { SendMessageW(self.control(id), LB_GETCURSEL, 0, 0) };
        usize::try_from(index).ok()
    }

    fn clear_selection(&self, hwnd: HWND) {
        let id = match self.page.get() {
            UNINSTALL => {
                self.cleared.set(true);
                self.disk.hot.set(None);
                self.disk_list()
            }
            STARTUP => START_LIST,
            PRIVACY_TAB => PROFILES,
            _ => return,
        };
        unsafe {
            let list = self.control(id);
            if self.selected(id).is_some() {
                SendMessageW(list, LB_SETCURSEL, usize::MAX, 0);
                InvalidateRect(list, null(), 0);
            }
            if id == PROGRAMS {
                self.sync_program_buttons();
                if self.disk.active.get() {
                    self.show_page_controls(hwnd);
                }
            } else if id == FILE_LIST {
                InvalidateRect(self.control(DISK_MAP), null(), 0);
            } else if id == START_LIST {
                self.sync_startup();
            }
            InvalidateRect(hwnd, null(), 0);
        }
    }

    fn selected_program(&self) -> Option<uninstall::App> {
        if self.files.active.get() {
            return self
                .files
                .tiles
                .borrow()
                .get(self.selected(FILE_LIST)?)?
                .program(&self.programs.borrow())
                .cloned();
        }
        let index = *self
            .visible_programs
            .borrow()
            .get(self.selected(PROGRAMS)?)?;
        self.programs.borrow().get(index).cloned()
    }

    unsafe fn list_menu(&self, hwnd: HWND, id: usize, coordinates: LPARAM) {
        let page = if id == START_LIST { STARTUP } else { UNINSTALL };
        if self.page.get() != page
            || self.work.borrow().is_some()
            || self.force_job.borrow().is_some()
        {
            return;
        }
        let list = self.control(id);
        let mut point = message_point(coordinates);
        let mut row = RECT::default();
        if coordinates == -1 {
            let Some(index) = self.selected(id) else {
                return;
            };
            if SendMessageW(
                list,
                LB_GETITEMRECT,
                index,
                (&mut row as *mut RECT) as isize,
            ) == LB_ERR as isize
            {
                return;
            }
            point = POINT {
                x: row.left + scale(30, self.dpi.get()),
                y: row.bottom,
            };
            ClientToScreen(list, &mut point);
        } else {
            let mut local = point;
            ScreenToClient(list, &mut local);
            let hit = SendMessageW(list, LB_ITEMFROMPOINT, 0, pack_point(local)) as usize;
            let index = hit & 0xffff;
            if hit >> 16 != 0
                || SendMessageW(
                    list,
                    LB_GETITEMRECT,
                    index,
                    (&mut row as *mut RECT) as isize,
                ) == LB_ERR as isize
                || PtInRect(&row, local) == 0
            {
                return;
            }
            SendMessageW(list, LB_SETCURSEL, index, 0);
            SetFocus(list);
            if id == PROGRAMS {
                self.cleared.set(false);
                self.sync_program_buttons();
                if self.disk.active.get() {
                    self.show_page_controls(hwnd);
                }
                InvalidateRect(self.control(DISK_MAP), null(), 0);
            }
            InvalidateRect(hwnd, null(), 0);
        }
        if id == START_LIST {
            self.sync_startup();
            self.startup_menu(hwnd, point);
            return;
        }
        if id == FILE_LIST {
            self.command(hwnd, id, LBN_SELCHANGE);
            if let Some(index) = self.selected(id) {
                self.file_menu(hwnd, point, index);
            }
            return;
        }
        self.program_menu(hwnd, point);
    }

    fn folder_item(enabled: bool) -> menu::Item {
        menu::Item {
            command: OPEN_FOLDER,
            glyph: Glyph::Folder,
            label: "打开文件夹",
            enabled,
            color: TEXT,
        }
    }

    fn open_folder(&self, hwnd: HWND, path: &std::path::Path) {
        if let Err(error) = system::open_folder(hwnd, path) {
            let name = if system::is_recycle_bin(path) {
                "回收站"
            } else {
                "文件夹"
            };
            self.alert(hwnd, format!("无法打开{name}（{error}）"));
        }
    }

    fn select_file(&self, hwnd: HWND, path: &std::path::Path) {
        if let Err(error) = system::select_file(path) {
            self.alert(hwnd, format!("无法在文件夹中选中该文件（{error}）"));
        }
    }

    unsafe fn source_menu(
        &self,
        hwnd: HWND,
        point: POINT,
        source: &std::path::Path,
        is_system: bool,
        kind: uninstall::RemovalKind,
    ) {
        use uninstall::RemovalKind::{Directory, File, Folder};
        let busy = || self.work.borrow().is_some() || self.force_job.borrow().is_some();
        if kind == Directory && system::is_recycle_bin(source) {
            let drive = self.current_drive().filter(|d| d.bin_path() == source);
            let options = [
                menu::Item {
                    glyph: Glyph::RecycleBin,
                    label: "打开回收站",
                    ..Self::folder_item(true)
                },
                menu::Item {
                    command: EMPTY_BIN,
                    glyph: Glyph::EmptyRecycleBin,
                    label: "清空回收站",
                    enabled: !busy() && drive.is_some_and(|d| d.recycled.unwrap_or(0) > 0),
                    color: DANGER,
                },
            ];
            match menu::show(hwnd, point, &options) {
                Some(OPEN_FOLDER) => self.open_folder(hwnd, source),
                Some(EMPTY_BIN) if !busy() => {
                    if let Some(drive) = drive {
                        self.confirm_empty_bin(hwnd, drive);
                    }
                }
                _ => (),
            }
            return;
        }
        let loose = kind == Directory && files::loose_files(source);
        let plan = if is_system || loose || busy() {
            None
        } else {
            uninstall::Removal::review(source, &self.programs.borrow(), kind)
        };
        let mut options = vec![Self::folder_item(true)];
        if kind == File {
            options.push(menu::Item {
                command: OPEN_FILE,
                glyph: Glyph::Document,
                label: "打开文件",
                enabled: true,
                color: TEXT,
            });
        }
        let (command, label) = match kind {
            File => (DELETE_FILE, "删除文件"),
            Directory | Folder => (DELETE_FOLDER, "删除文件夹"),
        };
        options.push(menu::Item {
            command,
            glyph: uninstall_glyph(STANDARD),
            label: if plan.is_some() {
                label
            } else if is_system && kind == Directory {
                "系统文件夹受保护"
            } else if loose {
                "散文件不可整组删除"
            } else if is_system {
                "系统文件受保护"
            } else if busy() {
                "暂不可删除"
            } else if kind == File {
                "文件受保护"
            } else {
                "文件夹受保护"
            },
            enabled: plan.is_some(),
            color: DANGER,
        });
        match menu::show(hwnd, point, &options) {
            Some(OPEN_FOLDER) if kind == Directory => return self.open_folder(hwnd, source),
            Some(OPEN_FOLDER) => return self.select_file(hwnd, source),
            Some(OPEN_FILE) => {
                if let Err(error) = system::open_file(hwnd, source) {
                    self.alert(hwnd, format!("无法打开文件（{error}）"));
                }
                return;
            }
            Some(action) if action == command => (),
            _ => return,
        }
        let Some(plan) = plan else {
            return;
        };
        let prompt = match kind {
            Directory => format!(
                "删除整个文件夹及其所有内容？\n\n{}\n\n图中仅统计部分空间。未显示的文件和子文件夹也会一起删除。确认后将移到回收站。",
                plan.path().display()
            ),
            File => format!(
                "仅删除此文件？\n\n{}\n\n将保留所在文件夹和其他文件。确认后将移到回收站。",
                plan.path().display()
            ),
            Folder => format!(
                "删除整个文件夹及其所有内容？\n\n{}\n\n所选文件为 {}。同一文件夹中的其他文件和子文件夹也会一起移除。确认后将移到回收站。",
                plan.path().display(),
                source.file_name().unwrap_or_default().to_string_lossy()
            ),
        };
        if !busy()
            && message_box(hwnd, &prompt, MB_ICONWARNING | MB_YESNO | MB_DEFBUTTON2) == IDYES
            && !busy()
        {
            self.remove_path(hwnd, plan, None);
        }
    }

    fn remove_path(
        &self,
        hwnd: HWND,
        plan: uninstall::Removal,
        approved: Option<uninstall::Blockers>,
    ) {
        let owner = hwnd as usize;
        self.removal_status.set(Some(if approved.is_some() {
            "正在解除占用并回收…"
        } else {
            "正在检查占用并回收…"
        }));
        unsafe { InvalidateRect(hwnd, null(), 0) };
        self.start_work(move || match plan.run(owner as HWND, approved.as_ref()) {
            Ok(Some(owners)) => Work::Blocked(plan, owners),
            result => Work::RemovedPath(plan.path().to_owned(), result.map(|_| disk::drives())),
        });
    }

    unsafe fn file_menu(&self, hwnd: HWND, point: POINT, index: usize) {
        if self
            .files
            .tiles
            .borrow()
            .get(index)
            .is_some_and(|tile| tile.app.is_some())
        {
            self.program_menu(hwnd, point);
            return;
        }
        let item = self
            .files
            .tiles
            .borrow()
            .get(index)
            .filter(|file| file.capacity.is_none())
            .map(|file| (file.path.clone(), file.system, file.folder));
        if let Some((path, system, folder)) = item {
            let kind = if folder {
                uninstall::RemovalKind::Directory
            } else {
                uninstall::RemovalKind::File
            };
            self.source_menu(hwnd, point, &path, system, kind);
        }
    }

    unsafe fn drive_menu(&self, hwnd: HWND, point: POINT) {
        let Some(d) = self.current_drive() else {
            return;
        };
        if menu::show(hwnd, point, &[Self::folder_item(true)]) == Some(OPEN_FOLDER) {
            self.open_folder(hwnd, &PathBuf::from(format!("{}:\\", d.letter)));
        }
    }

    unsafe fn program_menu(&self, hwnd: HWND, point: POINT) {
        if self.page.get() != UNINSTALL
            || self.work.borrow().is_some()
            || self.force_job.borrow().is_some()
        {
            return;
        }
        let Some(app) = self.selected_program() else {
            if self.disk.active.get() {
                self.drive_menu(hwnd, point);
            }
            return;
        };
        if let Some(source) = &app.portable_exe {
            self.source_menu(hwnd, point, source, false, uninstall::RemovalKind::Folder);
            return;
        }
        let drive = self
            .disk
            .active
            .get()
            .then(|| self.current_drive())
            .flatten();
        let folder = drive
            .and_then(|d| app.directories_on(d.letter).next())
            .or(app.folder.as_ref())
            .map(|p| p.as_path())
            .or_else(|| app.install_location());
        let mut options = vec![
            Self::folder_item(folder.is_some()),
            menu::Item {
                command: STANDARD,
                glyph: uninstall_glyph(STANDARD),
                label: "卸载",
                enabled: app.has_uninstaller(),
                color: TEXT,
            },
            menu::Item {
                command: FORCE,
                glyph: uninstall_glyph(FORCE),
                label: "强制卸载",
                enabled: true,
                color: AMBER,
            },
        ];
        const DETAILS: usize = 102;
        if !app.data_dirs.is_empty() {
            options.insert(
                1,
                menu::Item {
                    command: DETAILS,
                    label: "目录大小",
                    glyph: Glyph::Treemap,
                    enabled: true,
                    color: TEXT,
                },
            );
        }
        if let Some(action) = menu::show(hwnd, point, &options)
            && self
                .selected_program()
                .is_some_and(|selected| selected.id == app.id)
        {
            if action == DETAILS {
                let mut lines = vec![format!(
                    "{}   /   {}",
                    app.name,
                    disk::bytes(app.bytes_on(None).unwrap_or(0))
                )];
                if let Some(dir) = &app.folder {
                    lines.push(match app.size_bytes {
                        Some(size) => format!("{}   /   {}", disk::bytes(size), dir.display()),
                        None => dir.display().to_string(),
                    });
                }
                for d in &app.data_dirs {
                    lines.push(format!(
                        "{}   /   {}",
                        disk::bytes(d.bytes),
                        d.path.display()
                    ));
                }
                message_box(hwnd, &lines.join("\n\n"), MB_OK);
            } else if action == OPEN_FOLDER {
                if let Some(path) = folder {
                    self.open_folder(hwnd, path);
                }
            } else {
                self.command(hwnd, action, 0);
            }
        }
    }

    fn switch_page(&self, hwnd: HWND, page: usize) {
        if self.page.get() == page {
            return;
        }
        unsafe {
            popup_motion::fade_page(hwnd, self.bounds.get(), PAGE_TOP - 10);
        }
        self.page.set(page);
        if page == UNINSTALL && self.disk.active.get() {
            self.sync_analysis(hwnd);
        }
        self.animate_nav(hwnd);
        self.show_page_controls(hwnd);
        self.load_page(hwnd);
    }

    fn load_page(&self, hwnd: HWND) {
        if self.work.borrow().is_some() || self.force_job.borrow().is_some() {
            return;
        }
        self.next_refresh.set(Instant::now() + REFRESH_INTERVAL);
        let page = self.page.get();
        if page == SETTINGS {
            if self.policy_job.borrow().is_none() {
                self.refresh_policy(hwnd);
            }
            return;
        }
        if self.refresh.borrow().is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        *self.refresh.borrow_mut() = Some(receiver);
        let skip_programs = page == UNINSTALL
            && !self.metadata_pending.get()
            && self
                .registrations
                .borrow()
                .as_ref()
                .is_some_and(uninstall::RegistryWatch::unchanged);
        let previous = (page == UNINSTALL && !skip_programs).then(|| {
            self.registrations
                .replace(uninstall::RegistryWatch::start());
            if self.metadata_pending.get() {
                Vec::new()
            } else {
                uninstall::registrations(&self.programs.borrow())
            }
        });
        let target = hwnd as usize;
        std::thread::spawn(move || {
            let notify = |result| {
                let ok = sender.send(result).is_ok();
                if ok {
                    unsafe {
                        PostMessageW(target as HWND, SEARCH_READY, 0, 0);
                    }
                }
                ok
            };
            let result = if page == STARTUP {
                Refresh::Startup(startup::read())
            } else if skip_programs {
                Refresh::Programs(None, disk::drives())
            } else if let Some(previous) = previous {
                let mut apps = uninstall::installed();
                // Directory size estimates can take several seconds. Only
                // rescan folders when the installed registrations changed.
                let changed = uninstall::registrations(&apps) != previous;
                if changed {
                    if previous.is_empty() && !notify(Refresh::Initial(apps.clone())) {
                        return;
                    }
                    uninstall::enrich_metadata(&mut apps);
                }
                Refresh::Programs(changed.then_some(apps), disk::drives())
            } else {
                Refresh::Accounts(accounts::windows_account(), accounts::profiles())
            };
            notify(result);
        });
    }

    fn check_portables(&self, hwnd: HWND, drives: Vec<char>) {
        if self.portable_job.borrow().is_some() || !self.portable.borrow().changed(&drives) {
            return;
        }
        let apps = self.programs.borrow().clone();
        let (sender, receiver) = mpsc::channel();
        self.portable_job.replace(Some(receiver));
        let previous = self.portable.borrow().sizes.clone();
        let target = hwnd as usize;
        std::thread::spawn(move || {
            let registered = uninstall::portable::registered_paths(&apps);
            let mut catalog = uninstall::portable::discover(drives, registered);
            uninstall::storage::populate(&apps, &mut catalog, &previous);
            drop(previous);
            drop(apps);
            catalog.publish(|catalog| {
                if sender.send(catalog).is_ok() {
                    unsafe {
                        PostMessageW(target as HWND, SEARCH_READY, 0, 0);
                    }
                }
            });
        });
    }

    fn merge_portables(&self, hwnd: HWND, mut catalog: uninstall::portable::Catalog) {
        catalog.apps.sort_by_cached_key(|a| a.name.to_lowercase());
        let previous = self.selected_program().map(|app| app.id);
        let mut apps = self.programs.borrow_mut();
        let mut changed = false;
        for app in apps.iter_mut().filter(|app| !app.portable()) {
            let data = catalog.data.remove(&app.id).unwrap_or_default();
            if app.data_dirs != data {
                app.data_dirs = data;
                changed = true;
            }
        }
        let unchanged = apps
            .iter()
            .filter(|a| a.portable())
            .map(|a| (&a.id, a.size_bytes))
            .eq(catalog.apps.iter().map(|a| (&a.id, a.size_bytes)));
        if !unchanged {
            apps.retain(|a| !a.portable());
            apps.append(&mut catalog.apps);
            apps.sort_by_cached_key(|a| a.name.to_lowercase());
            let ids: std::collections::HashSet<_> = apps.iter().map(|app| &app.id).collect();
            self.program_icons
                .borrow_mut()
                .retain(|id, _| ids.contains(id));
            self.disk
                .backgrounds
                .borrow_mut()
                .retain(|id, _| ids.contains(id));
        }
        drop(apps);
        if !unchanged || changed {
            self.files.metadata_changed();
            self.filter_programs(hwnd, previous);
        }
        catalog.apps.clear();
        self.portable.replace(catalog);
    }

    fn poll_refresh(&self, hwnd: HWND) {
        if unsafe { IsIconic(hwnd) != 0 || IsWindowEnabled(hwnd) == 0 || !GetCapture().is_null() } {
            return;
        }
        let ready = self.portable_job.borrow().as_ref().map(Receiver::try_recv);
        match ready {
            Some(Ok(catalog)) => {
                self.portable_job.take();
                self.merge_portables(hwnd, catalog);
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.portable_job.take();
            }
            _ => {}
        }
        let ready = self.refresh.borrow().as_ref().map(Receiver::try_recv);
        match ready {
            Some(Ok(Refresh::Initial(apps))) => {
                if self.page.get() == UNINSTALL && !self.disk.active.get() {
                    self.replace_programs(hwnd, apps);
                    self.metadata_pending.set(true);
                    self.prefetch_icons();
                    unsafe {
                        popup_motion::prepare_page(hwnd);
                    }
                }
            }
            Some(Ok(result)) => {
                self.refresh.borrow_mut().take();
                let page = match result {
                    Refresh::Initial(_) => unreachable!(),
                    Refresh::Startup(report) => {
                        self.update_startup(hwnd, report);
                        STARTUP
                    }
                    Refresh::Programs(apps, drives) => {
                        let letters = drives.iter().map(|d| d.letter).collect();
                        let changed = self.update_drives(hwnd, drives);
                        if let Some(apps) = apps {
                            self.replace_programs(hwnd, apps);
                        } else if changed && self.disk.active.get() {
                            self.filter_programs(hwnd, self.selected_program().map(|app| app.id));
                        }
                        self.check_portables(hwnd, letters);
                        if self.programs.borrow().is_empty() {
                            unsafe {
                                InvalidateRect(hwnd, null(), 0);
                            }
                        }
                        UNINSTALL
                    }
                    Refresh::Accounts(account, profiles) => {
                        self.refresh_accounts(hwnd, account, profiles);
                        PRIVACY_TAB
                    }
                };
                if self.page.get() != page {
                    self.load_page(hwnd);
                }
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.refresh.borrow_mut().take();
                self.registrations.borrow_mut().take();
            }
            _ => {}
        }
        if Instant::now() >= self.next_refresh.get() {
            self.load_page(hwnd);
        }
    }

    fn animate_nav(&self, hwnd: HWND) {
        let target = nav_target(self.page.get(), self.compact.get(), self.folded.get());
        unsafe {
            if IsWindowVisible(hwnd) != 0
                && motion::enabled()
                && SetTimer(hwnd, NAV_TIMER, 15, None) != 0
            {
                self.nav_motion.set(Some(NavMotion {
                    from: self.nav_weights.get(),
                    to: target,
                    started: Instant::now(),
                }));
            } else {
                KillTimer(hwnd, NAV_TIMER);
                self.nav_motion.set(None);
                self.nav_weights.set(target);
            }
        }
    }

    fn advance_nav(&self, hwnd: HWND) {
        let Some(motion) = self.nav_motion.get() else {
            return;
        };
        let sidebar = NAV_TABS.len();
        let resizing = motion.from[sidebar] != motion.to[sidebar];
        let switching = motion.from[..sidebar] != motion.to[..sidebar];
        let duration = if resizing {
            SIDEBAR_DURATION
        } else if switching {
            NAV_SLIDE_DURATION
        } else {
            NAV_DURATION
        };
        let progress = (motion.started.elapsed().as_secs_f32() / duration.as_secs_f32()).min(1.0);
        let eased = progress * progress * (3.0 - 2.0 * progress);
        self.nav_weights.set(std::array::from_fn(|i| {
            motion.from[i] + (motion.to[i] - motion.from[i]) * eased
        }));
        if progress >= 1.0 {
            self.nav_motion.set(None);
            unsafe {
                KillTimer(hwnd, NAV_TIMER);
            }
        }
        if resizing {
            self.arrange_controls(hwnd);
            return;
        }
        for (i, id) in NAV_TABS.into_iter().chain(DISCLOSURES).enumerate() {
            // A long slide crosses buttons that are neither source nor target.
            if !(switching && i < sidebar) && motion.from[i] == motion.to[i] {
                continue;
            }
            unsafe {
                InvalidateRect(self.control(id), null(), 0);
            }
        }
    }

    fn refresh_accounts(
        &self,
        hwnd: HWND,
        account: accounts::WindowsAccount,
        profiles: Vec<accounts::Profile>,
    ) {
        if *self.account.borrow() == account && *self.profiles.borrow() == profiles {
            return;
        }
        *self.account.borrow_mut() = account;
        let selected = self.selected(PROFILES).and_then(|i| {
            let old = self.profiles.borrow();
            let prior = old.get(i)?;
            profiles.iter().position(|p| p.same_profile(prior))
        });
        let labels: Vec<_> = profiles
            .iter()
            .map(|profile| {
                format!(
                    "{}    {}  /  {}",
                    profile.browser.name(),
                    profile.name,
                    profile.account.as_deref().unwrap_or(NO_BROWSER_ACCOUNT)
                )
            })
            .collect();
        *self.profiles.borrow_mut() = profiles;
        self.portraits.borrow_mut().clear();
        self.replace_list(PROFILES, &labels, selected);
        if !self.input_font.get().is_null() {
            self.arrange_controls(hwnd);
        }
        if self.page.get() == PRIVACY_TAB {
            unsafe {
                for id in [PROFILES, PROFILE_SCROLL] {
                    ShowWindow(
                        self.control(id),
                        if labels.is_empty() {
                            SW_HIDE
                        } else {
                            SW_SHOWNA
                        },
                    );
                }
            }
        }
        self.enable(
            WINDOWS_ACCOUNT,
            self.account.borrow().connected == Some(true),
        );
    }

    fn refresh_policy(&self, hwnd: HWND) {
        *self.status.borrow_mut() = system::status();
        self.sync_policy();
        unsafe {
            InvalidateRect(self.control(UPDATES_GROUP), null(), 0);
            InvalidateRect(hwnd, null(), 0)
        };
    }

    fn sync_policy(&self) {
        let busy = self.policy_job.borrow().is_some();
        let status = self.status.borrow();
        let (label, input, paused) = match status.pause {
            PauseState::Ready => ("暂停自动更新", true, false),
            PauseState::Paused { .. } | PauseState::WindowsPaused { .. } => {
                ("更改暂停时长", true, true)
            }
            PauseState::External => ("由现有策略管理", false, false),
            PauseState::Unavailable => ("状态不可用", false, false),
        };
        drop(status);
        self.label(PAUSE, if busy { "正在处理…" } else { label });
        self.enable(PAUSE, !busy && input);
        self.enable(DAYS, !busy && input);
        self.enable(RESUME_UPDATES, !busy && paused);
        self.enable(UPDATE_UNIT, !busy && input);
        unsafe {
            ShowWindow(
                self.control(RESUME_UPDATES),
                if paused && !self.folded.get() && self.page.get() == SETTINGS {
                    SW_SHOWNA
                } else {
                    SW_HIDE
                },
            );
        }
    }

    fn label(&self, id: usize, label: &str) {
        unsafe {
            let control = self.control(id);
            if window_text(control) != label {
                SetWindowTextW(control, wide(label).as_ptr());
                InvalidateRect(control, null(), 0);
            }
        }
    }

    fn enable(&self, id: usize, enabled: bool) {
        unsafe {
            let control = self.control(id);
            if (IsWindowEnabled(control) != 0) != enabled {
                EnableWindow(control, i32::from(enabled));
            }
        }
    }

    fn alert(&self, hwnd: HWND, text: impl Into<String>) {
        self.pending_alerts.borrow_mut().push_back(text.into());
        unsafe {
            PostMessageW(hwnd, SHOW_ALERT, 0, 0);
        }
    }

    fn sync_program_buttons(&self) {
        self.sync_startup();
        let busy = self.work.borrow().is_some() || self.force_job.borrow().is_some();
        let selected = self.selected_program();
        let portable = selected.as_ref().is_some_and(|a| a.portable());
        self.label(
            STANDARD,
            if portable {
                "打开文件夹"
            } else {
                "常规卸载"
            },
        );
        self.enable(
            STANDARD,
            !busy
                && (portable
                    || selected
                        .as_ref()
                        .is_some_and(uninstall::App::has_uninstaller)),
        );
        self.enable(FORCE, !busy && selected.is_some_and(|a| !a.portable()));
        self.enable(TRACK, !busy);
        self.enable(
            WINDOWS_ACCOUNT,
            !busy && self.account.borrow().connected == Some(true),
        );
        self.label(
            TRACK,
            if self.snapshot.borrow().is_some() {
                "完成安装并保存跟踪"
            } else {
                "跟踪安装"
            },
        );
    }

    // Overlap local icon extraction with the initial metadata scan. Bound the
    // queue on machines with large registries and never wait for it on a click.
    fn prefetch_icons(&self) {
        let mut apps = self.programs.borrow().clone();
        apps.sort_by_key(|a| std::cmp::Reverse(a.size_bytes));
        apps.truncate(96);
        if apps.is_empty() {
            return;
        }
        let size = scale(19, self.dpi.get());
        let (tx, rx) = mpsc::channel();
        self.icon_job.replace(Some(rx));
        std::thread::spawn(move || {
            let Ok(_com) = system::shell_apartment() else {
                return;
            };
            for app in apps {
                if let Some(icon) = app.load_icon(size)
                    && tx.send((app.id, icon)).is_err()
                {
                    return;
                }
            }
        });
    }

    fn collect_icons(&self) {
        let mut job = self.icon_job.borrow_mut();
        if let Some(rx) = job.as_ref() {
            let mut icons = self.program_icons.borrow_mut();
            loop {
                match rx.try_recv() {
                    Ok((id, icon)) => {
                        icons.entry(id).or_insert_with(|| Some(icon.into()));
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        *job = None;
                        break;
                    }
                }
            }
        }
    }

    fn replace_programs(&self, hwnd: HWND, programs: Vec<uninstall::App>) {
        // A registry replacement invalidates the exclusions used by a pending scan.
        self.portable_job.take();
        self.portable.take();
        let previous = self.selected_program().map(|app| app.id);
        if !self.metadata_pending.replace(false) {
            self.icon_job.take();
            self.program_icons.borrow_mut().clear();
            self.disk.backgrounds.borrow_mut().clear();
        }
        self.files.metadata_changed();
        *self.programs.borrow_mut() = programs;
        self.filter_programs(hwnd, previous);
    }

    fn filter_programs(&self, hwnd: HWND, previous: Option<uninstall::Id>) {
        let query = window_text(self.control(QUERY)).trim().to_lowercase();
        let programs = self.programs.borrow();
        let drive = self.current_drive();
        let disk = self
            .disk
            .active
            .get()
            .then(|| drive.map(|d| d.letter))
            .flatten();
        let mut visible = Vec::new();
        for (index, app) in programs.iter().enumerate() {
            if !query.is_empty() && !app.search_key.contains(&query) {
                continue;
            }
            if self.disk.active.get() && (disk.is_none() || app.bytes_on(disk).unwrap_or(0) == 0) {
                continue;
            }
            visible.push(index);
        }
        let sizes = visible.iter().filter_map(|&i| programs[i].bytes_on(disk));
        self.disk.known_sizes.set(sizes.clone().count());
        self.disk
            .estimate
            .set(sizes.fold(0u64, u64::saturating_add));
        if self.disk.active.get() {
            visible.sort_by_key(|&i| std::cmp::Reverse(programs[i].bytes_on(disk)));
            self.disk.hot.set(None);
            self.disk.areas.borrow_mut().clear();
            self.disk.drive_estimate.set(
                programs
                    .iter()
                    .filter_map(|app| app.bytes_on(disk))
                    .fold(0, u64::saturating_add),
            );
            self.enable(ALL_MODE, drive.is_some());
            self.enable(FILES_MODE, drive.is_some());
        }
        let items: Vec<_> = visible.iter().map(|&i| programs[i].name.clone()).collect();
        let selected = previous.and_then(|id| visible.iter().position(|&i| programs[i].id == id));
        drop(programs);
        *self.visible_programs.borrow_mut() = visible;
        let list = self.control(PROGRAMS);
        if *self.program_labels.borrow() != items {
            self.replace_list(PROGRAMS, &items, selected);
            *self.program_labels.borrow_mut() = items;
        } else {
            // Metadata can arrive after the first search. Keep the native list,
            // scroll offset, focus and hover state when labels have not changed.
            unsafe {
                if let Some(i) = selected
                    && self.selected(PROGRAMS) != Some(i)
                {
                    SendMessageW(list, LB_SETCURSEL, i, 0);
                }
                InvalidateRect(list, null(), 0);
            }
        }
        if self.disk.active.get() && self.page.get() == UNINSTALL {
            self.sync_analysis(hwnd);
        }
        if self.page.get() == UNINSTALL && self.disk.active.get() {
            self.show_page_controls(hwnd);
        }
        if self.disk.active.get() {
            unsafe {
                InvalidateRect(self.control(DISK_MAP), null(), 0);
            }
        }
        self.sync_program_buttons();
        unsafe { InvalidateRect(hwnd, null(), 0) };
    }

    fn start_work(&self, job: impl FnOnce() -> Work + Send + 'static) {
        if self.removal_status.get().is_none() {
            self.refresh.borrow_mut().take();
            self.registrations.borrow_mut().take();
            self.next_refresh.set(Instant::now());
        }
        let (sender, receiver) = mpsc::channel();
        *self.work.borrow_mut() = Some(receiver);
        self.sync_program_buttons();
        std::thread::spawn(move || {
            let _ = sender.send(job());
        });
    }

    fn poll_update(&self, hwnd: HWND) {
        // Avoid interrupting a confirmation, an installer trace, or an operation
        // that may still be writing data when the update needs to restart.
        if self.work.borrow().is_some()
            || self.snapshot.borrow().is_some()
            || self.force_job.borrow().is_some()
            || self.policy_job.borrow().is_some()
            || unsafe {
                GetForegroundWindow() != hwnd
                    || !GetCapture().is_null()
                    || IsWindowEnabled(hwnd) == 0
                    || IsIconic(hwnd) != 0
            }
        {
            return;
        }
        let event = self.updater.borrow_mut().poll();
        match event {
            Some(update::Event::Available(release)) => {
                let prompt = format!(
                    "发现 Stele v{}，当前版本为 v{}。\n\n从 ChatTMD/Stele 下载更新并验证文件？验证通过后将自动重启 Stele。",
                    release.version,
                    update::CURRENT
                );
                if message_box(hwnd, &prompt, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) == IDYES {
                    self.updater.borrow_mut().download(release);
                }
            }
            Some(update::Event::Ready(result)) => {
                match result.and_then(update::Download::restart) {
                    Ok(()) => unsafe {
                        PostMessageW(hwnd, WM_CLOSE, 0, 0);
                    },
                    Err(error) => self.alert(hwnd, error),
                }
            }
            None => return,
        }
        unsafe {
            InvalidateRect(hwnd, null(), 0);
        }
    }

    fn poll(&self, hwnd: HWND) {
        self.collect_icons();
        self.poll_analysis(hwnd);
        self.poll_update(hwnd);
        self.poll_refresh(hwnd);
        let done = self
            .policy_job
            .borrow()
            .as_ref()
            .and_then(system::Handle::exit_code);
        if let Some(code) = done {
            self.policy_job.borrow_mut().take();
            if code == 0 {
                self.pause_edited.set(false);
            }
            self.refresh_policy(hwnd);
            if code != 0 {
                self.policy_error(hwnd, code);
            }
        }
        let force_result = self
            .force_job
            .borrow()
            .as_ref()
            .and_then(system::Handle::exit_code);
        if let Some(code) = force_result {
            self.force_job.borrow_mut().take();
            let result = match code {
                0 => Ok(()),
                system::CONFLICT => Err(std::io::Error::other("卸载信息已变化，请重新核对")),
                other => Err(std::io::Error::from_raw_os_error(other as i32)),
            };
            self.start_work(move || Work::Forced(uninstall::installed_with_metadata(), result));
        }
        let ready = self.work.borrow().as_ref().map(Receiver::try_recv);
        if matches!(ready, Some(Ok(_) | Err(mpsc::TryRecvError::Disconnected)))
            && self.removal_status.take().is_some()
        {
            unsafe { InvalidateRect(hwnd, null(), 0) };
        }
        match ready {
            Some(Ok(work)) => {
                self.work.borrow_mut().take();
                self.finish_work(hwnd, work);
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.work.borrow_mut().take();
                self.sync_program_buttons();
                self.startup.pending.borrow_mut().take();
                self.alert(hwnd, "操作异常结束，请重试");
            }
            _ => (),
        }
    }

    fn finish_work(&self, hwnd: HWND, work: Work) {
        match work {
            Work::Startup(result) => {
                self.finish_startup(hwnd, result);
            }
            Work::Tracking(snapshot, path) => match uninstall::launch_installer(&path) {
                Ok(()) => {
                    *self.snapshot.borrow_mut() = Some(snapshot);
                }
                Err(error) => self.alert(hwnd, format!("无法启动安装程序（{error}）")),
            },
            Work::Traced(programs, result) => {
                self.replace_programs(hwnd, programs);
                match result {
                    Ok(0) => self.alert(hwnd, "未发现新增的已注册软件"),
                    Ok(_) => (),
                    Err(error) => self.alert(hwnd, format!("无法保存跟踪记录（{error}）")),
                }
            }
            Work::Blocked(plan, owners) => {
                let prompt = owners.prompt(plan.path());
                if message_box(hwnd, &prompt, MB_ICONWARNING | MB_YESNO | MB_DEFBUTTON2) == IDYES
                    && self.work.borrow().is_none()
                    && self.force_job.borrow().is_none()
                {
                    self.remove_path(hwnd, plan, Some(owners));
                }
            }
            Work::RemovedPath(path, result) => match result {
                Ok(drives) => self.path_removed(hwnd, &path, drives),
                Err(error) => self.alert(hwnd, error.to_string()),
            },
            Work::EmptiedBin(drives, result) => {
                if self.update_drives(hwnd, drives) && self.disk.active.get() {
                    self.filter_programs(hwnd, self.selected_program().map(|app| app.id));
                }
                if let Err(error) = result {
                    self.alert(hwnd, error);
                }
            }
            Work::Forced(programs, result) => {
                self.replace_programs(hwnd, programs);
                if let Err(error) = result {
                    self.alert(hwnd, format!("强制卸载未完成（{error}）"));
                }
            }
            Work::AccountAction(result) => {
                self.refresh_accounts(hwnd, accounts::windows_account(), accounts::profiles());
                unsafe {
                    SetForegroundWindow(hwnd);
                }
                match result {
                    Ok(message) => {
                        message_box(hwnd, &message, MB_OK);
                    }
                    Err(message) => self.alert(hwnd, message),
                }
            }
        }
        self.sync_program_buttons();
    }

    fn policy_error(&self, hwnd: HWND, code: u32) {
        let message = match code {
            ERROR_CANCELLED => return,
            system::CONFLICT => "更新策略已变化，请核对后重试".into(),
            system::SCHEDULER_ERROR => "无法创建到期恢复任务，暂停未生效".into(),
            _ => format!("无法更改更新策略（错误 {code}）"),
        };
        self.alert(hwnd, message);
    }

    fn command(&self, hwnd: HWND, id: usize, notification: u32) {
        if SEARCH_FIELDS.contains(&id) && matches!(notification, EN_SETFOCUS | EN_KILLFOCUS) {
            self.search
                .start(hwnd, SEARCH_TIMER, notification == EN_SETFOCUS);
            unsafe {
                self.size_search(hwnd);
            }
            return;
        }
        if matches!(id, FILE_SEARCH | FILE_STOP | FILE_LIST) {
            self.file_command(hwnd, id, notification);
            return;
        }
        if (START_LIST..=START_CLEAN).contains(&id) {
            self.startup_command(hwnd, id, notification);
            return;
        }
        if matches!(id, UPDATE_UNIT | DRIVE_SELECT) {
            let combo = self.control(id);
            if notification == CBN_DROPDOWN {
                unsafe {
                    dropdown::opening(combo, true);
                    let index = SendMessageW(combo, CB_GETCURSEL, 0, 0);
                    SetWindowLongPtrW(combo, GWLP_USERDATA, index + 1);
                    InvalidateRect(combo, null(), 0);
                }
            } else if notification == CBN_CLOSEUP {
                unsafe {
                    dropdown::opening(combo, false);
                    RemovePropW(combo, HOVER_PROPERTY);
                    InvalidateRect(combo, null(), 0);
                }
            }
            if notification == CBN_SELCHANGE {
                if id == DRIVE_SELECT {
                    self.filter_programs(hwnd, None);
                    return;
                }
                self.pause_edited.set(true);
                unsafe { InvalidateRect(hwnd, null(), 0) };
            }
            return;
        }
        if matches!(id, QUERY | DAYS) {
            if notification == EDIT_CHANGED && !self.control(id).is_null() {
                if id == QUERY {
                    self.filter_programs(hwnd, None);
                } else {
                    self.pause_edited.set(true);
                    unsafe { InvalidateRect(hwnd, null(), 0) };
                }
            }
            return;
        }
        if id == PROGRAMS {
            if notification == LBN_SELCHANGE {
                self.cleared.set(false);
                if self.disk.active.get() {
                    self.show_page_controls(hwnd);
                }
                unsafe {
                    InvalidateRect(self.control(DISK_MAP), null(), 0);
                }
                self.sync_program_buttons();
                unsafe { InvalidateRect(hwnd, null(), 0) };
            }
            if notification == LBN_DBLCLK {
                self.command(hwnd, STANDARD, 0);
            }
            return;
        }
        if notification != 0 {
            return;
        }
        match id {
            LIST_MODE | DISK_MODE | ALL_MODE | APPS_MODE | FILES_MODE => self.change_view(hwnd, id),
            MINIMIZE | MAXIMIZE | CLOSE => unsafe { frame::command(hwnd, id) },
            SETTINGS | UNINSTALL | PRIVACY_TAB | STARTUP => self.switch_page(hwnd, id),
            TOOL_TREE | UPDATES_GROUP => {
                if id == TOOL_TREE {
                    unsafe {
                        popup_motion::cancel_page(hwnd);
                    }
                    self.compact.set(!self.compact.get());
                } else {
                    unsafe {
                        popup_motion::fade_page(hwnd, self.bounds.get(), PAGE_TOP - 10);
                    }
                    self.folded.set(!self.folded.get());
                }
                self.animate_nav(hwnd);
                self.arrange_controls(hwnd);
                self.show_page_controls(hwnd);
            }
            PAUSE => self.change_policy(hwnd),
            RESUME_UPDATES => self.resume_updates(hwnd),
            WINDOWS_ACCOUNT => {
                if self.account.borrow().connected != Some(true) || self.work.borrow().is_some() {
                    return;
                }
                let Some(expected) = self.account.borrow().identity_tag() else {
                    self.alert(hwnd, "无法唯一确定关联账户，未更改注册表。");
                    return;
                };
                let email = self.account.borrow().email.clone().unwrap_or_default();
                let agreed = message_box(
                    hwnd,
                    &format!(
                        "尝试退出 {email}？\n\n将以管理员权限清空当前用户及系统共享的 .DEFAULT 下 IdentityCRL 的所有直接值，保留子项。可能影响其他 Microsoft 服务的登录。重启后仍可能需要 Windows 验证才能改用本地账户。"
                    ),
                    MB_ICONQUESTION | MB_YESNO | MB_DEFBUTTON2,
                ) == IDYES;
                if agreed && self.work.borrow().is_none() {
                    self.start_work(move || {
                        Work::AccountAction(accounts::sign_out_windows(expected))
                    });
                }
            }
            STANDARD => {
                if unsafe { IsWindowEnabled(self.control(STANDARD)) } != 0
                    && let Some(app) = self.selected_program()
                {
                    if let Some(exe) = &app.portable_exe {
                        self.select_file(hwnd, exe);
                    } else if let Err(error) = app.run_uninstaller() {
                        self.alert(hwnd, format!("无法启动卸载器（{error}）"));
                    }
                }
            }
            FORCE => self.force_uninstall(hwnd),
            TRACK => self.track(hwnd),
            _ => (),
        }
    }

    fn open(&self, hwnd: HWND, uri: &str) {
        if let Err(code) = system::open_settings(hwnd, uri) {
            self.alert(hwnd, format!("无法打开系统设置（错误 {code}）"));
        }
    }

    fn sign_out_browser(&self, hwnd: HWND, index: usize) {
        if self.work.borrow().is_some() || self.force_job.borrow().is_some() {
            return;
        }
        let Some(profile) = self.profiles.borrow().get(index).cloned() else {
            return;
        };
        let Some(account) = profile.account.as_deref() else {
            return;
        };
        let prompt = format!(
            "尝试退出 {} / {} 的账户 {account}？\n\n请先关闭浏览器。将清理此资料的本地主账户与同步关联，保留书签、密码和网站会话。重启浏览器后可能自动登录。",
            profile.browser.name(),
            profile.name
        );
        if message_box(hwnd, &prompt, MB_ICONQUESTION | MB_YESNO | MB_DEFBUTTON2) == IDYES
            && self.work.borrow().is_none()
        {
            self.start_work(move || Work::AccountAction(profile.sign_out()));
        }
    }

    fn days(&self, today: Date) -> Option<u32> {
        let duration = window_text(self.control(DAYS)).parse::<u32>().ok()?;
        let days = match self.combo_index(UPDATE_UNIT)? {
            0 => duration,
            1 => today.days_for_months(duration)?,
            _ => today.days_for_months(duration.checked_mul(12)?)?,
        };
        (1..=today.max_days()).contains(&days).then_some(days)
    }

    fn change_policy(&self, hwnd: HWND) {
        if self.policy_job.borrow().is_some() {
            return;
        }
        let today = Date::today();
        let Some(days) = self.days(today) else {
            self.alert(hwnd, "请输入有效的暂停时长，最长十年");
            return;
        };
        let change = match self.status.borrow().pause {
            PauseState::Ready => UpdateChange::Pause(days),
            PauseState::Paused { .. } => UpdateChange::Reschedule(days),
            PauseState::WindowsPaused { .. } => UpdateChange::ChangeWindowsPause(days),
            _ => return,
        };
        let prompt = format!(
            "将自动更新的恢复日期设为 {}？\n\n从今天起暂停 {days} 天。",
            today.add_days(days).iso()
        );
        if message_box(hwnd, &prompt, MB_ICONQUESTION | MB_YESNO | MB_DEFBUTTON2) == IDYES {
            self.submit_update_change(hwnd, change);
        }
    }

    fn resume_updates(&self, hwnd: HWND) {
        if self.policy_job.borrow().is_some() {
            return;
        }
        let native = match self.status.borrow().pause {
            PauseState::Paused { .. } => false,
            PauseState::WindowsPaused { .. } => true,
            _ => return,
        };
        if native {
            self.open(hwnd, "ms-settings:windowsupdate");
        } else {
            self.submit_update_change(hwnd, UpdateChange::Resume);
        }
    }

    fn submit_update_change(&self, hwnd: HWND, change: UpdateChange) {
        match system::start_policy_change(hwnd, change) {
            Ok(process) => {
                *self.policy_job.borrow_mut() = Some(process);
                self.sync_policy();
            }
            Err(error) => self.policy_error(hwnd, error),
        }
    }

    fn force_uninstall(&self, hwnd: HWND) {
        if self.work.borrow().is_some() || self.force_job.borrow().is_some() {
            return;
        }
        let Some(app) = self.selected_program() else {
            return;
        };
        if app.portable() {
            return;
        }
        let paths = uninstall::force_paths(&app, !app.id.machine);
        let entries = paths
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let summary = if entries.is_empty() {
            "本次只移除软件的卸载列表记录。未找到能确认归属的目录。".into()
        } else {
            format!("将移除卸载列表记录，并交由 Windows 回收以下目录及其内容。\n\n{entries}")
        };
        let prompt = format!("强制卸载「{}」？\n\n{summary}", app.name);
        if message_box(hwnd, &prompt, MB_ICONWARNING | MB_YESNO | MB_DEFBUTTON2) != IDYES {
            return;
        }
        if app.id.machine {
            match uninstall::start_machine_force(hwnd, &app, &paths) {
                Ok(handle) => {
                    self.refresh.borrow_mut().take();
                    *self.force_job.borrow_mut() = Some(handle);
                    self.sync_program_buttons();
                }
                Err(ERROR_CANCELLED) => (),
                Err(error) => self.alert(hwnd, format!("无法启动强制卸载（错误 {error}）")),
            }
            return;
        }
        let parent = hwnd as usize;
        self.start_work(move || {
            let result = uninstall::force(&app, &paths, true, parent as HWND);
            Work::Forced(uninstall::installed_with_metadata(), result)
        });
    }

    fn track(&self, hwnd: HWND) {
        if self.work.borrow().is_some() || self.force_job.borrow().is_some() {
            return;
        }
        let snapshot = self.snapshot.borrow_mut().take();
        if let Some(snapshot) = snapshot {
            self.start_work(move || {
                let mut programs = uninstall::installed();
                let tracked = snapshot.finish(&programs);
                uninstall::enrich_metadata(&mut programs);
                Work::Traced(programs, tracked)
            });
        } else if let Some(path) = choose_installer(hwnd) {
            self.start_work(move || Work::Tracking(Snapshot::capture(), path));
        }
    }

    unsafe fn paint(&self, hwnd: HWND, dc: HDC) {
        let dpi = self.dpi.get();
        // Resizing the edit invalidates the search strip on every animation tick.
        // Do not allocate and redraw the entire window for that strip.
        let mut clip = RECT::default();
        if let Some((id, full)) = self.search_layout()
            && GetClipBox(dc, &mut clip) > 0
        {
            let band =
                Paint { dc, dpi }.bounds(self.bounds.get().left(), PAGE_TOP, full, CONTROL_HEIGHT);
            if clip.left >= band.left
                && clip.right <= band.right
                && clip.top >= band.top
                && clip.bottom <= band.bottom
            {
                paint_buffered_rect(dc, band, |buffer, area| {
                    fill(buffer, area, CANVAS);
                    OffsetViewportOrgEx(buffer, -band.left, -band.top, null_mut());
                    self.paint_search(&Paint { dc: buffer, dpi }, id, full);
                    OffsetViewportOrgEx(buffer, band.left, band.top, null_mut());
                });
                return;
            }
        }
        let mut bounds = RECT::default();
        GetClientRect(hwnd, &mut bounds);
        let memory = CreateCompatibleDC(dc);
        let bitmap = CreateCompatibleBitmap(dc, bounds.right.max(1), bounds.bottom.max(1));
        let previous = SelectObject(memory, bitmap);
        let paint = Paint { dc: memory, dpi };
        let layout = self.bounds.get();
        fill(memory, bounds, CANVAS);
        fill(
            memory,
            paint.bounds(0, 0, layout.sidebar, layout.height),
            BG,
        );
        frame::paint(hwnd, &paint, layout);
        if self.updater.borrow().downloading {
            paint.text(
                layout.left(),
                0,
                220,
                TITLE_HEIGHT,
                "正在下载 Stele 更新…",
                12,
                400,
                MUTED,
                DT_LEFT,
            );
        }
        let footer = paint.bounds(0, layout.bottom() - NAV_FOOTER, layout.sidebar, NAV_FOOTER);
        paint.sidebar_item(
            footer,
            Glyph::Display,
            22,
            MUTED,
            self.status.borrow().windows,
            12,
            blend(BG, MUTED, layout.label_opacity()),
            layout,
        );
        match self.page.get() {
            STARTUP => self.paint_startup(&paint),
            SETTINGS => self.paint_settings(&paint),
            PRIVACY_TAB => self.paint_privacy(&paint),
            _ => self.paint_uninstall(&paint),
        }

        BitBlt(dc, 0, 0, bounds.right, bounds.bottom, memory, 0, 0, SRCCOPY);
        SelectObject(memory, previous);
        DeleteObject(bitmap);
        DeleteDC(memory);
    }

    fn paint_settings(&self, paint: &Paint) {
        let layout = self.bounds.get();
        let x = layout.left() + PAD;
        let width = layout.width - PAD * 2;
        let height = if self.folded.get() {
            GROUP_HEIGHT
        } else {
            ACTION_Y + CONTROL_HEIGHT + PAD - CARD_TOP
        };
        paint.card(layout, CARD_TOP, height);
        if self.folded.get() {
            return;
        }
        paint.rule(x, CARD_TOP + GROUP_HEIGHT, width);
        paint.text(
            x,
            DURATION_Y - 5,
            200,
            24,
            "暂停时长",
            15,
            500,
            TEXT,
            DT_LEFT,
        );
        paint.text(
            x,
            DURATION_Y + 20,
            200,
            20,
            "最长可暂停 10 年",
            12,
            400,
            MUTED,
            DT_LEFT,
        );
        paint.capsule(
            paint.bounds(layout.days_x(), DURATION_Y, DAYS_WIDTH, CONTROL_HEIGHT),
            motion::field(self.control(DAYS), false),
        );
        let today = Date::today();
        let status = self.status.borrow();
        let (label, date) = match &status.pause {
            PauseState::WindowsPaused { until } if !self.pause_edited.get() => {
                ("恢复日期", format!("{until}"))
            }
            PauseState::Paused { until, .. } if !self.pause_edited.get() => {
                ("恢复日期", until.split(' ').next().unwrap_or(until).into())
            }
            PauseState::External | PauseState::Unavailable => ("恢复日期", String::new()),
            _ => (
                "计划恢复日期",
                self.days(today)
                    .map(|days| today.add_days(days).iso())
                    .unwrap_or_else(|| "请输入有效时长".into()),
            ),
        };
        paint.text(
            x,
            DATE_Y,
            180,
            CONTROL_HEIGHT,
            label,
            15,
            500,
            TEXT,
            DT_LEFT,
        );
        paint.text(
            layout.days_x(),
            DATE_Y,
            layout.right() - PAD - layout.days_x(),
            CONTROL_HEIGHT,
            &date,
            15,
            500,
            EMPHASIS,
            DT_RIGHT,
        );
        paint.rule(x, ACTION_Y - 18, width);
    }

    fn paint_privacy(&self, paint: &Paint) {
        let layout = self.bounds.get();
        let left = layout.left();
        paint.card(layout, CARD_TOP, ACCOUNT_HEIGHT);
        let account = self.account.borrow();
        let identity = match (account.connected, account.email.as_deref()) {
            (Some(true), Some(email)) if account.microsoft_sign_in => {
                format!("Microsoft 账户登录 / {email}")
            }
            (Some(true), Some(email)) => format!("已关联 Microsoft 账户 / {email}"),
            (Some(true), None) => "已关联 Microsoft 账户".into(),
            (Some(false), _) => "Windows 本地账户".into(),
            (None, _) => "Windows 登录账户".into(),
        };
        let picture_y = CARD_TOP + (ACCOUNT_HEIGHT - 44) / 2;
        self.paint_portrait(
            paint,
            paint.px(left + PAD),
            paint.px(picture_y),
            paint.px(44),
            account.avatar.as_ref(),
        );
        let name_x = left + PAD + 60;
        let name_width = layout.width - PAD * 2 - 60 - ACTION_WIDTH - 14;
        paint.text(
            name_x,
            picture_y,
            name_width,
            24,
            &account.label,
            16,
            600,
            TEXT,
            DT_LEFT,
        );
        paint.text(
            name_x,
            picture_y + 24,
            name_width,
            20,
            &identity,
            13,
            400,
            MUTED,
            DT_LEFT,
        );
        paint.text(
            left,
            PROFILE_LIST_Y - 48,
            320,
            CONTROL_HEIGHT,
            "浏览器个人资料",
            16,
            600,
            TEXT,
            DT_LEFT,
        );
        let list_height = layout.bottom() - PROFILE_LIST_Y;
        paint.card(layout, PROFILE_LIST_Y, list_height);
        if self.profiles.borrow().is_empty() {
            paint.text(
                left,
                PROFILE_LIST_Y + (list_height - 39) / 2,
                layout.width,
                39,
                "未读到 Edge 或 Chrome 的个人资料",
                14,
                400,
                MUTED,
                DT_CENTER,
            );
        }
    }

    fn paint_search(&self, paint: &Paint, id: usize, width: i32) {
        let left = self.bounds.get().left();
        let width = self.search_width(width);
        let edit = self.control(id);
        let filtered = !window_text(edit).is_empty();
        let progress = self.search.value.get();
        let hot = self.search_hot.get();
        let surface = motion::field(edit, hot);
        let bounds = paint.bounds(left, PAGE_TOP, width, CONTROL_HEIGHT);
        paint.capsule(bounds, surface);
        if filtered && progress < 0.20 {
            paint.solid(
                paint.bounds(left + 25, PAGE_TOP + 7, 4, 4),
                4,
                blend(PRIMARY, surface, progress / 0.20),
            );
        }
        let ink = motion::color(
            edit,
            1,
            if filtered || hot || unsafe { GetFocus() == edit } {
                TEXT
            } else {
                EMPHASIS
            },
            false,
        );
        let size = paint.px(ACTION_ICON);
        let inset = (bounds.bottom - bounds.top - size) / 2;
        visuals::glyph(
            paint.dc,
            bounds.left + inset,
            bounds.top + inset,
            size,
            ink,
            Glyph::Search,
        );
    }

    fn paint_uninstall(&self, paint: &Paint) {
        let layout = self.bounds.get();
        let dx = layout.width - BODY_WIDTH;
        let left = layout.left();
        let row_y = layout.footer();
        paint.card(layout, TABLE_TOP, row_y - DETAILS_HEIGHT - TABLE_TOP);
        if self.files.active.get() {
            self.paint_search(paint, FILE_SEARCH, self.disk.search_width(layout));
            self.paint_disk_info(paint);
            return;
        }
        self.paint_search(paint, QUERY, self.disk.search_width(layout));
        if self.disk.active.get() {
            self.paint_disk_info(paint);
        } else {
            let column_y = TABLE_TOP + 8;
            paint.text(
                left + LIST_PAD + 39,
                column_y,
                305 + dx,
                22,
                "名称",
                12,
                600,
                MUTED,
                DT_LEFT,
            );
            paint.text(
                left + LIST_PAD + dx + 350,
                column_y,
                145,
                22,
                "发布者",
                12,
                600,
                MUTED,
                DT_LEFT,
            );
            paint.text(
                left + LIST_PAD + dx + 522,
                column_y,
                75,
                22,
                "大小",
                12,
                600,
                MUTED,
                DT_LEFT,
            );
            paint.text(
                left + LIST_PAD + dx + 607,
                column_y,
                91,
                22,
                "安装日期",
                12,
                600,
                MUTED,
                DT_LEFT,
            );
            paint.rule(
                left + LIST_PAD,
                UNINSTALL_TABLE_Y,
                layout.width - LIST_PAD * 2,
            );
            if let Some(app) = self.selected_program() {
                let tracked = if app.portable() {
                    "便携版"
                } else if uninstall::is_tracked(&app) {
                    "已跟踪"
                } else {
                    ""
                };
                let details = [
                    app.version.as_str(),
                    tracked,
                    app.location.to_str().unwrap_or(""),
                ]
                .into_iter()
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
                .join("   /   ");
                paint.text(
                    left,
                    layout.detail_top(),
                    layout.width,
                    DETAIL_LINE,
                    &app.name,
                    15,
                    600,
                    TEXT,
                    DT_LEFT,
                );
                paint.text(
                    left,
                    layout.detail_top() + DETAIL_LINE,
                    layout.width,
                    DETAIL_LINE,
                    &details,
                    12,
                    400,
                    MUTED,
                    DT_LEFT,
                );
            }
        }
        let info = if let Some(status) = self.removal_status.get() {
            status.into()
        } else if self.programs.borrow().is_empty() && self.refresh.borrow().is_some() {
            "正在读取…".into()
        } else if self.work.borrow().is_some() {
            "处理中…".into()
        } else {
            self.program_summary()
        };
        paint.text(
            left,
            row_y,
            layout.width - FOOTER_BUTTONS - 12,
            CONTROL_HEIGHT,
            &info,
            13,
            400,
            MUTED,
            DT_LEFT,
        );
    }

    fn program_summary(&self) -> String {
        let count = self.visible_programs.borrow().len();
        if count > 0 && self.disk.known_sizes.get() == 0 {
            format!("{count} 程序")
        } else {
            format!("{count} 程序 / {}", disk::bytes(self.disk.estimate.get()))
        }
    }

    unsafe fn draw_program_icon(&self, paint: &Paint, app: &uninstall::App, x: i32, y: i32) {
        self.draw_sized_icon(paint, app, x, y, paint.px(19));
    }

    unsafe fn draw_sized_icon(
        &self,
        paint: &Paint,
        app: &uninstall::App,
        x: i32,
        y: i32,
        size: i32,
    ) {
        let mut icons = self.program_icons.borrow_mut();
        if let Some(icon) = icons
            .entry(app.id.clone())
            .or_insert_with(|| app.load_icon(scale(19, self.dpi.get())).map(Into::into))
        {
            icon.draw(paint.dc, x, y, size);
        } else {
            paint.solid(rect(x, y, x + size, y + size), 7, RAISED);
            visuals::glyph(
                paint.dc,
                x + size / 6,
                y + size / 6,
                size - 2 * (size / 6),
                EMPHASIS,
                Glyph::Application,
            );
        }
    }

    unsafe fn draw_control(&self, id: usize, item: &DRAWITEMSTRUCT) {
        let paint = Paint {
            dc: item.hDC,
            dpi: self.dpi.get(),
        };
        let bounds = item.rcItem;
        if matches!(id, UPDATE_UNIT | DRIVE_SELECT) {
            self.draw_combo_option(id, item, &paint);
            return;
        }
        if id == START_LIST {
            paint.list_row(item);
            self.draw_startup_row(&paint, item.itemID as usize, bounds);
            return;
        }
        if id == PROFILES {
            self.draw_profile_row(item, &paint);
            return;
        }
        if matches!(id, PROGRAMS | FILE_LIST) {
            paint.list_row(item);
            if item.itemID == u32::MAX {
                return;
            }
            if self.disk.active.get() {
                self.draw_disk_row(&paint, id, item.itemID as usize, bounds);
                return;
            }
            let visible = self.visible_programs.borrow();
            let programs = self.programs.borrow();
            if let Some(app) = visible
                .get(item.itemID as usize)
                .and_then(|&i| programs.get(i))
            {
                let top = bounds.top;
                let bottom = bounds.bottom;
                let left = bounds.left;
                let dx = self.bounds.get().width - BODY_WIDTH;
                let size = paint.px(19);
                let x = left + paint.px(9);
                let y = (top + bottom - size) / 2;
                self.draw_program_icon(&paint, app, x, y);
                let name_end = if let Some(drive) = app.install_drive {
                    let height = paint.px(20);
                    let badge_top = (top + bottom - height) / 2;
                    let badge = rect(
                        left + paint.px(dx + 304),
                        badge_top,
                        left + paint.px(dx + 341),
                        badge_top + height,
                    );
                    paint.solid(badge, CORNER, RAISED);
                    paint.text_in(badge, &format!("{drive}盘"), 11, 600, EMPHASIS, DT_CENTER);
                    298
                } else {
                    340
                };
                let name_end = if app.portable() {
                    let right = left + paint.px(dx + name_end);
                    let badge_top = (top + bottom - paint.px(20)) / 2;
                    let badge = rect(
                        right - paint.px(44),
                        badge_top,
                        right,
                        badge_top + paint.px(20),
                    );
                    paint.solid(badge, CORNER, RAISED);
                    paint.text_in(badge, "便携版", 11, 500, EMPHASIS, DT_CENTER);
                    name_end - 50
                } else {
                    name_end
                };
                paint.text_in(
                    rect(
                        left + paint.px(39),
                        top,
                        left + paint.px(dx + name_end),
                        bottom,
                    ),
                    &app.name,
                    13,
                    500,
                    TEXT,
                    DT_LEFT,
                );
                paint.text_in(
                    rect(
                        left + paint.px(dx + 350),
                        top,
                        left + paint.px(dx + 509),
                        bottom,
                    ),
                    &app.publisher,
                    12,
                    400,
                    MUTED,
                    DT_LEFT,
                );
                let size = app.bytes_on(None).map(disk::bytes).unwrap_or_default();
                paint.text_in(
                    rect(
                        left + paint.px(dx + 522),
                        top,
                        left + paint.px(dx + 599),
                        bottom,
                    ),
                    &size,
                    12,
                    400,
                    MUTED,
                    DT_LEFT,
                );
                paint.text_in(
                    rect(
                        left + paint.px(dx + 607),
                        top,
                        bounds.right - paint.px(5),
                        bottom,
                    ),
                    &app.installed,
                    12,
                    400,
                    MUTED,
                    DT_LEFT,
                );
            }
        }
    }

    unsafe fn paint_button(&self, hwnd: HWND, dc: HDC, bounds: RECT) {
        let id = (GetDlgCtrlID(hwnd) - 1) as usize;
        let paint = Paint {
            dc,
            dpi: self.dpi.get(),
        };
        let disabled = IsWindowEnabled(hwnd) == 0;
        let state = SendMessageW(hwnd, BM_GETSTATE, 0, 0) as u32;
        let pressed = state & BST_PUSHED != 0;
        let hover = !disabled && !GetPropW(hwnd, HOVER_PROPERTY).is_null();
        let active = hover || pressed;
        if (MINIMIZE..=CLOSE).contains(&id) {
            frame::paint_button(hwnd, &paint, bounds, id, active, pressed);
            return;
        }
        if let Some(index) = SCOPES.iter().position(|&v| v == id) {
            let glyph = [Glyph::Treemap, Glyph::Programs, Glyph::Document][index];
            self.disk.scope.paint(
                &paint,
                SCOPES.map(|i| self.control(i)),
                index,
                bounds,
                glyph,
                active,
                pressed,
            );
            return;
        }
        if matches!(id, LIST_MODE | DISK_MODE) {
            let glyph = if id == LIST_MODE {
                Glyph::List
            } else {
                Glyph::Treemap
            };
            self.disk.pill.paint(
                &paint,
                [self.control(LIST_MODE), self.control(DISK_MODE)],
                usize::from(id == DISK_MODE),
                bounds,
                glyph,
                active,
                pressed,
            );
            return;
        }
        let primary =
            matches!(id, PAUSE | TRACK) || id == START_INVALID && self.startup.invalid.get();
        if let Some(index) = NAV_TABS.iter().position(|&tab| tab == id) {
            let layout = self.bounds.get();
            let weights = self.nav_weights.get();
            let weight = weights[index];
            let base = motion::color(hwnd, 0, if active { HOVER } else { BG }, pressed);
            let surface = if pressed { gray(72) } else { base };
            fill(dc, bounds, BG);
            if surface != BG {
                let row = paint.nav_square(layout, index, bounds, index as f32);
                paint.solid(row, CORNER, surface);
            }
            // The existing easing weights also preserve the current position
            // when another click reverses a slide before it settles.
            let position = weights[..NAV_TABS.len()]
                .iter()
                .enumerate()
                .map(|(i, w)| i as f32 * w)
                .sum();
            let selected = paint.nav_square(layout, index, bounds, position);
            if selected.bottom > 0 && selected.top < bounds.bottom {
                paint.solid(selected, CORNER, if pressed { surface } else { SELECTION });
                let marker = paint.px(14);
                let top = selected.top + (selected.bottom - selected.top - marker) / 2
                    - paint.px(layout.label_height() / 5);
                paint.solid(
                    rect(
                        selected.left + paint.px(4),
                        top,
                        selected.left + paint.px(7),
                        top + marker,
                    ),
                    3,
                    TEXT,
                );
            }
            let glyph = match id {
                STARTUP => Glyph::Startup,
                SETTINGS => Glyph::Settings,
                UNINSTALL => Glyph::Programs,
                _ => Glyph::Privacy,
            };
            let icon_color = if active {
                TEXT
            } else {
                blend(MUTED, TEXT, weight)
            };
            paint.sidebar_item(
                bounds,
                glyph,
                NAV_ICON_SIZE,
                icon_color,
                &window_text(hwnd),
                12,
                blend(
                    blend(surface, SELECTION, weight),
                    blend(EMPHASIS, TEXT, weight),
                    layout.label_opacity(),
                ),
                layout,
            );
            return;
        }
        if let Some(index) = DISCLOSURES.iter().position(|&button| button == id) {
            let root = id == TOOL_TREE;
            let bg = if root { BG } else { PANEL };
            fill(dc, bounds, bg);
            let surface = motion::color(
                hwnd,
                0,
                if pressed {
                    SELECTION
                } else if active {
                    HOVER
                } else {
                    bg
                },
                pressed,
            );
            paint.solid(bounds, CORNER, surface);
            if root {
                let size = paint.px(NAV_TOGGLE_ICON);
                visuals::glyph(
                    dc,
                    (bounds.right - size) / 2,
                    (bounds.bottom - size) / 2,
                    size,
                    if active { TEXT } else { MUTED },
                    Glyph::Sidebar,
                );
                return;
            }
            let size = paint.px(16);
            let x = bounds.right - size - paint.px(14);
            visuals::glyph(
                dc,
                x,
                (bounds.bottom - size) / 2,
                size,
                MUTED,
                Glyph::Disclosure(self.nav_weights.get()[NAV_TABS.len() + index]),
            );
            let mut label = bounds;
            label.left = paint.px(16);
            {
                let size = paint.px(24);
                visuals::glyph(
                    dc,
                    label.left,
                    (bounds.bottom - size) / 2,
                    size,
                    EMPHASIS,
                    Glyph::Update,
                );
                label.left += paint.px(36);
                paint.text_in(label, &window_text(hwnd), 17, 600, TEXT, DT_LEFT);
            }
            {
                let (tag, color) = match self.status.borrow().pause {
                    PauseState::Ready => ("正常更新", GREEN),
                    PauseState::Paused { expired: true, .. } => ("等待恢复", AMBER),
                    PauseState::Paused { .. } | PauseState::WindowsPaused { .. } => {
                        ("已暂停", EMPHASIS)
                    }
                    PauseState::External => ("已有策略", AMBER),
                    PauseState::Unavailable => ("读取失败", AMBER),
                };
                let mid = bounds.bottom / 2;
                let right = x - paint.px(14);
                let badge = rect(
                    right - paint.px(80),
                    mid - paint.px(13),
                    right,
                    mid + paint.px(13),
                );
                let tint = blend(PANEL, color, 0.1);
                paint.solid(badge, 26, tint);
                paint.solid(
                    rect(
                        badge.left + paint.px(11),
                        mid - paint.px(3),
                        badge.left + paint.px(17),
                        mid + paint.px(3),
                    ),
                    6,
                    color,
                );
                paint.text_in(
                    rect(
                        badge.left + paint.px(18),
                        badge.top,
                        badge.right - paint.px(4),
                        badge.bottom,
                    ),
                    tag,
                    12,
                    500,
                    color,
                    DT_CENTER,
                );
            }
            return;
        }
        let foreground = paint.button_surface(
            hwnd,
            bounds,
            if matches!(id, PAUSE | RESUME_UPDATES | WINDOWS_ACCOUNT) {
                PANEL
            } else {
                CANVAS
            },
            primary,
            disabled,
            active,
            pressed,
            if matches!(id, FORCE | START_DELETE) {
                AMBER
            } else {
                TEXT
            },
        );
        let glyph = match id {
            FILE_STOP if self.files.running() => Glyph::Pause,
            FILE_STOP => Glyph::Search,
            START_INVALID if self.startup.invalid.get() => Glyph::List,
            START_INVALID => Glyph::Search,
            START_TOGGLE if window_text(hwnd) == "启用" => Glyph::Resume,
            START_TOGGLE => Glyph::Pause,
            START_CLEAN => uninstall_glyph(STANDARD),
            START_DELETE => uninstall_glyph(STANDARD),
            STANDARD if window_text(hwnd) == "打开文件夹" => Glyph::Folder,
            STANDARD | FORCE => uninstall_glyph(id),
            TRACK if self.snapshot.borrow().is_some() => Glyph::Check,
            TRACK => Glyph::Track,
            WINDOWS_ACCOUNT => Glyph::SignOut,
            RESUME_UPDATES => Glyph::Resume,
            PAUSE if matches!(self.status.borrow().pause, PauseState::Ready) => Glyph::Pause,
            _ => Glyph::Clock,
        };
        paint.action_label(bounds, &window_text(hwnd), glyph, 13, foreground);
    }

    unsafe fn draw_profile_row(&self, item: &DRAWITEMSTRUCT, paint: &Paint) {
        let bounds = item.rcItem;
        paint.list_row(item);
        let profiles = self.profiles.borrow();
        let Some(profile) = profiles.get(item.itemID as usize) else {
            return;
        };

        let inset = paint.px(PROFILE_ROW_INSET);
        let row = rect(
            bounds.left + inset,
            bounds.top + inset,
            bounds.right - inset,
            bounds.bottom - inset,
        );
        let content_padding = paint.px(10);
        let size = paint.px(19);
        let x = row.left + content_padding;
        let y = (row.top + row.bottom - size) / 2;
        self.paint_portrait(paint, x, y, size, profile.avatar.as_ref());

        let gap = paint.px(PROFILE_COLUMN_GAP);
        let browser_left = x + size + gap;
        let browser_right = browser_left + paint.px(106);
        let name_left = browser_right + gap;
        let name_right = name_left + paint.px(104);
        let text_bounds = |left, right| rect(left, row.top, right, row.bottom);
        paint.text_in(
            text_bounds(browser_left, browser_right),
            profile.browser.name(),
            13,
            500,
            TEXT,
            DT_LEFT,
        );
        paint.text_in(
            text_bounds(name_left, name_right),
            &profile.name,
            13,
            400,
            TEXT,
            DT_LEFT,
        );
        let action = profile_exit_bounds(bounds, paint.dpi);
        if profile.account.is_some() {
            let hot = GetPropW(item.hwndItem, HOT_ROW) as usize == item.itemID as usize + 1;
            let color = motion::color(
                item.hwndItem,
                (1u64 << 32) + u64::from(item.itemID),
                if hot { gray(76) } else { RAISED },
                false,
            );
            paint.solid(action, CORNER, color);
            paint.action_label(action, "退出", Glyph::SignOut, 12, TEXT);
        }
        paint.text_in(
            text_bounds(name_right + gap, action.left - gap),
            profile.account.as_deref().unwrap_or(NO_BROWSER_ACCOUNT),
            13,
            400,
            if profile.account.is_some() {
                TEXT
            } else {
                MUTED
            },
            DT_LEFT,
        );
    }

    fn paint_portrait(&self, paint: &Paint, x: i32, y: i32, size: i32, avatar: Option<&PathBuf>) {
        let rendered = avatar.is_some_and(|path| {
            self.portraits
                .borrow_mut()
                .entry(path.clone())
                .or_insert_with(|| Portrait::load(path))
                .as_ref()
                .is_some_and(|image| image.draw(paint.dc, x, y, size))
        });
        if !rendered {
            let margin = size / 7;
            visuals::rounded_rect(paint.dc, rect(x, y, x + size, y + size), size, RAISED);
            visuals::glyph(
                paint.dc,
                x + margin,
                y + margin,
                size - 2 * margin,
                EMPHASIS,
                Glyph::Profile,
            );
        }
    }

    unsafe fn draw_combo_option(&self, id: usize, item: &DRAWITEMSTRUCT, paint: &Paint) {
        let bounds = item.rcItem;
        if item.itemID == u32::MAX {
            fill(item.hDC, bounds, FIELD);
            return;
        }
        let committed =
            GetWindowLongPtrW(self.control(id), GWLP_USERDATA) == item.itemID as isize + 1;
        let highlighted = item.itemState & ODS_SELECTED != 0;
        let list = combo_list(self.control(id)).unwrap_or(item.hwndItem);
        // Buffered owner-draw rows have a local origin, so use the native list
        // coordinates to identify the two visible outer edges.
        let mut row = RECT::default();
        let mut client = RECT::default();
        let bounds = if GetClientRect(list, &mut client) != 0
            && SendMessageW(
                list,
                LB_GETITEMRECT,
                item.itemID as usize,
                (&mut row as *mut RECT) as isize,
            ) != LB_ERR as isize
        {
            paint.popup_surface(bounds);
            paint.dropdown_row_bounds(bounds, row.top <= client.top, row.bottom >= client.bottom)
        } else {
            bounds
        };
        paint.combo_row(
            self.control(id),
            list,
            item.itemID,
            bounds,
            highlighted,
            committed,
        );
    }
}

struct ScrollMetrics {
    top: i32,
    limit: i32,
    pad: i32,
    thumb: i32,
    travel: i32,
}

impl ScrollMetrics {
    unsafe fn read(track: HWND, list: HWND) -> Option<Self> {
        let mut bounds = RECT::default();
        GetClientRect(track, &mut bounds);
        let item = SendMessageW(list, LB_GETITEMHEIGHT, 0, 0) as i32;
        let count = SendMessageW(list, LB_GETCOUNT, 0, 0) as i32;
        let top = SendMessageW(list, scroll::POSITION, 0, 0) as i32;
        let pad = scale(3, GetDpiForWindow(track) as i32);
        if item <= 0 || count <= 0 || bounds.bottom <= 2 * pad {
            return None;
        }
        let content = count.saturating_mul(item);
        let limit = content - bounds.bottom;
        if limit <= 0 {
            return None;
        }
        let length = bounds.bottom - 2 * pad;
        let thumb = ((length as i64 * bounds.bottom as i64 / content as i64) as i32)
            .clamp((6 * pad).min(length), length);
        Some(Self {
            top,
            limit,
            pad,
            thumb,
            travel: length - thumb,
        })
    }

    fn thumb_top(&self) -> i32 {
        self.pad
            + ((self.top.clamp(0, self.limit) as i64 * self.travel as i64 + self.limit as i64 / 2)
                / self.limit as i64) as i32
    }

    unsafe fn seek(&self, list: HWND, cursor: i32, grip: i32) {
        if self.travel > 0 {
            let pixel = (cursor - self.pad - grip).clamp(0, self.travel);
            let target =
                (pixel as i64 * self.limit as i64 + self.travel as i64 / 2) / self.travel as i64;
            SendMessageW(list, scroll::SEEK, 0, target as isize);
        }
    }
}

// Store index + 1 so that an absent property means no hovered row.
unsafe fn update_hot_row(list: HWND, cursor: Option<POINT>) {
    let previous = GetPropW(list, HOT_ROW) as usize;
    let next = cursor
        .and_then(|point| {
            let hit = SendMessageW(list, LB_ITEMFROMPOINT, 0, pack_point(point)) as usize;
            let mut row = RECT::default();
            (hit >> 16 == 0
                && SendMessageW(list, LB_GETITEMRECT, hit, (&mut row as *mut RECT) as isize)
                    != LB_ERR as isize
                && PtInRect(&row, point) != 0)
                .then_some(hit + 1)
        })
        .unwrap_or(0);
    if previous == next {
        return;
    }
    if next == 0 {
        RemovePropW(list, HOT_ROW);
    } else {
        SetPropW(list, HOT_ROW, next as HANDLE);
        if previous == 0 {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: list,
                dwHoverTime: 0,
            };
            TrackMouseEvent(&mut track);
        }
    }
    if matches!((GetDlgCtrlID(list) - 1) as usize, PROGRAMS | FILE_LIST) {
        let map = GetDlgItem(GetParent(list), DISK_MAP as i32 + 1);
        if !map.is_null() && IsWindowVisible(map) != 0 {
            InvalidateRect(map, null(), 0);
        }
    }
    for index in [previous, next] {
        let mut row = RECT::default();
        if index > 0
            && SendMessageW(
                list,
                LB_GETITEMRECT,
                index - 1,
                (&mut row as *mut RECT) as isize,
            ) != LB_ERR as isize
        {
            InvalidateRect(list, &row, 0);
        }
    }
}

fn profile_exit_bounds(row: RECT, dpi: i32) -> RECT {
    let right = row.right - scale(PROFILE_ROW_INSET + 10, dpi);
    rect(
        right - scale(68, dpi),
        row.top + scale(5, dpi),
        right,
        row.bottom - scale(5, dpi),
    )
}

fn message_point(value: LPARAM) -> POINT {
    POINT {
        x: value as u16 as i16 as i32,
        y: (value >> 16) as u16 as i16 as i32,
    }
}

fn pack_point(point: POINT) -> LPARAM {
    (u32::from(point.x as u16) | (u32::from(point.y as u16) << 16)) as LPARAM
}

unsafe extern "system" fn scroll_proc(
    hwnd: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    let list = data as HWND;
    let drag = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as i32;
    let y = ((l >> 16) as u16 as i16) as i32;
    match message {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            paint_buffered(hwnd, dc, |memory, bounds| {
                fill(memory, bounds, PANEL);
                if let Some(scroll) = ScrollMetrics::read(hwnd, list) {
                    let mut cursor = POINT::default();
                    let hover = GetCursorPos(&mut cursor) != 0 && WindowFromPoint(cursor) == hwnd;
                    let paint = Paint {
                        dc: memory,
                        dpi: GetDpiForWindow(hwnd) as i32,
                    };
                    let top = scroll.thumb_top();
                    paint.scroll_thumb(hwnd, bounds, top, top + scroll.thumb, hover, drag != 0);
                }
            });
            EndPaint(hwnd, &ps);
            0
        }
        WM_LBUTTONDOWN => {
            if let Some(scroll) = ScrollMetrics::read(hwnd, list) {
                let top = scroll.thumb_top();
                let grip = if (top..top + scroll.thumb).contains(&y) {
                    y - top
                } else {
                    scroll.thumb / 2
                };
                SetFocus(list);
                SetCapture(hwnd);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (grip + 1) as isize);
                if (top..top + scroll.thumb).contains(&y) {
                    SendMessageW(list, scroll::SEEK, 0, scroll.top as isize);
                } else {
                    scroll.seek(list, y, grip);
                }
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_MOUSEMOVE => {
            if drag > 0 {
                if let Some(scroll) = ScrollMetrics::read(hwnd, list) {
                    scroll.seek(list, y, drag - 1);
                }
            } else {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut track);
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_MOUSELEAVE => {
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_LBUTTONUP => {
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
            0
        }
        WM_CAPTURECHANGED => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_MOUSEWHEEL => SendMessageW(list, message, w, l),
        _ => DefSubclassProc(hwnd, message, w, l),
    }
}

unsafe fn paint_combo(hwnd: HWND, dc: HDC, bounds: RECT) {
    let paint = Paint {
        dc,
        dpi: GetDpiForWindow(hwnd) as i32,
    };
    let enabled = IsWindowEnabled(hwnd) != 0;
    let expanded = SendMessageW(hwnd, CB_GETDROPPEDSTATE, 0, 0) != 0;
    let mut cursor = POINT::default();
    let hover = !GetPropW(hwnd, HOVER_PROPERTY).is_null()
        && GetCursorPos(&mut cursor) != 0
        && WindowFromPoint(cursor) == hwnd;
    let target = if !enabled {
        RAISED
    } else if expanded {
        gray(64)
    } else if hover {
        gray(54)
    } else {
        FIELD
    };
    let surface = motion::color(hwnd, 0, target, false);
    fill(
        dc,
        bounds,
        if GetDlgCtrlID(hwnd) == DRIVE_SELECT as i32 + 1 {
            CANVAS
        } else {
            PANEL
        },
    );
    paint.capsule(bounds, surface);
    let index = SendMessageW(hwnd, CB_GETCURSEL, 0, 0) as u32;
    let label = combo_text(hwnd, index);
    let mut text = inset_x(bounds, paint.px(13));
    text.right -= paint.px(19);
    let color = if enabled { TEXT } else { MUTED };
    paint.text_in(text, &label, 13, 400, color, DT_LEFT);
    let size = paint.px(16);
    visuals::glyph(
        dc,
        bounds.right - paint.px(27),
        (bounds.bottom - size) / 2,
        size,
        color,
        Glyph::Chevron { up: expanded },
    );
}

unsafe extern "system" fn combo_proc(
    hwnd: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            paint_buffered(hwnd, dc, |memory, bounds| paint_combo(hwnd, memory, bounds));
            EndPaint(hwnd, &ps);
            0
        }
        WM_PRINTCLIENT => {
            paint_buffered(hwnd, w as HDC, |memory, bounds| {
                paint_combo(hwnd, memory, bounds)
            });
            0
        }
        _ => {
            let result = DefSubclassProc(hwnd, message, w, l);
            update_hover(hwnd, message, l);
            if matches!(
                message,
                WM_SETFOCUS
                    | WM_KILLFOCUS
                    | CB_SETCURSEL
                    | CB_SHOWDROPDOWN
                    | WM_ENABLE
                    | WM_LBUTTONUP
                    | WM_KEYUP
            ) {
                InvalidateRect(hwnd, null(), 0);
            }
            result
        }
    }
}

unsafe fn combo_list(combo: HWND) -> Option<HWND> {
    let mut info = COMBOBOXINFO {
        cbSize: size_of::<COMBOBOXINFO>() as u32,
        ..Default::default()
    };
    (GetComboBoxInfo(combo, &mut info) != 0 && !info.hwndList.is_null()).then_some(info.hwndList)
}

unsafe fn queue_popup_paint(hwnd: HWND) {
    if !hwnd.is_null()
        && GetPropW(hwnd, POPUP_PAINT_PENDING).is_null()
        && SetPropW(hwnd, POPUP_PAINT_PENDING, 1usize as HANDLE) != 0
        && PostMessageW(hwnd, PAINT_POPUP_RIM, 0, 0) == 0
    {
        RemovePropW(hwnd, POPUP_PAINT_PENDING);
    }
}

unsafe fn disable_system_popup_border(hwnd: HWND) {
    // Earlier builds reject DWMWA_BORDER_COLOR with E_INVALIDARG.
    if !matches!(system::windows_build(), Some(system::WINDOWS_11_BUILD..)) {
        return;
    }
    DwmSetWindowAttribute(
        hwnd,
        DWMWA_BORDER_COLOR as u32,
        (&DWMWA_COLOR_NONE as *const u32).cast(),
        size_of::<u32>() as u32,
    );
}

unsafe fn round_popup_window(hwnd: HWND) {
    round_window(hwnd, POPUP_FRAME_DIAMETER);
}

unsafe fn round_window(hwnd: HWND, diameter: i32) {
    let mut window = RECT::default();
    if GetWindowRect(hwnd, &mut window) == 0 || window.right <= window.left {
        return;
    }
    let diameter = scale(diameter, GetDpiForWindow(hwnd) as i32);
    let region = CreateRoundRectRgn(
        0,
        0,
        window.right - window.left + 1,
        window.bottom - window.top + 1,
        diameter,
        diameter,
    );
    if !region.is_null() && SetWindowRgn(hwnd, region, 1) == 0 {
        DeleteObject(region);
    }
}

unsafe fn paint_popup_scrollbar(hwnd: HWND, paint: &Paint, window: RECT) {
    let mut bar = SCROLLBARINFO {
        cbSize: size_of::<SCROLLBARINFO>() as u32,
        ..Default::default()
    };
    if GetScrollBarInfo(hwnd, OBJID_VSCROLL, &mut bar) != 0
        && bar.rgstate[0]
            & (STATE_SYSTEM_INVISIBLE | STATE_SYSTEM_OFFSCREEN | STATE_SYSTEM_UNAVAILABLE)
            == 0
        && bar.xyThumbBottom > bar.xyThumbTop
    {
        let mut cursor = POINT::default();
        let hovered = GetCursorPos(&mut cursor) != 0 && PtInRect(&bar.rcScrollBar, cursor) != 0;
        let dragging = bar.rgstate[3] & STATE_SYSTEM_PRESSED != 0
            || (hovered && GetCapture() == hwnd && GetKeyState(VK_LBUTTON as i32) < 0);
        let track = rect(
            bar.rcScrollBar.left - window.left,
            bar.rcScrollBar.top - window.top,
            bar.rcScrollBar.right - window.left,
            bar.rcScrollBar.bottom - window.top,
        );
        paint.scroll_thumb(
            hwnd,
            track,
            track.top + bar.xyThumbTop,
            track.top + bar.xyThumbBottom,
            hovered,
            dragging,
        );
    }
}

unsafe extern "system" fn button_proc(
    hwnd: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    let ui = &*(data as *const Ui);
    match message {
        WM_QUERYUISTATE => (DefSubclassProc(hwnd, message, w, l) as u32 | UISF_HIDEFOCUS) as isize,
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            paint_buffered(hwnd, dc, |memory, bounds| {
                ui.paint_button(hwnd, memory, bounds)
            });
            EndPaint(hwnd, &ps);
            0
        }
        WM_PRINTCLIENT => {
            paint_buffered(hwnd, w as HDC, |memory, bounds| {
                ui.paint_button(hwnd, memory, bounds)
            });
            0
        }
        _ => {
            update_hover(hwnd, message, l);
            let result = DefSubclassProc(hwnd, message, w, l);
            if matches!(
                message,
                WM_UPDATEUISTATE | WM_ENABLE | WM_SETTEXT | WM_SHOWWINDOW
            ) {
                InvalidateRect(hwnd, null(), 0);
            }
            result
        }
    }
}

unsafe fn update_hover(hwnd: HWND, message: u32, coordinates: LPARAM) {
    let hovered = match message {
        WM_MOUSEMOVE => {
            let mut bounds = RECT::default();
            GetClientRect(hwnd, &mut bounds);
            PtInRect(&bounds, message_point(coordinates)) != 0
        }
        WM_MOUSELEAVE | WM_SHOWWINDOW | WM_NCDESTROY => false,
        _ => return,
    };
    let was_hovered = !GetPropW(hwnd, HOVER_PROPERTY).is_null();
    if hovered == was_hovered {
        return;
    }
    if hovered {
        let mut track = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        TrackMouseEvent(&mut track);
        SetPropW(hwnd, HOVER_PROPERTY, 1usize as HANDLE);
    } else {
        RemovePropW(hwnd, HOVER_PROPERTY);
    }
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn paint_buffered(hwnd: HWND, dc: HDC, draw: impl FnOnce(HDC, RECT)) {
    let mut bounds = RECT::default();
    if GetClientRect(hwnd, &mut bounds) != 0 {
        paint_buffered_rect(dc, bounds, draw);
    }
}

unsafe fn paint_buffered_rect(dc: HDC, target: RECT, draw: impl FnOnce(HDC, RECT)) {
    let bounds = rect(0, 0, target.right - target.left, target.bottom - target.top);
    if dc.is_null() || bounds.right <= 0 || bounds.bottom <= 0 {
        return;
    }
    let memory = CreateCompatibleDC(dc);
    let bitmap = CreateCompatibleBitmap(dc, bounds.right, bounds.bottom);
    if memory.is_null() || bitmap.is_null() {
        DeleteObject(bitmap);
        DeleteDC(memory);
        let saved = SaveDC(dc);
        OffsetViewportOrgEx(dc, target.left, target.top, null_mut());
        draw(dc, bounds);
        RestoreDC(dc, saved);
        return;
    }
    let previous = SelectObject(memory, bitmap);
    draw(memory, bounds);
    BitBlt(
        dc,
        target.left,
        target.top,
        bounds.right,
        bounds.bottom,
        memory,
        0,
        0,
        SRCCOPY,
    );
    SelectObject(memory, previous);
    DeleteObject(bitmap);
    DeleteDC(memory);
}

fn choose_installer(parent: HWND) -> Option<PathBuf> {
    let filter = wide("安装程序 (*.exe;*.msi)\0*.exe;*.msi\0");
    let title = wide("选择要跟踪的安装程序");
    let mut file = [0u16; 32768];
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: parent,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: file.as_mut_ptr(),
        nMaxFile: file.len() as u32,
        lpstrTitle: title.as_ptr(),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER,
        ..unsafe { zeroed() }
    };
    if unsafe { GetOpenFileNameW(&mut dialog) } == 0 {
        return None;
    }
    let length = file.iter().position(|&unit| unit == 0)?;
    Some(PathBuf::from(std::ffi::OsString::from_wide(
        &file[..length],
    )))
}

fn window_text(hwnd: HWND) -> String {
    unsafe {
        let mut text = vec![0; GetWindowTextLengthW(hwnd).max(0) as usize + 1];
        let length = GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32);
        String::from_utf16_lossy(&text[..length.max(0) as usize])
    }
}

unsafe fn combo_text(hwnd: HWND, index: u32) -> String {
    if index == u32::MAX {
        return String::new();
    }
    let len = SendMessageW(hwnd, CB_GETLBTEXTLEN, index as usize, 0);
    if len < 0 {
        return String::new();
    }
    let mut text = vec![0; len as usize + 1];
    let count = SendMessageW(
        hwnd,
        CB_GETLBTEXT,
        index as usize,
        text.as_mut_ptr() as isize,
    );
    String::from_utf16_lossy(&text[..count.max(0) as usize])
}

fn blend(a: u32, b: u32, amount: f32) -> u32 {
    let channel = |shift: u32| {
        let x = ((a >> shift) & 255) as f32;
        let y = ((b >> shift) & 255) as f32;
        (x + (y - x) * amount).round() as u32
    };
    rgb(channel(0), channel(8), channel(16))
}

fn scale(value: i32, dpi: i32) -> i32 {
    (value * dpi + 48) / 96
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

fn inset_x(mut bounds: RECT, amount: i32) -> RECT {
    bounds.left += amount;
    bounds.right -= amount;
    bounds
}

unsafe fn fill(dc: HDC, bounds: RECT, color: u32) {
    let brush = CreateSolidBrush(color);
    FillRect(dc, &bounds, brush);
    DeleteObject(brush);
}

fn font(size: i32, weight: i32, dpi: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -scale(size, dpi),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            DEFAULT_PITCH as u32,
            wide("Microsoft YaHei UI").as_ptr(),
        )
    }
}

fn uninstall_glyph(id: usize) -> Glyph {
    if id == FORCE {
        Glyph::ForceUninstall
    } else {
        Glyph::Uninstall
    }
}

enum OptionIcon {
    Check(bool),
    Action(Glyph),
}

struct Paint {
    dc: HDC,
    dpi: i32,
}

impl Paint {
    fn px(&self, value: i32) -> i32 {
        scale(value, self.dpi)
    }

    // Each native button clips the same moving square to its own row.
    // Convert absolute row positions before subtracting to avoid DPI seams.
    fn nav_square(&self, layout: Layout, index: usize, bounds: RECT, position: f32) -> RECT {
        let (_, first, _, row) = layout.nav(1);
        let side = self.px(row - NAV_GAP);
        let x = (bounds.right - side) / 2;
        let origin = self.px(first + index as i32 * row);
        let center = first as f32 + (position + 0.5) * row as f32;
        let y = (center * self.dpi as f32 / 96. - side as f32 / 2.).round() as i32 - origin;
        rect(x, y, x + side, y + side)
    }

    fn sidebar_item(
        &self,
        bounds: RECT,
        glyph: Glyph,
        icon_size: i32,
        icon_color: u32,
        label: &str,
        point: i32,
        color: u32,
        layout: Layout,
    ) {
        let size = self.px(icon_size);
        let label_height = self.px(layout.label_height());
        let top = (bounds.top + bounds.bottom - size - label_height) / 2;
        visuals::glyph(
            self.dc,
            (bounds.left + bounds.right - size) / 2,
            top,
            size,
            icon_color,
            glyph,
        );
        if layout.label_opacity() > 0. {
            let mut text = bounds;
            text.top = top + size;
            text.bottom = text.top + self.px(NAV_LABEL_HEIGHT);
            self.text_in(text, label, point, 400, color, DT_CENTER);
        }
    }

    fn bounds(&self, x: i32, y: i32, w: i32, h: i32) -> RECT {
        rect(self.px(x), self.px(y), self.px(x + w), self.px(y + h))
    }

    fn text(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        text: &str,
        size: i32,
        weight: i32,
        color: u32,
        align: u32,
    ) {
        self.text_in(self.bounds(x, y, w, h), text, size, weight, color, align);
    }

    fn text_in(
        &self,
        mut bounds: RECT,
        text: &str,
        size: i32,
        weight: i32,
        color: u32,
        align: u32,
    ) {
        if text.is_empty() {
            return;
        }
        unsafe {
            let font = font(size, weight, self.dpi);
            let prev = SelectObject(self.dc, font);
            SetTextColor(self.dc, color);
            SetBkMode(self.dc, TRANSPARENT as i32);
            DrawTextW(
                self.dc,
                wide(text).as_ptr(),
                -1,
                &mut bounds,
                align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            SelectObject(self.dc, prev);
            DeleteObject(font);
        }
    }

    fn solid(&self, bounds: RECT, diameter: i32, color: u32) {
        visuals::rounded_rect(self.dc, bounds, self.px(diameter), color);
    }

    fn capsule(&self, bounds: RECT, color: u32) {
        visuals::rounded_rect(self.dc, bounds, bounds.bottom - bounds.top, color);
    }

    unsafe fn list_row(&self, item: &DRAWITEMSTRUCT) {
        let selected = item.itemState & ODS_SELECTED != 0;
        fill(self.dc, item.rcItem, PANEL);
        if item.itemID == u32::MAX {
            return;
        }
        let hover = item.itemState & ODS_HOTLIGHT != 0
            || GetPropW(item.hwndItem, HOT_ROW) as usize == item.itemID as usize + 1;
        let down = hover && GetCapture() == item.hwndItem && GetKeyState(VK_LBUTTON as i32) < 0;
        let target = if down {
            gray(71)
        } else if selected && hover {
            gray(62)
        } else if selected {
            SELECTION
        } else if hover {
            HOVER
        } else {
            PANEL
        };
        let color = motion::color(item.hwndItem, u64::from(item.itemID), target, down);
        if color != PANEL {
            self.solid(item.rcItem, CORNER, color);
        }
    }

    fn popup_surface(&self, bounds: RECT) {
        unsafe {
            fill(self.dc, bounds, FIELD);
        }
    }

    fn action_label(&self, bounds: RECT, label: &str, glyph: Glyph, size: i32, foreground: u32) {
        let icon = self.px(if size < 13 { 16 } else { ACTION_ICON });
        let gap = self.px(ACTION_GAP);
        let text = wide(label);
        let mut extent = SIZE::default();
        unsafe {
            let font = font(size, 400, self.dpi);
            let previous = SelectObject(self.dc, font);
            GetTextExtentPoint32W(self.dc, text.as_ptr(), text.len() as i32 - 1, &mut extent);
            let left = bounds.left
                + ((bounds.right - bounds.left - icon - gap - extent.cx) / 2).max(self.px(4));
            visuals::glyph(
                self.dc,
                left,
                (bounds.top + bounds.bottom - icon) / 2,
                icon,
                foreground,
                glyph,
            );
            let mut area = rect(
                left + icon + gap,
                bounds.top,
                bounds.right - self.px(3),
                bounds.bottom,
            );
            SetTextColor(self.dc, foreground);
            SetBkMode(self.dc, TRANSPARENT as i32);
            DrawTextW(
                self.dc,
                text.as_ptr(),
                -1,
                &mut area,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            SelectObject(self.dc, previous);
            DeleteObject(font);
        }
    }

    fn button_surface(
        &self,
        hwnd: HWND,
        bounds: RECT,
        background: u32,
        primary: bool,
        disabled: bool,
        active: bool,
        pressed: bool,
        text: u32,
    ) -> u32 {
        let (surface, foreground) = if disabled {
            (gray(41), gray(138))
        } else if primary {
            (
                if pressed {
                    gray(198)
                } else if active {
                    gray(255)
                } else {
                    PRIMARY
                },
                BG,
            )
        } else {
            (
                if pressed {
                    HOVER
                } else if active {
                    gray(63)
                } else {
                    RAISED
                },
                text,
            )
        };
        unsafe {
            fill(self.dc, bounds, background);
        }
        self.solid(
            bounds,
            CORNER,
            motion::color(hwnd, 0, surface, pressed || disabled),
        );
        foreground
    }

    fn dropdown_row_bounds(&self, mut bounds: RECT, first: bool, last: bool) -> RECT {
        let inset = self.px(POPUP_OPTION_INSET);
        if first {
            bounds.top += inset;
        }
        if last {
            bounds.bottom -= inset;
        }
        bounds
    }

    unsafe fn combo_row(
        &self,
        combo: HWND,
        list: HWND,
        index: u32,
        bounds: RECT,
        highlighted: bool,
        committed: bool,
    ) {
        let ui = (GetWindowLongPtrW(GetParent(combo), GWLP_USERDATA) as *const Ui).as_ref();
        let drive = ui.filter(|ui| ui.control(DRIVE_SELECT) == combo);
        let label = if drive.is_some() {
            String::new()
        } else {
            combo_text(combo, index)
        };
        self.popup_option(
            list,
            index,
            bounds,
            &label,
            TEXT,
            highlighted,
            OptionIcon::Check(committed),
        );
        if let Some(ui) = drive {
            ui.drive_option(self, bounds, index as usize);
        }
    }

    fn popup_option(
        &self,
        hwnd: HWND,
        item: u32,
        bounds: RECT,
        label: &str,
        foreground: u32,
        highlighted: bool,
        icon: OptionIcon,
    ) {
        unsafe {
            fill(self.dc, bounds, FIELD);
        }
        let target = if highlighted {
            gray(69)
        } else if matches!(icon, OptionIcon::Check(true)) {
            gray(57)
        } else {
            FIELD
        };
        let color = motion::color(hwnd, u64::from(item), target, false);
        if color != FIELD {
            let inset = self.px(POPUP_OPTION_INSET);
            let mut highlight = inset_x(bounds, inset);
            // Adjacent combo rows share an edge. Keep the option menu's padding.
            if matches!(icon, OptionIcon::Action(_)) {
                highlight.top += inset;
                highlight.bottom -= inset;
            }
            self.solid(highlight, POPUP_OPTION_DIAMETER, color);
        }
        let (label_padding, check_padding, gap) = if bounds.right - bounds.left < self.px(80) {
            (9, 8, 4)
        } else {
            (14, 11, 6)
        };
        let mut text = inset_x(bounds, self.px(label_padding));
        if let OptionIcon::Action(glyph) = icon {
            let size = self.px(ACTION_ICON);
            visuals::glyph(
                self.dc,
                text.left,
                (bounds.top + bounds.bottom - size) / 2,
                size,
                foreground,
                glyph,
            );
            text.left += size + self.px(ACTION_GAP);
        } else if let OptionIcon::Check(checked) = icon {
            let size = self.px(16);
            let x = bounds.right - self.px(check_padding) - size;
            text.right = x - self.px(gap);
            if checked {
                visuals::glyph(
                    self.dc,
                    x,
                    (bounds.top + bounds.bottom - size) / 2,
                    size,
                    EMPHASIS,
                    Glyph::Check,
                );
            }
        }
        self.text_in(text, label, 13, 400, foreground, DT_LEFT);
    }

    fn scroll_thumb(
        &self,
        hwnd: HWND,
        track: RECT,
        top: i32,
        bottom: i32,
        hovered: bool,
        dragging: bool,
    ) {
        let target = gray(if dragging {
            152
        } else if hovered {
            115
        } else {
            77
        });
        let color = motion::color(hwnd, u64::MAX, target, dragging);
        let width = self.px(5)
            + ((self.px(2) as f32) * ((color & 255) as f32 - 77.0).clamp(0., 38.) / 38.).round()
                as i32;
        let left = track.left + (track.right - track.left - width) / 2;
        visuals::rounded_rect(self.dc, rect(left, top, left + width, bottom), width, color);
    }

    fn rule(&self, x: i32, y: i32, width: i32) {
        unsafe { fill(self.dc, self.bounds(x, y, width, 1), BORDER) };
    }

    fn card(&self, layout: Layout, top: i32, height: i32) {
        self.solid(
            self.bounds(layout.left(), top, layout.width, height),
            CARD_CORNER,
            PANEL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "opens a short-lived preview on an interactive Windows desktop"]
    fn live_frame_and_page_transitions() {
        let _graphics = GraphicsLibrary::start();
        let (hwnd, ui) = create_main_window().unwrap();
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            UpdateWindow(hwnd);
            let mut bounds = RECT::default();
            let mut client = RECT::default();
            GetWindowRect(hwnd, &mut bounds);
            GetClientRect(hwnd, &mut client);
            assert_eq!(client.right, bounds.right - bounds.left);
            assert_eq!(client.bottom, bounds.bottom - bounds.top);
            assert_eq!(client.bottom, initial_bounds(ui.dpi.get()).bottom);
            let check_gutters = || {
                let mut window = RECT::default();
                GetWindowRect(hwnd, &mut window);
                let bounds_of = |id| {
                    let mut bounds = RECT::default();
                    GetWindowRect(ui.control(id), &mut bounds);
                    bounds
                };
                let nav = bounds_of(UNINSTALL);
                let mode = bounds_of(DISK_MODE);
                let footer = bounds_of(TRACK);
                let tool = bounds_of(TOOL_TREE);
                let gap = scale(GUTTER, ui.dpi.get());
                let close = bounds_of(CLOSE);
                assert!(((close.top - window.top) - (mode.top - close.bottom)).abs() <= 1);
                for actual in [
                    window.right - mode.right,
                    window.right - footer.right,
                    window.bottom - footer.bottom,
                ] {
                    assert!((gap - actual).abs() <= 1, "expected {gap}, got {actual}");
                }
                for id in NAV_TABS.into_iter().chain([TOOL_TREE]) {
                    let b = bounds_of(id);
                    let center = window.left * 2 + scale(ui.bounds.get().sidebar, ui.dpi.get());
                    assert!((b.left + b.right - center).abs() <= 2);
                }
                let y = NAV_HEADER + NAV_LABEL_HEIGHT;
                let dpi = ui.dpi.get();
                assert_eq!(tool.top - window.top, scale(y, dpi));
                assert_eq!(tool.bottom - window.top, scale(y + NAV_TOGGLE, dpi));
                assert!(nav.left - window.left >= gap - 1);
                assert!(tool.bottom <= nav.top);
            };
            check_gutters();
            let shadow = ui.shadow.handle();
            assert!(!shadow.is_null() && IsWindowVisible(shadow) != 0);
            let shadow_styles = GetWindowLongPtrW(shadow, GWL_EXSTYLE) as u32;
            let required = WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW;
            assert_eq!(shadow_styles & required, required);
            let mut before = RECT::default();
            GetWindowRect(shadow, &mut before);
            assert!(before.left < bounds.left && before.right > bounds.right);
            assert!(before.top < bounds.top && before.bottom > bounds.bottom);
            assert!(before.bottom - bounds.bottom > bounds.top - before.top);
            SetWindowPos(
                hwnd,
                null_mut(),
                bounds.left + 8,
                bounds.top + 6,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
            );
            let mut after = RECT::default();
            GetWindowRect(shadow, &mut after);
            assert_eq!((after.left - before.left, after.top - before.top), (8, 6));
            let region = CreateRectRgn(0, 0, 0, 0);
            assert_ne!(GetWindowRgn(hwnd, region), 0);
            assert_eq!(PtInRegion(region, 0, 0), 0);
            assert_ne!(PtInRegion(region, client.right / 2, 0), 0);
            DeleteObject(region);
            for id in [MINIMIZE, MAXIMIZE, CLOSE] {
                let mut button = RECT::default();
                GetWindowRect(ui.control(id), &mut button);
                let center = POINT {
                    x: (button.left + button.right) / 2,
                    y: (button.top + button.bottom) / 2,
                };
                assert_ne!(IsWindowVisible(ui.control(id)), 0);
                assert_eq!(frame::hit_test(hwnd, center, ui.dpi.get()), HTCLIENT);
            }
            let click = |x, y| {
                let point = POINT {
                    x: scale(x, ui.dpi.get()),
                    y: scale(y, ui.dpi.get()),
                };
                SendMessageW(hwnd, WM_LBUTTONDOWN, 0, pack_point(point));
                SendMessageW(hwnd, WM_LBUTTONUP, 0, pack_point(point));
            };
            let layout = ui.bounds.get();
            let edit_width = || {
                let mut b = RECT::default();
                GetClientRect(ui.control(QUERY), &mut b);
                b.right
            };
            let check_search_shape = || {
                let dpi = ui.dpi.get();
                let dc = CreateCompatibleDC(null_mut());
                let paint = Paint { dc, dpi };
                let (id, width) = ui.search_layout().unwrap();
                let bounds = paint.bounds(
                    layout.left(),
                    PAGE_TOP,
                    ui.search_width(width),
                    CONTROL_HEIGHT,
                );
                let bitmap = CreateBitmap(bounds.right, bounds.bottom, 1, 32, null());
                let old = SelectObject(dc, bitmap);
                fill(dc, bounds, CANVAS);
                ui.paint_search(&paint, id, width);
                let edge = paint.px(3);
                for x in [bounds.left + edge, bounds.right - edge - 1] {
                    assert_eq!(GetPixel(dc, x, bounds.top + edge), CANVAS);
                    assert_ne!(GetPixel(dc, x, (bounds.top + bounds.bottom) / 2), CANVAS);
                }
                SelectObject(dc, old);
                DeleteObject(bitmap);
                DeleteDC(dc);
            };
            assert_eq!(edit_width(), 0);
            check_search_shape();
            let search_icon = pack_point(POINT {
                x: scale(layout.left() + 18, ui.dpi.get()),
                y: scale(PAGE_TOP + 18, ui.dpi.get()),
            });
            SendMessageW(hwnd, WM_MOUSEMOVE, 0, search_icon);
            assert!(ui.search_hot.get());
            UpdateWindow(hwnd);
            click(layout.left() + 10, PAGE_TOP + 4);
            assert_eq!(GetFocus(), ui.control(QUERY));
            if motion::enabled() {
                std::thread::sleep(Duration::from_millis(90));
                SendMessageW(hwnd, WM_TIMER, SEARCH_TIMER, 0);
                assert!(edit_width() > 0 && ui.search.value.get() < 1.);
                check_search_shape();
                UpdateWindow(hwnd);
            }
            std::thread::sleep(SEARCH_DURATION);
            SendMessageW(hwnd, WM_TIMER, SEARCH_TIMER, 0);
            assert!(edit_width() > 100);
            check_search_shape();
            UpdateWindow(ui.control(QUERY));
            let mut info = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            assert_ne!(
                GetGUIThreadInfo(GetWindowThreadProcessId(hwnd, null_mut()), &mut info),
                0
            );
            assert_eq!(info.hwndCaret, ui.control(QUERY));
            assert!((0..edit_width()).contains(&info.rcCaret.left));
            assert!(info.rcCaret.bottom > info.rcCaret.top);
            SetWindowTextW(ui.control(QUERY), wide("test").as_ptr());
            click(layout.left() + 6, TABLE_TOP + 4);
            assert_eq!(GetFocus(), hwnd);
            assert_eq!(window_text(ui.control(QUERY)), "test");
            std::thread::sleep(SEARCH_DURATION);
            SendMessageW(hwnd, WM_TIMER, SEARCH_TIMER, 0);
            assert_eq!(edit_width(), 0);
            click(layout.left() + 10, PAGE_TOP + 4);
            SendMessageW(
                hwnd,
                WM_PARENTNOTIFY,
                WM_LBUTTONDOWN as usize,
                pack_point(POINT { x: 20, y: 100 }),
            );
            assert_eq!(GetFocus(), hwnd);
            SetWindowTextW(ui.control(QUERY), wide("").as_ptr());
            // Keep the real startup scan and periodic refresh from replacing
            // the two fixture drives while native popups pump messages.
            ui.refresh.take();
            ui.next_refresh
                .set(Instant::now() + Duration::from_secs(60));
            ui.update_drives(
                hwnd,
                vec![
                    disk::Drive {
                        letter: 'C',
                        total: 100,
                        free: 35,
                        reserved: 2,
                        recycled: None,
                    },
                    disk::Drive {
                        letter: 'D',
                        total: 100,
                        free: 20,
                        reserved: 0,
                        recycled: None,
                    },
                ],
            );
            ui.replace_programs(
                hwnd,
                vec![
                    uninstall::sample_app("Alpha", 'C', Some(30)),
                    uninstall::sample_app("Third", 'D', Some(50)),
                    uninstall::sample_app("Missing", 'C', None),
                ],
            );
            let mut beta = uninstall::sample_app("Beta", 'C', Some(15));
            beta.location = PathBuf::from(r"C:\Beta");
            beta.folder = Some(beta.location.clone());
            beta.portable_exe = Some(beta.location.join("Beta.exe"));
            let mut catalog = uninstall::portable::Catalog::default();
            catalog.apps.push(beta);
            ui.merge_portables(hwnd, catalog);
            assert_eq!(ui.program_summary(), "4 程序 / 95 B");
            SetWindowTextW(ui.control(QUERY), wide("Missing").as_ptr());
            assert_eq!(ui.program_summary(), "1 程序");
            // The filtered fixture has a C drive and no publisher, size or date.
            let dc = CreateCompatibleDC(null_mut());
            let p = Paint {
                dc,
                dpi: ui.dpi.get(),
            };
            let row = p.bounds(0, 0, ui.bounds.get().width, 36);
            let bitmap = CreateBitmap(row.right, row.bottom, 1, 32, null());
            let old = SelectObject(dc, bitmap);
            ui.draw_control(
                PROGRAMS,
                &DRAWITEMSTRUCT {
                    hwndItem: ui.control(PROGRAMS),
                    hDC: dc,
                    rcItem: row,
                    ..Default::default()
                },
            );
            let dx = ui.bounds.get().width - BODY_WIDTH;
            let bg = GetPixel(dc, p.px(dx + 345), p.px(18));
            for x in p.px(dx + 350)..row.right - p.px(8) {
                assert!((p.px(5)..p.px(31)).all(|y| GetPixel(dc, x, y) == bg));
            }
            let ink = |x| (p.px(9)..p.px(27)).any(|y| GetPixel(dc, x, y) & 255 > 100);
            let badge = p.px(dx + 304)..p.px(dx + 341);
            let left = badge.clone().position(ink).unwrap();
            let right = badge.rev().position(ink).unwrap();
            assert!(left.abs_diff(right) <= p.px(3) as usize);
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            SetWindowTextW(ui.control(QUERY), wide("").as_ptr());
            assert_eq!(ui.visible_programs.borrow().len(), 4);
            let button = |id| {
                SendMessageW(ui.control(id), BM_CLICK, 0, 0);
                UpdateWindow(hwnd);
            };
            assert_eq!(combo_text(ui.control(DRIVE_SELECT), 0), "C 盘：100 B");
            assert_eq!(combo_text(ui.control(DRIVE_SELECT), 1), "D 盘：100 B");
            button(TOOL_TREE);
            if motion::enabled() {
                std::thread::sleep(SIDEBAR_DURATION / 2);
                ui.advance_nav(hwnd);
                assert!((RAIL + 1..SIDEBAR).contains(&ui.bounds.get().sidebar));
                check_gutters();
                UpdateWindow(hwnd);
                std::thread::sleep(SIDEBAR_DURATION / 2);
                ui.advance_nav(hwnd);
            }
            assert_eq!(ui.bounds.get().sidebar, RAIL);
            check_gutters();
            button(TOOL_TREE);
            std::thread::sleep(SIDEBAR_DURATION);
            ui.advance_nav(hwnd);
            assert_eq!(ui.bounds.get().sidebar, SIDEBAR);
            check_gutters();
            let map = ui.control(DISK_MAP);
            assert_eq!(IsWindowVisible(map), 0);
            button(DISK_MODE);
            assert!(ui.disk.all.get() && ui.files.active.get());
            assert!(ui.disk.scope.settled_at(0));
            // Simulate a continuous corner drag with the native map and list visible.
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let mut original = RECT::default();
            GetWindowRect(hwnd, &mut original);
            SendMessageW(hwnd, WM_ENTERSIZEMOVE, 0, 0);
            for step in (1..=8).chain((0..8).rev()) {
                let mut next = original;
                next.right -= step * 5;
                next.bottom -= step * 3;
                SendMessageW(
                    hwnd,
                    WM_SIZING,
                    WMSZ_BOTTOMRIGHT as usize,
                    (&mut next as *mut RECT) as isize,
                );
                assert_ne!(
                    GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_COMPOSITED,
                    0
                );
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    0,
                    0,
                    next.right - next.left,
                    next.bottom - next.top,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                ui.check_disk_alignment(hwnd);
                for surface in [hwnd, map, ui.control(FILE_LIST), ui.control(UNINSTALL)] {
                    assert_eq!(
                        GetUpdateRect(surface, null_mut(), 0),
                        0,
                        "pending paint at step {step}"
                    );
                }
                // Sample the newly exposed right gutter and map edge before
                // another message cycle can cover up stale pixels.
                let dc = GetDC(hwnd);
                let edge = GetPixel(
                    dc,
                    next.right - next.left - scale(6, ui.dpi.get()),
                    (next.bottom - next.top) / 2,
                );
                ReleaseDC(hwnd, dc);
                assert_eq!(edge, CANVAS, "right gutter at step {step}");
                let dc = GetDC(map);
                let edge = GetPixel(dc, 0, 0);
                ReleaseDC(map, dc);
                assert_eq!(edge, PANEL, "map edge at step {step}");
            }
            SendMessageW(hwnd, WM_EXITSIZEMOVE, 0, 0);
            assert_eq!(GetWindowLongPtrW(hwnd, GWL_EXSTYLE), style);
            ui.check_free_tracks();
            button(APPS_MODE);
            if motion::enabled() {
                assert!(!ui.disk.scope.settled_at(1));
            }
            ui.finish_map_motion();
            SendMessageW(hwnd, WM_TIMER, SCOPE_TIMER, 0);
            assert!(ui.disk.scope.settled_at(1));
            assert_ne!(IsWindowVisible(map), 0);
            ui.check_disk_alignment(hwnd);
            let combo = ui.control(DRIVE_SELECT);
            let popup = combo_list(combo).unwrap();
            // Sample the real DC before WM_PAINT can overwrite a native focus flash.
            let check_combo_focus = |control: HWND| {
                UpdateWindow(control);
                let sample = || {
                    let dc = GetDC(control);
                    let color = GetPixel(dc, scale(9, ui.dpi.get()), scale(18, ui.dpi.get()));
                    ReleaseDC(control, dc);
                    color
                };
                let surface = sample();
                assert_ne!(surface, CLR_INVALID);
                SetFocus(control);
                assert_eq!(GetFocus(), control);
                assert_eq!(sample(), surface);
                SetFocus(hwnd);
                assert_eq!(sample(), surface);
            };
            check_combo_focus(combo);
            assert_eq!(
                SendMessageW(combo, CB_GETITEMHEIGHT, 0, 0) as i32,
                scale(disk::DRIVE_HEIGHT, ui.dpi.get())
            );
            let before_open = Instant::now();
            SendMessageW(combo, CB_SHOWDROPDOWN, 1, 0);
            UpdateWindow(popup);
            let initial = before_open.elapsed();
            let painting = Instant::now();
            for _ in 0..12 {
                SendMessageW(popup, WM_TIMER, dropdown::TIMER, 0);
            }
            eprintln!(
                "Open {initial:?}, mean popup frame {:?}",
                painting.elapsed() / 12
            );
            let (opened, alpha, _) = dropdown::status(popup);
            assert!(opened && alpha > 0, "dropdown alpha {alpha}");
            if motion::enabled() {
                assert!(alpha < 255);
                std::thread::sleep(Duration::from_millis(80));
                SendMessageW(popup, WM_TIMER, dropdown::TIMER, 0);
                let mid = dropdown::status(popup).1;
                assert!(alpha < mid && mid < 255);
            }
            std::thread::sleep(Duration::from_millis(225));
            SendMessageW(popup, PAINT_POPUP_RIM, 0, 0);
            assert_eq!(dropdown::status(popup).1, 255);
            SendMessageW(combo, CB_SHOWDROPDOWN, 0, 0);
            let (opened, _, closing) = dropdown::status(popup);
            assert!(!opened);
            assert_eq!(IsWindowVisible(popup), 0);
            assert_eq!(SendMessageW(combo, CB_GETDROPPEDSTATE, 0, 0), 0);
            assert_ne!(GetCapture(), popup);
            assert!(GetPropW(combo, HOVER_PROPERTY).is_null());
            if motion::enabled() {
                assert_ne!(IsWindowVisible(closing), 0);
                let full = dropdown::visible_height(closing);
                std::thread::sleep(Duration::from_millis(58));
                SendMessageW(closing, WM_TIMER, dropdown::TIMER, 0);
                assert_ne!(IsWindowVisible(closing), 0);
                assert!((1..full).contains(&dropdown::visible_height(closing)));
            }
            SetFocus(combo);
            let sample_closed_combo = || {
                let dc = CreateCompatibleDC(null_mut());
                let bitmap = CreateBitmap(500, 160, 1, 32, null());
                let old = SelectObject(dc, bitmap);
                SendMessageW(combo, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
                let value = GetPixel(dc, scale(70, ui.dpi.get()), scale(5, ui.dpi.get()));
                SelectObject(dc, old);
                DeleteObject(bitmap);
                DeleteDC(dc);
                value
            };
            sample_closed_combo();
            std::thread::sleep(motion::DURATION);
            assert_eq!(sample_closed_combo(), FIELD);
            if motion::enabled() {
                SendMessageW(closing, WM_TIMER, dropdown::TIMER, 0);
                assert_eq!(IsWindow(closing), 0);
            }
            SendMessageW(combo, CB_SHOWDROPDOWN, 1, 0);
            assert_ne!(IsWindowVisible(popup), 0);
            assert_ne!(SendMessageW(combo, CB_GETDROPPEDSTATE, 0, 0), 0);
            SendMessageW(combo, WM_KEYDOWN, VK_ESCAPE as usize, 0);
            assert_eq!(IsWindowVisible(popup), 0);
            let interrupted = dropdown::status(popup).2;
            if motion::enabled() {
                assert_ne!(IsWindowVisible(interrupted), 0);
            }
            SendMessageW(combo, CB_SHOWDROPDOWN, 1, 0);
            assert_eq!(IsWindow(interrupted), 0);
            SendMessageW(combo, WM_KEYDOWN, VK_RETURN as usize, 0);
            assert_eq!(IsWindowVisible(popup), 0);
            if motion::enabled() {
                assert_ne!(IsWindowVisible(dropdown::status(popup).2), 0);
            }
            assert_eq!(ui.combo_index(DRIVE_SELECT), Some(0));
            assert_eq!(ui.visible_programs.borrow().len(), 2);
            assert_eq!(ui.program_summary(), "2 程序 / 45 B");
            ui.test_disk_hover();
            let notify_click = |id| {
                let mut rc = RECT::default();
                GetWindowRect(ui.control(id), &mut rc);
                let mut point = POINT {
                    x: (rc.left + rc.right) / 2,
                    y: (rc.top + rc.bottom) / 2,
                };
                ScreenToClient(hwnd, &mut point);
                SendMessageW(
                    hwnd,
                    WM_PARENTNOTIFY,
                    WM_LBUTTONDOWN as usize,
                    pack_point(point),
                );
            };
            let hit_tile = |index: usize| {
                InvalidateRect(map, null(), 0);
                UpdateWindow(map);
                let (_, r) = ui
                    .disk
                    .areas
                    .borrow()
                    .iter()
                    .find(|(row, _)| *row == index)
                    .copied()
                    .unwrap();
                let location = pack_point(POINT {
                    x: (r.left + r.right) / 2,
                    y: (r.top + r.bottom) / 2,
                });
                SendMessageW(map, WM_MOUSEMOVE, 0, location);
                assert_eq!(ui.disk.hot.get(), Some(index));
                SendMessageW(map, WM_LBUTTONDOWN, 0, location);
                SendMessageW(map, WM_LBUTTONUP, 0, location);
                assert_eq!(ui.selected(PROGRAMS), Some(index));
            };
            ui.clear_selection(hwnd);
            assert!(ui.selected_program().is_none());
            let check_menu = |index| {
                UpdateWindow(map);
                let tile = ui
                    .disk
                    .areas
                    .borrow()
                    .iter()
                    .find(|(row, _)| *row == index)
                    .unwrap()
                    .1;
                menu::test_folder_menu(map, tile)
            };
            menu::test_deletion_options(&ui, hwnd);
            ui.test_file_results(hwnd);
            ShowWindow(hwnd, SW_MAXIMIZE);
            UpdateWindow(hwnd);
            assert_ne!(IsZoomed(hwnd), 0);
            ui.check_disk_alignment(hwnd);
            assert_eq!(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_CAPTION, 0);
            ShowWindow(hwnd, SW_RESTORE);
            UpdateWindow(hwnd);
            button(FILES_MODE);
            ui.finish_map_motion();
            assert!(ui.files.active.get());
            assert!(!ui.files.running());
            ui.check_disk_alignment(hwnd);
            assert_eq!(IsWindowVisible(ui.control(PROGRAMS)), 0);
            assert_ne!(IsWindowVisible(ui.control(FILE_LIST)), 0);
            assert_eq!(check_menu(0), Some(false));
            assert!(check_menu(1).is_some());
            ui.test_file_map();
            ui.test_overview(hwnd);
            button(APPS_MODE);
            ui.finish_map_motion();
            assert!(!ui.files.active.get());
            assert_ne!(IsWindowVisible(map), 0);
            hit_tile(1);
            assert_eq!(ui.selected_program().unwrap().name, "Beta");
            notify_click(STANDARD);
            assert_eq!(ui.selected_program().unwrap().name, "Beta");
            assert_ne!(
                SendMessageW(ui.control(STANDARD), WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS,
                0
            );
            click(layout.left() + 100, layout.footer() + 10);
            assert!(ui.selected_program().is_none());
            assert_eq!(IsWindowEnabled(ui.control(STANDARD)), 0);
            hit_tile(1);
            notify_click(TRACK);
            assert!(ui.selected_program().is_none());
            hit_tile(1);
            assert_eq!(IsWindowEnabled(ui.control(FORCE)), 0);
            assert_eq!(window_text(ui.control(STANDARD)), "打开文件夹");
            check_menu(1);
            hit_tile(0);
            assert_eq!(ui.disk.areas.borrow().len(), 2);
            check_menu(0);
            button(FILES_MODE);
            ui.finish_map_motion();
            assert!(ui.files.active.get());
            assert_eq!(ui.files.tiles.borrow().len(), 2);
            assert!(
                !ui.files.running(),
                "cached drive must not rescan on view switches"
            );
            check_menu(1);
            assert_eq!(IsWindowVisible(ui.control(PROGRAMS)), 0);
            button(APPS_MODE);
            assert!(!ui.files.active.get());
            assert_ne!(IsWindowVisible(ui.control(PROGRAMS)), 0);
            assert_eq!(IsWindowVisible(ui.control(FILE_LIST)), 0);
            button(FILES_MODE);
            button(APPS_MODE);
            SendMessageW(ui.control(DRIVE_SELECT), CB_SETCURSEL, 1, 0);
            ui.command(hwnd, DRIVE_SELECT, CBN_SELCHANGE);
            assert_eq!(
                ui.selected_program().map(|app| app.name).as_deref(),
                Some("Third"),
                "cleared={} scope={} selected={:?} visible={:?}",
                ui.cleared.get(),
                ui.files.active.get(),
                ui.selected(PROGRAMS),
                ui.visible_programs.borrow()
            );
            assert_eq!(ui.program_summary(), "1 程序 / 50 B");
            SetWindowPos(
                hwnd,
                null_mut(),
                0,
                0,
                scale(MIN_WIDTH, ui.dpi.get()),
                scale(MIN_HEIGHT, ui.dpi.get()),
                SWP_NOMOVE | SWP_NOZORDER,
            );
            check_gutters();
            ui.check_disk_alignment(hwnd);
            hit_tile(0);
            assert_eq!(ui.disk.areas.borrow().len(), 1);
            button(LIST_MODE);
            assert_eq!(ui.visible_programs.borrow().len(), 4);
            assert_eq!(IsWindowVisible(map), 0);
            assert!(ui.disk.scope.settled_at(0));
            button(DISK_MODE);
            assert!(ui.disk.scope.settled_at(0));
            button(FILES_MODE);
            button(LIST_MODE);
            button(DISK_MODE);
            SendMessageW(hwnd, WM_TIMER, SCOPE_TIMER, 0);
            assert!(ui.disk.all.get() && ui.disk.scope.settled_at(0));
            button(LIST_MODE);
            ui.switch_page(hwnd, STARTUP);
            // The menu pumps messages. Keep a late system report from replacing
            // the sample rows while the test is selecting a command.
            ui.refresh.take();
            ui.next_refresh
                .set(Instant::now() + Duration::from_secs(60));
            ui.update_startup(hwnd, Ok(startup::fixture()));
            UpdateWindow(hwnd);
            let list = ui.control(START_LIST);
            assert_ne!(IsWindowVisible(list), 0);
            assert_eq!(IsWindowVisible(ui.control(PROGRAMS)), 0);
            let row_height = SendMessageW(list, LB_GETITEMHEIGHT, 0, 0) as i32;
            let mut viewport = RECT::default();
            GetClientRect(list, &mut viewport);
            let offset = (row_height * 3 / 4 - viewport.bottom).rem_euclid(row_height);
            SendMessageW(list, scroll::SEEK, 0, offset as isize);
            let bottom = POINT {
                x: scale(14, ui.dpi.get()),
                y: viewport.bottom - 1,
            };
            let partial = SendMessageW(list, LB_ITEMFROMPOINT, 0, pack_point(bottom)) as usize;
            assert_eq!(partial, ((bottom.y + offset) / row_height) as usize);
            let mut clipped = RECT::default();
            SendMessageW(
                list,
                LB_GETITEMRECT,
                partial,
                (&mut clipped as *mut RECT) as isize,
            );
            assert!(clipped.top < viewport.bottom && clipped.bottom > viewport.bottom);
            let dc = CreateCompatibleDC(null_mut());
            let bitmap = CreateBitmap(viewport.right, viewport.bottom, 1, 32, null());
            let old = SelectObject(dc, bitmap);
            SendMessageW(list, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
            let checkbox = GetPixel(dc, scale(12, ui.dpi.get()), clipped.top + row_height / 2);
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            assert_ne!(checkbox, PANEL, "partial row did not render");
            // Drive the real context menu on the partial row using a fixture.
            unsafe extern "system" fn choose_first(owner: HWND, _: u32, id: usize, _: u32) {
                KillTimer(owner, id);
                let popup = GetCapture();
                if !popup.is_null() && GetWindow(popup, GW_OWNER) == owner {
                    SendMessageW(popup, WM_MOUSEMOVE, 0, pack_point(POINT { x: 10, y: 10 }));
                    SendMessageW(popup, WM_LBUTTONUP, 0, pack_point(POINT { x: 10, y: 10 }));
                }
            }
            assert_ne!(SetTimer(hwnd, 0x911, 55, Some(choose_first)), 0);
            SendMessageW(
                list,
                WM_RBUTTONUP,
                0,
                pack_point(POINT {
                    x: viewport.right / 2,
                    y: viewport.bottom - 1,
                }),
            );
            assert_eq!(ui.selected(START_LIST), Some(partial));
            assert_eq!(
                ui.startup.pending.take(),
                Some((format!("fixture-{partial}"), false))
            );
            let track = ui.control(START_SCROLL);
            let thumb = ScrollMetrics::read(track, list).unwrap();
            let grip = thumb.thumb_top() + 1;
            let point = |y| pack_point(POINT { x: 5, y });
            SendMessageW(track, WM_LBUTTONDOWN, 0, point(grip));
            SendMessageW(track, WM_MOUSEMOVE, 0, point(grip + 1));
            let moved = SendMessageW(list, scroll::POSITION, 0, 0);
            assert!(moved != offset as isize && moved % row_height as isize != 0);
            SendMessageW(track, WM_MOUSEMOVE, 0, point(viewport.bottom));
            SendMessageW(track, WM_LBUTTONUP, 0, point(viewport.bottom));
            assert_eq!(
                SendMessageW(list, scroll::POSITION, 0, 0),
                (row_height * 38 - viewport.bottom) as isize
            );
            SendMessageW(list, scroll::SEEK, 0, 0);
            let dc = CreateCompatibleDC(null_mut());
            let bitmap = CreateBitmap(viewport.right, viewport.bottom, 1, 32, null());
            let old = SelectObject(dc, bitmap);
            let sample = |row: i32| {
                SendMessageW(list, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
                GetPixel(
                    dc,
                    scale(13, ui.dpi.get()),
                    row * row_height + scale(14, ui.dpi.get()),
                )
            };
            assert_eq!(sample(0), PRIMARY);
            assert_eq!(sample(1), gray(55));
            assert_eq!(sample(2), gray(80));
            let box_pt = pack_point(POINT {
                x: scale(14, ui.dpi.get()),
                y: scale(18, ui.dpi.get()),
            });
            SendMessageW(list, WM_MOUSEMOVE, 0, box_pt);
            SendMessageW(list, WM_LBUTTONDOWN, 0, box_pt);
            SendMessageW(list, WM_LBUTTONUP, 0, box_pt);
            assert_eq!(
                ui.startup.pending.borrow().as_ref(),
                Some(&("fixture-0".to_owned(), false))
            );
            let settle = || {
                std::thread::sleep(motion::DURATION);
                SendMessageW(list, WM_TIMER, motion::TICK, 0);
            };
            if motion::enabled() {
                assert_eq!(sample(0), PRIMARY);
                settle();
            }
            assert_eq!(sample(0), gray(80));
            ui.finish_startup(hwnd, Err("fixture rollback".into()));
            assert_eq!(
                ui.pending_alerts.borrow_mut().pop_front().unwrap(),
                "fixture rollback"
            );
            let mut alert = MSG::default();
            PeekMessageW(&mut alert, hwnd, SHOW_ALERT, SHOW_ALERT, PM_REMOVE);
            if motion::enabled() {
                assert_eq!(sample(0), gray(80));
                settle();
            }
            assert_eq!(sample(0), PRIMARY);
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            SendMessageW(list, LB_SETCURSEL, 1, 0);
            SendMessageW(list, WM_KEYDOWN, VK_SPACE as usize, 0);
            assert!(ui.startup.pending.borrow().is_none());
            SendMessageW(list, LB_SETCURSEL, 2, 0);
            SendMessageW(list, WM_KEYDOWN, VK_SPACE as usize, 0);
            assert_eq!(
                ui.startup.pending.take(),
                Some(("fixture-2".to_owned(), true))
            );
            SendMessageW(list, WM_MOUSEWHEEL, ((-120i32) << 16) as usize, 0);
            std::thread::sleep(Duration::from_millis(195));
            SendMessageW(list, WM_TIMER, scroll::TICK, 0);
            assert_eq!(SendMessageW(list, LB_GETTOPINDEX, 0, 0), 3);
            button(START_INVALID);
            assert_eq!(SendMessageW(list, LB_GETCOUNT, 0, 0), 2);
            assert_ne!(IsWindowEnabled(ui.control(START_CLEAN)), 0);
            SetWindowTextW(ui.control(START_QUERY), wide("no results").as_ptr());
            assert_eq!(IsWindowEnabled(ui.control(START_DELETE)), 0);
            SetWindowPos(
                hwnd,
                null_mut(),
                0,
                0,
                client.right,
                client.bottom,
                SWP_NOMOVE | SWP_NOZORDER,
            );
            for page in [SETTINGS, PRIVACY_TAB, UNINSTALL] {
                ui.switch_page(hwnd, page);
                UpdateWindow(hwnd);
                assert_eq!(popup_motion::page_active(hwnd), motion::enabled());
                if page == SETTINGS {
                    let days = ui.control(DAYS);
                    EnableWindow(ui.control(UPDATE_UNIT), 1);
                    check_combo_focus(ui.control(UPDATE_UNIT));
                    EnableWindow(days, 1);
                    click(layout.days_x() + 2, DURATION_Y + 12);
                    assert_eq!(GetFocus(), days);
                    click(layout.days_x() - 15, DURATION_Y + 12);
                    assert_eq!(GetFocus(), hwnd);
                    assert_eq!(window_text(days), "7");
                }
            }
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline && popup_motion::page_active(hwnd) {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, null_mut(), WM_TIMER, WM_TIMER, PM_REMOVE) != 0 {
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!popup_motion::page_active(hwnd));
            ShowWindow(hwnd, SW_HIDE);
            assert_eq!(IsWindowVisible(shadow), 0);
            DestroyWindow(hwnd);
            assert_eq!(IsWindow(shadow), 0);
        }
    }

    #[test]
    fn native_controls_keep_scroll_and_selection_across_refresh_and_resize() {
        let _graphics = GraphicsLibrary::start();
        let (hwnd, ui) = create_main_window().unwrap();
        assert_eq!(ui.page.get(), UNINSTALL);
        assert!(ui.refresh.borrow().is_some());
        let list = ui.control(PROGRAMS);
        let items = (0..80).map(|i| format!("App {i}")).collect::<Vec<_>>();
        unsafe {
            let shown = |id| GetWindowLongPtrW(ui.control(id), GWL_STYLE) as u32 & WS_VISIBLE != 0;
            assert!(shown(PROGRAMS) && !shown(DAYS));
            let button = ui.control(TRACK);
            let mut bounds = RECT::default();
            GetClientRect(button, &mut bounds);
            let dc = CreateCompatibleDC(null_mut());
            let bitmap = CreateBitmap(bounds.right, bounds.bottom, 1, 32, null());
            let old = SelectObject(dc, bitmap);
            let sample = || {
                SendMessageW(button, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
                assert_eq!(GetPixel(dc, 0, 0), CANVAS);
                GetPixel(dc, scale(12, ui.dpi.get()), bounds.bottom / 2)
            };
            assert_eq!(sample(), PRIMARY);
            SetPropW(button, HOVER_PROPERTY, 1usize as HANDLE);
            let settle = || {
                std::thread::sleep(motion::DURATION);
                SendMessageW(button, WM_TIMER, motion::TICK, 0);
            };
            if motion::enabled() {
                assert_eq!(sample(), PRIMARY);
                settle();
            }
            assert_eq!(sample(), gray(255));
            SendMessageW(button, BM_SETSTATE, 1, 0);
            assert_eq!(sample(), gray(198));
            SendMessageW(button, BM_SETSTATE, 0, 0);
            RemovePropW(button, HOVER_PROPERTY);
            if motion::enabled() {
                assert_eq!(sample(), gray(198));
                settle();
            }
            assert_eq!(sample(), PRIMARY);
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            ui.replace_list(PROGRAMS, &items, None);
            SendMessageW(list, LB_SETCURSEL, 24, 0);
            SendMessageW(list, LB_SETTOPINDEX, 22, 0);
            ui.replace_list(PROGRAMS, &items, Some(24));
            assert_eq!(ui.selected(PROGRAMS), Some(24));
            assert_eq!(SendMessageW(list, LB_GETTOPINDEX, 0, 0), 22);
            ui.command(hwnd, SETTINGS, 0);
            ui.replace_list(PROGRAMS, &items, Some(24));
            assert!(!shown(PROGRAMS) && shown(DAYS));
            ui.command(hwnd, UPDATES_GROUP, 0);
            assert!(!shown(DAYS));
            ui.command(hwnd, UPDATES_GROUP, 0);
            ui.command(hwnd, TOOL_TREE, 0);
            assert_eq!(ui.bounds.get().sidebar, RAIL);
            for dpi in [96, 120, 144, 192] {
                ui.dpi.set(dpi);
                let bounds = outer_rect(dpi, MIN_WIDTH, MIN_HEIGHT);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    0,
                    0,
                    bounds.right - bounds.left,
                    bounds.bottom - bounds.top,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                ui.layout(hwnd);
                let mut field = RECT::default();
                let mut unit = RECT::default();
                GetWindowRect(ui.control(DAYS), &mut field);
                GetWindowRect(ui.control(UPDATE_UNIT), &mut unit);
                assert!(field.right < unit.left && field.left < field.right);
                assert!(shown(DAYS) && shown(UPDATE_UNIT));
                let dc = CreateCompatibleDC(null_mut());
                let bitmap = CreateBitmap(bounds.right, bounds.bottom, 1, 32, null());
                let previous = SelectObject(dc, bitmap);
                let paint = Paint { dc, dpi };
                ui.paint_settings(&paint);
                let x = ui.bounds.get().days_x();
                for edge in [x + 3, x + DAYS_WIDTH - 3] {
                    assert_eq!(
                        GetPixel(dc, paint.px(edge), paint.px(DURATION_Y + 3)),
                        PANEL
                    );
                    assert_ne!(
                        GetPixel(
                            dc,
                            paint.px(edge),
                            paint.px(DURATION_Y + CONTROL_HEIGHT / 2)
                        ),
                        PANEL
                    );
                }
                SelectObject(dc, previous);
                DeleteObject(bitmap);
                DeleteDC(dc);
            }
            DestroyWindow(hwnd);
        }
    }

    #[test]
    fn action_icons_and_labels_fit_at_common_dpi() {
        let _com = system::shell_apartment().unwrap();
        let _graphics = GraphicsLibrary::start();
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let bitmap = CreateBitmap(400, 80, 1, 32, null());
            let old = SelectObject(dc, bitmap);
            for dpi in [96, 120, 144, 168, 192] {
                let paint = Paint { dc, dpi };
                for (width, label, glyph, point) in [
                    (ACTION_WIDTH, "常规卸载", uninstall_glyph(STANDARD), 13),
                    (ACTION_WIDTH, "打开文件夹", Glyph::Folder, 13),
                    (ACTION_WIDTH, "强制卸载", uninstall_glyph(FORCE), 13),
                    (TRACK_WIDTH, "完成安装并保存跟踪", Glyph::Check, 13),
                    (UPDATE_WIDTH, "由现有策略管理", Glyph::Clock, 13),
                    (ACTION_WIDTH, "恢复更新", Glyph::Resume, 13),
                    (ACTION_WIDTH, "退出账户", Glyph::SignOut, 13),
                    (92, "取消", Glyph::Close, 13),
                    (68, "退出", Glyph::SignOut, 12),
                ] {
                    let bounds = paint.bounds(0, 0, width, CONTROL_HEIGHT);
                    fill(dc, bounds, BG);
                    paint.action_label(bounds, label, glyph, point, TEXT);
                    let occupied = |x| (0..bounds.bottom).any(|y| GetPixel(dc, x, y) != BG);
                    let left = (0..bounds.right).find(|&x| occupied(x)).unwrap();
                    let right = (0..bounds.right).rev().find(|&x| occupied(x)).unwrap();
                    let pad = bounds.right - right - 1;
                    assert!(
                        left >= paint.px(5) && pad >= paint.px(5),
                        "{label} {dpi}: {left} {pad}"
                    );
                    assert!(
                        (left - pad).abs() <= paint.px(5),
                        "{label} {dpi}: {left} {pad}"
                    );
                }
                for (name, glyph, size) in [
                    ("搜索", Glyph::Search, ACTION_ICON),
                    ("列表", Glyph::List, ACTION_ICON),
                    ("详情", Glyph::Treemap, ACTION_ICON),
                    ("软件", Glyph::Programs, ACTION_ICON),
                    ("文件", Glyph::Document, ACTION_ICON),
                    ("常规卸载", uninstall_glyph(STANDARD), ACTION_ICON),
                    ("强制卸载", uninstall_glyph(FORCE), ACTION_ICON),
                    ("跟踪安装", Glyph::Track, ACTION_ICON),
                    ("软件卸载", Glyph::Programs, NAV_ICON_SIZE),
                    ("切换侧边栏", Glyph::Sidebar, NAV_TOGGLE_ICON),
                    ("自启动项", Glyph::Startup, NAV_ICON_SIZE),
                    ("系统设置", Glyph::Settings, NAV_ICON_SIZE),
                    ("隐私与账户", Glyph::Privacy, NAV_ICON_SIZE),
                    ("Windows", Glyph::Display, 22),
                ] {
                    let side = paint.px(size);
                    fill(dc, rect(0, 0, side, side), BG);
                    visuals::glyph(dc, 0, 0, side, TEXT, glyph);
                    let mut ink = rect(side, side, 0, 0);
                    for y in 0..side {
                        for x in 0..side {
                            if GetPixel(dc, x, y) != BG {
                                ink.left = ink.left.min(x);
                                ink.top = ink.top.min(y);
                                ink.right = ink.right.max(x + 1);
                                ink.bottom = ink.bottom.max(y + 1);
                            }
                        }
                    }
                    // The navigation glyphs scale from the same 24-unit canvas.
                    let minimum = if size == NAV_ICON_SIZE {
                        side * 3 / 4
                    } else {
                        paint.px(size - 6)
                    };
                    assert!(
                        ink.right - ink.left >= minimum && ink.bottom - ink.top >= minimum,
                        "{name} {dpi} ink {}x{} / {side}",
                        ink.right - ink.left,
                        ink.bottom - ink.top
                    );
                    assert!(
                        (ink.left + ink.right - side).abs() <= 1
                            && (ink.top + ink.bottom - side).abs() <= 1,
                        "{name} {dpi}"
                    );
                }
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
        }
    }

    #[test]
    fn nav_slide_is_one_square_across_row_boundaries() {
        for dpi in [96, 120, 144, 168, 192] {
            let p = Paint {
                dc: null_mut(),
                dpi,
            };
            for sidebar in RAIL..=SIDEBAR {
                for height in [MIN_HEIGHT, HEIGHT] {
                    let layout = Layout::with_sidebar(WIDTH, height, sidebar);
                    for pos in [0., 0.5, 1.5, 2.25, 3.] {
                        let mut previous = None;
                        for index in 0..NAV_TABS.len() {
                            let (x, y, w, h) = layout.nav(index as i32 + 1);
                            let row = p.bounds(x, y, w, h);
                            let bounds = rect(0, 0, row.right - row.left, row.bottom - row.top);
                            let square = p.nav_square(layout, index, bounds, pos);
                            let side = square.right - square.left;
                            assert_eq!(side, square.bottom - square.top);
                            assert!(square.left >= 0 && square.right <= bounds.right);
                            let global = (row.left + square.left, row.top + square.top, side);
                            if let Some(last) = previous {
                                assert_eq!(global, last);
                            }
                            previous = Some(global);
                            if pos == index as f32 {
                                assert!(square.top > 0 && square.bottom < bounds.bottom);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn sidebar_toggle_tracks_center_at_fixed_height_throughout_animation() {
        for sidebar in RAIL..=SIDEBAR {
            let layout = Layout::with_sidebar(MIN_WIDTH, MIN_HEIGHT, sidebar);
            let (x, y, w, h) = layout.nav(0);
            assert_eq!(
                (y, w, h),
                (NAV_HEADER + NAV_LABEL_HEIGHT, NAV_TOGGLE, NAV_TOGGLE)
            );
            assert!((2 * x + w - sidebar).abs() <= 1);
            assert!(y + h <= layout.nav(1).1);
        }
    }

    #[test]
    fn all_pages_fit_the_minimum_window() {
        for compact in [false, true] {
            let layout = Layout::new(MIN_WIDTH, MIN_HEIGHT, compact);
            assert_eq!(layout.right(), MIN_WIDTH - GUTTER);
            assert_eq!(layout.bottom(), MIN_HEIGHT - GUTTER);
            assert!(layout.nav(1).0 >= GUTTER);
            let mut bottom = NAV_HEADER + layout.label_height();
            for i in 0..=NAV_TABS.len() as i32 {
                let (x, y, width, height) = layout.nav(i);
                assert!(y >= bottom);
                assert_eq!(2 * x + width, layout.sidebar);
                if i > 0 {
                    assert!(height >= NAV_ICON_SIZE + layout.label_height() + 8);
                }
                bottom = y + height;
            }
            assert!(bottom + 8 <= layout.bottom() - NAV_FOOTER);
            assert!(layout.days_x() >= layout.left() + PAD + 200);
            assert!(ACTION_Y + CONTROL_HEIGHT + PAD <= layout.bottom());
            assert!(
                layout.footer() - DETAILS_HEIGHT - UNINSTALL_TABLE_Y - 2 * LIST_PAD
                    >= 3 * PROGRAM_ROW_HEIGHT
            );
            assert!(
                layout.bottom() - PROFILE_LIST_Y - 2 * PROFILE_LIST_PADDING
                    >= 3 * PROFILE_ROW_HEIGHT
            );
        }
    }

    #[test]
    fn navigation_targets_match_the_selected_page_and_disclosures() {
        assert_eq!(NAV_TABS, [UNINSTALL, STARTUP, SETTINGS, PRIVACY_TAB]);
        assert_eq!(
            nav_target(NAV_TABS[0], false, false),
            [1.0, 0.0, 0.0, 0.0, 0.0, 0.0]
        );
        assert_eq!(
            nav_target(PRIVACY_TAB, true, false),
            [0.0, 0.0, 0.0, 1.0, 1.0, 0.0]
        );
        assert_eq!(blend(BG, SELECTION, 0.0), BG);
        assert_eq!(blend(BG, SELECTION, 1.0), SELECTION);
    }

    #[test]
    fn buffered_popup_option_survives_nonzero_item_origin() {
        let _graphics = GraphicsLibrary::start();
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let bitmap = CreateBitmap(64, 64, 1, 32, null());
            assert!(!dc.is_null() && !bitmap.is_null());
            let previous = SelectObject(dc, bitmap);
            fill(dc, rect(0, 0, 64, 64), BG);
            paint_buffered_rect(dc, rect(4, 12, 60, 43), |memory, bounds| {
                Paint {
                    dc: memory,
                    dpi: 96,
                }
                .popup_option(
                    null_mut(),
                    0,
                    bounds,
                    "",
                    TEXT,
                    true,
                    OptionIcon::Check(false),
                );
            });
            let pixels = [
                GetPixel(dc, 4, 12),
                GetPixel(dc, 24, 27),
                GetPixel(dc, 24, 11),
                GetPixel(dc, 24, 43),
            ];
            SelectObject(dc, previous);
            DeleteObject(bitmap);
            DeleteDC(dc);
            assert_eq!(pixels, [FIELD, gray(69), BG, BG]);
        }
    }
}
