use super::*;

pub(super) const TIMER_ID: usize = 0x611;
const OPEN_TIME: Duration = Duration::from_millis(170);
const CLOSE_TIME: Duration = Duration::from_millis(110);
const FRAME_CLASS: *const u16 = windows_sys::core::w!("Stele.PopupTransition");
const PAGE_FRAME: *const u16 = windows_sys::core::w!("Stele.PageFrame");

#[derive(Clone, Copy)]
struct Transition {
    started: Instant,
    from: u8,
    result: Option<i32>,
}

impl Transition {
    fn sample(self, elapsed: Duration) -> (u8, bool) {
        let closing = self.result.is_some();
        let duration = if closing { CLOSE_TIME } else { OPEN_TIME };
        let t = (elapsed.as_secs_f32() / duration.as_secs_f32()).min(1.);
        let from = self.from as f32;
        let opacity = if closing {
            from * (1. - t * t)
        } else {
            255. - (255. - from) * (1. - t).powi(3)
        };
        (opacity.round().max(1.) as u8, t >= 1.)
    }
}

// Keep the real modal window, its child controls and its shadow together.
// No snapshot is needed, and the owner stays disabled until the fade ends.
#[derive(Default)]
pub(super) struct DialogMotion {
    transition: Cell<Option<Transition>>,
    alpha: Cell<u8>,
    offset: Cell<i32>,
    shadow: shadow::Shadow,
}

impl DialogMotion {
    pub(super) unsafe fn open(&self, hwnd: HWND) {
        self.alpha.set(255);
        if !motion::enabled() {
            return;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED as isize);
        if SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA) == 0 {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style);
            return;
        }
        if SetTimer(hwnd, TIMER_ID, 15, None) == 0 {
            SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            return;
        }
        self.apply(hwnd, 1);
        self.transition.set(Some(Transition {
            started: Instant::now(),
            from: 1,
            result: None,
        }));
    }

    pub(super) unsafe fn sync(&self, hwnd: HWND) {
        if self.alpha.get() != 0 {
            self.shadow.sync_dialog(hwnd, self.alpha.get());
        }
    }

    unsafe fn apply(&self, hwnd: HWND, alpha: u8) {
        self.alpha.set(alpha);
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
        let travel = scale(9, GetDpiForWindow(hwnd) as i32);
        let offset = (travel * i32::from(255 - alpha) + 127) / 255;
        let mut bounds = RECT::default();
        if offset != self.offset.get() && GetWindowRect(hwnd, &mut bounds) != 0 {
            let delta = offset - self.offset.replace(offset);
            SetWindowPos(
                hwnd,
                null_mut(),
                bounds.left,
                bounds.top + delta,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        } else {
            self.sync(hwnd);
        }
    }

    pub(super) unsafe fn close(&self, hwnd: HWND, result: i32) {
        // Repeated clicks or Enter while fading must not change the decision.
        if self.transition.get().is_some_and(|t| t.result.is_some()) {
            return;
        }
        let from = self.alpha.get();
        if from <= 1
            || !motion::enabled()
            || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_LAYERED as isize == 0
            || SetTimer(hwnd, TIMER_ID, 15, None) == 0
        {
            EndDialog(hwnd, result as isize);
            return;
        }
        self.transition.set(Some(Transition {
            started: Instant::now(),
            from,
            result: Some(result),
        }));
    }

    pub(super) unsafe fn tick(&self, hwnd: HWND) {
        let Some(transition) = self.transition.get() else {
            return;
        };
        let (alpha, done) = transition.sample(transition.started.elapsed());
        if done {
            KillTimer(hwnd, TIMER_ID);
            self.transition.set(None);
            if let Some(result) = transition.result {
                // EndDialog can enable the owner before hiding the popup.
                // Finish the fade and drop the shadow before handing focus back.
                self.alpha.set(0);
                SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA);
                self.shadow.close();
                EndDialog(hwnd, result as isize);
                return;
            }
        }
        self.apply(hwnd, alpha);
    }

    pub(super) unsafe fn destroy(&self, hwnd: HWND) {
        KillTimer(hwnd, TIMER_ID);
        self.alpha.set(0);
        self.shadow.close();
    }
}

#[cfg(test)]
pub(super) unsafe fn page_active(hwnd: HWND) -> bool {
    let frame = GetPropW(hwnd, PAGE_FRAME);
    !frame.is_null() && IsWindowVisible(frame) != 0
}

pub(super) unsafe fn cancel_page(hwnd: HWND) {
    let frame = GetPropW(hwnd, PAGE_FRAME);
    if !frame.is_null() && GetWindowLongPtrW(frame, GWLP_USERDATA) != 0 {
        // Keep only the owned HWND between transitions. Each snapshot belongs
        // to one animation and must be discarded even on a rapid reversal.
        KillTimer(frame, TIMER_ID);
        ShowWindow(frame, SW_HIDE);
        release_frame(frame);
    }
}

// Creating a layered window can block the first navigation. Allocate the
// hidden, owned frame once while the application list is loading.
pub(super) unsafe fn prepare_page(hwnd: HWND) {
    if GetPropW(hwnd, PAGE_FRAME).is_null() && motion::enabled() {
        let frame = create_frame(hwnd, rect(0, 0, 1, 1));
        if !frame.is_null() && SetPropW(hwnd, PAGE_FRAME, frame) == 0 {
            DestroyWindow(frame);
        }
    }
}

