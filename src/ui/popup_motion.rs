use super::*;

const SUBCLASS: usize = 3;
const TIMER_ID: usize = 0x611;
const OPEN_TIME: Duration = Duration::from_millis(105);
const CLOSE_TIME: Duration = Duration::from_millis(80);
const FRAME_CLASS: *const u16 = windows_sys::core::w!("Stele.PopupTransition");
const MOTION_STATE: *const u16 = windows_sys::core::w!("Stele.PopupMotion");
const PAGE_FRAME: *const u16 = windows_sys::core::w!("Stele.PageFrame");

struct Motion {
    opened: bool,
    closing: bool,
    started: Instant,
    active: bool,
    last_inset: (i32, i32),
}

fn frame(progress: f64) -> (f64, u8) {
    let progress = progress.clamp(0.0, 1.0);
    (0.99 + 0.01 * progress, (255.0 * progress).round() as u8)
}

pub(super) unsafe fn watch(hwnd: HWND) {
    if !GetPropW(hwnd, MOTION_STATE).is_null() {
        return;
    }
    if !motion::enabled() {
        return;
    }
    let motion = Box::new(Motion {
        opened: false,
        closing: false,
        started: Instant::now(),
        active: false,
        last_inset: (-1, -1),
    });
    let motion = Box::into_raw(motion);
    if SetPropW(hwnd, MOTION_STATE, motion.cast()) == 0
        || SetWindowSubclass(hwnd, Some(motion_proc), SUBCLASS, motion as usize) == 0
    {
        RemovePropW(hwnd, MOTION_STATE);
        drop(Box::from_raw(motion));
    }
}

pub(super) unsafe fn hide(hwnd: HWND) {
    let state = GetPropW(hwnd, MOTION_STATE).cast::<Motion>();
    if !state.is_null() {
        begin_close(hwnd, state);
    }
}

unsafe extern "system" fn motion_proc(
    hwnd: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    let state = data as *mut Motion;
    if message == WM_NCDESTROY {
        KillTimer(hwnd, TIMER_ID);
        RemovePropW(hwnd, MOTION_STATE);
        drop(Box::from_raw(state));
        return DefSubclassProc(hwnd, message, w, l);
    }
    if message == WM_TIMER && w == TIMER_ID {
        animate_open(hwnd, state);
        return 0;
    }
    if message == WM_WINDOWPOSCHANGING && l != 0 {
        let flags = (*(l as *const WINDOWPOS)).flags;
        if flags & SWP_SHOWWINDOW != 0 && !(*state).opened {
            prepare_open(hwnd, state);
        } else if flags & SWP_HIDEWINDOW != 0 {
            begin_close(hwnd, state);
        }
    }
    if message == WM_SHOWWINDOW && w == 0 || message == WM_DESTROY {
        begin_close(hwnd, state);
    }
    if message == WM_SHOWWINDOW && w != 0 && !(*state).opened {
        prepare_open(hwnd, state);
    }
    // Native menu windows can start with WS_VISIBLE set without SWP_SHOWWINDOW.
    if !(*state).opened
        && matches!(message, WM_PAINT | WM_WINDOWPOSCHANGED)
        && IsWindowVisible(hwnd) != 0
    {
        let mut bounds = RECT::default();
        if GetWindowRect(hwnd, &mut bounds) != 0
            && bounds.right > bounds.left
            && bounds.bottom > bounds.top
        {
            prepare_open(hwnd, state);
        }
    }
    let result = DefSubclassProc(hwnd, message, w, l);
    if message == WM_WINDOWPOSCHANGED
        && l != 0
        && (*(l as *const WINDOWPOS)).flags & SWP_HIDEWINDOW != 0
        && GetPropW(hwnd, MOTION_STATE) == state.cast()
    {
        (*state).opened = false;
        (*state).closing = false;
    }
    result
}

unsafe fn prepare_open(hwnd: HWND, state: *mut Motion) {
    (*state).opened = true;
    (*state).closing = false;
    (*state).last_inset = (-1, -1);
    let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED as isize);
    if SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA) != 0 {
        (*state).started = Instant::now();
        (*state).active = SetTimer(hwnd, TIMER_ID, 15, None) != 0;
        if !(*state).active {
            SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
        }
    }
}

unsafe fn animate_open(hwnd: HWND, state: *mut Motion) {
    if !(*state).active {
        return;
    }
    let time = (*state).started.elapsed().as_secs_f64() / OPEN_TIME.as_secs_f64();
    let progress = 1.0 - (1.0 - time.min(1.0)).powi(3);
    let (factor, alpha) = frame(progress);
    let mut bounds = RECT::default();
    GetWindowRect(hwnd, &mut bounds);
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    let inset = (
        ((1.0 - factor) * f64::from(width) / 2.0).round() as i32,
        ((1.0 - factor) * f64::from(height) / 2.0).round() as i32,
    );
    if (*state).last_inset != inset {
        (*state).last_inset = inset;
        set_outline(
            hwnd,
            rect(inset.0, inset.1, width - inset.0, height - inset.1),
            GetDpiForWindow(hwnd) as i32,
        );
    }
    SetLayeredWindowAttributes(hwnd, 0, alpha.max(1), LWA_ALPHA);
    if time >= 1.0 {
        (*state).active = false;
        KillTimer(hwnd, TIMER_ID);
    }
}

unsafe fn set_outline(hwnd: HWND, bounds: RECT, dpi: i32) {
    let diameter = scale(POPUP_FRAME_DIAMETER, dpi);
    let region = CreateRoundRectRgn(
        bounds.left,
        bounds.top,
        bounds.right + 1,
        bounds.bottom + 1,
        diameter,
        diameter,
    );
    if !region.is_null() && SetWindowRgn(hwnd, region, 1) == 0 {
        DeleteObject(region);
    }
}

