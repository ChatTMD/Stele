use std::cell::RefCell;
use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::{Gdi::HDC, GdiPlus::*};

pub struct GraphicsLibrary(usize);

impl GraphicsLibrary {
    pub fn start() -> Option<Self> {
        let mut token = 0;
        let settings = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        (unsafe { GdiplusStartup(&mut token, &settings, null_mut()) } == Ok).then(|| Self(token))
    }
}

impl Drop for GraphicsLibrary {
    fn drop(&mut self) {
        unsafe { GdiplusShutdown(self.0) };
    }
}

struct Surface(*mut GpGraphics);

impl Surface {
    fn new(dc: HDC) -> Option<Self> {
        unsafe {
            let mut graphics = null_mut();
            if GdipCreateFromHDC(dc, &mut graphics) != Ok {
                return None;
            }
            GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            Some(Self(graphics))
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe { GdipDeleteGraphics(self.0) };
    }
}

// Rasterize once at the icon's native size. Black/white composites preserve
// transparency for both legacy mask icons and modern alpha icons.
pub struct IconImage {
    image: *mut GpImage,
    pixels: Vec<u32>,
}

impl IconImage {
    const PARGB: i32 = 0x000e_200b;
    const ARGB: i32 = 0x0026_200a;

    pub fn new(icon: windows_sys::Win32::UI::WindowsAndMessaging::HICON) -> Option<Self> {
        use windows_sys::Win32::Graphics::Gdi::*;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        unsafe {
            let mut info = ICONINFO::default();
            if GetIconInfo(icon, &mut info) == 0 {
                return None;
            }
            let mut bm = BITMAP::default();
            GetObjectW(
                info.hbmColor,
                size_of::<BITMAP>() as i32,
                (&mut bm as *mut BITMAP).cast(),
            );
            DeleteObject(info.hbmMask);
            DeleteObject(info.hbmColor);
            let n = bm.bmWidth;
            if !(1..=512).contains(&n) || n != bm.bmHeight {
                return None;
            }
            let mut dib = BITMAPINFO::default();
            dib.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: n,
                biHeight: -n,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bits = null_mut();
            let bmp = CreateDIBSection(dc, &dib, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bmp);
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (n * n) as usize);
            let mut render = |bg| {
                pixels.fill(bg);
                let ok = DrawIconEx(dc, 0, 0, icon, n, n, 0, null_mut(), DI_NORMAL);
                GdiFlush();
                (ok != 0).then(|| pixels.to_vec())
            };
            let black = render(0);
            let white = render(0x00ffffff);
            SelectObject(dc, old);
            DeleteObject(bmp);
            DeleteDC(dc);
            let mut pixels = black?;
            for (p, w) in pixels.iter_mut().zip(white?) {
                let alpha = 255 - (w & 255).saturating_sub(*p & 255);
                *p = (*p & 0xffffff) | (alpha << 24);
            }
            Self::from_pixels(n, pixels, Self::PARGB)
        }
    }

    fn from_pixels(n: i32, mut pixels: Vec<u32>, format: i32) -> Option<Self> {
        assert_eq!(pixels.len(), (n * n) as usize);
        unsafe {
            let mut bitmap = null_mut();
            if GdipCreateBitmapFromScan0(
                n,
                n,
                4 * n,
                format,
                pixels.as_mut_ptr().cast(),
                &mut bitmap,
            ) != Ok
            {
                return None;
            }
            Some(Self {
                image: bitmap.cast(),
                pixels,
            })
        }
    }

    pub fn draw(&self, dc: HDC, x: i32, y: i32, size: i32) -> bool {
        let Some(g) = Surface::new(dc) else {
            return false;
        };
        self.render(&g, x, y, size)
    }

    fn render(&self, g: &Surface, x: i32, y: i32, size: i32) -> bool {
        unsafe {
            GdipSetPixelOffsetMode(g.0, PixelOffsetModeHalf);
            GdipSetInterpolationMode(g.0, InterpolationModeHighQualityBicubic);
            GdipDrawImageRectI(g.0, self.image, x, y, size, size) == Ok
        }
    }
}
impl Drop for IconImage {
    fn drop(&mut self) {
        unsafe {
            GdipDisposeImage(self.image);
        }
    }
}

