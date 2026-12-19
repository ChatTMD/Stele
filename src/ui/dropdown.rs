use super::*;

pub(super) const TIMER: usize = 0x635;
const OPEN_MS: f32 = 145.;
const CLOSE_MS: f32 = 125.;
const REC_ON: *const u16 = windows_sys::core::w!("Stele.Dropdown");
const FADE_CLASS: *const u16 = windows_sys::core::w!("Stele.DropdownFade");

pub(super) struct Image {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    pixels: *mut u32,
    content: Vec<u32>,
    reveal: Option<Reveal>,
    width: i32,
    height: i32,
}

#[derive(Clone, Copy)]
struct Reveal {
    up: bool,
    height: i32,
    slide: i32,
    radius: f32,
}

impl Drop for Image {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

impl Image {
    #[cfg(test)]
    pub(super) unsafe fn smooth_corners(&self) -> bool {
        let pixels = std::slice::from_raw_parts(self.pixels, (self.width * self.height) as usize);
        pixels[0] == 0 && pixels.iter().any(|p| (1..255).contains(&(p >> 24)))
    }

    pub(super) unsafe fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 || width > 8192 || height > 8192 {
            return None;
        }
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() {
            return None;
        }
        let header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(dc, &header, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bitmap.is_null() {
            DeleteDC(dc);
            return None;
        }
        let previous = SelectObject(dc, bitmap);
        Some(Self {
            dc,
            bitmap,
            previous,
            pixels: bits.cast(),
            content: Vec::new(),
            reveal: None,
            width,
            height,
        })
    }
    pub(super) unsafe fn draw_menu(
        &mut self,
        hwnd: HWND,
        dpi: i32,
        alpha: u8,
        draw: impl FnOnce(&Paint, RECT),
    ) -> bool {
        let paint = Paint { dc: self.dc, dpi };
        draw(&paint, rect(0, 0, self.width, self.height));
        GdiFlush();
        let pixels =
            std::slice::from_raw_parts_mut(self.pixels, (self.width * self.height) as usize);
        for p in pixels.iter_mut() {
            *p |= 0xff000000;
        }
        round(
            pixels,
            self.width as usize,
            self.height as usize,
            paint.px(POPUP_FRAME_DIAMETER) as f32 * 0.5,
        );
        self.present(hwnd, alpha)
    }
    // Use the unmasked rows for both directions so the moving edge stays rounded.
    unsafe fn reveal(&self, frame: Reveal) {
        let (w, h) = (self.width, self.height);
        let top = if frame.up { h - frame.height } else { 0 };
        let slide = frame.slide.min(h - frame.height);
        let start = (w * if frame.up { top - slide } else { slide }) as usize;
        let a = (w * top) as usize;
        let z = (w * (top + frame.height)) as usize;
        let pixels = std::slice::from_raw_parts_mut(self.pixels, (w * h) as usize);
        pixels[a..z].copy_from_slice(&self.content[start..start + (z - a)]);
        pixels[..a].fill(0);
        pixels[z..].fill(0);
        round(
            &mut pixels[a..z],
            w as usize,
            frame.height as usize,
            frame.radius,
        );
    }

    unsafe fn present(&self, hwnd: HWND, alpha: u8) -> bool {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
            BlendFlags: 0,
        };
        UpdateLayeredWindow(
            hwnd,
            null_mut(),
            null(),
            &SIZE {
                cx: self.width,
                cy: self.height,
            },
            self.dc,
            &POINT::default(),
            0,
            &blend,
            ULW_ALPHA,
        ) != 0
    }
}

// Coverage of the rounded edge at pixel centers. ULW_ALPHA requires premultiplied RGB.
fn round(pixels: &mut [u32], width: usize, height: usize, radius: f32) {
    let r = radius.min(height as f32 / 2.).min(width as f32 / 2.);
    // The cached rows are opaque. Only pixels in the four corners need a mask.
    for y in 0..(r.ceil() as usize).min(height / 2) {
        let dy = (r - y as f32 - 0.5).max(0.);
        for x in 0..(r.ceil() as usize).min(width / 2) {
            let dx = (r - x as f32 - 0.5).max(0.);
            let alpha = ((r + 0.5 - dx.hypot(dy)).clamp(0., 1.) * 255.).round() as u32;
            if alpha == 255 {
                continue;
            }
            for row in [y, height - 1 - y] {
                for col in [x, width - 1 - x] {
                    let pix = &mut pixels[row * width + col];
                    let c = *pix;
                    *pix = (alpha << 24)
                        | (((c >> 16 & 255) * alpha / 255) << 16)
                        | (((c >> 8 & 255) * alpha / 255) << 8)
                        | ((c & 255) * alpha / 255);
                }
            }
        }
    }
}

