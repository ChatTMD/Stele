use super::*;

const CLASS: *const u16 = windows_sys::core::w!("Stele.OptionMenu");

#[cfg(test)]
thread_local! {
    static INSPECT: Cell<Option<bool>> = const { Cell::new(None) };
    static DELETE_ITEM: Cell<Option<bool>> = const { Cell::new(None) };
    static DELETE_SINGLE: Cell<Option<bool>> = const { Cell::new(None) };
}

#[cfg(test)]
pub(super) unsafe fn test_folder_menu(map: HWND, tile: RECT) -> Option<bool> {
    let point = pack_point(POINT {
        x: (tile.left + tile.right) / 2,
        y: (tile.top + tile.bottom) / 2,
    });
    INSPECT.set(Some(false));
    SendMessageW(map, WM_RBUTTONUP, 0, point);
    assert_eq!(INSPECT.take(), Some(true));
    DELETE_SINGLE.take().or(DELETE_ITEM.take())
}

#[cfg(test)]
pub(super) unsafe fn test_deletion_options(ui: &Ui, owner: HWND) {
    use uninstall::RemovalKind::{File, Folder};
    let dir = std::env::current_dir()
        .unwrap()
        .join(format!("stele-menu-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("示例 文件,01.img");
    std::fs::write(&path, b"sample").unwrap();
    let mut bounds = RECT::default();
    GetWindowRect(ui.control(DISK_MAP), &mut bounds);
    let point = POINT {
        x: bounds.left + 16,
        y: bounds.top + 16,
    };
    let inspect = |system, kind| {
        INSPECT.set(Some(false));
        let target = if kind == uninstall::RemovalKind::Directory {
            &dir
        } else {
            &path
        };
        ui.source_menu(owner, point, target, system, kind);
        assert_eq!(INSPECT.take(), Some(true));
        (DELETE_SINGLE.take(), DELETE_ITEM.take())
    };
    assert_eq!(inspect(false, File), (Some(true), None));
    assert_eq!(inspect(true, File), (Some(false), None));
    assert_eq!(inspect(false, Folder), (None, Some(true)));
    assert_eq!(
        inspect(false, uninstall::RemovalKind::Directory),
        (None, Some(true))
    );
    assert_eq!(
        inspect(true, uninstall::RemovalKind::Directory),
        (None, Some(false))
    );
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

pub(super) struct Item {
    pub command: usize,
    pub glyph: Glyph,
    pub label: &'static str,
    pub enabled: bool,
    pub color: u32,
}

struct Menu<'a> {
    items: &'a [Item],
    image: RefCell<Option<dropdown::Image>>,
    opened: Cell<Option<Instant>>,
    alpha: Cell<u8>,
    hovered: Cell<Option<usize>>,
    result: Cell<Option<usize>>,
    open: Cell<bool>,
    dpi: i32,
}

pub(super) unsafe fn show(owner: HWND, point: POINT, items: &[Item]) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: GetModuleHandleW(null()),
        lpszClassName: CLASS,
        hCursor: LoadCursorW(null_mut(), IDC_ARROW),
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return None;
    }
    let dpi = GetDpiForWindow(owner) as i32;
    let state = Menu {
        items,
        image: RefCell::new(None),
        opened: Cell::new(None),
        alpha: Cell::new(255),
        hovered: Cell::new(None),
        result: Cell::new(None),
        open: Cell::new(true),
        dpi,
    };
    let width = scale(162, dpi);
    let height =
        scale(POPUP_OPTION_INSET, dpi) * 2 + scale(POPUP_OPTION_HEIGHT, dpi) * items.len() as i32;
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut position = point;
    if GetMonitorInfoW(
        MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST),
        &mut monitor,
    ) != 0
    {
        let area = monitor.rcWork;
        position.x = point
            .x
            .clamp(area.left, (area.right - width).max(area.left));
        position.y = point
            .y
            .clamp(area.top, (area.bottom - height).max(area.top));
    }
    #[cfg(test)]
    let active_before = GetActiveWindow();
    let hwnd = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
        CLASS,
        windows_sys::core::w!("操作菜单"),
        WS_POPUP | WS_CLIPCHILDREN,
        position.x,
        position.y,
        width,
        height,
        owner,
        null_mut(),
        class.hInstance,
        (&state as *const Menu<'_>).cast(),
    );
    if hwnd.is_null() {
        return None;
    }
    motion::watch(hwnd, false);
    disable_system_popup_border(hwnd);
    *state.image.borrow_mut() = dropdown::Image::new(width, height);
    if motion::enabled() && SetTimer(hwnd, dropdown::TIMER, 15, None) != 0 {
        state.opened.set(Some(Instant::now()));
    }
    state.render(hwnd);
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    SetCapture(hwnd);
    #[cfg(test)]
    if INSPECT.get().is_some() {
        DELETE_SINGLE.set(
            items
                .iter()
                .find(|item| item.command == DELETE_FILE)
                .map(|item| item.enabled),
        );
        DELETE_ITEM.set(
            items
                .iter()
                .find(|item| item.command == DELETE_FOLDER)
                .map(|item| item.enabled),
        );
        let open_file = items
            .iter()
            .any(|item| item.command == OPEN_FILE && item.enabled);
        INSPECT.set(Some(
            open_file == DELETE_SINGLE.get().is_some()
                && !(DELETE_SINGLE.get().is_some() && DELETE_ITEM.get().is_some())
                && items
                    .iter()
                    .filter(|item| matches!(item.command, DELETE_FOLDER | DELETE_FILE))
                    .all(|item| item.color == DANGER)
                && items.iter().any(|item| item.command == OPEN_FOLDER)
                && state
                    .image
                    .borrow()
                    .as_ref()
                    .is_some_and(|image| image.smooth_corners())
                && IsWindowVisible(hwnd) != 0
                && GetActiveWindow() == active_before
                && GetFocus() != hwnd
                && GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE != 0,
        ));
        let bin = matches!(items[0].glyph, Glyph::RecycleBin);
        if bin {
            assert_eq!(items[0].label, "打开回收站");
            assert_eq!(items.len(), 2);
            assert_eq!(items[1].command, EMPTY_BIN);
            assert!(items[1].enabled);
            let clear = POINT {
                x: scale(20, dpi),
                y: scale(POPUP_OPTION_HEIGHT + 16, dpi),
            };
            SendMessageW(hwnd, WM_MOUSEMOVE, 0, pack_point(clear));
            assert_eq!(state.hovered.get(), Some(1));
            assert_eq!(items[1].label, "清空回收站");
            assert!(matches!(items[1].glyph, Glyph::EmptyRecycleBin));
            assert_eq!(items[1].color, DANGER);
        }
        let open_bin = bin && std::env::var_os("STELE_TEST_OPEN_BIN").is_some();
        if open_bin {
            let pos = pack_point(POINT {
                x: scale(20, dpi),
                y: scale(20, dpi),
            });
            SendMessageW(hwnd, WM_MOUSEMOVE, 0, pos);
            SendMessageW(hwnd, WM_LBUTTONUP, 0, pos);
            assert_eq!(state.result.get(), Some(OPEN_FOLDER));
        } else {
            // A second right press must release the mouse before the next map/list release.
            SendMessageW(hwnd, WM_RBUTTONDOWN, 0, pack_point(POINT { x: 12, y: 12 }));
            assert!(state.result.get().is_none());
        }
        assert_ne!(GetCapture(), hwnd);
        assert!(!state.open.get());
    }
    let mut message = MSG::default();
    while state.open.get() {
        let status = GetMessageW(&mut message, null_mut(), 0, 0);
        if status <= 0 {
            if status == 0 {
                PostQuitMessage(message.wParam as i32);
            }
            break;
        }
        // The main window retains keyboard focus while this popup owns the mouse.
        if matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN) {
            SendMessageW(hwnd, message.message, message.wParam, message.lParam);
            continue;
        }
        if matches!(
            message.message,
            WM_CHAR | WM_SYSCHAR | WM_KEYUP | WM_SYSKEYUP
        ) {
            continue;
        }
        TranslateMessage(&message);
        DispatchMessageW(&message);
    }
    if IsWindow(hwnd) != 0 {
        state.dismiss(hwnd, None);
    }
    state.result.get()
}