#[cfg(test)]
#[test]
fn reduced_icon_blends_a_hard_alpha_edge() {
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let _lib = GraphicsLibrary::start().unwrap();
    unsafe {
        let mask = [0u8; 128];
        let pixels: Vec<u32> = (0..1024)
            .map(|i| if i % 32 < 16 { 0xffffffff } else { 0 })
            .collect();
        let handle = CreateIcon(
            null_mut(),
            32,
            32,
            1,
            32,
            mask.as_ptr(),
            pixels.as_ptr().cast(),
        );
        assert!(!handle.is_null());
        let native = StockIcon(handle);
        let image = IconImage::new(native.0).unwrap();
        let scaled = native.scaled(13).unwrap();
        let dc = CreateCompatibleDC(null_mut());
        let bmp = CreateBitmap(13, 13, 1, 32, std::ptr::null());
        let old = SelectObject(dc, bmp);
        PatBlt(dc, 0, 0, 13, 13, BLACKNESS);
        assert!(image.draw(dc, 0, 0, 13));
        let sample = |x| GetPixel(dc, x, 6) & 255;
        let direct = (sample(2), sample(6), sample(10));
        PatBlt(dc, 0, 0, 13, 13, BLACKNESS);
        assert_ne!(
            DrawIconEx(dc, 0, 0, scaled.0, 13, 13, 0, null_mut(), DI_NORMAL),
            0
        );
        let cached = (sample(2), sample(6), sample(10));
        SelectObject(dc, old);
        DeleteObject(bmp);
        DeleteDC(dc);
        // Also catch double premultiplication in the cached Windows icon.
        assert!(direct.1.abs_diff(cached.1) <= 2, "{direct:?} vs {cached:?}");
        for values in [direct, cached] {
            assert!(
                values.0 > 245 && (15..240).contains(&values.1) && values.2 < 10,
                "{values:?}"
            );
        }
    }
}

pub struct Portrait(*mut GpImage, u32);

impl Portrait {
    pub fn load(path: &Path) -> Option<Self> {
        let file: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            let mut bitmap = null_mut();
            if GdipCreateBitmapFromFile(file.as_ptr(), &mut bitmap) != Ok {
                return None;
            }
            let source = Self(bitmap.cast(), 0);
            let mut width = 0;
            let mut height = 0;
            GdipGetImageWidth(source.0, &mut width);
            GdipGetImageHeight(source.0, &mut height);
            if !(1..=2048).contains(&width) || !(1..=2048).contains(&height) {
                return None;
            }
            // Clone the pixels so Chrome or Edge can replace its cache while Stele is open.
            const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x0026_200a;
            let side = width.min(height);
            let mut copy = null_mut();
            (GdipCloneBitmapAreaI(
                ((width - side) / 2) as i32,
                ((height - side) / 2) as i32,
                side as i32,
                side as i32,
                PIXEL_FORMAT_32BPP_ARGB,
                bitmap,
                &mut copy,
            ) == Ok)
                .then(|| Self(copy.cast(), side))
        }
    }

    pub fn draw(&self, dc: HDC, x: i32, y: i32, size: i32) -> bool {
        let Some(surface) = Surface::new(dc) else {
            return false;
        };
        unsafe {
            let mut texture = null_mut();
            if GdipCreateTexture(self.0, WrapModeClamp, &mut texture) != Ok {
                return false;
            }
            let ratio = size as f32 / self.1 as f32;
            let mut transform = null_mut();
            let ready =
                GdipCreateMatrix2(ratio, 0.0, 0.0, ratio, x as f32, y as f32, &mut transform) == Ok;
            if ready {
                GdipSetTextureTransform(texture, transform);
                GdipDeleteMatrix(transform);
            }
            GdipSetPixelOffsetMode(surface.0, PixelOffsetModeHalf);
            GdipSetInterpolationMode(surface.0, InterpolationModeHighQualityBicubic);
            let success =
                ready && GdipFillEllipseI(surface.0, texture.cast(), x, y, size, size) == Ok;
            GdipDeleteBrush(texture.cast());
            success
        }
    }
}

