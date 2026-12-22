use std::mem::{size_of, zeroed};
use std::os::windows::{ffi::OsStrExt, process::CommandExt};
use std::path::PathBuf;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::LazyLock;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Cryptography::*;
use windows_sys::Win32::Storage::FileSystem::{CommitTransaction, CreateTransaction};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::SystemInformation::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::System::Time::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

const VERSION_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
const UPDATE_KEY: &str = r"SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU";
const UPDATE_UX_KEY: &str = r"SOFTWARE\Microsoft\WindowsUpdate\UX\Settings";
const WINDOWS_PAUSE_EXPIRY: &str = "PauseUpdatesExpiryTime";
const STATE_KEY: &str = r"SOFTWARE\Stele";
const POLICY: &str = "NoAutoUpdate";
const TASK: &str = "ResumeTask";
const END: &str = "ResumeDate";
const MUTEX: &str = r"Global\Stele.UpdatePolicy";
const DAY_TICKS: u64 = 864_000_000_000;
pub const CONFLICT: u32 = 0x2000_0001;
pub const SCHEDULER_ERROR: u32 = 0x2000_0002;

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

// Shell extensions use COM on the calling thread. The guard cannot be sent
// to a different thread, and balances both S_OK and S_FALSE on every exit.
pub(crate) struct ShellApartment(std::marker::PhantomData<*mut ()>);

pub(crate) fn shell_apartment() -> Result<ShellApartment, u32> {
    let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
    if hr < 0 {
        return Err(hr as u32);
    }
    Ok(ShellApartment(std::marker::PhantomData))
}

impl Drop for ShellApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

#[derive(Clone, Copy)]
pub struct Date(u64);

impl Date {
    pub fn today() -> Self {
        unsafe {
            let mut date = zeroed();
            GetLocalTime(&mut date);
            date.wHour = 0;
            date.wMinute = 0;
            date.wSecond = 0;
            date.wMilliseconds = 0;
            Self::from_system_time(&date).expect("valid Windows local date")
        }
    }

    fn from_system_time(date: &SYSTEMTIME) -> Option<Self> {
        let mut filetime = FILETIME::default();
        let ok = unsafe { SystemTimeToFileTime(date, &mut filetime) } != 0;
        ok.then(|| Self(ticks(filetime)))
    }

    fn system_time(self) -> SYSTEMTIME {
        let mut date = SYSTEMTIME::default();
        let filetime = FILETIME {
            dwLowDateTime: self.0 as u32,
            dwHighDateTime: (self.0 >> 32) as u32,
        };
        unsafe { FileTimeToSystemTime(&filetime, &mut date) };
        date
    }

    pub fn add_days(self, days: u32) -> Self {
        Self(self.0 + u64::from(days) * DAY_TICKS)
    }

    pub fn days_for_months(self, months: u32) -> Option<u32> {
        if !(1..=120).contains(&months) {
            return None;
        }
        let mut date = self.system_time();
        let month = u32::from(date.wMonth) - 1 + months;
        date.wYear += (month / 12) as u16;
        date.wMonth = (month % 12 + 1) as u16;
        loop {
            if let Some(end) = Self::from_system_time(&date) {
                return Some(((end.0 - self.0) / DAY_TICKS) as u32);
            }
            date.wDay = date.wDay.checked_sub(1)?;
        }
    }

    pub fn max_days(self) -> u32 {
        self.days_for_months(120)
            .expect("ten-year calendar duration")
    }

    pub fn iso(self) -> String {
        let date = self.system_time();
        format!("{:04}-{:02}-{:02}", date.wYear, date.wMonth, date.wDay)
    }

    fn with_current_time(self) -> String {
        let mut now = SYSTEMTIME::default();
        unsafe { GetLocalTime(&mut now) };
        format!(
            "{} {:02}:{:02}:{:02}",
            self.iso(),
            now.wHour,
            now.wMinute,
            now.wSecond
        )
    }
}

