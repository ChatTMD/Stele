use super::*;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

pub(super) const FILTER_WIDTH: i32 = 112;
const SCRIPT: &str = include_str!("../startup.ps1");
const UNAVAILABLE: &str = "读取自启动项失败，将自动重试";

#[derive(PartialEq)]
struct Entry {
    id: String,
    name: String,
    source: String,
    command: String,
    path: String,
    company: String,
    status: String,
    enabled: Option<bool>,
    removable: bool,
}
impl Entry {
    fn missing(&self) -> bool {
        self.status == "missing"
    }
    fn state(&self) -> (&'static str, u32) {
        if self.missing() {
            ("无效", rgb(255, 140, 130))
        } else if self.status == "unknown" {
            ("待核实", AMBER)
        } else {
            match self.enabled {
                Some(true) => ("已启用", GREEN),
                Some(false) => ("已禁用", MUTED),
                None => ("已登记", EMPHASIS),
            }
        }
    }
}

#[derive(Default, PartialEq)]
pub(super) struct Report {
    items: Vec<Entry>,
    partial: bool,
}

fn invoke(action: &str, ids: &[String]) -> Result<Report, String> {
    run_script(SCRIPT, action, ids)
}

fn run_script(script: &str, action: &str, ids: &[String]) -> Result<Report, String> {
    let err = |_| UNAVAILABLE.to_owned();
    let mut child = Command::new(system::powershell().map_err(err)?)
        .current_dir(system::system_directory().map_err(err)?)
        .args([
            "-NoProfile",
            "-NoLogo",
            "-NonInteractive",
            "-EncodedCommand",
        ])
        .arg(system::encode_script(script).map_err(err)?)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| UNAVAILABLE)?;
    let request = json::object! {action:action, ids:ids.to_vec()};
    let written = child
        .stdin
        .take()
        .unwrap()
        .write_all(request.dump().as_bytes());
    let output = child.wait_with_output().map_err(|_| UNAVAILABLE)?;
    if !output.status.success() || written.is_err() {
        return Err(UNAVAILABLE.into());
    }
    let result = json::parse(&String::from_utf8_lossy(&output.stdout)).map_err(|_| UNAVAILABLE)?;
    if !result["items"].is_array() {
        return Err(UNAVAILABLE.into());
    }
    let failed = result["failed"].as_usize().ok_or(UNAVAILABLE)?;
    if failed > 0 {
        return Err(format!(
            "{failed} 项未更改，可能已变化或权限不足。请核对刷新后的列表。"
        ));
    }
    let mut items: Vec<_> = result["items"]
        .members()
        .map(|item| {
            let get = |key: &str| item[key].as_str().unwrap_or("").to_owned();
            Entry {
                id: get("id"),
                name: get("name"),
                source: match get("source").as_str() {
                    "Windows Task" => "计划任务".into(),
                    "HKCU Startup" => "用户启动文件夹".into(),
                    "HKLM Startup" => "公共启动文件夹".into(),
                    source => source.to_owned(),
                },
                command: get("command"),
                path: get("path"),
                company: get("company"),
                status: get("status"),
                enabled: item["enabled"].as_bool(),
                removable: item["removable"].as_bool() == Some(true),
            }
        })
        .collect();
    items.sort_by_cached_key(|item| (!item.missing(), item.name.to_lowercase(), item.id.clone()));
    Ok(Report {
        items,
        partial: result["partial"].as_bool().unwrap_or(true),
    })
}
pub(super) fn read() -> Result<Report, String> {
    invoke("list", &[])
}

#[derive(Default)]
pub(super) struct Page {
    report: RefCell<Option<Report>>,
    visible: RefCell<Vec<usize>>,
    pub pending: RefCell<Option<(String, bool)>>,
    pub icons: RefCell<HashMap<String, Option<uninstall::AppIcon>>>,
    pub invalid: Cell<bool>,
    failed: Cell<bool>,
}