impl Drop for Portrait {
    fn drop(&mut self) {
        unsafe { GdipDisposeImage(self.0) };
    }
}

// Separable five-pixel box blur with replicated edge pixels. The running
// sum keeps each RGB channel in a separate 16-bit lane (max 5 * 255).
fn blur_icon(pixels: &mut [u32; 256]) {
    for step in [1usize, 16, 1, 16, 1, 16] {
        let prev = *pixels;
        for line in 0..16 {
            let base = if step == 1 { line * 16 } else { line };
            let sample = |x: usize| {
                let p = prev[base + x * step] as u64;
                (p & 255) | ((p & 0xff00) << 8) | ((p & 0xff0000) << 16)
            };
            let mut sum = 3 * sample(0) + sample(1) + sample(2);
            for x in 0usize..16 {
                let b = (sum & 0xffff) / 5;
                let g = ((sum >> 16) & 0xffff) / 5;
                let r = (sum >> 32) / 5;
                pixels[base + x * step] = (b | (g << 8) | (r << 16)) as u32;
                sum -= sample(x.saturating_sub(2));
                sum += sample((x + 3).min(15));
            }
        }
    }
}

#[test]
fn blur_matches_independent_channel_averages() {
    let mut expected = std::array::from_fn(|i| (i as u32).wrapping_mul(0x7f5583fd));
    let mut actual = expected;
    blur_icon(&mut actual);
    for step in [1usize, 16, 1, 16, 1, 16] {
        let prev = expected;
        for (i, value) in expected.iter_mut().enumerate() {
            *value = 0;
            let x = (i / step % 16) as i32;
            for shift in [0, 8, 16] {
                let sum: u32 = (-2..=2)
                    .map(|dx| {
                        let j = i + (x + dx).clamp(0, 15) as usize * step - x as usize * step;
                        (prev[j] >> shift) & 255
                    })
                    .sum();
                *value |= (sum / 5) << shift;
            }
        }
    }
    assert_eq!(actual, expected);
}

// Cache a tiny, low-pass filtered copy of the software icon. Enlarging the
// center crop through a rounded texture keeps the foreground text legible.
pub struct IconBlur {
    image: *mut GpImage,
    pixels: Box<[u32; 256]>,
}
impl IconBlur {
    pub unsafe fn new(draw: impl FnOnce(HDC)) -> Option<Self> {
        use windows_sys::Win32::Graphics::Gdi::*;
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let mut dib = BITMAPINFO::default();
            dib.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: 16,
                biHeight: -16,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &dib, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            draw(dc);
            GdiFlush();
            let mut pixels = Box::new([0u32; 256]);
            pixels.copy_from_slice(std::slice::from_raw_parts(bits.cast::<u32>(), 256));
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            blur_icon(&mut pixels);
            for pixel in pixels.iter_mut() {
                let mut value = 0xff000000;
                for shift in [0, 8, 16] {
                    value |= (12 + ((*pixel >> shift) & 255) * 43 / 100) << shift;
                }
                *pixel = value;
            }
            let mut bitmap = null_mut();
            if GdipCreateBitmapFromScan0(
                16,
                16,
                64,
                0x0026_200a,
                pixels.as_mut_ptr().cast(),
                &mut bitmap,
            ) != Ok
            {
                return None;
            }
            Some(Self {
                image: bitmap.cast(),
                pixels,
            })
        }
    }
    // The smallest map cells only have room for a solid COLORREF.
    pub fn center_color(&self) -> u32 {
        let [b, g, r, _] = self.pixels[8 * 16 + 8].to_le_bytes();
        u32::from_le_bytes([r, g, b, 0])
    }

    pub fn draw(&self, dc: HDC, b: RECT, radius: i32, light: u8) {
        let Some(g) = Surface::new(dc) else { return };
        unsafe {
            let (w, h) = ((b.right - b.left) as f32, (b.bottom - b.top) as f32);
            let side = w.max(h) * 1.16;
            let mut texture = null_mut();
            if GdipCreateTexture(self.image, WrapModeClamp, &mut texture) != Ok {
                return;
            }
            let path = rounded_path(b.left as f32, b.top as f32, w, h, radius as f32);
            if !path.is_null() {
                GdipSetPixelOffsetMode(g.0, PixelOffsetModeHalf);
                GdipSetInterpolationMode(g.0, InterpolationModeBilinear);
                GdipTranslateTextureTransform(
                    texture,
                    b.left as f32 + (w - side) * 0.5,
                    b.top as f32 + (h - side) * 0.5,
                    MatrixOrderAppend,
                );
                GdipScaleTextureTransform(texture, side / 16., side / 16., MatrixOrderPrepend);
                GdipFillPath(g.0, texture.cast(), path);
                if light > 0 {
                    let mut brush = null_mut();
                    if GdipCreateSolidFill(((light as u32) << 24) | 0xffffff, &mut brush) == Ok {
                        GdipFillPath(g.0, brush.cast(), path);
                        GdipDeleteBrush(brush.cast());
                    }
                }
                GdipDeletePath(path);
            }
            GdipDeleteBrush(texture.cast());
        }
    }
}
impl Drop for IconBlur {
    fn drop(&mut self) {
        unsafe {
            GdipDisposeImage(self.image);
        }
    }
}

