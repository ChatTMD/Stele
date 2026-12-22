use super::*;

// Native windows use a region for consistent corners on Windows 10 and 11.
// Keep the soft outer pixels in a separate click-through surface behind it.
const SPREAD: i32 = 30;
const OFFSET: i32 = 4;

#[derive(Clone, Copy)]
enum Surface {
    Main,
    Dialog,
}

impl Surface {
    fn diameter(self) -> i32 {
        match self {
            Self::Main => frame::DIAMETER,
            Self::Dialog => dialog::DIAMETER,
        }
    }
}

#[derive(Default)]
pub(super) struct Shadow {
    window: Cell<HWND>,
    rendered: Cell<Option<(i32, i32, i32, u8)>>,
}

impl Shadow {
    pub(super) unsafe fn sync(&self, main: HWND, dpi: i32) {
        self.update(main, dpi, Surface::Main, 255);
    }

    pub(super) unsafe fn sync_dialog(&self, hwnd: HWND, alpha: u8) {
        self.update(hwnd, GetDpiForWindow(hwnd) as i32, Surface::Dialog, alpha);
    }

    unsafe fn update(&self, main: HWND, dpi: i32, surface: Surface, opacity: u8) {
        let mut window = self.window.get();
        if IsWindowVisible(main) == 0 || IsIconic(main) != 0 || IsZoomed(main) != 0 {
            if !window.is_null() && IsWindowVisible(window) != 0 {
                ShowWindow(window, SW_HIDE);
            }
            return;
        }
        let mut bounds = RECT::default();
        if GetWindowRect(main, &mut bounds) == 0
            || bounds.right <= bounds.left
            || bounds.bottom <= bounds.top
        {
            return;
        }
        if window.is_null() {
            window = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                windows_sys::core::w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                GetWindow(main, GW_OWNER),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            if window.is_null() {
                return;
            }
            self.window.set(window);
        }
        let pad = scale(SPREAD, dpi);
        let pos = POINT {
            x: bounds.left - pad,
            y: bounds.top - pad + scale(OFFSET, dpi),
        };
        let size = SIZE {
            cx: bounds.right - bounds.left + pad * 2,
            cy: bounds.bottom - bounds.top + pad * 2,
        };
        let key = (size.cx, size.cy, dpi, opacity);
        // Moving the window only repositions the cached layered bitmap.
        if self.rendered.get() != Some(key) {
            if !render(window, pos, size, dpi, surface, opacity) {
                ShowWindow(window, SW_HIDE);
                return;
            }
            self.rendered.set(Some(key));
        }
        SetWindowPos(
            window,
            main,
            pos.x,
            pos.y,
            0,
            0,
            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOSIZE | SWP_NOOWNERZORDER,
        );
    }

    pub(super) unsafe fn close(&self) {
        let window = self.window.replace(null_mut());
        if !window.is_null() {
            DestroyWindow(window);
        }
        self.rendered.set(None);
    }

    #[cfg(test)]
    pub(super) fn handle(&self) -> HWND {
        self.window.get()
    }
}

unsafe fn render(
    window: HWND,
    pos: POINT,
    size: SIZE,
    dpi: i32,
    surface: Surface,
    opacity: u8,
) -> bool {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size.cx,
            biHeight: -size.cy,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let dc = CreateCompatibleDC(null_mut());
    if dc.is_null() {
        return false;
    }
    let mut bits = null_mut();
    let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if bitmap.is_null() || bits.is_null() {
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        DeleteDC(dc);
        return false;
    }
    let pixels =
        std::slice::from_raw_parts_mut(bits.cast::<u32>(), size.cx as usize * size.cy as usize);
    raster(pixels, size.cx as usize, dpi, surface);
    let old = SelectObject(dc, bitmap);
    let alpha = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: opacity,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let result = UpdateLayeredWindow(
        window,
        null_mut(),
        &pos,
        &size,
        dc,
        &POINT::default(),
        0,
        &alpha,
        ULW_ALPHA,
    );
    SelectObject(dc, old);
    DeleteObject(bitmap);
    DeleteDC(dc);
    result != 0
}

