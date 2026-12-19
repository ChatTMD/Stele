use super::*;

const BUTTON_WIDTH: i32 = 42;
const INSET: i32 = 6;
pub(super) const DIAMETER: i32 = 24;
const APP_ICON: i32 = 20;

pub(super) unsafe fn setup(hwnd: HWND) {
    disable_system_popup_border(hwnd);
    // Keep resize, system commands and default placement, but prevent Windows
    // from painting native caption buttons when an owned popup is shown.
    let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
    SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_CAPTION as isize));
    SetWindowPos(
        hwnd,
        null_mut(),
        0,
        0,
        0,
        0,
        SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
    );
}

pub(super) unsafe fn round(hwnd: HWND) {
    if IsZoomed(hwnd) != 0 {
        SetWindowRgn(hwnd, null_mut(), 1);
    } else {
        let mut b = RECT::default();
        if GetClientRect(hwnd, &mut b) == 0 {
            return;
        }
        let radius = scale(DIAMETER, GetDpiForWindow(hwnd) as i32) / 2;
        if b.right < 2 * radius || b.bottom < 2 * radius {
            return;
        }
        // Only completely covered pixels belong to the binary window region.
        // The shadow layer composites the fractional part of these same arcs.
        let region = CreateRectRgn(0, radius, b.right, b.bottom - radius);
        let row = CreateRectRgn(0, 0, 0, 0);
        if region.is_null() || row.is_null() {
            DeleteObject(region);
            DeleteObject(row);
            round_window(hwnd, DIAMETER);
            return;
        }
        for y in 0..radius {
            let inset = corner_inset(radius, y as f32).ceil() as i32;
            for top in [y, b.bottom - 1 - y] {
                SetRectRgn(row, inset, top, b.right - inset, top + 1);
                CombineRgn(region, region, row, RGN_OR);
            }
        }
        DeleteObject(row);
        if SetWindowRgn(hwnd, region, 1) == 0 {
            DeleteObject(region);
        }
    }
}

pub(super) fn corner_inset(radius: i32, y: f32) -> f32 {
    let r = radius as f32;
    r - (r * r - (r - y).powi(2)).max(0.).sqrt()
}

pub(super) unsafe fn maximize_bounds(hwnd: HWND, info: &mut MINMAXINFO) {
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut data = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(monitor, &mut data) != 0 {
        let work = data.rcWork;
        info.ptMaxPosition = POINT {
            x: work.left - data.rcMonitor.left,
            y: work.top - data.rcMonitor.top,
        };
        info.ptMaxSize = POINT {
            x: work.right - work.left,
            y: work.bottom - work.top,
        };
    }
}

pub(super) unsafe fn hit_test(hwnd: HWND, mut pt: POINT, dpi: i32) -> u32 {
    let mut bounds = RECT::default();
    GetClientRect(hwnd, &mut bounds);
    ScreenToClient(hwnd, &mut pt);
    hit(pt, bounds, dpi, IsZoomed(hwnd) != 0)
}

fn hit(pt: POINT, bounds: RECT, dpi: i32, maximized: bool) -> u32 {
    let edge = if maximized { 0 } else { scale(INSET, dpi) };
    let left = pt.x < edge;
    let right = pt.x >= bounds.right - edge;
    match (left, right, pt.y < edge, pt.y >= bounds.bottom - edge) {
        (true, _, true, _) => HTTOPLEFT,
        (_, true, true, _) => HTTOPRIGHT,
        (true, _, _, true) => HTBOTTOMLEFT,
        (_, true, _, true) => HTBOTTOMRIGHT,
        (_, _, true, _) => HTTOP,
        (_, _, _, true) => HTBOTTOM,
        (true, ..) => HTLEFT,
        (_, true, ..) => HTRIGHT,
        _ if pt.y >= scale(INSET, dpi)
            && pt.y < scale(TITLE_HEIGHT - INSET, dpi)
            && pt.x >= bounds.right - scale(3 * BUTTON_WIDTH + INSET, dpi) =>
        {
            HTCLIENT
        }
        _ if pt.y < scale(TITLE_HEIGHT, dpi) => HTCAPTION,
        _ => HTCLIENT,
    }
}

pub(super) fn button(width: i32, index: i32) -> (i32, i32, i32, i32) {
    (
        width - INSET - index * BUTTON_WIDTH,
        INSET,
        BUTTON_WIDTH,
        TITLE_HEIGHT - 2 * INSET,
    )
}

pub(super) unsafe fn command(hwnd: HWND, id: usize) {
    let command = match id {
        MINIMIZE => SC_MINIMIZE,
        MAXIMIZE if IsZoomed(hwnd) != 0 => SC_RESTORE,
        MAXIMIZE => SC_MAXIMIZE,
        _ => SC_CLOSE,
    };
    PostMessageW(hwnd, WM_SYSCOMMAND, command as usize, 0);
}