#[derive(Clone, Copy)]
pub enum Glyph {
    Minimize,
    Maximize,
    Restore,
    Close,
    Sidebar,
    Uninstall,
    RecycleBin,
    EmptyRecycleBin,
    ForceUninstall,
    Track,
    SignOut,
    Pause,
    Resume,
    Clock,
    Settings,
    Disclosure(f32),
    Update,
    Search,
    Privacy,
    Programs,
    List,
    Treemap,
    Startup,
    Application,
    Document,
    Folder,
    Profile,
    Display,
    Chevron { up: bool },
    Check,
    CheckProgress(f32),
}

pub fn rounded_rect(dc: HDC, bounds: RECT, diameter: i32, fill: u32) {
    let Some(surface) = Surface::new(dc) else {
        return;
    };
    let width = (bounds.right - bounds.left) as f32;
    let height = (bounds.bottom - bounds.top) as f32;
    if width <= 1.0 || height <= 1.0 {
        return;
    }
    unsafe {
        GdipSetPixelOffsetMode(surface.0, PixelOffsetModeHalf);
        let path = rounded_path(
            bounds.left as f32,
            bounds.top as f32,
            width,
            height,
            diameter as f32 / 2.0,
        );
        if path.is_null() {
            return;
        }
        let mut brush = null_mut();
        if GdipCreateSolidFill(opaque_argb(fill), &mut brush) == Ok {
            GdipFillPath(surface.0, brush.cast(), path);
            GdipDeleteBrush(brush.cast());
        }
        GdipDeletePath(path);
    }
}

fn opaque_argb(color: u32) -> u32 {
    0xff000000 | ((color & 0xff) << 16) | (color & 0xff00) | ((color >> 16) & 0xff)
}

// Stroke width in the same 24-unit grid as the glyph outlines.
const GLYPH_STROKE: f32 = 2.2;

#[cfg(test)]
#[test]
fn windows_folder_and_bin_icons_draw_at_menu_and_map_sizes() {
    use windows_sys::Win32::Graphics::Gdi::*;
    let _com = crate::system::shell_apartment().unwrap();
    let _lib = GraphicsLibrary::start().unwrap();
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let bmp = CreateBitmap(40, 40, 1, 32, std::ptr::null());
        let old = SelectObject(dc, bmp);
        let sizes = [12, 16, 19, 24, 38];
        for size in sizes {
            for glyph in [Glyph::Folder, Glyph::RecycleBin, Glyph::EmptyRecycleBin] {
                PatBlt(dc, 0, 0, 40, 40, BLACKNESS);
                assert!(draw_stock_icon(dc, 0, 0, size, glyph));
                assert!((0..size).any(|x| GetPixel(dc, x, size / 2) != 0));
                assert_eq!(GetPixel(dc, 39, 39), 0);
            }
        }
        assert_eq!(
            STOCK_ICONS.with_borrow(|cache| cache.len()),
            sizes.len() * 3
        );
        reset_stock_icons();
        assert!(STOCK_ICONS.with_borrow(|cache| cache.is_empty()));
        assert!(draw_stock_icon(dc, 0, 0, 19, Glyph::Folder));
        SelectObject(dc, old);
        DeleteObject(bmp);
        DeleteDC(dc);
    }
}

