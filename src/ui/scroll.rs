use super::*;

pub(super) const POSITION: u32 = WM_APP + 20;
pub(super) const SEEK: u32 = WM_APP + 21;
pub(super) const TICK: usize = 0x812;
const DURATION: Duration = Duration::from_millis(175);

#[derive(Clone, Copy)]
struct Glide {
    start: Instant,
    from: i32,
    to: i32,
}
impl Glide {
    fn position(self, t: f32) -> i32 {
        self.to - ((self.to - self.from) as f32 * (1. - t.clamp(0., 1.)).powi(3)).round() as i32
    }
}

#[derive(Default)]
pub(super) struct View {
    offset: Cell<i32>,
    glide: Cell<Option<Glide>>,
}

struct List<'a> {
    ui: &'a Ui,
    id: usize,
    hwnd: HWND,
    track: HWND,
    view: &'a View,
    bounds: RECT,
    count: i32,
    height: i32,
}

impl List<'_> {
    fn limit(&self) -> i32 {
        (self.count.saturating_mul(self.height) - self.bounds.bottom).max(0)
    }
    fn row(&self, index: i32) -> RECT {
        let y = index * self.height - self.view.offset.get();
        rect(0, y, self.bounds.right, y + self.height)
    }
    fn hit(&self, p: POINT) -> Option<usize> {
        if p.x < 0 || p.x >= self.bounds.right || p.y < 0 || p.y >= self.bounds.bottom {
            return None;
        }
        let index = (p.y + self.view.offset.get()) / self.height;
        (index < self.count).then_some(index as usize)
    }
    unsafe fn stop(&self) {
        if self.view.glide.take().is_some() {
            KillTimer(self.hwnd, TICK);
        }
    }
    unsafe fn move_to(&self, y: i32) {
        let offset = y.clamp(0, self.limit());
        if self.view.offset.replace(offset) != offset {
            let mut point = POINT::default();
            let inside = GetCursorPos(&mut point) != 0
                && WindowFromPoint(point) == self.hwnd
                && ScreenToClient(self.hwnd, &mut point) != 0;
            update_hot_row(self.hwnd, inside.then_some(point));
            InvalidateRect(self.hwnd, null(), 0);
            InvalidateRect(self.track, null(), 0);
        }
    }
    unsafe fn wheel(&self, delta: i32) {
        let previous = self.view.glide.get();
        // High-resolution wheels can send events faster than our timer. Sample
        // the ongoing glide before retargeting and keep its timer running.
        if let Some(g) = previous {
            self.move_to(g.position(g.start.elapsed().as_secs_f32() / DURATION.as_secs_f32()));
        }
        let from = self.view.offset.get();
        let base = previous.map_or(from, |g| {
            if (g.to - from).signum() == delta.signum() {
                g.to
            } else {
                from
            }
        });
        let to = base.saturating_add(delta).clamp(0, self.limit());
        if from != to
            && motion::enabled()
            && IsWindowVisible(self.hwnd) != 0
            && (previous.is_some() || SetTimer(self.hwnd, TICK, 15, None) != 0)
        {
            self.view.glide.set(Some(Glide {
                from,
                to,
                start: Instant::now(),
            }));
        } else {
            self.stop();
            self.move_to(to);
        }
    }
    unsafe fn reveal(&self, all: bool) {
        if let Some(index) = self.ui.selected(self.id) {
            let row = self.row(index as i32);
            let bottom = self.bounds.bottom;
            let shift = if row.top < 0 && (all || row.bottom <= 0) {
                row.top
            } else if row.bottom > bottom && (all || row.top >= bottom) {
                row.bottom - bottom
            } else {
                0
            };
            if shift != 0 {
                self.stop();
                self.move_to(self.view.offset.get() + shift);
            }
        }
        InvalidateRect(self.hwnd, null(), 0);
    }

    // Keep native selection and keyboard navigation. Draw one clipped viewport
    // so partial first and last rows use the same coordinates as hit testing.
    unsafe fn paint(&self, dc: HDC) {
        paint_buffered(self.hwnd, dc, |dc, b| {
            fill(dc, b, PANEL);
            let selected = self.ui.selected(self.id);
            for index in self.view.offset.get() / self.height..self.count {
                let row = self.row(index);
                if row.top >= b.bottom {
                    break;
                }
                let saved = SaveDC(dc);
                IntersectClipRect(dc, 0, row.top, b.right, row.bottom);
                OffsetViewportOrgEx(dc, 0, row.top, null_mut());
                self.ui.draw_control(
                    self.id,
                    &DRAWITEMSTRUCT {
                        CtlType: ODT_LISTBOX,
                        CtlID: (self.id + 1) as u32,
                        itemID: index as u32,
                        itemState: if selected == Some(index as usize) {
                            ODS_SELECTED
                        } else {
                            0
                        } | if matches!(self.id, PROGRAMS | FILE_LIST)
                            && self.ui.disk.active.get()
                            && self.ui.disk.hot.get() == Some(index as usize)
                        {
                            ODS_HOTLIGHT
                        } else {
                            0
                        },
                        hwndItem: self.hwnd,
                        hDC: dc,
                        rcItem: rect(0, 0, b.right, self.height),
                        ..Default::default()
                    },
                );
                RestoreDC(dc, saved);
            }
        });
    }
}