pub(super) unsafe fn paint(hwnd: HWND, paint: &Paint, layout: Layout) {
    let icon = GetClassLongPtrW(hwnd, GCLP_HICON) as HICON;
    let size = paint.px(APP_ICON);
    let height = paint.px(TITLE_HEIGHT);
    let top = (height - size) / 2;
    // Align the visible plinth, excluding the icon's transparent side padding.
    let left = paint.px(GUTTER) - (size * 8 + 48) / 96;
    DrawIconEx(
        paint.dc,
        left,
        top,
        icon,
        size,
        size,
        0,
        null_mut(),
        DI_NORMAL,
    );
    if layout.label_opacity() > 0. {
        // The plinth spans x=8..88 on the 96-unit canvas in scripts/icon.ps1.
        // Count its transparent right inset as part of the gap, rounding ties down.
        let gap = top - (size * 8 + 47) / 96;
        let label = rect(
            left + size + gap,
            0,
            paint.px(layout.sidebar) - left,
            height,
        );
        paint.text_in(
            label,
            "Stele",
            14,
            600,
            blend(BG, TEXT, layout.label_opacity()),
            DT_LEFT,
        );
    }
}

pub(super) unsafe fn paint_button(
    hwnd: HWND,
    paint: &Paint,
    bounds: RECT,
    id: usize,
    active: bool,
    pressed: bool,
) {
    let glyph = match id {
        MINIMIZE => Glyph::Minimize,
        MAXIMIZE if IsZoomed(GetParent(hwnd)) != 0 => Glyph::Restore,
        MAXIMIZE => Glyph::Maximize,
        _ => Glyph::Close,
    };
    let target = if pressed {
        SELECTION
    } else if active {
        HOVER
    } else {
        CANVAS
    };
    let color = motion::color(hwnd, 0, target, pressed);
    fill(paint.dc, bounds, CANVAS);
    paint.solid(inset_x(bounds, paint.px(2)), CORNER, color);
    let size = paint.px(17);
    visuals::glyph(
        paint.dc,
        (bounds.right - size) / 2,
        (bounds.bottom - size) / 2,
        size,
        TEXT,
        glyph,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "uses the embedded Stele icon on a native test window"]
    fn title_ink_alignment() {
        let (hwnd, _ui) = create_main_window().unwrap();
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let bitmap = CreateBitmap(512, 100, 1, 32, null());
            let old = SelectObject(dc, bitmap);
            for dpi in [96, 120, 144, 168, 192] {
                let p = Paint { dc, dpi };
                let h = p.px(TITLE_HEIGHT);
                let bounds = rect(0, 0, p.px(SIDEBAR), h);
                fill(dc, bounds, BG);
                paint(hwnd, &p, Layout::new(WIDTH, HEIGHT, false));
                let ink = |start, end| {
                    let mut area = rect(end, h, 0, 0);
                    for x in start..end {
                        for y in 0..h {
                            if GetPixel(dc, x, y) & 255 > 70 {
                                area.left = area.left.min(x);
                                area.right = area.right.max(x + 1);
                                area.top = area.top.min(y);
                                area.bottom = area.bottom.max(y + 1);
                            }
                        }
                    }
                    area
                };
                let split = p.px(GUTTER + APP_ICON);
                let icon = ink(0, split);
                let text = ink(split, bounds.right);
                assert!((icon.left - p.px(GUTTER)).abs() <= 1);
                let margins = [icon.top, h - icon.bottom, text.left - icon.right];
                assert!(margins.iter().all(|&v| v > 0));
                assert!(
                    margins.iter().max().unwrap() - margins.iter().min().unwrap() <= 1,
                    "DPI {dpi}, margins {margins:?}"
                );
                assert!((text.top + text.bottom - h).abs() <= 2);
                println!(
                    "dpi {dpi}: left {} top {} bottom {} gap {} text top {} bottom {}",
                    icon.left,
                    icon.top,
                    h - icon.bottom,
                    text.left - icon.right,
                    text.top,
                    h - text.bottom
                );
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            DestroyWindow(hwnd);
        }
    }

    #[test]
    fn borderless_window_keeps_resize_drag_and_client_regions() {
        for dpi in [96, 120, 144, 192] {
            let bounds = outer_rect(dpi, WIDTH, HEIGHT);
            let point = |x, y| POINT {
                x: scale(x, dpi),
                y: scale(y, dpi),
            };
            assert_eq!(hit(point(1, 2), bounds, dpi, false), HTTOPLEFT);
            assert_eq!(
                hit(point(WIDTH - 2, HEIGHT - 2), bounds, dpi, false),
                HTBOTTOMRIGHT
            );
            assert_eq!(hit(point(100, 15), bounds, dpi, false), HTCAPTION);
            assert_eq!(hit(point(WIDTH - 25, 15), bounds, dpi, false), HTCLIENT);
            assert_eq!(hit(point(100, PAGE_TOP), bounds, dpi, false), HTCLIENT);
            assert_eq!(hit(point(1, 90), bounds, dpi, true), HTCLIENT);
        }
    }
}