struct StockIcon(windows_sys::Win32::UI::WindowsAndMessaging::HICON);

impl StockIcon {
    // DrawIconEx stretches without filtering. Resample the transparent pixels
    // once, then let Windows composite an exact-size icon on any background.
    fn scaled(&self, size: i32) -> Option<Self> {
        if !(1..=512).contains(&size) {
            return None;
        }
        let source = IconImage::new(self.0)?;
        let target =
            IconImage::from_pixels(size, vec![0; (size * size) as usize], IconImage::ARGB)?;
        unsafe {
            let mut graphics = null_mut();
            if GdipGetImageGraphicsContext(target.image, &mut graphics) != Ok {
                return None;
            }
            let surface = Surface(graphics);
            if !source.render(&surface, 0, 0, size) {
                return None;
            }
            drop(surface);
            // Pass straight ARGB to CreateIcon. Using premultiplied pixels here
            // would apply alpha twice and leave dark rims on light backgrounds.
            let mask = vec![0u8; ((size + 31) / 32 * 4 * size) as usize];
            let icon = windows_sys::Win32::UI::WindowsAndMessaging::CreateIcon(
                null_mut(),
                size,
                size,
                1,
                32,
                mask.as_ptr(),
                target.pixels.as_ptr().cast(),
            );
            (!icon.is_null()).then(|| Self(icon))
        }
    }
}

impl Drop for StockIcon {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon(self.0) };
    }
}

thread_local! {
    // One native handle per Shell icon and size, shared by every folder row,
    // map tile and action. Never query the filesystem from the paint loop.
    static STOCK_ICONS: RefCell<HashMap<(i32, i32), Option<StockIcon>>> = RefCell::default();
}

pub fn reset_stock_icons() {
    STOCK_ICONS.with_borrow_mut(|cache| cache.clear());
}

fn draw_stock_icon(dc: HDC, x: i32, y: i32, size: i32, glyph: Glyph) -> bool {
    use windows_sys::Win32::UI::Shell::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DrawIconEx};
    let id = match glyph {
        Glyph::Folder => SIID_FOLDER,
        Glyph::RecycleBin => SIID_RECYCLERFULL,
        Glyph::EmptyRecycleBin => SIID_RECYCLER,
        _ => return false,
    };
    let key = (id, size);
    let draw = |icon: &Option<StockIcon>| {
        icon.as_ref().is_some_and(|icon| unsafe {
            DrawIconEx(dc, x, y, icon.0, size, size, 0, null_mut(), DI_NORMAL) != 0
        })
    };
    if let Some(drawn) = STOCK_ICONS.with_borrow(|cache| cache.get(&key).map(draw)) {
        return drawn;
    }
    // Shell calls can dispatch window messages, so hold no cache borrow here.
    let mut info = SHSTOCKICONINFO {
        cbSize: size_of::<SHSTOCKICONINFO>() as u32,
        ..Default::default()
    };
    let hr = unsafe { SHGetStockIconInfo(id, SHGSI_ICON | SHGSI_LARGEICON, &mut info) };
    let icon = (hr >= 0 && !info.hIcon.is_null()).then(|| {
        let native = StockIcon(info.hIcon);
        native.scaled(size).unwrap_or(native)
    });
    let drawn = draw(&icon);
    STOCK_ICONS.with_borrow_mut(|cache| cache.insert(key, icon));
    drawn
}