// Fade out the previous client contents over the newly laid out controls.
// The transient window is owned, non-activating and transparent to hit testing.
pub(super) unsafe fn fade_page(hwnd: HWND, layout: Layout, top: i32) {
    cancel_page(hwnd);
    if !motion::enabled() || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
        return;
    }
    let dpi = GetDpiForWindow(hwnd) as i32;
    let mut window = RECT::default();
    if GetWindowRect(hwnd, &mut window) == 0 {
        return;
    }
    let x = scale(layout.left() - 8, dpi);
    let y = scale(top, dpi);
    let bounds = rect(
        window.left + x,
        window.top + y,
        window.right - scale(GUTTER - 8, dpi),
        window.bottom - scale(PAGE_PAD - 8, dpi),
    );
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    if width <= 0 || height <= 0 {
        return;
    }
    let dc = GetDCEx(hwnd, null_mut(), DCX_CACHE | DCX_WINDOW);
    if dc.is_null() {
        return;
    }
    let image = CreateCompatibleBitmap(dc, width, height);
    let memory = CreateCompatibleDC(dc);
    let snapshot = if image.is_null() || memory.is_null() {
        false
    } else {
        let previous = SelectObject(memory, image);
        let ok = BitBlt(memory, 0, 0, width, height, dc, x, y, SRCCOPY) != 0;
        SelectObject(memory, previous);
        ok
    };
    DeleteDC(memory);
    ReleaseDC(hwnd, dc);
    if !snapshot {
        DeleteObject(image);
        return;
    }
    prepare_page(hwnd);
    let overlay = GetPropW(hwnd, PAGE_FRAME);
    if overlay.is_null() {
        DeleteObject(image);
        return;
    }
    SetWindowPos(
        overlay,
        HWND_TOP,
        bounds.left,
        bounds.top,
        width,
        height,
        SWP_NOACTIVATE,
    );
    let info = Box::new(CloseFrame {
        image,
        bounds,
        started: Instant::now(),
        page: hwnd,
    });
    SetWindowLongPtrW(overlay, GWLP_USERDATA, Box::into_raw(info) as isize);
    SetLayeredWindowAttributes(overlay, 0, 255, LWA_ALPHA);
    InvalidateRect(overlay, null(), 0);
    ShowWindow(overlay, SW_SHOWNOACTIVATE);
    UpdateWindow(overlay);
    if SetTimer(overlay, TIMER_ID, 15, None) == 0 {
        DestroyWindow(overlay);
    }
}

unsafe fn create_frame(owner: HWND, bounds: RECT) -> HWND {
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    let class = WNDCLASSW {
        lpfnWndProc: Some(frame_proc),
        hInstance: GetModuleHandleW(null()),
        lpszClassName: FRAME_CLASS,
        ..Default::default()
    };
    RegisterClassW(&class);
    CreateWindowExW(
        WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW,
        FRAME_CLASS,
        null(),
        WS_POPUP,
        bounds.left,
        bounds.top,
        width,
        height,
        owner,
        null_mut(),
        class.hInstance,
        null(),
    )
}

unsafe fn release_frame(hwnd: HWND) {
    let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut CloseFrame;
    if !ptr.is_null() {
        let info = Box::from_raw(ptr);
        DeleteObject(info.image);
    }
}

struct CloseFrame {
    page: HWND,
    image: HBITMAP,
    bounds: RECT,
    started: Instant,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modal_transition_reverses_without_an_opacity_jump() {
        let opening = Transition {
            started: Instant::now(),
            from: 1,
            result: None,
        };
        assert_eq!(opening.sample(Duration::ZERO), (1, false));
        assert_eq!(opening.sample(OPEN_TIME), (255, true));
        let mid = opening.sample(OPEN_TIME / 3).0;
        assert!((1..255).contains(&mid));
        let closing = Transition {
            from: mid,
            result: Some(IDNO),
            ..opening
        };
        assert_eq!(closing.sample(Duration::ZERO), (mid, false));
        assert!(closing.sample(CLOSE_TIME / 2).0 < mid);
        assert_eq!(closing.sample(CLOSE_TIME), (1, true));
    }
}

unsafe extern "system" fn frame_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_NCDESTROY {
        let owner = GetWindow(hwnd, GW_OWNER);
        if !owner.is_null() && GetPropW(owner, PAGE_FRAME) == hwnd {
            RemovePropW(owner, PAGE_FRAME);
        }
        KillTimer(hwnd, TIMER_ID);
        release_frame(hwnd);
        return DefWindowProcW(hwnd, message, w, l);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const CloseFrame;
    let Some(info) = ptr.as_ref() else {
        return DefWindowProcW(hwnd, message, w, l);
    };
    let width = info.bounds.right - info.bounds.left;
    let height = info.bounds.bottom - info.bounds.top;
    match message {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut bounds = RECT::default();
            GetClientRect(hwnd, &mut bounds);
            let memory = CreateCompatibleDC(dc);
            if !memory.is_null() {
                let previous = SelectObject(memory, info.image);
                if bounds.right == width && bounds.bottom == height {
                    BitBlt(dc, 0, 0, width, height, memory, 0, 0, SRCCOPY);
                } else {
                    SetStretchBltMode(dc, HALFTONE);
                    SetBrushOrgEx(dc, 0, 0, null_mut());
                    StretchBlt(
                        dc,
                        0,
                        0,
                        bounds.right,
                        bounds.bottom,
                        memory,
                        0,
                        0,
                        width,
                        height,
                        SRCCOPY,
                    );
                }
                SelectObject(memory, previous);
                DeleteDC(memory);
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_TIMER if w == TIMER_ID => {
            let remaining = 1.0 - info.started.elapsed().as_secs_f64() / NAV_DURATION.as_secs_f64();
            if remaining <= 0.0 {
                cancel_page(info.page);
            } else {
                SetLayeredWindowAttributes(
                    hwnd,
                    0,
                    (255.0 * remaining.powi(2)).round() as u8,
                    LWA_ALPHA,
                );
            }
            0
        }
        _ => DefWindowProcW(hwnd, message, w, l),
    }
}
