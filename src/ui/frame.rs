use super::*;

const BUTTON_WIDTH: i32 = 42;
const INSET: i32 = 6;
pub(super) const DIAMETER: i32 = 24;
const APP_ICON: i32 = 32;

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
    round_surface(hwnd, DIAMETER);
}

pub(super) unsafe fn round_surface(hwnd: HWND, diameter: i32) {
    // The caller repaints after the child layout is complete. Repainting the
    // region here would briefly expose the old controls on the new surface.
    if IsZoomed(hwnd) != 0 {
        SetWindowRgn(hwnd, null_mut(), 0);
    } else {
        let mut b = RECT::default();
        if GetClientRect(hwnd, &mut b) == 0 {
            return;
        }
        let radius = scale(diameter, GetDpiForWindow(hwnd) as i32) / 2;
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
            round_window(hwnd, diameter);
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
        if SetWindowRgn(hwnd, region, 0) == 0 {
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
    let width = paint.px(layout.sidebar);
    let height = paint.px(NAV_HEADER);
    let top = (height - size) / 2;
    let left = (width - size) / 2;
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
        // Keep the name and version on a common baseline below the logo.
        let prev_align = SetTextAlign(paint.dc, TA_LEFT | TA_BASELINE);
        let prev_mode = SetBkMode(paint.dc, TRANSPARENT as i32);
        let prev_color = GetTextColor(paint.dc);
        let mut metrics = TEXTMETRICW::default();
        let runs = [("Stele", 14, 600, TEXT), (update::CURRENT, 12, 400, MUTED)].map(
            |(text, point, weight, color)| {
                let face = font(point, weight, paint.dpi);
                let previous = SelectObject(paint.dc, face);
                if metrics.tmHeight == 0 {
                    GetTextMetricsW(paint.dc, &mut metrics);
                }
                let text = wide(text);
                let mut extent = SIZE::default();
                GetTextExtentPoint32W(paint.dc, text.as_ptr(), text.len() as i32 - 1, &mut extent);
                SelectObject(paint.dc, previous);
                (face, text, color, extent.cx)
            },
        );
        let gap = paint.px(6);
        let mut x = (width - runs[0].3 - gap - runs[1].3) / 2;
        let label = rect(0, height, width, height + paint.px(NAV_LABEL_HEIGHT));
        let baseline =
            height + (paint.px(NAV_LABEL_HEIGHT) - metrics.tmHeight) / 2 + metrics.tmAscent;
        for (face, text, color, advance) in runs {
            let previous = SelectObject(paint.dc, face);
            SetTextColor(paint.dc, blend(BG, color, layout.label_opacity()));
            ExtTextOutW(
                paint.dc,
                x,
                baseline,
                ETO_CLIPPED,
                &label,
                text.as_ptr(),
                text.len() as u32 - 1,
                null(),
            );
            x += advance + gap;
            SelectObject(paint.dc, previous);
            DeleteObject(face);
        }
        SetTextAlign(paint.dc, prev_align);
        SetBkMode(paint.dc, prev_mode);
        SetTextColor(paint.dc, prev_color);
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
            let bitmap = CreateBitmap(512, 160, 1, 32, null());
            let old = SelectObject(dc, bitmap);
            for dpi in [96, 120, 144, 168, 192] {
                let p = Paint { dc, dpi };
                let h = p.px(NAV_HEADER + NAV_LABEL_HEIGHT);
                let bounds = rect(0, 0, p.px(SIDEBAR), h);
                fill(dc, bounds, BG);
                paint(hwnd, &p, Layout::new(WIDTH, HEIGHT, false));
                let ink = |start, end, top, bottom| {
                    let mut area = rect(end, bottom, 0, 0);
                    for x in start..end {
                        for y in top..bottom {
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
                let split = p.px(NAV_HEADER);
                let icon = ink(0, bounds.right, 0, split);
                let text = ink(0, bounds.right, split, h);
                let title_font = font(14, 600, dpi);
                let previous = SelectObject(dc, title_font);
                let mut extent = SIZE::default();
                GetTextExtentPoint32W(dc, wide("Stele").as_ptr(), 5, &mut extent);
                SelectObject(dc, previous);
                DeleteObject(title_font);
                let gap = text.left + extent.cx + p.px(4);
                let name = ink(0, gap, split, h);
                let version = ink(gap, bounds.right, split, h);
                assert!(version.right > version.left);
                assert!(
                    (name.bottom - version.bottom).abs() <= 1,
                    "DPI {dpi}, title {} version {}",
                    name.bottom,
                    version.bottom
                );
                assert!((icon.left + icon.right - bounds.right).abs() <= 2);
                assert!((icon.top + icon.bottom - split).abs() <= 2);
                assert!((text.left + text.right - bounds.right).abs() <= 3);
                assert!(text.top > icon.bottom && text.bottom < h);
                fill(dc, bounds, BG);
                paint(hwnd, &p, Layout::new(WIDTH, HEIGHT, true));
                let folded = ink(0, bounds.right, 0, h);
                assert!((folded.left + folded.right - p.px(RAIL)).abs() <= 2);
                assert_eq!((folded.top, folded.bottom), (icon.top, icon.bottom));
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