pub fn glyph(dc: HDC, x: i32, y: i32, size: i32, color: u32, glyph: Glyph) {
    if draw_stock_icon(dc, x, y, size, glyph) {
        return;
    }
    let Some(surface) = Surface::new(dc) else {
        return;
    };
    let color = opaque_argb(color);
    let unit = size as f32 / 24.0;
    let mut pen = null_mut();
    unsafe {
        GdipSetPixelOffsetMode(surface.0, PixelOffsetModeHalf);
        let thickness = if matches!(glyph, Glyph::Check | Glyph::CheckProgress(_)) {
            GLYPH_STROKE + 0.75
        } else {
            GLYPH_STROKE
        };
        if GdipCreatePen1(color, (unit * thickness).max(1.0), UnitPixel, &mut pen) != Ok {
            return;
        }
        GdipSetPenStartCap(pen, LineCapRound);
        GdipSetPenEndCap(pen, LineCapRound);
        GdipSetPenLineJoin(pen, LineJoinRound);
        let icon = Outline {
            graphics: surface.0,
            pen,
            x: x as f32,
            y: y as f32,
            unit,
        };
        match glyph {
            Glyph::Minimize => icon.line(&[(5.0, 12.0), (19.0, 12.0)]),
            Glyph::Maximize => icon.rounded(5.0, 5.0, 14.0, 14.0, 2.0),
            Glyph::Restore => {
                icon.rounded(4.0, 8.0, 12.0, 12.0, 2.0);
                icon.line(&[
                    (8.0, 5.0),
                    (8.0, 4.0),
                    (20.0, 4.0),
                    (20.0, 16.0),
                    (19.0, 16.0),
                ]);
            }
            Glyph::Close => {
                icon.line(&[(5.5, 5.5), (18.5, 18.5)]);
                icon.line(&[(18.5, 5.5), (5.5, 18.5)]);
            }
            Glyph::Sidebar => {
                icon.rounded(2.5, 3.5, 19., 17., 3.5);
                icon.line(&[(9., 3.5), (9., 20.5)]);
            }
            Glyph::Uninstall
            | Glyph::ForceUninstall
            | Glyph::RecycleBin
            | Glyph::EmptyRecycleBin => {
                icon.line(&[(3., 6.), (21., 6.)]);
                icon.line(&[(9., 6.), (9., 3.), (15., 3.), (15., 6.)]);
                icon.line(&[
                    (5., 6.),
                    (6., 20.),
                    (7., 21.),
                    (17., 21.),
                    (18., 20.),
                    (19., 6.),
                ]);
                if matches!(glyph, Glyph::ForceUninstall) {
                    icon.line(&[(9.5, 11.), (14.5, 16.)]);
                    icon.line(&[(14.5, 11.), (9.5, 16.)]);
                } else {
                    for x in [10., 14.] {
                        icon.line(&[(x, 10.5), (x, 16.5)]);
                    }
                }
            }
            Glyph::Track => {
                icon.circle(5., 5., 14.);
                icon.circle(10., 10., 4.);
                for (x, y) in [(1., 0.), (0., 1.), (-1., 0.), (0., -1.)] {
                    icon.line(&[(12. + 7. * x, 12. + 7. * y), (12. + 9.5 * x, 12. + 9.5 * y)]);
                }
            }
            Glyph::SignOut => {
                icon.line(&[
                    (10., 4.),
                    (5., 4.),
                    (3., 6.),
                    (3., 18.),
                    (5., 20.),
                    (10., 20.),
                ]);
                icon.line(&[(9., 12.), (21., 12.)]);
                icon.line(&[(16., 7.), (21., 12.), (16., 17.)]);
            }
            Glyph::Pause | Glyph::Resume | Glyph::Clock => {
                icon.circle(3., 3., 18.);
                match glyph {
                    Glyph::Pause => {
                        icon.line(&[(9.5, 9.), (9.5, 15.)]);
                        icon.line(&[(14.5, 9.), (14.5, 15.)]);
                    }
                    Glyph::Resume => icon.line(&[(10., 8.), (16., 12.), (10., 16.), (10., 8.)]),
                    _ => icon.line(&[(12., 7.), (12., 12.), (15., 14.)]),
                }
            }
            Glyph::Disclosure(fold) => {
                let (sin, cos) = (fold * std::f32::consts::FRAC_PI_2).sin_cos();
                let rotate = |x: f32, y: f32| (12.0 + x * cos + y * sin, 12.0 - x * sin + y * cos);
                icon.line(&[rotate(-7.0, -3.5), rotate(0.0, 3.5), rotate(7.0, -3.5)]);
            }
            Glyph::Settings => {
                for (y, x) in [(5.0, 8.0), (12.0, 16.0), (19.0, 10.0)] {
                    icon.line(&[(3.0, y), (x - 2.2, y)]);
                    icon.circle(x - 2.2, y - 2.2, 4.4);
                    icon.line(&[(x + 2.2, y), (21.0, y)]);
                }
            }
            Glyph::Update => {
                icon.circle(3.0, 3.0, 18.0);
                icon.line(&[(8.0, 11.6), (12.0, 7.6), (16.0, 11.6)]);
                icon.line(&[(12.0, 7.6), (12.0, 16.2)]);
            }
            Glyph::Search => {
                icon.circle(3.5, 3.5, 11.8);
                icon.line(&[(14.1, 14.1), (20.4, 20.4)]);
            }
            Glyph::Privacy => {
                icon.line(&[(12.0, 2.8), (20.0, 6.0), (20.0, 12.5)]);
                icon.arc(4.0, 5.0, 16.0, 16.0, 0.0, 180.0);
                icon.line(&[(4.0, 12.5), (4.0, 6.0), (12.0, 2.8)]);
                icon.line(&[(8.9, 11.8), (11.2, 14.1), (15.4, 9.9)]);
            }
            Glyph::List => {
                for y in [5., 12., 19.] {
                    icon.line(&[(3., y), (4., y)]);
                    icon.line(&[(9., y), (21., y)]);
                }
            }
            Glyph::Startup => {
                icon.line(&[(12., 3.), (12., 13.)]);
                icon.arc(3., 3., 18., 18., -55., 290.);
            }
            Glyph::Treemap => {
                icon.rounded(3., 3., 18., 18., 3.);
                icon.line(&[(11., 3.), (11., 21.)]);
                icon.line(&[(11., 12.), (21., 12.)]);
            }
            Glyph::Programs => {
                icon.rounded(3.0, 3.0, 7.2, 7.2, 1.8);
                icon.rounded(13.8, 3.0, 7.2, 7.2, 1.8);
                icon.rounded(3.0, 13.8, 7.2, 7.2, 1.8);
                icon.rounded(13.8, 13.8, 7.2, 7.2, 1.8);
            }
            Glyph::Folder => {
                icon.contour(&[
                    (3., 16.5),
                    (3., 7.2),
                    (3., 4.5),
                    (5.7, 4.5),
                    (8.4, 4.5),
                    (9.6, 4.5),
                    (10.5, 5.5),
                    (11.7, 6.8),
                    (12.4, 7.5),
                    (13.6, 7.5),
                    (18.3, 7.5),
                    (21., 7.5),
                    (21., 10.2),
                    (21., 16.5),
                    (21., 19.5),
                    (18., 19.5),
                    (6., 19.5),
                    (3., 19.5),
                    (3., 16.5),
                ]);
                icon.line(&[(3.6, 11.), (20.4, 11.)]);
            }
            Glyph::Document => {
                icon.contour(&[
                    (5., 18.),
                    (5., 6.),
                    (5., 3.),
                    (8., 3.),
                    (12., 3.),
                    (13.1, 3.),
                    (13.9, 3.8),
                    (18.2, 8.1),
                    (19., 8.9),
                    (19., 10.),
                    (19., 18.),
                    (19., 21.),
                    (16., 21.),
                    (8., 21.),
                    (5., 21.),
                    (5., 18.),
                ]);
                icon.contour(&[
                    (12.8, 3.6),
                    (12.8, 7.),
                    (12.8, 9.2),
                    (15., 9.2),
                    (18.5, 9.2),
                ]);
                icon.line(&[(9., 13.), (15., 13.)]);
                icon.line(&[(9., 17.), (13., 17.)]);
            }
            Glyph::Application => {
                icon.rounded(3.5, 5.3, 17.0, 13.4, 2.6);
                icon.line(&[(4.0, 10.0), (20.0, 10.0)]);
                icon.line(&[(7.5, 14.0), (12.5, 14.0)]);
            }
            Glyph::Profile => {
                icon.circle(8.0, 4.0, 8.0);
                icon.arc(4.0, 14.0, 16.0, 10.0, 180.0, 180.0);
            }
            Glyph::Display => {
                icon.rounded(2.8, 4.0, 18.4, 12.6, 2.2);
                icon.line(&[(12.0, 16.7), (12.0, 20.0)]);
                icon.line(&[(7.8, 20.0), (16.2, 20.0)]);
            }
            Glyph::Chevron { up } => {
                let (outer, middle) = if up { (15.0, 8.0) } else { (9.0, 16.0) };
                icon.line(&[(5.0, outer), (12.0, middle), (19.0, outer)]);
            }
            Glyph::Check | Glyph::CheckProgress(_) => {
                let t = if let Glyph::CheckProgress(t) = glyph {
                    t.clamp(0., 1.)
                } else {
                    1.
                };
                let first = (t * 3.).min(1.);
                let second = ((t * 3. - 1.) / 2.).max(0.);
                if second == 0. {
                    icon.line(&[(4.5, 12.), (4.5 + first * 5., 12. + first * 5.)]);
                } else {
                    icon.line(&[
                        (4.5, 12.),
                        (9.5, 17.),
                        (9.5 + second * 10., 17. - second * 9.5),
                    ]);
                }
            }
        }
        GdipDeletePen(pen);
    }
}