impl Menu<'_> {
    fn row_at(&self, hwnd: HWND, point: POINT) -> Option<usize> {
        let pad = scale(POPUP_OPTION_INSET, self.dpi);
        let mut bounds = RECT::default();
        unsafe {
            GetClientRect(hwnd, &mut bounds);
        }
        if !(pad..bounds.right - pad).contains(&point.x)
            || !(pad..bounds.bottom - pad).contains(&point.y)
        {
            return None;
        }
        let row = ((point.y - pad) / scale(POPUP_OPTION_HEIGHT, self.dpi)) as usize;
        self.items.get(row).filter(|item| item.enabled).map(|_| row)
    }

    unsafe fn move_selection(&self, hwnd: HWND, index: Option<usize>) {
        if self.hovered.replace(index) != index {
            InvalidateRect(hwnd, null(), 0);
        }
    }

    fn draw(&self, hwnd: HWND, paint: &Paint, bounds: RECT) {
        paint.popup_surface(bounds);
        let pad = paint.px(POPUP_OPTION_INSET);
        let height = paint.px(POPUP_OPTION_HEIGHT);
        for (i, item) in self.items.iter().enumerate() {
            let top = pad + i as i32 * height;
            paint.popup_option(
                hwnd,
                i as u32,
                rect(pad, top, bounds.right - pad, top + height),
                item.label,
                if item.enabled {
                    item.color
                } else if item.color == DANGER {
                    blend(FIELD, DANGER, 0.72)
                } else {
                    MUTED
                },
                item.enabled && self.hovered.get() == Some(i),
                OptionIcon::Action(item.glyph),
            );
        }
    }

    unsafe fn render(&self, hwnd: HWND) {
        let Ok(mut slot) = self.image.try_borrow_mut() else {
            return;
        };
        if let Some(start) = self.opened.get() {
            let t = (start.elapsed().as_secs_f32() / 0.145).min(1.);
            self.alpha.set((255. - 222. * (1. - t).powi(2)) as u8);
            if t >= 1. {
                self.opened.set(None);
                KillTimer(hwnd, dropdown::TIMER);
            }
        }
        if slot.as_mut().is_some_and(|image| {
            image.draw_menu(hwnd, self.dpi, self.alpha.get(), |paint, b| {
                self.draw(hwnd, paint, b)
            })
        }) {
            return;
        }
        *slot = None;
        KillTimer(hwnd, dropdown::TIMER);
        SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & !(WS_EX_LAYERED as isize),
        );
        round_popup_window(hwnd);
    }

    unsafe fn dismiss(&self, hwnd: HWND, row: Option<usize>) {
        if self.open.replace(false) {
            self.result.set(
                row.and_then(|i| self.items.get(i))
                    .filter(|item| item.enabled)
                    .map(|item| item.command),
            );
            if let Some(image) = self.image.borrow_mut().take() {
                dropdown::fade_out(hwnd, GetWindow(hwnd, GW_OWNER), image, self.alpha.get());
            }
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
            DestroyWindow(hwnd);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(l as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    let Some(state) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Menu<'_>).as_ref() else {
        return DefWindowProcW(hwnd, message, w, l);
    };
    match message {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as isize,
        WM_ERASEBKGND => 1,
        WM_TIMER if w == dropdown::TIMER => {
            state.render(hwnd);
            0
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if state.image.borrow().is_some() {
                state.render(hwnd);
            } else {
                paint_buffered(hwnd, dc, |memory, bounds| {
                    state.draw(
                        hwnd,
                        &Paint {
                            dc: memory,
                            dpi: state.dpi,
                        },
                        bounds,
                    )
                });
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_MOUSEMOVE => {
            state.move_selection(hwnd, state.row_at(hwnd, message_point(l)));
            0
        }
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP => {
            // Release on press. The new target receives the matching right-button
            // release and opens its own menu after this modal loop has unwound.
            state.image.borrow_mut().take();
            state.dismiss(hwnd, None);
            0
        }
        WM_LBUTTONUP => {
            state.dismiss(hwnd, state.row_at(hwnd, message_point(l)));
            0
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if w == VK_RETURN as usize {
                state.dismiss(hwnd, state.hovered.get());
            } else if w == VK_ESCAPE as usize || w == VK_MENU as usize {
                state.dismiss(hwnd, None);
            } else if w == VK_DOWN as usize || w == VK_UP as usize {
                let count = state.items.len();
                let next = state.hovered.get().map_or_else(
                    || if w == VK_DOWN as usize { 0 } else { count - 1 },
                    |current| {
                        if w == VK_DOWN as usize {
                            (current + 1) % count
                        } else {
                            (current + count - 1) % count
                        }
                    },
                );
                let next = (0..count)
                    .map(|offset| {
                        if w == VK_DOWN as usize {
                            (next + offset) % count
                        } else {
                            (next + count - offset) % count
                        }
                    })
                    .find(|&i| state.items[i].enabled);
                state.move_selection(hwnd, next);
            }
            0
        }
        WM_CANCELMODE | WM_CAPTURECHANGED | WM_CLOSE => {
            state.dismiss(hwnd, None);
            0
        }
        WM_ACTIVATEAPP if w == 0 => {
            state.dismiss(hwnd, None);
            0
        }
        _ => DefWindowProcW(hwnd, message, w, l),
    }
}
