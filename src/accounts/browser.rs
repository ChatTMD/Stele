use super::{Browser, Profile, valid_profile_name};
use crate::system::Transaction;
use json::JsonValue;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::windows::{ffi::OsStrExt, fs::MetadataExt, io::FromRawHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;

const CHANGED: &str = "资料或登录账户已变化，请重新核对。";
const UNSUPPORTED: &str = "无法核对这份资料的主账户，未修改任何文件。";
const MAX_BYTES: u64 = 16 * 1024 * 1024;

fn require_closed(browser: Browser) -> Result<(), String> {
    let exe = match browser {
        Browser::Chrome => "chrome.exe",
        Browser::Edge => "msedge.exe",
    };
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err("无法检查浏览器进程。".into());
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            let n = entry
                .szExeFile
                .iter()
                .position(|&ch| ch == 0)
                .unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..n]).eq_ignore_ascii_case(exe) {
                CloseHandle(snapshot);
                return Err(format!(
                    "请先关闭 {}（包括后台进程）再重试，未更改资料。",
                    browser.name()
                ));
            }
            more = Process32NextW(snapshot, &mut entry);
        }
        let code = GetLastError();
        CloseHandle(snapshot);
        if code != ERROR_NO_MORE_FILES {
            return Err("无法确认浏览器已关闭。".into());
        }
    }
    Ok(())
}

