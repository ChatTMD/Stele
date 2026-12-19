use super::*;

const BODY: i32 = 10;

#[repr(C, align(4))]
struct Template {
    header: DLGTEMPLATE,
    menu: u16,
    class: u16,
    title: u16,
}

struct Dialog<'a> {
    text: &'a str,
    confirm: bool,
    caution: bool,
    default: i32,
    dpi: i32,
    font: HFONT,
    brush: HBRUSH,
}

impl Drop for Dialog<'_> {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.font);
            DeleteObject(self.brush);
        }
    }
}

pub(super) fn show(parent: HWND, text: &str, style: u32) -> i32 {
    let confirm = style & MB_TYPEMASK == MB_YESNO;
    let default = if !confirm {
        IDOK
    } else if style & MB_DEFBUTTON2 != 0 {
        IDNO
    } else {
        IDYES
    };
    let template = Template {
        header: DLGTEMPLATE {
            style: WS_POPUP | WS_CLIPCHILDREN,
            cx: 220,
            cy: 95,
            ..Default::default()
        },
        menu: 0,
        class: 0,
        title: 0,
    };
    let _graphics = GraphicsLibrary::start();
    let mut dialog = Dialog {
        text,
        confirm,
        caution: matches!(style & MB_ICONMASK, MB_ICONWARNING | MB_ICONERROR),
        default,
        dpi: 96,
        font: null_mut(),
        brush: unsafe { CreateSolidBrush(FIELD) },
    };
    let result = unsafe {
        DialogBoxIndirectParamW(
            GetModuleHandleW(null()),
            &template.header,
            parent,
            Some(dialog_proc),
            (&mut dialog as *mut Dialog<'_>) as isize,
        )
    };
    if result == -1 {
        if confirm { IDNO } else { IDOK }
    } else {
        result as i32
    }
}

unsafe extern "system" fn dialog_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> isize {
    if message == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, l);
        let state = &mut *(l as *mut Dialog<'_>);
        return state.initialize(hwnd);
    }
    let Some(state) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Dialog<'_>).as_ref() else {
        return 0;
    };
    match message {
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN
            if GetFocus() == GetDlgItem(hwnd, BODY) =>
        {
            SetFocus(GetDlgItem(hwnd, state.default));
            0
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            paint_buffered(hwnd, dc, |memory, bounds| state.paint(memory, bounds));
            EndPaint(hwnd, &ps);
            1
        }
        WM_PRINTCLIENT => {
            paint_buffered(hwnd, w as HDC, |memory, bounds| state.paint(memory, bounds));
            1
        }
        WM_ERASEBKGND => 1,
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            SetTextColor(w as HDC, TEXT);
            SetBkColor(w as HDC, FIELD);
            state.brush as isize
        }
        WM_DRAWITEM if l != 0 => {
            let item = &*(l as *const DRAWITEMSTRUCT);
            if item.CtlType == ODT_BUTTON {
                InvalidateRect(item.hwndItem, null(), 0);
                return 1;
            }
            0
        }
        WM_COMMAND if matches!((w & 0xffff) as i32, IDOK | IDYES | IDNO | IDCANCEL) => {
            let action = (w & 0xffff) as i32;
            popup_motion::hide(hwnd);
            if state.confirm && action == IDOK {
                EndDialog(hwnd, state.default as isize);
            } else {
                EndDialog(hwnd, action as isize);
            }
            1
        }
        WM_CLOSE => {
            popup_motion::hide(hwnd);
            EndDialog(hwnd, IDCANCEL as isize);
            1
        }
        _ => 0,
    }
}