impl Page {
    fn rows(&self, query: &str) {
        let report = self.report.borrow();
        let visible = report
            .iter()
            .flat_map(|r| r.items.iter().enumerate())
            .filter(|(_, e)| {
                (!self.invalid.get() || e.missing())
                    && (query.is_empty()
                        || [&e.name, &e.company, &e.source, &e.command]
                            .iter()
                            .any(|s| s.to_lowercase().contains(query)))
            })
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        *self.visible.borrow_mut() = visible;
    }
    fn selected_id(&self, row: usize) -> Option<String> {
        let index = *self.visible.borrow().get(row)?;
        Some(self.report.borrow().as_ref()?.items.get(index)?.id.clone())
    }
    fn invalid_ids(&self) -> Vec<String> {
        let report = self.report.borrow();
        let Some(r) = report.as_ref() else {
            return vec![];
        };
        self.visible
            .borrow()
            .iter()
            .map(|&i| &r.items[i])
            .filter(|e| e.missing() && e.removable)
            .map(|e| e.id.clone())
            .collect()
    }
}

impl Ui {
    pub(super) fn update_startup(&self, hwnd: HWND, result: Result<Report, String>) {
        let page = &self.startup;
        let failed = page.failed.replace(result.is_err());
        if let Ok(report) = result
            && page.report.borrow().as_ref() != Some(&report)
        {
            // A toggle changes the action fingerprint. Preserve the selected row
            // by its unique display identity, never reuse its old action token.
            let id = self.selected(START_LIST).and_then(|row| {
                let previous = page.report.borrow();
                let old = previous
                    .as_ref()?
                    .items
                    .get(*page.visible.borrow().get(row)?)?;
                if report.items.iter().any(|e| e.id == old.id) {
                    return Some(old.id.clone());
                }
                let mut matches = report.items.iter().filter(|e| {
                    e.name == old.name && e.source == old.source && e.command == old.command
                });
                let next = matches.next()?;
                matches.next().is_none().then(|| next.id.clone())
            });
            *page.report.borrow_mut() = Some(report);
            page.icons.borrow_mut().clear();
            self.filter_startup(hwnd, id);
        } else if failed != page.failed.get() {
            self.sync_startup();
            unsafe {
                InvalidateRect(hwnd, null(), 0);
            }
        }
    }

    fn filter_startup(&self, hwnd: HWND, prev: Option<String>) {
        let page = &self.startup;
        page.rows(&window_text(self.control(START_QUERY)).trim().to_lowercase());
        let mut labels = vec![];
        let mut selected = None;
        if let Some(r) = page.report.borrow().as_ref() {
            for &i in page.visible.borrow().iter() {
                if Some(&r.items[i].id) == prev.as_ref() {
                    selected = Some(labels.len());
                }
                labels.push(r.items[i].name.clone());
            }
        }
        self.replace_list(START_LIST, &labels, selected);
        self.sync_startup();
        unsafe {
            InvalidateRect(hwnd, null(), 0);
        }
    }

    pub(super) fn sync_startup(&self) {
        let page = &self.startup;
        let busy =
            self.work.borrow().is_some() || self.force_job.borrow().is_some() || page.failed.get();
        let report = page.report.borrow();
        let visible = page.visible.borrow();
        let entry = self
            .selected(START_LIST)
            .and_then(|row| visible.get(row))
            .and_then(|&i| report.as_ref()?.items.get(i));
        let enabled = entry.and_then(|e| e.enabled);
        self.enable(START_DELETE, !busy && entry.is_some_and(|e| e.removable));
        self.enable(START_TOGGLE, !busy && enabled.is_some());
        self.label(
            START_TOGGLE,
            if enabled == Some(false) {
                "启用"
            } else {
                "禁用"
            },
        );
        self.enable(START_CLEAN, !busy && !page.invalid_ids().is_empty());
    }

    pub(super) fn toggle_startup(&self, hwnd: HWND, row: usize) {
        let page = &self.startup;
        let Some(id) = page.selected_id(row) else {
            return;
        };
        let enabled = page
            .report
            .borrow()
            .as_ref()
            .and_then(|r| r.items.iter().find(|e| e.id == id))
            .and_then(|e| e.enabled);
        if let Some(enabled) = enabled {
            self.apply_startup(hwnd, START_TOGGLE, vec![id], !enabled);
        }
    }

    pub(super) fn finish_startup(&self, hwnd: HWND, result: Result<Report, String>) {
        let page = &self.startup;
        page.pending.borrow_mut().take();
        match result {
            Ok(report) => self.update_startup(hwnd, Ok(report)),
            Err(message) => {
                self.alert(hwnd, message);
                self.load_page(hwnd);
            }
        }
        unsafe {
            InvalidateRect(self.control(START_LIST), null(), 0);
            InvalidateRect(hwnd, null(), 0);
        }
    }