fn ticks(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

struct Value {
    kind: REG_VALUE_TYPE,
    bytes: Vec<u8>,
}

impl Value {
    fn as_dword(&self) -> Option<u32> {
        (self.kind == REG_DWORD && self.bytes.len() == 4)
            .then(|| u32::from_le_bytes(self.bytes[..4].try_into().unwrap()))
    }

    fn as_string(&self) -> Option<String> {
        if self.kind != REG_SZ || !self.bytes.len().is_multiple_of(2) {
            return None;
        }
        let units: Vec<_> = self
            .bytes
            .chunks_exact(2)
            .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
            .take_while(|&unit| unit != 0)
            .collect();
        String::from_utf16(&units).ok()
    }
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

fn check(code: u32) -> Result<(), u32> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(code)
    }
}

impl Key {
    fn open(path: &str) -> Result<Option<Self>, u32> {
        let mut key = null_mut();
        let code = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                wide(path).as_ptr(),
                0,
                KEY_QUERY_VALUE | KEY_WOW64_64KEY,
                &mut key,
            )
        };
        match code {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
            other => check(other).map(|()| Some(Self(key))),
        }
    }

    fn value(&self, name: &str) -> Result<Option<Value>, u32> {
        let mut kind = 0;
        let mut buffer = [0; 256];
        let mut size = buffer.len() as u32;
        let code = unsafe {
            RegQueryValueExW(
                self.0,
                wide(name).as_ptr(),
                null(),
                &mut kind,
                buffer.as_mut_ptr(),
                &mut size,
            )
        };
        match code {
            ERROR_FILE_NOT_FOUND => Ok(None),
            other => check(other).map(|()| {
                Some(Value {
                    kind,
                    bytes: buffer[..size as usize].to_vec(),
                })
            }),
        }
    }

    fn string(&self, name: &str) -> Result<Option<String>, u32> {
        Ok(self.value(name)?.and_then(|value| value.as_string()))
    }

    fn set(&self, name: &str, kind: REG_VALUE_TYPE, bytes: &[u8]) -> Result<(), u32> {
        check(unsafe {
            RegSetValueExW(
                self.0,
                wide(name).as_ptr(),
                0,
                kind,
                bytes.as_ptr(),
                bytes.len() as u32,
            )
        })
    }

    fn set_string(&self, name: &str, text: &str) -> Result<(), u32> {
        let bytes: Vec<_> = wide(text).into_iter().flat_map(u16::to_le_bytes).collect();
        self.set(name, REG_SZ, &bytes)
    }

    fn delete(&self, name: &str) -> Result<(), u32> {
        match unsafe { RegDeleteValueW(self.0, wide(name).as_ptr()) } {
            ERROR_FILE_NOT_FOUND => Ok(()),
            code => check(code),
        }
    }
}

pub enum PauseState {
    Ready,
    External,
    Paused { until: String, expired: bool },
    WindowsPaused { until: String },
    Unavailable,
}

pub struct Status {
    pub windows: &'static str,
    pub pause: PauseState,
}

pub const WINDOWS_11_BUILD: u32 = 22000;

pub fn windows_build() -> Option<u32> {
    static BUILD: LazyLock<Option<u32>> = LazyLock::new(|| {
        let key = Key::open(VERSION_KEY).ok()??;
        key.string("CurrentBuild").ok()??.parse().ok()
    });
    *BUILD
}

pub fn status() -> Status {
    let windows = match windows_build() {
        Some(WINDOWS_11_BUILD..) => "Windows 11",
        Some(10240..) => "Windows 10",
        _ => "Windows",
    };
    Status {
        windows,
        pause: read_pause().unwrap_or(PauseState::Unavailable),
    }
}