fn open_json(path: &Path, tx: &Transaction) -> Result<(File, JsonValue), String> {
    let name: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let handle = unsafe {
        CreateFileTransactedW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
            tx.handle(),
            null(),
            null(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(format!(
            "无法独占打开浏览器资料，文件可能被占用或不支持事务（错误 {}）。",
            unsafe { GetLastError() }
        ));
    }
    let mut file = unsafe { File::from_raw_handle(handle) };
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file()
        || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || meta.len() > MAX_BYTES
    {
        return Err(UNSUPPORTED.into());
    }
    let mut raw = String::new();
    file.read_to_string(&mut raw).map_err(|e| e.to_string())?;
    let data = json::parse(&raw).map_err(|_| UNSUPPORTED)?;
    Ok((file, data))
}

fn save_json(mut file: File, data: &JsonValue) -> std::io::Result<()> {
    let bytes = data.dump();
    if json::parse(&bytes).as_ref().ok() != Some(data) {
        return Err(std::io::Error::other("无法无损保存配置"));
    }
    file.rewind()?;
    file.write_all(bytes.as_bytes())?;
    file.set_len(bytes.len() as u64)?;
    file.sync_all()
}

// Only change the primary identity for the confirmed profile. Never delete
// the profile, website cookies, passwords or the shared Local State file.
fn detach(
    state: &mut JsonValue,
    prefs: &mut JsonValue,
    directory: &str,
    email: &str,
) -> Result<(), &'static str> {
    let entry = &state["profile"]["info_cache"][directory];
    let fields = [
        "user_name",
        "email",
        "edge_account_email",
        "edge_account_user_name",
        "gaia_name",
    ];
    let emails: Vec<_> = fields
        .iter()
        .filter_map(|&k| entry[k].as_str())
        .filter(|s| s.contains('@'))
        .collect();
    if emails.is_empty() || emails.iter().any(|s| !s.eq_ignore_ascii_case(email)) {
        return Err(CHANGED);
    }
    let accounts = &prefs["account_info"];
    if !accounts.is_array() || accounts.len() != 1 {
        return Err(UNSUPPORTED);
    }
    let info = &accounts[0];
    let services = &prefs["google"]["services"];
    let primary = services["account_id"]
        .as_str()
        .or_else(|| {
            // Some Edge profiles only persist the primary id in info_cache.
            if !info["edge_account_type"].is_null() && services["account_id"].is_null() {
                entry["gaia_id"].as_str()
            } else {
                None
            }
        })
        .filter(|s| !s.is_empty())
        .ok_or(UNSUPPORTED)?;
    if entry["gaia_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty() && id != primary && !primary.eq_ignore_ascii_case(email))
    {
        return Err(CHANGED);
    }
    if !info["email"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case(email))
        || !(["account_id", "gaia", "gaia_id"]
            .iter()
            .any(|&k| info[k].as_str() == Some(primary))
            || primary.eq_ignore_ascii_case(email))
    {
        return Err(CHANGED);
    }
    if entry["is_managed"].as_bool() == Some(true) || entry["is_child"].as_bool() == Some(true) {
        return Err(UNSUPPORTED);
    }
    if services.is_object() {
        let services = &mut prefs["google"]["services"];
        for key in ["account_id", "consented_to_sync", "signin_scoped_device_id"] {
            services.remove(key);
        }
    }
    prefs.remove("account_info");
    let entry = &mut state["profile"]["info_cache"][directory];
    for key in fields.into_iter().chain([
        "gaia_id",
        "gaia_given_name",
        "gaia_picture_file_name",
        "is_consented_primary_account",
        "is_authenticated",
    ]) {
        entry.remove(key);
    }
    Ok(())
}

impl Profile {
    pub fn sign_out(self) -> Result<String, String> {
        let email = self.account.as_deref().ok_or(CHANGED)?;
        if !valid_profile_name(&self.directory) || self.directory.ends_with([' ', '.']) {
            return Err(CHANGED.into());
        }
        require_closed(self.browser)?;
        let root = self.browser.root().ok_or(UNSUPPORTED)?;
        let directory = root.join(&self.directory);
        let local = std::env::var_os("LOCALAPPDATA").ok_or(UNSUPPORTED)?;
        for folder in directory
            .ancestors()
            .take_while(|p| *p != Path::new(&local))
        {
            if folder
                .symlink_metadata()
                .map_err(|_| UNSUPPORTED)?
                .file_attributes()
                & FILE_ATTRIBUTE_REPARSE_POINT
                != 0
            {
                return Err(UNSUPPORTED.into());
            }
        }
        let tx = Transaction::new().map_err(|code| format!("无法启动资料事务（错误 {code}）"))?;
        let (local_file, mut state) = open_json(&root.join("Local State"), &tx)?;
        let (pref_file, mut prefs) = open_json(&directory.join("Preferences"), &tx)?;
        detach(&mut state, &mut prefs, &self.directory, email)?;
        save_json(pref_file, &prefs)
            .and_then(|_| save_json(local_file, &state))
            .map_err(|e| format!("未保存资料，已取消更改（{e}）"))?;
        require_closed(self.browser)?;
        tx.commit()
            .map_err(|code| format!("无法提交资料更改（错误 {code}）"))?;
        Ok("已清理所选资料的本地主账户记录。未注销网站会话，浏览器重启后可能自动登录。".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> (JsonValue, JsonValue) {
        (json::parse(r#"{"profile":{"info_cache":{"Default":{"name":"Home","user_name":"a@example.org","gaia_id":"123"},"Profile 2":{"user_name":"b@example.org"}}}}"#).unwrap(),
         json::parse(r#"{"account_info":[{"email":"a@example.org","gaia":"123"}],"google":{"services":{"account_id":"123","consented_to_sync":true,"other":7}},"theme":"dark"}"#).unwrap())
    }
    #[test]
    fn edge_primary_can_be_verified_from_the_profile_cache() {
        let (mut state, mut prefs) = sample();
        prefs.remove("google");
        prefs["account_info"][0]["edge_account_type"] = 1.into();
        detach(&mut state, &mut prefs, "Default", "a@example.org").unwrap();
        assert!(prefs["account_info"].is_null());
        assert!(!prefs.has_key("google"));
    }

    #[test]
    fn profile_files_commit_together_or_roll_back() {
        use std::fs;
        let folder =
            std::env::temp_dir().join(format!("Stele-profile-test-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let local = folder.join("Local State");
        let profile = folder.join("Preferences");
        let (state, prefs) = sample();
        fs::write(&local, state.dump()).unwrap();
        fs::write(&profile, prefs.dump()).unwrap();
        for commit in [false, true] {
            let tx = Transaction::new().unwrap();
            let (local_file, mut cache) = open_json(&local, &tx).unwrap();
            let (prefs_file, mut settings) = open_json(&profile, &tx).unwrap();
            detach(&mut cache, &mut settings, "Default", "a@example.org").unwrap();
            save_json(prefs_file, &settings).unwrap();
            if commit {
                save_json(local_file, &cache).unwrap();
                tx.commit().unwrap();
            } else {
                drop(local_file);
                drop(tx);
            }
            assert_eq!(
                fs::read_to_string(&local).unwrap(),
                if commit { cache.dump() } else { state.dump() }
            );
            assert_eq!(
                fs::read_to_string(&profile).unwrap(),
                if commit {
                    settings.dump()
                } else {
                    prefs.dump()
                }
            );
        }
        fs::remove_file(local).unwrap();
        fs::remove_file(profile).unwrap();
        fs::remove_dir(folder).unwrap();
    }

    #[test]
    fn detach_is_scoped_to_the_confirmed_profile() {
        let (mut state, mut prefs) = sample();
        detach(&mut state, &mut prefs, "Default", "a@example.org").unwrap();
        let cache = &state["profile"]["info_cache"];
        assert_eq!(cache["Profile 2"]["user_name"], "b@example.org");
        assert_eq!(cache["Default"]["name"], "Home");
        assert!(cache["Default"]["user_name"].is_null());
        assert!(prefs["google"]["services"]["account_id"].is_null());
        assert_eq!(prefs["google"]["services"]["other"], 7);
        assert_eq!(prefs["theme"], "dark");
    }
    #[test]
    fn refuse_changed_or_ambiguous_accounts() {
        let (mut state, mut prefs) = sample();
        assert!(detach(&mut state, &mut prefs, "Default", "b@example.org").is_err());
        prefs["account_info"]
            .push(json::object! {email:"b@example.org"})
            .unwrap();
        assert!(detach(&mut state, &mut prefs, "Default", "a@example.org").is_err());
        assert_eq!(state, sample().0);
        assert_eq!(prefs["google"]["services"]["account_id"], "123");
    }
}