    pub(super) fn startup_command(&self, hwnd: HWND, id: usize, notification: u32) {
        let page = &self.startup;
        match id {
            START_QUERY if notification == EDIT_CHANGED && !self.control(id).is_null() => {
                self.filter_startup(hwnd, None)
            }
            START_LIST if notification == LBN_SELCHANGE => unsafe {
                self.sync_startup();
                InvalidateRect(hwnd, null(), 0);
            },
            START_INVALID if notification == 0 => {
                page.invalid.set(!page.invalid.get());
                self.label(
                    id,
                    if page.invalid.get() {
                        "显示全部"
                    } else {
                        "仅看无效"
                    },
                );
                self.filter_startup(hwnd, None);
            }
            START_CLEAN | START_DELETE | START_TOGGLE
                if notification == 0
                    && self.page.get() == STARTUP
                    && unsafe { IsWindowEnabled(self.control(id)) != 0 } =>
            {
                if id == START_CLEAN {
                    self.apply_startup(hwnd, START_DELETE, page.invalid_ids(), false);
                } else if let Some(row) = self.selected(START_LIST) {
                    if id == START_TOGGLE {
                        self.toggle_startup(hwnd, row);
                    } else if let Some(entry) = page.selected_id(row) {
                        self.apply_startup(hwnd, START_DELETE, vec![entry], false);
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) unsafe fn startup_menu(&self, hwnd: HWND, point: POINT) {
        let page = &self.startup;
        let Some(row) = self.selected(START_LIST) else {
            return;
        };
        let Some(id) = page.selected_id(row) else {
            return;
        };
        let (enabled, removable, folder) = {
            let report = page.report.borrow();
            let Some(e) = report
                .as_ref()
                .and_then(|r| r.items.iter().find(|e| e.id == id))
            else {
                return;
            };
            let path = std::path::Path::new(&e.path);
            (
                e.enabled,
                e.removable,
                path.parent()
                    .filter(|p| p.is_absolute())
                    .map(|p| p.to_owned()),
            )
        };
        let enable = enabled == Some(false);
        let available = !page.failed.get();
        let options = [
            menu::Item {
                command: START_TOGGLE,
                label: if enable { "启用" } else { "禁用" },
                glyph: if enable { Glyph::Resume } else { Glyph::Pause },
                enabled: available && enabled.is_some(),
                color: TEXT,
            },
            menu::Item {
                command: START_DELETE,
                label: "删除此项",
                glyph: uninstall_glyph(STANDARD),
                enabled: available && removable,
                color: DANGER,
            },
            Self::folder_item(folder.is_some()),
        ];
        if let Some(action) = menu::show(hwnd, point, &options)
            && self.page.get() == STARTUP
            && page.selected_id(row).as_ref() == Some(&id)
        {
            if action == OPEN_FOLDER {
                if let Some(path) = folder {
                    self.open_folder(hwnd, &path);
                }
            } else {
                self.apply_startup(hwnd, action, vec![id], enable);
            }
        }
    }

    fn apply_startup(&self, hwnd: HWND, id: usize, ids: Vec<String>, enable: bool) {
        let page = &self.startup;
        if ids.is_empty()
            || page.failed.get()
            || self.page.get() != STARTUP
            || self.work.borrow().is_some()
            || self.force_job.borrow().is_some()
        {
            return;
        }
        let action = if id == START_DELETE {
            let names = page
                .report
                .borrow()
                .iter()
                .flat_map(|r| &r.items)
                .filter(|e| ids.contains(&e.id))
                .take(5)
                .map(|e| format!("{}  /  {}", e.name, e.source))
                .collect::<Vec<_>>()
                .join("\n");
            let more = if ids.len() > 5 { "\n…" } else { "" };
            let prompt = format!(
                "确定删除以下 {} 个自启动项？\n\n{names}{more}\n\n将移除对应的注册表值、快捷方式或计划任务，保留目标程序。此操作无法撤销。",
                ids.len()
            );
            if message_box(hwnd, &prompt, MB_ICONWARNING | MB_YESNO | MB_DEFBUTTON2) != IDYES {
                return;
            }
            "delete"
        } else if enable {
            "enable"
        } else {
            "disable"
        };
        if self.work.borrow().is_some() || self.force_job.borrow().is_some() {
            return;
        }
        if id == START_TOGGLE {
            *page.pending.borrow_mut() = Some((ids[0].clone(), enable));
        }
        #[cfg(test)]
        if ids.iter().all(|id| id.starts_with("fixture-")) {
            return;
        }
        self.start_work(move || Work::Startup(invoke(action, &ids).and_then(|_| read())));
        unsafe {
            InvalidateRect(self.control(START_LIST), null(), 0);
            InvalidateRect(hwnd, null(), 0);
        }
    }

    pub(super) fn paint_startup(&self, p: &Paint) {
        let l = self.bounds.get();
        let page = &self.startup;
        let left = l.left();
        self.paint_search(p, START_QUERY, l.width - FILTER_WIDTH - BUTTON_SPACING);
        p.card(l, TABLE_TOP, l.footer() - DETAILS_HEIGHT - TABLE_TOP);
        let columns = columns(l);
        for (i, label) in ["程序名称", "状态", "来源", "公司"].iter().enumerate() {
            p.text(
                left + LIST_PAD + columns[i],
                TABLE_TOP + 8,
                columns[i + 1] - columns[i] - 6,
                22,
                label,
                12,
                600,
                MUTED,
                DT_LEFT,
            );
        }
        p.rule(left + LIST_PAD, UNINSTALL_TABLE_Y, l.width - 2 * LIST_PAD);
        let report = page.report.borrow();
        let count = page.visible.borrow().len();
        let info = if page.failed.get() {
            "读取失败 / 将重试".into()
        } else if report.is_none() {
            "正在读取…".into()
        } else if self.work.borrow().is_some() {
            "处理中…".into()
        } else {
            format!(
                "{count} 项   /   {} 项无效",
                report
                    .iter()
                    .flat_map(|r| &r.items)
                    .filter(|e| e.missing())
                    .count()
            )
        };
        p.text(
            left,
            l.footer(),
            l.width - 3 * ACTION_WIDTH - 26,
            CONTROL_HEIGHT,
            &info,
            13,
            400,
            MUTED,
            DT_LEFT,
        );
        if let Some(r) = report.as_ref()
            && let Some(row) = self.selected(START_LIST)
            && let Some(&i) = page.visible.borrow().get(row)
        {
            let e = &r.items[i];
            let mut tags = vec![e.name.as_str()];
            if e.missing() {
                tags.push("目标不存在");
            }
            if e.status == "unknown" {
                tags.push("无法核实目标");
            }
            if e.status != "present"
                && let Some(enabled) = e.enabled
            {
                tags.push(if enabled { "已启用" } else { "已禁用" });
            }
            if !e.removable {
                tags.push("不可删除");
            }
            if e.enabled.is_none() {
                tags.push("不支持切换");
            }
            if r.partial {
                tags.push("部分来源未读取");
            }
            p.text(
                left,
                l.detail_top(),
                l.width,
                DETAIL_LINE,
                &tags.join("   /   "),
                14,
                600,
                TEXT,
                DT_LEFT,
            );
            p.text(
                left,
                l.detail_top() + DETAIL_LINE,
                l.width,
                DETAIL_LINE,
                &e.command,
                12,
                400,
                MUTED,
                DT_LEFT,
            );
        } else if report.is_some() {
            p.text(
                left,
                l.detail_top(),
                l.width,
                2 * DETAIL_LINE,
                if report.as_ref().unwrap().partial {
                    "未找到匹配项，部分来源未读取"
                } else {
                    "未找到匹配的自启动项"
                },
                13,
                400,
                MUTED,
                DT_LEFT,
            );
        }
    }

    pub(super) unsafe fn draw_startup_row(&self, p: &Paint, row: usize, b: RECT) {
        let page = &self.startup;
        let report = page.report.borrow();
        let Some(r) = report.as_ref() else { return };
        let Some(&i) = page.visible.borrow().get(row) else {
            return;
        };
        let e = &r.items[i];
        let cy = (b.top + b.bottom) / 2;
        let pending = page.pending.borrow();
        let target = pending
            .as_ref()
            .filter(|(id, _)| *id == e.id)
            .map(|(_, enabled)| *enabled);
        let checked = target.or(e.enabled);
        let size = p.px(16);
        let y = cy - size / 2;
        let progress = (motion::color(
            self.control(START_LIST),
            0x100000000 + row as u64,
            if checked == Some(true) { gray(255) } else { 0 },
            false,
        ) & 255) as f32
            / 255.;
        let bg = if checked.is_none() {
            gray(55)
        } else {
            blend(gray(80), PRIMARY, progress)
        };
        p.solid(rect(p.px(9), y, p.px(9) + size, y + size), 8, bg);
        if checked.is_none() {
            let mid = p.px(17);
            p.solid(
                rect(mid - p.px(4), cy - p.px(1), mid + p.px(4), cy + p.px(1)),
                2,
                MUTED,
            );
        } else if progress > 0. {
            visuals::glyph(p.dc, p.px(9), y, size, BG, Glyph::CheckProgress(progress));
        }
        let size = p.px(19);
        let mut icons = page.icons.borrow_mut();
        if let Some(icon) = icons.entry(e.path.clone()).or_insert_with(|| {
            if e.status == "present" {
                uninstall::extract_icon(std::path::Path::new(&e.path), 0, size)
            } else {
                None
            }
        }) {
            icon.draw(p.dc, p.px(35), cy - size / 2, size);
        } else {
            visuals::glyph(
                p.dc,
                p.px(35),
                cy - size / 2,
                size,
                MUTED,
                Glyph::Application,
            );
        }
        let c = columns(self.bounds.get());
        let (state, color) = if target.is_some() {
            ("处理中…", MUTED)
        } else {
            e.state()
        };
        for (i, (value, tint)) in [
            (e.name.as_str(), if e.missing() { color } else { TEXT }),
            (state, color),
            (e.source.as_str(), EMPHASIS),
            (e.company.as_str(), MUTED),
        ]
        .iter()
        .enumerate()
        {
            p.text_in(
                rect(p.px(c[i]), b.top, p.px(c[i + 1] - 6), b.bottom),
                value,
                if i == 0 { 13 } else { 12 },
                400,
                *tint,
                DT_LEFT,
            );
        }
    }
}

fn columns(l: Layout) -> [i32; 5] {
    let end = l.width - LIST_PAD - 18;
    let state = (end * 46 / 100).max(195);
    [64, state, state + 72, state + 198, end]
}

#[cfg(test)]
pub(super) fn fixture() -> Report {
    Report {
        partial: false,
        items: (0..38)
            .map(|i| Entry {
                id: format!("fixture-{i}"),
                name: format!("示例 {i}"),
                command: "example.exe".into(),
                path: String::new(),
                company: "示例公司".into(),
                source: "HKCU Run".into(),
                status: match i {
                    0 | 1 => "missing",
                    2 => "unknown",
                    _ => "present",
                }
                .into(),
                enabled: match i {
                    1 => None,
                    2 => Some(false),
                    _ => Some(true),
                },
                removable: i != 1,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filtered_checks_cannot_target_hidden_or_unverified_entries() {
        let page = Page::default();
        *page.report.borrow_mut() = Some(fixture());
        page.rows("");
        assert_eq!(page.invalid_ids(), ["fixture-0"]);
        page.rows("示例 2");
        assert!(page.invalid_ids().is_empty());
        page.invalid.set(true);
        page.rows("");
        assert_eq!(page.visible.borrow().as_slice(), [0, 1]);
    }

    #[test]
    fn startup_changes_are_bound_to_the_reviewed_entry() {
        // Only use the matching function, with a fake callback and no real startup sources.
        let (prefix, _) = SCRIPT.split_once("function Read-Approval").unwrap();
        let mock = format!(
            "{prefix}\n{}",
            r#"
$script:changed = @()
foreach ($name in 'A','B') {
    Read-Entry $name 'Test' 'never execute' '' 'fixture' $true $true {
        $script:changed += $name
    }
}
if ($action -ne 'list' -and $script:changed -join ',' -cne 'A') { throw 'Unexpected selection' }
[Console]::Write((@{items=$items.ToArray();failed=$pending.Count;partial=$false} | ConvertTo-Json -Depth 4 -Compress))
"#
        );
        let report = run_script(&mock, "list", &[]).unwrap();
        assert_eq!(report.items.len(), 2);
        let ids = [report.items[0].id.clone()];
        for action in ["enable", "disable", "delete"] {
            assert!(run_script(&mock, action, &ids).is_ok());
        }
        assert!(run_script(&mock.replace("never execute", "changed"), "delete", &ids).is_err());
    }

    #[test]
    fn startup_scan_is_read_only() {
        assert!(system::encode_script(SCRIPT).unwrap().len() < 32000);
        let r = read().unwrap();
        assert!(
            r.items
                .iter()
                .all(|e| !e.id.is_empty() && !e.name.is_empty())
        );
    }
}