fn read_pause() -> Result<PauseState, u32> {
    let date = match Key::open(STATE_KEY)? {
        Some(key) if key.string(TASK)?.is_some() => key.string(END)?,
        _ => None,
    };
    let policy = match Key::open(UPDATE_KEY)? {
        Some(key) => key.value(POLICY)?,
        None => None,
    };
    if let Some(until) = date.as_ref()
        && policy.as_ref().and_then(Value::as_dword) == Some(1)
    {
        return Ok(PauseState::Paused {
            expired: *until <= Date::today().with_current_time(),
            until: until.clone(),
        });
    }
    if let Some(key) = Key::open(UPDATE_UX_KEY)?
        && let Some(expiry) = key.string(WINDOWS_PAUSE_EXPIRY)?
        && let Some(until) = active_pause_expiry(&expiry)
    {
        return Ok(PauseState::WindowsPaused { until });
    }
    Ok(if date.is_some() || policy.is_some() {
        PauseState::External
    } else {
        PauseState::Ready
    })
}

fn active_pause_expiry(value: &str) -> Option<String> {
    let mut now = FILETIME::default();
    unsafe { GetSystemTimeAsFileTime(&mut now) };
    windows_pause_resume_date(value, ticks(now), Date::today()).map(Date::iso)
}

fn windows_pause_resume_date(value: &str, now: u64, today: Date) -> Option<Date> {
    let value = value.trim();
    let [
        _,
        _,
        _,
        _,
        b'-',
        _,
        _,
        b'-',
        _,
        _,
        b'T',
        _,
        _,
        b':',
        _,
        _,
        b':',
        _,
        _,
        b'Z',
    ] = *value.as_bytes()
    else {
        return None;
    };
    if !value.is_ascii() {
        return None;
    }
    let utc = SYSTEMTIME {
        wYear: value[..4].parse().ok()?,
        wMonth: value[5..7].parse().ok()?,
        wDay: value[8..10].parse().ok()?,
        wHour: value[11..13].parse().ok()?,
        wMinute: value[14..16].parse().ok()?,
        wSecond: value[17..19].parse().ok()?,
        ..Default::default()
    };
    let expiry = Date::from_system_time(&utc)?;
    let remaining = expiry.0.checked_sub(now)?;
    // Windows Update shows the remaining duration rounded up to a whole day.
    (remaining != 0).then(|| today.add_days(remaining.div_ceil(DAY_TICKS) as u32))
}

pub struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

struct PolicyLock(Handle);

impl PolicyLock {
    fn acquire() -> Result<Self, u32> {
        let mutex = unsafe { CreateMutexW(null(), 0, wide(MUTEX).as_ptr()) };
        if mutex.is_null() {
            return Err(unsafe { GetLastError() });
        }
        let mutex = Handle(mutex);
        match unsafe { WaitForSingleObject(mutex.0, 45_000) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(mutex)),
            WAIT_TIMEOUT => Err(ERROR_TIMEOUT),
            _ => Err(unsafe { GetLastError() }),
        }
    }
}

impl Drop for PolicyLock {
    fn drop(&mut self) {
        unsafe { ReleaseMutex(self.0.0) };
    }
}

pub(crate) struct Transaction(Handle);

impl Transaction {
    pub(crate) fn new() -> Result<Self, u32> {
        let handle = unsafe { CreateTransaction(null_mut(), null_mut(), 0, 0, 0, 0, null()) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(unsafe { GetLastError() });
        }
        Ok(Self(Handle(handle)))
    }

    fn key(&self, root: HKEY, path: &str) -> Result<Key, u32> {
        let mut key = null_mut();
        check(unsafe {
            RegCreateKeyTransactedW(
                root,
                wide(path).as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_WOW64_64KEY,
                null(),
                &mut key,
                null_mut(),
                self.0.0,
                null(),
            )
        })?;
        Ok(Key(key))
    }

    pub(crate) fn handle(&self) -> HANDLE {
        self.0.0
    }