struct Popup {
    combo: HWND,
    started: Cell<Option<Instant>>,
    image: RefCell<Option<Image>>,
    shown: Cell<bool>,
    opening: Cell<bool>,
    fading: Cell<HWND>,
    alpha: Cell<u8>,
}
pub(super) unsafe fn watch(list: HWND, combo: HWND) {
    let state = Box::into_raw(Box::new(Popup {
        combo,
        started: Cell::new(None),
        image: RefCell::new(None),
        shown: Cell::new(false),
        opening: Cell::new(false),
        fading: Cell::new(null_mut()),
        alpha: Cell::new(0),
    }));
    if SetPropW(list, REC_ON, state.cast()) == 0
        || SetWindowSubclass(list, Some(proc), 5, state as usize) == 0
    {
        RemovePropW(list, REC_ON);
        drop(Box::from_raw(state));
        return;
    }
    SetWindowLongPtrW(
        list,
        GWL_EXSTYLE,
        GetWindowLongPtrW(list, GWL_EXSTYLE) | WS_EX_LAYERED as isize,
    );
    disable_system_popup_border(list);
    motion::watch(list, false);
}

pub(super) unsafe fn opening(combo: HWND, opening: bool) {
    if let Some(list) = combo_list(combo)
        && let Some(popup) = GetPropW(list, REC_ON).cast::<Popup>().as_ref()
    {
        popup.opening.set(opening);
    }
}

impl Popup {
    unsafe fn show(&self, hwnd: HWND) {
        if !self.shown.replace(true) {
            let old = self.fading.replace(null_mut());
            if !old.is_null() && IsWindow(old) != 0 && GetPropW(old, REC_ON) == hwnd {
                DestroyWindow(old);
            }
            if motion::enabled() && SetTimer(hwnd, TIMER, 15, None) != 0 {
                self.started.set(Some(Instant::now()));
            }
        }
        self.paint(hwnd, false);
    }

    unsafe fn paint(&self, hwnd: HWND, animation_tick: bool) {
        if !self.shown.get() {
            return;
        }
        let mut b = RECT::default();
        let mut client = RECT::default();
        let mut origin = POINT::default();
        if GetWindowRect(hwnd, &mut b) == 0
            || GetClientRect(hwnd, &mut client) == 0
            || ClientToScreen(hwnd, &mut origin) == 0
        {
            return;
        }
        let (w, h) = (b.right - b.left, b.bottom - b.top);
        let Ok(mut slot) = self.image.try_borrow_mut() else {
            return;
        };
        if slot.as_ref().is_none_or(|i| i.width != w || i.height != h) {
            *slot = Image::new(w, h);
        }
        let Some(image) = slot.as_mut() else { return };
        let t = self.started.get().map_or(1., |s| {
            (s.elapsed().as_secs_f32() * 1000. / OPEN_MS).min(1.)
        });
        if t >= 1. {
            self.started.set(None);
            KillTimer(hwnd, TIMER);
        }
        let progress = t * t * (3. - 2. * t);
        let dpi = GetDpiForWindow(hwnd) as i32;
        let paint = Paint { dc: image.dc, dpi };
        let mut anchor = RECT::default();
        GetWindowRect(self.combo, &mut anchor);
        let up = b.bottom <= anchor.top;
        let height = (h as f32 * (0.45 + 0.55 * progress)).round() as i32;
        if !animation_tick || image.content.is_empty() {
            let left = origin.x - b.left;
            let offset = origin.y - b.top;
            paint.popup_surface(rect(0, 0, w, h));
            let selected = SendMessageW(hwnd, LB_GETCURSEL, 0, 0);
            let committed = GetWindowLongPtrW(self.combo, GWLP_USERDATA);
            let first = SendMessageW(hwnd, LB_GETTOPINDEX, 0, 0).max(0);
            let count = SendMessageW(hwnd, LB_GETCOUNT, 0, 0);
            for i in first..count {
                let mut row = RECT::default();
                if SendMessageW(
                    hwnd,
                    LB_GETITEMRECT,
                    i as usize,
                    (&mut row as *mut RECT) as isize,
                ) == LB_ERR as isize
                    || row.top >= client.bottom
                {
                    break;
                }
                let first_visible = i == first;
                let last_visible = i + 1 == count || row.bottom >= client.bottom;
                OffsetRect(&mut row, left, offset);
                let row = paint.dropdown_row_bounds(row, first_visible, last_visible);
                paint.combo_row(
                    self.combo,
                    hwnd,
                    i as u32,
                    row,
                    i == selected,
                    committed == i + 1,
                );
            }
            paint_popup_scrollbar(hwnd, &paint, b);
            GdiFlush();
            let source = std::slice::from_raw_parts(image.pixels, (w * h) as usize);
            image.content.clear();
            image
                .content
                .extend(source.iter().map(|pixel| pixel | 0xff000000));
        }
        let frame = Reveal {
            up,
            height,
            slide: ((1. - progress) * paint.px(10) as f32).round() as i32,
            radius: paint.px(POPUP_FRAME_DIAMETER) as f32 / 2.,
        };
        image.reveal = Some(frame);
        image.reveal(frame);
        let alpha = (255. * (0.15 + 0.85 * progress)).round() as u8;
        if image.present(hwnd, alpha) {
            self.alpha.set(alpha);
        } else {
            // A non-layerable native window still needs a usable list.
            SetWindowLongPtrW(
                hwnd,
                GWL_EXSTYLE,
                GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & !(WS_EX_LAYERED as isize),
            );
            round_popup_window(hwnd);
        }
    }
    unsafe fn hide(&self, hwnd: HWND) {
        if !self.shown.replace(false) {
            return;
        }
        self.started.set(None);
        KillTimer(hwnd, TIMER);
        if !motion::enabled() || self.alpha.get() == 0 {
            return;
        }
        let Some(image) = self.image.borrow_mut().take() else {
            return;
        };
        self.fading.set(fade_out(
            hwnd,
            GetAncestor(self.combo, GA_ROOT),
            image,
            self.alpha.replace(0),
        ));
    }
}