// Native list controls expose row offsets only. All page lists share
// the same pixel position for drawing, the thumb, hover, clicks and menus.
pub(super) unsafe extern "system" fn list_proc(
    hwnd: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    let ui = &*(data as *const Ui);
    let id = (GetDlgCtrlID(hwnd) - 1) as usize;
    let (index, bar) = match id {
        PROGRAMS => (0, PROGRAM_SCROLL),
        FILE_LIST => (3, FILE_SCROLL),
        START_LIST => (1, START_SCROLL),
        _ => (2, PROFILE_SCROLL),
    };
    let view = &ui.lists[index];
    let track = ui.control(bar);
    match message {
        POSITION => return view.offset.get() as isize,
        WM_ERASEBKGND => return 1,
        WM_NCDESTROY => {
            KillTimer(hwnd, TICK);
            RemovePropW(hwnd, HOT_ROW);
            return DefSubclassProc(hwnd, message, w, l);
        }
        WM_TIMER if w == motion::TICK => return DefSubclassProc(hwnd, message, w, l),
        WM_SHOWWINDOW if w == 0 => {
            view.glide.set(None);
            KillTimer(hwnd, TICK);
            update_hot_row(hwnd, None);
        }
        LB_RESETCONTENT => {
            view.offset.set(0);
            view.glide.set(None);
            KillTimer(hwnd, TICK);
            update_hot_row(hwnd, None);
            InvalidateRect(track, null(), 0);
        }
        WM_MOUSELEAVE => update_hot_row(hwnd, None),
        WM_MOUSEMOVE => {
            update_hot_row(hwnd, Some(message_point(l)));
            return 0;
        }
        WM_RBUTTONDOWN if id != PROFILES => {
            if view.glide.take().is_some() {
                KillTimer(hwnd, TICK);
            }
            return 0;
        }
        WM_RBUTTONUP if id != PROFILES => {
            let mut point = message_point(l);
            ClientToScreen(hwnd, &mut point);
            return SendMessageW(
                GetParent(hwnd),
                WM_CONTEXTMENU,
                hwnd as usize,
                pack_point(point),
            );
        }
        WM_GETDLGCODE | WM_PAINT | WM_PRINTCLIENT | LB_ITEMFROMPOINT | LB_GETITEMRECT
        | LB_GETTOPINDEX | LB_SETTOPINDEX | LB_SETCURSEL | LB_SETITEMHEIGHT | WM_SIZE
        | WM_KEYDOWN | WM_CHAR | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK
        | WM_MOUSEWHEEL | WM_TIMER | SEEK => {}
        _ => return DefSubclassProc(hwnd, message, w, l),
    }
    let mut bounds = RECT::default();
    GetClientRect(hwnd, &mut bounds);
    let height = SendMessageW(hwnd, LB_GETITEMHEIGHT, 0, 0).max(1) as i32;
    let count = SendMessageW(hwnd, LB_GETCOUNT, 0, 0).max(0) as i32;
    let list = List {
        ui,
        id,
        hwnd,
        track,
        view,
        bounds,
        count,
        height,
    };
    let parent = GetParent(hwnd);
    match message {
        WM_PAINT | WM_PRINTCLIENT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = if message == WM_PAINT {
                BeginPaint(hwnd, &mut ps)
            } else {
                w as HDC
            };
            list.paint(dc);
            if message == WM_PAINT {
                EndPaint(hwnd, &ps);
            }
            return 0;
        }
        LB_GETTOPINDEX => return (view.offset.get() / height) as isize,
        LB_SETTOPINDEX | SEEK => {
            list.stop();
            list.move_to(if message == SEEK {
                l as i32
            } else {
                (w as i32).saturating_mul(height)
            });
            return 0;
        }
        LB_ITEMFROMPOINT => return list.hit(message_point(l)).unwrap_or(1 << 16) as isize,
        LB_GETITEMRECT => {
            if l == 0 || w >= count as usize {
                return LB_ERR as isize;
            }
            *(l as *mut RECT) = list.row(w as i32);
            return 1;
        }
        WM_MOUSEWHEEL => {
            let delta = (w >> 16) as i16 as i32;
            list.wheel((-delta * height * 3) / 120);
            return 0;
        }
        WM_TIMER if w == TICK => {
            if let Some(glide) = view.glide.get() {
                let t = glide.start.elapsed().as_secs_f32() / DURATION.as_secs_f32();
                list.move_to(glide.position(t));
                if t >= 1. {
                    list.stop();
                }
            }
            return 0;
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            list.stop();
            SetFocus(hwnd);
            let p = message_point(l);
            if let Some(row) = list.hit(p) {
                SendMessageW(hwnd, LB_SETCURSEL, row, 0);
                ui.command(parent, id, LBN_SELCHANGE);
                if id == START_LIST && p.x < scale(33, ui.dpi.get()) {
                    if message == WM_LBUTTONDOWN {
                        ui.toggle_startup(parent, row);
                    }
                } else if message == WM_LBUTTONDBLCLK && matches!(id, PROGRAMS | FILE_LIST) {
                    ui.command(parent, id, LBN_DBLCLK);
                }
                if id == PROFILES {
                    SetCapture(hwnd);
                }
            } else {
                ui.clear_selection(parent);
            }
            return 0;
        }
        WM_LBUTTONUP => {
            if id == PROFILES && GetCapture() == hwnd {
                ReleaseCapture();
                let p = message_point(l);
                if let Some(row) = list.hit(p)
                    && ui.selected(id) == Some(row)
                    && PtInRect(&profile_exit_bounds(list.row(row as i32), ui.dpi.get()), p) != 0
                {
                    PostMessageW(parent, BROWSER_ROW_SIGNOUT, row, 0);
                }
            }
            return 0;
        }
        WM_GETDLGCODE if id == PROFILES && w == VK_RETURN as usize => {
            return DLGC_WANTMESSAGE as isize;
        }
        WM_KEYDOWN if id == PROFILES && w == VK_RETURN as usize => {
            if let Some(row) = ui.selected(id) {
                PostMessageW(parent, BROWSER_ROW_SIGNOUT, row, 0);
            }
            return 0;
        }
        WM_KEYDOWN if id == START_LIST && w == VK_SPACE as usize => {
            if l & (1 << 30) == 0
                && let Some(row) = ui.selected(id)
            {
                ui.toggle_startup(parent, row);
            }
            return 0;
        }
        WM_CHAR if id == START_LIST && w == VK_SPACE as usize => return 0,
        _ => {}
    }
    let result = DefSubclassProc(hwnd, message, w, l);
    match message {
        WM_KEYDOWN | WM_CHAR | LB_SETCURSEL => list.reveal(message != LB_SETCURSEL),
        WM_SIZE | LB_SETITEMHEIGHT => {
            list.move_to(view.offset.get());
            InvalidateRect(track, null(), 0);
        }
        _ => {}
    }
    result
}
