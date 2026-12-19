mod browser;
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::NetworkManagement::NetManagement::{
    NetApiBufferFree, NetUserGetInfo, USER_INFO_23, USER_INFO_24,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::PSID;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_ENUMERATE_SUB_KEYS,
    RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows_sys::Win32::System::WindowsProgramming::GetUserNameW;

use crate::system::{self, wide};

#[derive(Default, PartialEq)]
pub struct WindowsAccount {
    sid: Option<String>,
    pub label: String,
    pub connected: Option<bool>,
    pub avatar: Option<PathBuf>,
    pub email: Option<String>,
    pub microsoft_sign_in: bool,
}

pub fn windows_account() -> WindowsAccount {
    let mut name = [0u16; 257];
    let mut len = name.len() as u32;
    if unsafe { GetUserNameW(name.as_mut_ptr(), &mut len) } == 0 {
        return WindowsAccount {
            label: "无法读取登录账户".into(),
            ..Default::default()
        };
    }
    let local = String::from_utf16_lossy(&name[..len as usize - 1]);
    let mut full_name = None;
    let mut sid = None;
    let mut details = null_mut();
    unsafe {
        if NetUserGetInfo(null(), name.as_ptr(), 23, &mut details) == 0 && !details.is_null() {
            let info = &*details.cast::<USER_INFO_23>();
            full_name = account_string(info.usri23_full_name);
            sid = sid_string(info.usri23_user_sid);
            NetApiBufferFree(details.cast());
        }
    }
    let label = full_name.unwrap_or(local);
    let avatar = sid.as_deref().and_then(account_picture).or_else(|| {
        let path = PathBuf::from(std::env::var_os("ProgramData")?)
            .join(r"Microsoft\User Account Pictures\user-192.png");
        path.is_file().then_some(path)
    });
    let mut connected = None;
    let mut email = None;
    let mut microsoft_sign_in = false;
    let mut info = null_mut();
    unsafe {
        if NetUserGetInfo(null(), name.as_ptr(), 24, &mut info) == 0 && !info.is_null() {
            let account = &*info.cast::<USER_INFO_24>();
            let provider = account_string(account.usri24_internet_provider_name);
            if account.usri24_internet_identity == 0 {
                connected = Some(false);
            } else if provider.as_deref().is_some_and(|name| {
                name.eq_ignore_ascii_case("MicrosoftAccount")
                    || name.eq_ignore_ascii_case("Microsoft Account")
            }) {
                connected = Some(true);
                microsoft_sign_in = true;
                email = account_string(account.usri24_internet_principal_name);
            }
            NetApiBufferFree(info.cast());
        }
    }
    if let Some(association) = sid.as_deref().and_then(associated_microsoft_account) {
        connected = Some(true);
        email = email.or(association);
    }
    WindowsAccount {
        sid,
        label,
        connected,
        avatar,
        email,
        microsoft_sign_in,
    }
}

unsafe fn account_string(value: *const u16) -> Option<String> {
    if value.is_null() {
        return None;
    }
    let length = (0..).take_while(|&i| unsafe { *value.add(i) != 0 }).count();
    (length != 0)
        .then(|| String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(value, length) }))
}

unsafe fn sid_string(sid: PSID) -> Option<String> {
    let mut text = null_mut();
    if sid.is_null() || unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return None;
    }
    let result = unsafe { account_string(text) };
    unsafe { LocalFree(text.cast()) };
    result
}