// Sample distance to a rounded rectangle. Mirror the corners and fill constant
// spans so only the small corner patches need per-pixel distance calculations.
fn raster(pixels: &mut [u32], width: usize, dpi: i32, surface: Surface) {
    let height = pixels.len() / width;
    let radius = (scale(surface.diameter(), dpi) / 2) as f32;
    let inset = scale(SPREAD, dpi) as f32 + radius;
    let span = (inset.ceil() as usize).min(width / 2);
    let alpha = |distance: f32| {
        let d = (distance * 96. / dpi as f32).max(0.);
        // A narrow contact shadow sits over a wider, lighter penumbra.
        let strength = match surface {
            Surface::Main => 1.,
            Surface::Dialog => 1.55,
        };
        let a = 32. * (-0.5 * (d / 4.).powi(2)).exp() + 48. * (-0.5 * (d / 9.).powi(2)).exp();
        ((a * strength).round() as u32) << 24
    };
    for y in 0..height.div_ceil(2) {
        let dy = (inset - y as f32 - 0.5).max(0.);
        let start = y * width;
        if y > inset.ceil() as usize {
            pixels.copy_within(start - width..start, start);
        } else {
            let row = &mut pixels[start..start + width];
            row[span..width - span].fill(alpha(dy - radius));
            for x in 0..span {
                let dx = (inset - x as f32 - 0.5).max(0.);
                let color = alpha(dx.hypot(dy) - radius);
                row[x] = color;
                row[width - x - 1] = color;
            }
        }
        pixels.copy_within(start..start + width, (height - y - 1) * width);
    }
    smooth_edges(pixels, width, dpi, surface);
}

// The main window is vertically offset from the shadow. Integrate partial
// pixel coverage against the arc and composite over the cached black shadow.
fn smooth_edges(pixels: &mut [u32], width: usize, dpi: i32, surface: Surface) {
    let height = pixels.len() / width;
    let pad = scale(SPREAD, dpi) as usize;
    let offset = scale(OFFSET, dpi) as usize;
    let radius = scale(surface.diameter(), dpi) / 2;
    let (left, right) = match surface {
        Surface::Main => (BG, CANVAS),
        Surface::Dialog => (FIELD, FIELD),
    };
    if width < 2 * (pad + radius as usize) || height < 2 * (pad + radius as usize) {
        return;
    }
    const SAMPLES: usize = 16;
    for y in 0..radius {
        let edge = |dy: f32| frame::corner_inset(radius, y as f32 + dy);
        let samples: [f32; SAMPLES] =
            std::array::from_fn(|i| edge((i as f32 + 0.5) / SAMPLES as f32));
        for x in edge(1.).floor() as usize..edge(0.).ceil() as usize {
            let coverage = samples
                .iter()
                .map(|s| (x as f32 + 1. - s).clamp(0., 1.))
                .sum::<f32>()
                / SAMPLES as f32;
            for row in [
                pad - offset + y as usize,
                height - pad - offset - 1 - y as usize,
            ] {
                for (col, ink) in [(pad + x, left), (width - pad - x - 1, right)] {
                    let pixel = &mut pixels[row * width + col];
                    let shadow = (*pixel >> 24) as f32;
                    let a = (255. * coverage + shadow * (1. - coverage)).round() as u32;
                    let channel = ((ink & 255) as f32 * coverage).round() as u32;
                    *pixel = (a << 24) | gray(channel);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_corner_blends_between_the_shadow_and_the_frame() {
        for surface in [Surface::Main, Surface::Dialog] {
            for dpi in [96, 120, 144, 168, 192] {
                let pad = scale(SPREAD, dpi) as usize;
                let offset = scale(OFFSET, dpi) as usize;
                let radius = scale(surface.diameter(), dpi) as usize / 2;
                let w = pad * 6;
                let mut pixels = vec![0; w * w];
                raster(&mut pixels, w, dpi, surface);
                for row in [pad - offset, w - pad - offset - 1] {
                    for side in [false, true] {
                        let mut partial = 0;
                        for x in 0..radius {
                            let col = if side { w - pad - 1 - x } else { pad + x };
                            let c = pixels[row * w + col];
                            if c & 255 > 0 && (c >> 24) < 255 {
                                partial += 1;
                            }
                        }
                        assert!(partial >= 3, "DPI {dpi} partial {partial}");
                    }
                }
            }
        }
    }

    #[test]
    fn shadow_fades_smoothly_around_all_four_corners() {
        for dpi in [96, 120, 144, 192] {
            let pad = scale(SPREAD, dpi) as usize;
            let w = pad * 6 + 1;
            let mut pixels = vec![0; w * w];
            raster(&mut pixels, w, dpi, Surface::Main);
            let at = |x: usize, y: usize| pixels[y * w + x] >> 24;
            let mid = w / 2;
            assert_eq!(at(0, mid), 0);
            assert!(at(pad, pad) < at(pad, mid));
            assert!(at(pad, mid) > at(pad / 2, mid));
            for x in 0..pad {
                assert_eq!(at(x, mid), at(mid, w - 1 - x));
                assert_eq!(at(x, x), at(w - 1 - x, w - 1 - x));
                assert!((0..=10).contains(&(at(x + 1, mid) as i32 - at(x, mid) as i32)));
            }
        }
    }
}