pub(super) unsafe fn fade_out(hwnd: HWND, owner: HWND, image: Image, alpha: u8) -> HWND {
    if !motion::enabled() || alpha == 0 {
        return null_mut();
    }
    let mut b = RECT::default();
    GetWindowRect(hwnd, &mut b);
    let instance = GetModuleHandleW(null());
    RegisterClassW(&WNDCLASSW {
        hInstance: instance,
        lpszClassName: FADE_CLASS,
        lpfnWndProc: Some(fade_proc),
        ..Default::default()
    });
    let overlay = CreateWindowExW(
        WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
        FADE_CLASS,
        null(),
        WS_POPUP,
        b.left,
        b.top,
        image.width,
        image.height,
        owner,
        null_mut(),
        instance,
        null(),
    );
    if overlay.is_null() {
        return null_mut();
    }
    image.present(overlay, alpha);
    let fade = Box::new(Fade {
        image,
        start: Instant::now(),
        alpha,
    });
    SetWindowLongPtrW(overlay, GWLP_USERDATA, Box::into_raw(fade) as isize);
    SetPropW(overlay, REC_ON, hwnd);
    ShowWindow(overlay, SW_SHOWNOACTIVATE);
    if SetTimer(overlay, TIMER, 15, None) == 0 {
        DestroyWindow(overlay);
        return null_mut();
    }
    overlay
}

struct Fade {
    image: Image,
    start: Instant,
    alpha: u8,
}
unsafe extern "system" fn fade_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Fade;
    if let Some(fade) = ptr.as_ref() {
        if msg == WM_TIMER && w == TIMER {
            let elapsed = fade.start.elapsed().as_secs_f32() * 1000.;
            if let Some(mut frame) = fade.image.reveal {
                let t = (elapsed / CLOSE_MS).min(1.);
                let progress = t * t * (3. - 2. * t);
                frame.height = (frame.height as f32 * (1. - progress)).round() as i32;
                if frame.height <= 0 {
                    DestroyWindow(hwnd);
                    return 0;
                }
                frame.slide +=
                    (progress * scale(10, GetDpiForWindow(hwnd) as i32) as f32).round() as i32;
                fade.image.reveal(frame);
                fade.image
                    .present(hwnd, (fade.alpha as f32 * (1. - progress * progress)) as u8);
            } else if elapsed >= 145. {
                DestroyWindow(hwnd);
            } else {
                fade.image.present(
                    hwnd,
                    (fade.alpha as f32 * (1. - elapsed / 145.).powi(2)) as u8,
                );
            }
            return 0;
        }
        if msg == WM_NCDESTROY {
            RemovePropW(hwnd, REC_ON);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
        }
    }
    DefWindowProcW(hwnd, msg, w, l)
}