fn registry_string(root: HKEY, path: &str, name: &str) -> Option<String> {
    let mut value = [0u16; 1024];
    let mut bytes = size_of_val(&value) as u32;
    let result = unsafe {
        RegGetValueW(
            root,
            wide(path).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            null_mut(),
            value.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    (result == ERROR_SUCCESS)
        .then(|| unsafe { account_string(value.as_ptr()) })
        .flatten()
}

fn associated_microsoft_account(sid: &str) -> Option<Option<String>> {
    let mut key = null_mut();
    let path = wide(r"Software\Microsoft\IdentityCRL\UserExtendedProperties");
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            0,
            KEY_ENUMERATE_SUB_KEYS,
            &mut key,
        )
    } != ERROR_SUCCESS
    {
        return None;
    }
    let mut matches = Vec::new();
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut length = name.len() as u32;
        let result = unsafe {
            RegEnumKeyExW(
                key,
                index,
                name.as_mut_ptr(),
                &mut length,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        if result == ERROR_NO_MORE_ITEMS {
            break;
        }
        if result != ERROR_SUCCESS {
            break;
        }
        let email = String::from_utf16_lossy(&name[..length as usize]);
        if email.contains('@') && !email.chars().any(|ch| ch == '\\' || ch.is_control()) {
            let path =
                format!(r".DEFAULT\Software\Microsoft\IdentityCRL\StoredIdentities\{email}\{sid}");
            // A stored email alone can be an app sign-in or a stale cache.
            // The SID subkey records the association to this Windows user.
            if registry_string(HKEY_USERS, &path, "AccountType").is_some() {
                matches.push(email);
            }
        }
    }
    unsafe { RegCloseKey(key) };
    match matches.len() {
        0 => None,
        1 => Some(matches.pop()),
        _ => Some(None),
    }
}

fn account_picture(sid: &str) -> Option<PathBuf> {
    let path = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\AccountPicture\Users\{sid}");
    ["Image192", "Image96", "Image48"]
        .into_iter()
        .find_map(|size| {
            let path = PathBuf::from(registry_string(HKEY_LOCAL_MACHINE, &path, size)?);
            (path.is_absolute()
                && std::fs::metadata(&path)
                    .is_ok_and(|meta| meta.is_file() && meta.len() <= 8 * 1024 * 1024))
            .then_some(path)
        })
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Browser {
    Edge,
    Chrome,
}

impl Browser {
    pub fn name(self) -> &'static str {
        match self {
            Self::Edge => "Microsoft Edge",
            Self::Chrome => "Google Chrome",
        }
    }

    fn app_path(self) -> &'static str {
        match self {
            Self::Edge => r"Microsoft\Edge\Application\msedge.exe",
            Self::Chrome => r"Google\Chrome\Application\chrome.exe",
        }
    }

    fn root(self) -> Option<PathBuf> {
        let directory = match self {
            Self::Edge => r"Microsoft\Edge\User Data",
            Self::Chrome => r"Google\Chrome\User Data",
        };
        Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(directory))
    }

    fn executable(self) -> Option<PathBuf> {
        [
            "ProgramFiles(x86)",
            "ProgramW6432",
            "ProgramFiles",
            "LOCALAPPDATA",
        ]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|root| PathBuf::from(root).join(self.app_path()))
        .find(|path| path.is_file())
    }
}

#[derive(Clone, PartialEq)]
pub struct Profile {
    pub browser: Browser,
    directory: String,
    pub name: String,
    pub account: Option<String>,
    pub avatar: Option<PathBuf>,
}

impl Profile {
    pub fn same_profile(&self, other: &Self) -> bool {
        self.browser == other.browser && self.directory == other.directory
    }
}

impl WindowsAccount {
    // Bind the elevation request to the same user and account without putting
    // an email address or a registry path on the command line.
    pub fn identity_tag(&self) -> Option<u64> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        if self.connected != Some(true) {
            return None;
        }
        let mut tag = DefaultHasher::new();
        self.sid.as_ref()?.hash(&mut tag);
        self.email.as_ref()?.to_ascii_lowercase().hash(&mut tag);
        self.microsoft_sign_in.hash(&mut tag);
        Some(tag.finish())
    }
}

pub fn clear_windows_identity(expected: u64) -> Result<(), u32> {
    if windows_account().identity_tag() != Some(expected) {
        return Err(system::CONFLICT);
    }
    system::clear_identity_values()
}