struct Outline {
    graphics: *mut GpGraphics,
    pen: *mut GpPen,
    x: f32,
    y: f32,
    unit: f32,
}

impl Outline {
    // First point, then straight endpoint / quadratic control / curved endpoint.
    fn contour(&self, points: &[(f32, f32)]) {
        let mut line = vec![points[0]];
        for part in points[1..].chunks(3) {
            let (x, y) = part[0];
            line.push((x, y));
            if let [_, (cx, cy), (end_x, end_y)] = *part {
                for step in 1..=6 {
                    let t = step as f32 / 6.;
                    let u = 1. - t;
                    line.push((
                        u * u * x + 2. * u * t * cx + t * t * end_x,
                        u * u * y + 2. * u * t * cy + t * t * end_y,
                    ));
                }
            }
        }
        self.line(&line);
    }

    fn line(&self, points: &[(f32, f32)]) {
        let points: Vec<_> = points
            .iter()
            .map(|&(x, y)| PointF {
                X: self.x + x * self.unit,
                Y: self.y + y * self.unit,
            })
            .collect();
        unsafe {
            GdipDrawLines(
                self.graphics,
                self.pen,
                points.as_ptr(),
                points.len() as i32,
            );
        }
    }

    fn arc(&self, x: f32, y: f32, w: f32, h: f32, start: f32, angle: f32) {
        unsafe {
            GdipDrawArc(
                self.graphics,
                self.pen,
                self.x + x * self.unit,
                self.y + y * self.unit,
                w * self.unit,
                h * self.unit,
                start,
                angle,
            );
        }
    }