unsafe extern "system" fn proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    let popup = &*(data as *const Popup);
    if msg == WM_NCDESTROY {
        KillTimer(hwnd, TIMER);
        RemovePropW(hwnd, POPUP_PAINT_PENDING);
        RemovePropW(hwnd, REC_ON);
        drop(Box::from_raw(data as *mut Popup));
        return DefSubclassProc(hwnd, msg, w, l);
    }
    if msg == PAINT_POPUP_RIM || (msg == WM_TIMER && w == TIMER) {
        if msg == PAINT_POPUP_RIM {
            RemovePropW(hwnd, POPUP_PAINT_PENDING);
        }
        if IsWindowVisible(hwnd) != 0 {
            if msg == WM_TIMER {
                popup.paint(hwnd, true);
            } else {
                popup.show(hwnd);
            }
        }
        return 0;
    }
    if msg == WM_SHOWWINDOW && w == 0
        || msg == WM_WINDOWPOSCHANGING
            && l != 0
            && (*(l as *const WINDOWPOS)).flags & SWP_HIDEWINDOW != 0
    {
        popup.hide(hwnd);
    }
    if msg == WM_NCMOUSEMOVE && w == HTVSCROLL as usize {
        TrackMouseEvent(&mut TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE | TME_NONCLIENT,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        });
    }
    let result = DefSubclassProc(hwnd, msg, w, l);
    // The combo positions its list before the synchronous Windows slide.
    // Show the layered list at that position once, so only our timer animates it.
    if msg == WM_WINDOWPOSCHANGED
        && GetPropW(hwnd, REC_ON) == data as HANDLE
        && popup.opening.replace(false)
        && GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_LAYERED as isize != 0
        && IsWindowVisible(hwnd) == 0
    {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    if GetPropW(hwnd, REC_ON) == data as HANDLE && IsWindowVisible(hwnd) != 0 {
        if matches!(msg, WM_SHOWWINDOW | WM_WINDOWPOSCHANGED | WM_PAINT) && !popup.shown.get() {
            popup.show(hwnd);
        } else if matches!(
            msg,
            WM_PAINT
                | WM_VSCROLL
                | WM_MOUSEMOVE
                | WM_MOUSEWHEEL
                | WM_KEYDOWN
                | WM_NCLBUTTONDOWN
                | WM_NCLBUTTONUP
                | WM_CAPTURECHANGED
                | WM_NCMOUSEMOVE
                | WM_NCMOUSELEAVE
                | LB_SETTOPINDEX
        ) {
            queue_popup_paint(hwnd);
        }
    }
    result
}

#[cfg(test)]
pub(super) unsafe fn visible_height(hwnd: HWND) -> i32 {
    let fade = &*(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Fade);
    let image = &fade.image;
    let pixels = std::slice::from_raw_parts(image.pixels, (image.width * image.height) as usize);
    pixels
        .chunks_exact(image.width as usize)
        .filter(|row| row[row.len() / 2] >> 24 != 0)
        .count() as i32
}

#[cfg(test)]
pub(super) unsafe fn status(hwnd: HWND) -> (bool, u8, HWND) {
    let p = &*GetPropW(hwnd, REC_ON).cast::<Popup>();
    (p.shown.get(), p.alpha.get(), p.fading.get())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropdown_highlights_touch_only_at_interior_edges() {
        let _graphics = GraphicsLibrary::start();
        unsafe {
            for dpi in [96, 120, 144, 168, 192] {
                for height in [disk::DRIVE_HEIGHT, POPUP_OPTION_HEIGHT] {
                    let w = scale(disk::DRIVE_WIDTH, dpi);
                    let h = scale(height, dpi);
                    let image = Image::new(w, 2 * h).unwrap();
                    let paint = Paint { dc: image.dc, dpi };
                    fill(image.dc, rect(0, 0, w, 2 * h), FIELD);
                    for i in 0..2 {
                        let row = paint.dropdown_row_bounds(
                            rect(0, i * h, w, (i + 1) * h),
                            i == 0,
                            i == 1,
                        );
                        paint.popup_option(
                            null_mut(),
                            i as u32,
                            row,
                            "",
                            TEXT,
                            i == 1,
                            OptionIcon::Check(i == 0),
                        );
                    }
                    let pad = paint.px(POPUP_OPTION_INSET);
                    assert_eq!(GetPixel(image.dc, w / 2, pad - 1), FIELD);
                    assert_eq!(GetPixel(image.dc, w / 2, pad), gray(57));
                    assert_eq!(GetPixel(image.dc, w / 2, h - 1), gray(57));
                    assert_eq!(GetPixel(image.dc, w / 2, h), gray(69));
                    assert_eq!(GetPixel(image.dc, w / 2, 2 * h - pad - 1), gray(69));
                    assert_eq!(GetPixel(image.dc, w / 2, 2 * h - pad), FIELD);
                    let single = paint.dropdown_row_bounds(rect(0, 0, w, h), true, true);
                    assert_eq!((single.top, single.bottom), (pad, h - pad));
                }
            }
        }
    }

    #[test]
    fn popup_edges_have_fractional_coverage() {
        let mut pixels = [0xffffffff; 40 * 40];
        super::round(&mut pixels, 40, 40, 9.);
        assert_eq!(pixels[0], 0);
        assert_eq!(pixels[20], 0xffffffff);
        assert!(pixels.iter().any(|c| (1..255).contains(&(c >> 24))));
    }
}