pub fn sign_out_windows(expected: u64) -> Result<String, String> {
    use windows_sys::Win32::Foundation::{ERROR_CANCELLED, ERROR_NO_MORE_ITEMS};
    if windows_account().identity_tag() != Some(expected) {
        return Err("登录账户已变化，请重新核对。".into());
    }
    let process =
        system::launch_elevated(null_mut(), &format!("--clear-windows-identity {expected}"))
            .map_err(|code| {
                if code == ERROR_CANCELLED {
                    "已取消操作。".into()
                } else {
                    format!("无法启动管理员操作（错误 {code}）")
                }
            })?;
    loop {
        match process.exit_code() {
            None => std::thread::sleep(std::time::Duration::from_millis(150)),
            Some(0) => break,
            Some(ERROR_NO_MORE_ITEMS) => {
                return Err("两个 IdentityCRL 项下都没有可清理的值，未更改账户。".into());
            }
            Some(system::CONFLICT) => {
                return Err("管理员身份或关联账户与确认时不同，未更改注册表。".into());
            }
            Some(code) => return Err(format!("未能清理注册表值（错误 {code}）。")),
        }
    }
    let after = windows_account();
    match after.connected {
        Some(false) => Ok("已清理注册表值，Windows 当前报告为本地账户。".into()),
        Some(true) if after.microsoft_sign_in => Err(
            "已清理注册表值。Windows 仍使用 Microsoft 账户登录，尚未切换为本地账户。请重启后复查。"
                .into(),
        ),
        _ => Err("已清理注册表值，尚未确认 Microsoft 账户关联已解除。请重启后复查。".into()),
    }
}

pub fn profiles() -> Vec<Profile> {
    [Browser::Edge, Browser::Chrome]
        .into_iter()
        .flat_map(|browser| {
            let mut profiles = read_profiles(browser).unwrap_or_default();
            if profiles.is_empty() && browser.executable().is_some() {
                profiles.push(Profile {
                    browser,
                    directory: String::new(),
                    name: "默认资料".into(),
                    account: None,
                    avatar: None,
                });
            }
            profiles
        })
        .collect()
}

fn read_profiles(browser: Browser) -> Option<Vec<Profile>> {
    let root = browser.root()?;
    let mut json = Vec::new();
    File::open(root.join("Local State"))
        .ok()?
        .take(16 * 1024 * 1024)
        .read_to_end(&mut json)
        .ok()?;
    let state = json::parse(std::str::from_utf8(&json).ok()?).ok()?;
    Some(
        state["profile"]["info_cache"]
            .entries()
            .filter_map(|(directory, entry)| {
                if !valid_profile_name(directory) || !root.join(directory).is_dir() {
                    return None;
                }
                let info = [
                    "user_name",
                    "email",
                    "gaia_name",
                    "edge_account_email",
                    "edge_account_user_name",
                ]
                .into_iter()
                .filter_map(|key| entry[key].as_str())
                .find(|text| text.contains('@') && !text.chars().any(char::is_control));
                let name = entry["name"].as_str().unwrap_or(directory);
                let avatar = [
                    entry["gaia_picture_file_name"].as_str(),
                    Some(match browser {
                        Browser::Chrome => "Google Profile Picture.png",
                        Browser::Edge => "Edge Profile Picture.png",
                    }),
                ]
                .into_iter()
                .flatten()
                .filter(|name| valid_profile_name(name))
                .map(|name| root.join(directory).join(name))
                .find(|path| {
                    path.extension().is_some_and(|ext| {
                        ["png", "jpg", "jpeg", "bmp"]
                            .iter()
                            .any(|kind| ext.eq_ignore_ascii_case(kind))
                    }) && std::fs::metadata(path)
                        .is_ok_and(|meta| meta.is_file() && meta.len() <= 8 * 1024 * 1024)
                });
                Some(Profile {
                    browser,
                    directory: directory.into(),
                    name: name.into(),
                    account: info.map(str::to_owned),
                    avatar,
                })
            })
            .collect(),
    )
}

fn valid_profile_name(directory: &str) -> bool {
    !directory.is_empty()
        && !matches!(directory, "." | "..")
        && !directory
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\\' | '/' | ':' | '"'))
}