    // Match reg delete /va. Do not create missing keys or traverse any subkeys.
    fn clear_values(&self, root: HKEY, path: &str) -> Result<usize, u32> {
        let mut key = null_mut();
        let result = unsafe {
            RegOpenKeyTransactedW(
                root,
                wide(path).as_ptr(),
                0,
                KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_WOW64_64KEY,
                &mut key,
                self.handle(),
                null(),
            )
        };
        if matches!(result, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
            return Ok(0);
        }
        check(result)?;
        let key = Key(key);
        let mut name = vec![0u16; 16384];
        let mut removed = 0;
        loop {
            let mut size = name.len() as u32;
            let code = unsafe {
                RegEnumValueW(
                    key.0,
                    0,
                    name.as_mut_ptr(),
                    &mut size,
                    null(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            if code == ERROR_NO_MORE_ITEMS {
                return Ok(removed);
            }
            check(code)?;
            check(unsafe { RegDeleteValueW(key.0, name.as_ptr()) })?;
            removed += 1;
        }
    }

    pub(crate) fn commit(self) -> Result<(), u32> {
        if unsafe { CommitTransaction(self.0.0) } == 0 {
            return Err(unsafe { GetLastError() });
        }
        Ok(())
    }
}

pub fn clear_identity_values() -> Result<(), u32> {
    let transaction = Transaction::new()?;
    let user = transaction.clear_values(HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\IdentityCRL")?;
    let shared =
        transaction.clear_values(HKEY_USERS, r".DEFAULT\Software\Microsoft\IdentityCRL")?;
    if user + shared == 0 {
        return Err(ERROR_NO_MORE_ITEMS);
    }
    transaction.commit()
}

#[derive(Clone, Copy)]
pub enum UpdateChange {
    Pause(u32),
    Reschedule(u32),
    ChangeWindowsPause(u32),
    Resume,
}

pub fn change_pause(change: UpdateChange) -> Result<(), u32> {
    let lock = PolicyLock::acquire()?;
    if let UpdateChange::ChangeWindowsPause(days) = change {
        let today = Date::today();
        if !(1..=today.max_days()).contains(&days) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if !matches!(read_pause()?, PauseState::WindowsPaused { .. }) {
            return Err(CONFLICT);
        }
        let mut now = FILETIME::default();
        unsafe { GetSystemTimeAsFileTime(&mut now) };
        let end = Date(ticks(now)).add_days(days).system_time();
        let expiry = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            end.wYear, end.wMonth, end.wDay, end.wHour, end.wMinute, end.wSecond
        );
        let transaction = Transaction::new()?;
        let settings = transaction.key(HKEY_LOCAL_MACHINE, UPDATE_UX_KEY)?;
        change_windows_expiry(&settings, &expiry)?;
        transaction.commit()?;
        return Ok(());
    }
    if matches!(change, UpdateChange::Pause(_)) && !matches!(read_pause()?, PauseState::Ready) {
        return Err(CONFLICT);
    }
    let transaction = Transaction::new()?;
    let policy = transaction.key(HKEY_LOCAL_MACHINE, UPDATE_KEY)?;
    let state = transaction.key(HKEY_LOCAL_MACHINE, STATE_KEY)?;
    let existing_task = state.string(TASK)?;
    let active_policy = policy.value(POLICY)?;

    if let UpdateChange::Pause(days) | UpdateChange::Reschedule(days) = change {
        let today = Date::today();
        if !(1..=today.max_days()).contains(&days) {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let valid = match change {
            UpdateChange::Pause(_) => active_policy.is_none() && existing_task.is_none(),
            UpdateChange::Reschedule(_) => {
                existing_task.is_some()
                    && active_policy.as_ref().and_then(Value::as_dword) == Some(1)
            }
            _ => false,
        };
        if !valid {
            return Err(CONFLICT);
        }
        let mut now = FILETIME::default();
        unsafe { GetSystemTimeAsFileTime(&mut now) };
        let name = format!("Stele Resume Windows Update {:016X}", ticks(now));
        let end = today.add_days(days).with_current_time();
        policy.set(POLICY, REG_DWORD, &1u32.to_le_bytes())?;
        state.set_string(TASK, &name)?;
        state.set_string(END, &end)?;

        // A task must exist before committing the policy. A task left by a failed
        // commit can only delete its own registration because it lacks the marker.
        register_resume_task(&name, &end)?;
        let result = transaction.commit();
        drop(lock);
        if result.is_err() {
            let _ = remove_task(&name);
        } else if let Some(old) = existing_task {
            let _ = remove_task(&old);
        }
        return result;
    }

    let Some(name) = existing_task else {
        return Err(CONFLICT);
    };
    if active_policy.and_then(|value| value.as_dword()) == Some(1) {
        policy.delete(POLICY)?;
    }
    state.delete(TASK)?;
    state.delete(END)?;
    transaction.commit()?;
    drop(lock);
    let _ = remove_task(&name);
    Ok(())
}

fn change_windows_expiry(key: &Key, expiry: &str) -> Result<(), u32> {
    if key
        .string(WINDOWS_PAUSE_EXPIRY)?
        .as_deref()
        .and_then(active_pause_expiry)
        .is_none()
    {
        return Err(CONFLICT);
    }
    for name in ["PauseFeatureUpdatesEndTime", "PauseQualityUpdatesEndTime"] {
        if key
            .string(name)?
            .as_deref()
            .and_then(active_pause_expiry)
            .is_some()
        {
            key.set_string(name, expiry)?;
        }
    }
    key.set_string(WINDOWS_PAUSE_EXPIRY, expiry)
}

pub fn system_directory() -> Result<PathBuf, u32> {
    let mut units = [0u16; 32768];
    let len = unsafe { GetSystemDirectoryW(units.as_mut_ptr(), units.len() as u32) } as usize;
    if len == 0 || len >= units.len() {
        return Err(unsafe { GetLastError() });
    }
    Ok(PathBuf::from(String::from_utf16_lossy(&units[..len])))
}

pub(crate) fn powershell() -> Result<PathBuf, u32> {
    Ok(system_directory()?.join(r"WindowsPowerShell\v1.0\powershell.exe"))
}

pub(crate) fn encode_script(script: &str) -> Result<String, u32> {
    let units: Vec<u8> = script
        .trim_start_matches('\u{feff}')
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let flags = CRYPT_STRING_BASE64 | CRYPT_STRING_NOCRLF;
    let mut count = 0;
    unsafe {
        if CryptBinaryToStringW(
            units.as_ptr(),
            units.len() as u32,
            flags,
            null_mut(),
            &mut count,
        ) == 0
        {
            return Err(GetLastError());
        }
        let mut output = vec![0u16; count as usize];
        if CryptBinaryToStringW(
            units.as_ptr(),
            units.len() as u32,
            flags,
            output.as_mut_ptr(),
            &mut count,
        ) == 0
        {
            return Err(GetLastError());
        }
        Ok(String::from_utf16_lossy(&output[..count as usize]))
    }
}

fn run_system_script(script: &str) -> Result<bool, u32> {
    let status = Command::new(powershell()?)
        .current_dir(system_directory()?)
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
        ])
        .arg(encode_script(script)?)
        .output()
        .map_err(|error| error.raw_os_error().unwrap_or(1) as u32)?;
    Ok(status.status.success())
}

fn scheduler_script(script: &str) -> Result<(), u32> {
    if run_system_script(script)? {
        Ok(())
    } else {
        Err(SCHEDULER_ERROR)
    }
}

fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn register_resume_task(name: &str, end: &str) -> Result<(), u32> {
    let body = include_str!("resume_update.ps1")
        .replace("'__MUTEX__'", &ps_quote(MUTEX))
        .replace("'__TASK__'", &ps_quote(name))
        .replace("'__STATE__'", &ps_quote(STATE_KEY))
        .replace("'__POLICY__'", &ps_quote(UPDATE_KEY));
    let script = include_str!("register_resume.ps1")
        .replace("'__TASK__'", &ps_quote(name))
        .replace("'__DATE__'", &ps_quote(end))
        .replace("'__EXE__'", &ps_quote(&powershell()?.to_string_lossy()))
        .replace("'__SCRIPT__'", &ps_quote(&encode_script(&body)?));
    scheduler_script(&script)
}

fn remove_task(name: &str) -> Result<(), u32> {
    if !name
        .strip_prefix("Stele Resume Windows Update ")
        .is_some_and(|id| id.len() == 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err(ERROR_INVALID_NAME);
    }
    scheduler_script(&format!(
        "$ErrorActionPreference = 'Stop'; Import-Module (Join-Path $PSHOME 'Modules\\ScheduledTasks'); Unregister-ScheduledTask -TaskName {} -Confirm:$false",
        ps_quote(name)
    ))
}

pub fn open_settings(parent: HWND, uri: &str) -> Result<(), u32> {
    shell(parent, "open", &wide(uri), None).map(|_| ())
}

pub fn is_recycle_bin(path: &std::path::Path) -> bool {
    use std::path::{Component, Prefix};
    let mut parts = path.components();
    matches!(parts.next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
        && parts.next() == Some(Component::RootDir)
        && matches!(parts.next(), Some(Component::Normal(name)) if name.eq_ignore_ascii_case("$Recycle.Bin"))
        && parts.next().is_none()
}

const RECYCLE_BIN: &str = "shell:RecycleBinFolder";

pub fn open_folder(parent: HWND, path: &std::path::Path) -> Result<(), u32> {
    // The drive-root path is an accounting key. Explorer displays recycled
    // items and their original names through the virtual shell folder.
    if is_recycle_bin(path) {
        return shell(parent, "open", &wide(RECYCLE_BIN), None).map(|_| ());
    }
    if !path.is_absolute() || !path.is_dir() {
        return Err(ERROR_PATH_NOT_FOUND);
    }
    let folder: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    shell(parent, "explore", &folder, None).map(|_| ())
}

fn file_path(path: &std::path::Path) -> Result<Vec<u16>, u32> {
    if !path.is_absolute() || !path.is_file() {
        return Err(ERROR_FILE_NOT_FOUND);
    }
    Ok(path.as_os_str().encode_wide().chain(Some(0)).collect())
}

pub fn open_file(parent: HWND, path: &std::path::Path) -> Result<(), u32> {
    shell(parent, "open", &file_path(path)?, None).map(|_| ())
}

pub fn select_file(path: &std::path::Path) -> Result<(), u32> {
    // A single absolute item with no child list opens its parent and selects it.
    with_file_item(path, |item| unsafe {
        SHOpenFolderAndSelectItems(item, 0, null(), 0)
    })
}

fn with_file_item(
    path: &std::path::Path,
    action: impl FnOnce(*const Common::ITEMIDLIST) -> i32,
) -> Result<(), u32> {
    let file = file_path(path)?;
    let _com = shell_apartment()?;
    unsafe {
        let mut item = null_mut();
        let mut hr = SHParseDisplayName(file.as_ptr(), null_mut(), &mut item, 0, null_mut());
        if hr >= 0 {
            hr = action(item);
            CoTaskMemFree(item.cast());
        }
        if hr < 0 { Err(hr as u32) } else { Ok(()) }
    }
}

pub fn start_policy_change(parent: HWND, change: UpdateChange) -> Result<Handle, u32> {
    let args = match change {
        UpdateChange::Pause(days) => format!("--pause-updates {days}"),
        UpdateChange::Reschedule(days) => format!("--reschedule-updates {days}"),
        UpdateChange::ChangeWindowsPause(days) => format!("--change-windows-pause {days}"),
        UpdateChange::Resume => "--resume-updates".into(),
    };
    launch_elevated(parent, &args)
}

pub fn launch_elevated(parent: HWND, args: &str) -> Result<Handle, u32> {
    let file: Vec<_> = std::env::current_exe()
        .map_err(|error| error.raw_os_error().unwrap_or(1) as u32)?
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    shell(parent, "runas", &file, Some(&wide(args)))?.ok_or(ERROR_INVALID_HANDLE)
}

fn shell(
    parent: HWND,
    verb: &str,
    file: &[u16],
    args: Option<&[u16]>,
) -> Result<Option<Handle>, u32> {
    let _com = shell_apartment()?;
    let verb = wide(verb);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI
            | if args.is_some() {
                SEE_MASK_NOCLOSEPROCESS
            } else {
                0
            },
        hwnd: parent,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: args.map_or(null(), |args| args.as_ptr()),
        nShow: if args.is_some() {
            SW_HIDE
        } else {
            SW_SHOWNORMAL
        },
        ..Default::default()
    };
    unsafe {
        if ShellExecuteExW(&mut info) == 0 {
            return Err(GetLastError());
        }
        Ok((!info.hProcess.is_null()).then(|| Handle(info.hProcess)))
    }
}

impl Handle {
    pub fn exit_code(&self) -> Option<u32> {
        match unsafe { WaitForSingleObject(self.0, 0) } {
            WAIT_TIMEOUT => None,
            WAIT_OBJECT_0 => {
                let mut code = 0;
                if unsafe { GetExitCodeProcess(self.0, &mut code) } == 0 {
                    code = unsafe { GetLastError() };
                }
                Some(code)
            }
            _ => Some(unsafe { GetLastError() }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bin_alias_resolves_to_the_virtual_folder_on_a_worker() {
        assert!(is_recycle_bin(std::path::Path::new(r"D:\$RECYCLE.BIN")));
        for path in [
            r"C:\data\$Recycle.Bin",
            r"C:\$Recycle.Bin\child",
            r"C:$Recycle.Bin",
            r"\\host\share\$Recycle.Bin",
        ] {
            assert!(!is_recycle_bin(std::path::Path::new(path)));
        }
        std::thread::spawn(|| unsafe {
            let _outer = shell_apartment().unwrap();
            let mut known = null_mut();
            let mut parsed = null_mut();
            {
                let _inner = shell_apartment().unwrap();
                assert_eq!(
                    SHParseDisplayName(
                        wide(RECYCLE_BIN).as_ptr(),
                        null_mut(),
                        &mut parsed,
                        0,
                        null_mut()
                    ),
                    0
                );
            }
            assert_eq!(
                SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, 0, null_mut(), &mut known),
                0
            );
            let same = ILIsEqual(known, parsed);
            CoTaskMemFree(known.cast());
            CoTaskMemFree(parsed.cast());
            assert_ne!(same, 0);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn explorer_target_is_the_exact_file_including_spaces_and_commas() {
        let path = std::env::temp_dir().join(format!("Stele 文件, {}.txt", std::process::id()));
        std::fs::File::create_new(&path).unwrap();
        let mut actual = [0u16; 260];
        let parsed = with_file_item(&path, |item| unsafe {
            if SHGetPathFromIDListW(item, actual.as_mut_ptr()) != 0 {
                0
            } else {
                -1
            }
        });
        // Explorer expands short (8.3) names in the temporary directory.
        let len = actual.iter().position(|&c| c == 0).unwrap();
        let resolved = std::fs::canonicalize(String::from_utf16_lossy(&actual[..len]));
        let expected = path.canonicalize();
        std::fs::remove_file(&path).unwrap();
        parsed.unwrap();
        assert_eq!(resolved.unwrap(), expected.unwrap());
        assert_eq!(select_file(&path), Err(ERROR_FILE_NOT_FOUND));
        assert_eq!(open_file(null_mut(), &path), Err(ERROR_FILE_NOT_FOUND));
    }

    fn date(year: u16, month: u16, day: u16) -> Date {
        Date::from_system_time(&SYSTEMTIME {
            wYear: year,
            wMonth: month,
            wDay: day,
            ..Default::default()
        })
        .unwrap()
    }

    #[test]
    fn calendar_limit_includes_leap_days() {
        let start = date(2026, 12, 11);
        assert_eq!(start.add_days(start.max_days()).iso(), "2036-12-11");
        let leap_day = date(2024, 2, 29);
        assert_eq!(leap_day.add_days(leap_day.max_days()).iso(), "2034-02-28");
        assert_eq!(date(2028, 2, 28).add_days(1).iso(), "2028-02-29");
        let month_end = date(2028, 1, 31);
        assert_eq!(
            month_end
                .add_days(month_end.days_for_months(1).unwrap())
                .iso(),
            "2028-02-29"
        );
        assert_eq!(
            month_end
                .add_days(month_end.days_for_months(2).unwrap())
                .iso(),
            "2028-03-31"
        );
        assert!(month_end.days_for_months(121).is_none());
    }

    #[test]
    fn windows_pause_expiry_must_be_future_utc() {
        let today = date(2026, 12, 12);
        let expiry = |value| windows_pause_resume_date(value, today.0, today).map(Date::iso);
        assert_eq!(
            expiry("2042-07-07T09:59:52Z").as_deref(),
            Some("2042-07-08")
        );
        assert!(expiry("2099-02-29T12:00:00Z").is_none());
        assert!(expiry("2026-12-12T00:00:00Z").is_none());
    }

    #[test]
    fn windows_pause_reschedule_updates_only_existing_active_dates() {
        let transaction = Transaction::new().unwrap();
        let path = format!(r"Software\Stele-Pause-Test-{}", std::process::id());
        let key = transaction.key(HKEY_CURRENT_USER, &path).unwrap();
        const OLD: &str = "2098-05-01T12:00:00Z";
        const NEW: &str = "2098-06-01T12:00:00Z";
        assert_eq!(change_windows_expiry(&key, NEW), Err(CONFLICT));
        key.set_string(WINDOWS_PAUSE_EXPIRY, OLD).unwrap();
        key.set_string("PauseQualityUpdatesEndTime", OLD).unwrap();
        change_windows_expiry(&key, NEW).unwrap();
        for name in [WINDOWS_PAUSE_EXPIRY, "PauseQualityUpdatesEndTime"] {
            assert_eq!(key.string(name).unwrap().as_deref(), Some(NEW));
        }
        assert!(key.string("PauseFeatureUpdatesEndTime").unwrap().is_none());
    }

    #[test]
    fn powershell_command_is_utf16le_base64() {
        assert_eq!(
            encode_script("Write-Host 1").unwrap(),
            "VwByAGkAdABlAC0ASABvAHMAdAAgADEA"
        );
    }

    #[test]
    fn clear_values_keeps_children_and_skips_absent_keys() {
        let tx = Transaction::new().unwrap();
        let path = format!(r"Software\Stele-Values-Test-{}", std::process::id());
        assert_eq!(tx.clear_values(HKEY_CURRENT_USER, &path), Ok(0));
        let parent = tx.key(HKEY_CURRENT_USER, &path).unwrap();
        let child = tx
            .key(HKEY_CURRENT_USER, &format!(r"{path}\Child"))
            .unwrap();
        parent.set_string("", "default").unwrap();
        parent.set_string("test", "value").unwrap();
        child.set_string("test", "keep").unwrap();
        assert_eq!(tx.clear_values(HKEY_CURRENT_USER, &path), Ok(2));
        assert_eq!(parent.string("test").unwrap(), None);
        assert_eq!(child.string("test").unwrap().as_deref(), Some("keep"));
    }

    #[test]
    fn closing_transaction_rolls_back_all_changes() {
        let path = r"Software\WindowsSet-Test-Transaction";
        let tx = Transaction::new().unwrap();
        let key = tx.key(HKEY_CURRENT_USER, path).unwrap();
        key.set(POLICY, REG_DWORD, &1u32.to_le_bytes()).unwrap();
        key.set_string(TASK, "test").unwrap();
        drop(key);
        drop(tx);
        let mut key = null_mut();
        let result = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                wide(path).as_ptr(),
                0,
                KEY_READ,
                &mut key,
            )
        };
        if result == ERROR_SUCCESS {
            unsafe { RegCloseKey(key) };
        }
        assert_eq!(result, ERROR_FILE_NOT_FOUND);
    }
}