unsafe fn begin_close(hwnd: HWND, state: *mut Motion) {
    if !(*state).opened || (*state).closing || IsWindowVisible(hwnd) == 0 {
        return;
    }
    (*state).closing = true;
    KillTimer(hwnd, TIMER_ID);
    (*state).active = false;
    let mut bounds = RECT::default();
    if GetWindowRect(hwnd, &mut bounds) == 0
        || bounds.right <= bounds.left
        || bounds.bottom <= bounds.top
    {
        return;
    }
    fade_out(hwnd, bounds, None);
}

#[cfg(test)]
pub(super) unsafe fn page_active(hwnd: HWND) -> bool {
    !GetPropW(hwnd, PAGE_FRAME).is_null()
}

pub(super) unsafe fn cancel_page(hwnd: HWND) {
    let frame = RemovePropW(hwnd, PAGE_FRAME);
    if !frame.is_null() {
        DestroyWindow(frame);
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
    fade_out(hwnd, bounds, Some((x, y)));
}

unsafe fn fade_out(hwnd: HWND, bounds: RECT, offset: Option<(i32, i32)>) {
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    if width <= 0 || height <= 0 {
        return;
    }
    let dc = if offset.is_some() {
        GetDCEx(hwnd, null_mut(), DCX_CACHE | DCX_WINDOW)
    } else {
        GetWindowDC(hwnd)
    };
    if dc.is_null() {
        return;
    }
    let image = CreateCompatibleBitmap(dc, width, height);
    let memory = CreateCompatibleDC(dc);
    let snapshot = if image.is_null() || memory.is_null() {
        false
    } else {
        let previous = SelectObject(memory, image);
        let (x, y) = offset.unwrap_or_default();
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
    let class = WNDCLASSW {
        lpfnWndProc: Some(frame_proc),
        hInstance: GetModuleHandleW(null()),
        lpszClassName: FRAME_CLASS,
        ..Default::default()
    };
    RegisterClassW(&class);
    let mut owner = GetAncestor(hwnd, GA_ROOTOWNER);
    if offset.is_some() {
        owner = hwnd;
    } else if owner == hwnd {
        owner = null_mut();
    }
    let overlay = CreateWindowExW(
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
    );
    if overlay.is_null() {
        DeleteObject(image);
        return;
    }
    let mut alpha = 255;
    if offset.is_some() {
        if SetPropW(hwnd, PAGE_FRAME, overlay) == 0 {
            DeleteObject(image);
            DestroyWindow(overlay);
            return;
        }
    } else {
        GetLayeredWindowAttributes(hwnd, null_mut(), &mut alpha, null_mut());
    }
    let info = Box::new(CloseFrame {
        image,
        bounds,
        started: Instant::now(),
        dpi: GetDpiForWindow(hwnd) as i32,
        alpha,
        page: offset.map(|_| hwnd),
    });
    SetWindowLongPtrW(overlay, GWLP_USERDATA, Box::into_raw(info) as isize);
    if offset.is_none() {
        set_outline(
            overlay,
            rect(0, 0, width, height),
            GetDpiForWindow(hwnd) as i32,
        );
    }
    SetLayeredWindowAttributes(overlay, 0, alpha, LWA_ALPHA);
    ShowWindow(overlay, SW_SHOWNOACTIVATE);
    UpdateWindow(overlay);
    if SetTimer(overlay, TIMER_ID, 15, None) == 0 {
        DestroyWindow(overlay);
    }
}

struct CloseFrame {
    page: Option<HWND>,
    image: HBITMAP,
    bounds: RECT,
    started: Instant,
    dpi: i32,
    alpha: u8,
}

#[cfg(test)]
mod tests {
    use super::frame;

    #[test]
    fn popup_animation_keeps_the_scale_change_subtle() {
        assert_eq!(frame(0.0), (0.99, 0));
        assert_eq!(frame(0.5), (0.995, 128));
        assert_eq!(frame(1.0), (1.0, 255));
    }
}

unsafe extern "system" fn frame_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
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
                SelectObject(memory, previous);
                DeleteDC(memory);
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_TIMER if w == TIMER_ID => {
            let duration = if info.page.is_some() {
                NAV_DURATION
            } else {
                CLOSE_TIME
            };
            let remaining = 1.0 - info.started.elapsed().as_secs_f64() / duration.as_secs_f64();
            if remaining <= 0.0 {
                DestroyWindow(hwnd);
                return 0;
            }
            if info.page.is_some() {
                SetLayeredWindowAttributes(
                    hwnd,
                    0,
                    (255.0 * remaining.powi(2)).round() as u8,
                    LWA_ALPHA,
                );
                return 0;
            }
            let (factor, _) = frame(remaining);
            let alpha = (f64::from(info.alpha) * remaining).round() as u8;
            let w = (f64::from(width) * factor).round() as i32;
            let h = (f64::from(height) * factor).round() as i32;
            SetWindowPos(
                hwnd,
                null_mut(),
                info.bounds.left + (width - w) / 2,
                info.bounds.top + (height - h) / 2,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            set_outline(hwnd, rect(0, 0, w, h), info.dpi);
            SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_NCDESTROY => {
            if let Some(owner) = info.page
                && GetPropW(owner, PAGE_FRAME) == hwnd
            {
                RemovePropW(owner, PAGE_FRAME);
            }
            KillTimer(hwnd, TIMER_ID);
            DeleteObject(info.image);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr as *mut CloseFrame));
            DefWindowProcW(hwnd, message, w, l)
        }
        _ => DefWindowProcW(hwnd, message, w, l),
    }
}