    fn circle(&self, x: f32, y: f32, size: f32) {
        unsafe {
            GdipDrawEllipse(
                self.graphics,
                self.pen,
                self.x + x * self.unit,
                self.y + y * self.unit,
                size * self.unit,
                size * self.unit,
            );
        }
    }

    fn rounded(&self, x: f32, y: f32, w: f32, h: f32, r: f32) {
        let path = rounded_path(
            self.x + x * self.unit,
            self.y + y * self.unit,
            w * self.unit,
            h * self.unit,
            r * self.unit,
        );
        if path.is_null() {
            return;
        }
        unsafe {
            GdipDrawPath(self.graphics, self.pen, path);
            GdipDeletePath(path);
        }
    }
}

fn rounded_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
    let d = (2.0 * r).min(w).min(h);
    let mut path = null_mut();
    unsafe {
        if GdipCreatePath(FillModeAlternate, &mut path) != Ok {
            return null_mut();
        }
        for (ox, oy, angle) in [
            (0.0, 0.0, 180.0),
            (w - d, 0.0, 270.0),
            (w - d, h - d, 0.0),
            (0.0, h - d, 90.0),
        ] {
            GdipAddPathArc(path, x + ox, y + oy, d, d, angle, 90.0);
        }
        GdipClosePathFigure(path);
    }
    path
}