impl Dialog<'_> {
    unsafe fn initialize(&mut self, hwnd: HWND) -> isize {
        let owner = GetWindow(hwnd, GW_OWNER);
        self.dpi = GetDpiForWindow(if owner.is_null() { hwnd } else { owner }).max(96) as i32;
        self.font = font(14, 400, self.dpi);
        let p = |value| scale(value, self.dpi);
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let screen = MonitorFromWindow(
            if owner.is_null() { hwnd } else { owner },
            MONITOR_DEFAULTTONEAREST,
        );
        if GetMonitorInfoW(screen, &mut monitor) == 0 {
            monitor.rcWork = rect(
                0,
                0,
                GetSystemMetrics(SM_CXSCREEN),
                GetSystemMetrics(SM_CYSCREEN),
            );
        }
        let available = monitor.rcWork;
        let width = p(440).min(available.right - available.left);
        let pad = p(22);
        let content_width = width - 2 * pad;
        let content_top = p(55);
        let text = wide(&self.text.replace("\r\n", "\n").replace('\n', "\r\n"));
        let mut measured = rect(0, 0, content_width, 0);
        let dc = GetDC(hwnd);
        let previous = SelectObject(dc, self.font);
        DrawTextW(
            dc,
            text.as_ptr(),
            -1,
            &mut measured,
            DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
        );
        SelectObject(dc, previous);
        ReleaseDC(hwnd, dc);
        let max_content = (available.bottom - available.top - p(134)).clamp(p(60), p(350));
        let measured_height = measured.bottom + p(6);
        let content_height = measured_height.clamp(p(42), max_content);
        let height = content_top + content_height + p(70);
        let mut center = available;
        if !owner.is_null() {
            GetWindowRect(owner, &mut center);
        }
        SetWindowPos(
            hwnd,
            null_mut(),
            ((center.left + center.right - width) / 2)
                .clamp(available.left, available.right - width),
            ((center.top + center.bottom - height) / 2).clamp(
                available.top,
                (available.bottom - height).max(available.top),
            ),
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        SetWindowTextW(hwnd, wide("Stele").as_ptr());
        let text_style = WS_CHILD | WS_VISIBLE | ES_MULTILINE as u32 | ES_READONLY as u32;
        let body = CreateWindowExW(
            0,
            windows_sys::core::w!("EDIT"),
            text.as_ptr(),
            text_style
                | if measured_height > max_content {
                    WS_TABSTOP | ES_AUTOVSCROLL as u32
                } else {
                    0
                },
            pad,
            content_top,
            content_width,
            content_height,
            hwnd,
            BODY as usize as HMENU,
            GetModuleHandleW(null()),
            null(),
        );
        SendMessageW(body, WM_SETFONT, self.font as usize, 0);
        SendMessageW(
            body,
            EM_SETMARGINS,
            (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize,
            0,
        );
        if measured_height > max_content {
            SetWindowSubclass(body, Some(scroll_text), 1, 0);
        }
        let buttons: &[(i32, &str)] = if self.confirm {
            &[(IDNO, "取消"), (IDYES, "确认")]
        } else {
            &[(IDOK, "确定")]
        };
        for (index, &(id, label)) in buttons.iter().enumerate() {
            let button = CreateWindowExW(
                0,
                windows_sys::core::w!("BUTTON"),
                wide(label).as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32,
                width - pad - p(92) - (buttons.len() - index - 1) as i32 * p(100),
                height - p(56),
                p(92),
                p(34),
                hwnd,
                id as usize as HMENU,
                GetModuleHandleW(null()),
                null(),
            );
            SetWindowSubclass(button, Some(dialog_button), 1, (id != IDNO) as usize);
            motion::watch(button, false);
        }
        if body.is_null() || GetDlgItem(hwnd, self.default).is_null() {
            EndDialog(hwnd, IDCANCEL as isize);
            return 0;
        }
        SendMessageW(hwnd, DM_SETDEFID, self.default as usize, 0);
        SetFocus(GetDlgItem(hwnd, self.default));
        round_popup_window(hwnd);
        popup_motion::watch(hwnd);
        0
    }

    fn paint(&self, dc: HDC, bounds: RECT) {
        let paint = Paint { dc, dpi: self.dpi };
        paint.popup_surface(bounds);
        let title = if self.confirm {
            "确认操作"
        } else if self.caution {
            "注意"
        } else {
            "提示"
        };
        paint.text_in(
            rect(
                paint.px(22),
                paint.px(13),
                bounds.right - paint.px(22),
                paint.px(48),
            ),
            title,
            15,
            600,
            if self.caution { AMBER } else { TEXT },
            DT_LEFT,
        );
    }
}

unsafe extern "system" fn dialog_button(
    hwnd: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    primary: usize,
) -> LRESULT {
    let draw = |dc: HDC, bounds: RECT| {
        let paint = Paint {
            dc,
            dpi: GetDpiForWindow(hwnd) as i32,
        };
        let state = SendMessageW(hwnd, BM_GETSTATE, 0, 0) as u32;
        let active = !GetPropW(hwnd, HOVER_PROPERTY).is_null() || state & BST_PUSHED != 0;
        let color = paint.button_surface(
            hwnd,
            bounds,
            FIELD,
            primary != 0,
            false,
            active,
            state & BST_PUSHED != 0,
            TEXT,
        );
        let glyph = if GetDlgCtrlID(hwnd) == IDNO {
            Glyph::Close
        } else {
            Glyph::Check
        };
        paint.action_label(bounds, &window_text(hwnd), glyph, 13, color);
    };
    match message {
        WM_QUERYUISTATE => (DefSubclassProc(hwnd, message, w, l) as u32 | UISF_HIDEFOCUS) as isize,
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            paint_buffered(hwnd, dc, draw);
            EndPaint(hwnd, &ps);
            0
        }
        WM_PRINTCLIENT => {
            paint_buffered(hwnd, w as HDC, draw);
            0
        }
        _ => {
            update_hover(hwnd, message, l);
            let result = DefSubclassProc(hwnd, message, w, l);
            if matches!(message, WM_KILLFOCUS | WM_SETFOCUS | BM_SETSTATE) {
                InvalidateRect(hwnd, null(), 0);
            }
            result
        }
    }
}

unsafe extern "system" fn scroll_text(
    hwnd: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    if message == WM_MOUSEWHEEL {
        let steps = ((w >> 16) as u16 as i16) as i32 / 120;
        SendMessageW(hwnd, EM_LINESCROLL, 0, (-3 * steps) as isize);
        return 0;
    }
    DefSubclassProc(hwnd, message, w, l)
}
