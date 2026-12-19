//! Updates for the portable release. No network or self-replacement in F5 builds.
use crate::system;
use semver::Version;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::process::{self, Command};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

pub const CURRENT: &str = concat!(
    env!("CARGO_PKG_VERSION_MAJOR"),
    ".",
    env!("CARGO_PKG_VERSION_MINOR")
);
const REPO: &str = env!("CARGO_PKG_REPOSITORY");
const API: &str = "https://api.github.com/repos/ChatTMD/Stele/releases/latest";
const LIMIT: usize = 64 * 1024 * 1024;
const CHECK_INTERVAL: Duration = Duration::from_secs(12 * 3600);
const FETCH: &str = r#"
$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.Net.Http
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$http = [Net.Http.HttpClient]::new()
try {
    $http.Timeout = [TimeSpan]::FromSeconds(60)
    $http.MaxResponseContentBufferSize = [long]$env:STELE_RESPONSE_LIMIT
    $http.DefaultRequestHeaders.UserAgent.ParseAdd('Stele-Updater')
    $response = $http.GetAsync($env:STELE_RELEASE_URL).GetAwaiter().GetResult()
    if (!$response.IsSuccessStatusCode -or $response.RequestMessage.RequestUri.Scheme -ne 'https') {exit 1}
    $bytes = $response.Content.ReadAsByteArrayAsync().GetAwaiter().GetResult()
    [Console]::OpenStandardOutput().Write($bytes,0,$bytes.Length)
} finally { $http.Dispose() }
"#;

fn powershell(script: &str) -> Result<Command, String> {
    let fail = |code| format!("无法准备更新进程（错误 {code}）");
    let mut cmd = Command::new(system::powershell().map_err(fail)?);
    cmd.current_dir(system::system_directory().map_err(fail)?)
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
        ])
        .arg(system::encode_script(script).map_err(fail)?);
    Ok(cmd)
}

fn fetch(url: &str, limit: usize) -> Result<Vec<u8>, String> {
    let output = powershell(FETCH)?
        .env("STELE_RELEASE_URL", url)
        .env("STELE_RESPONSE_LIMIT", limit.to_string())
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() || output.stdout.len() > limit {
        return Err("GitHub 请求失败，请稍后重试。".into());
    }
    Ok(output.stdout)
}

pub struct Release {
    pub version: String,
    url: String,
    size: usize,
    hash: String,
}

fn latest(bytes: &[u8]) -> Option<Release> {
    let data = json::parse(std::str::from_utf8(bytes).ok()?).ok()?;
    if data["draft"].as_bool()? || data["prerelease"].as_bool()? {
        return None;
    }
    let tag = data["tag_name"].as_str()?;
    let raw = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
    // Accept short release tags while retaining the original tag in the URL.
    let version =
        if raw.matches('.').count() == 1 && raw.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            Version::parse(&format!("{raw}.0"))
        } else {
            Version::parse(raw)
        }
        .ok()?;
    if !version.pre.is_empty()
        || !version
            .cmp_precedence(&Version::parse(env!("CARGO_PKG_VERSION")).ok()?)
            .is_gt()
    {
        return None;
    }
    let asset = data["assets"]
        .members()
        .find(|a| a["name"] == "Stele.exe" && a["state"] == "uploaded")?;
    let url = format!("{REPO}/releases/download/{tag}/Stele.exe");
    if asset["browser_download_url"].as_str()? != url {
        return None;
    }
    let size = asset["size"].as_usize()?;
    let hash = asset["digest"].as_str()?.strip_prefix("sha256:")?;
    if !(256..=LIMIT).contains(&size)
        || hash.len() != 64
        || !hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    Some(Release {
        version: if version.patch == 0 {
            format!("{}.{}", version.major, version.minor)
        } else {
            version.to_string()
        },
        url,
        size,
        hash: hash.to_ascii_lowercase(),
    })
}

fn digest(bytes: &[u8]) -> Option<String> {
    let mut output = [0u8; 32];
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            bytes.as_ptr(),
            bytes.len().try_into().ok()?,
            output.as_mut_ptr(),
            32,
        )
    };
    (status == 0).then(|| output.iter().map(|b| format!("{b:02x}")).collect())
}

fn valid_image(bytes: &[u8], release: &Release) -> bool {
    if bytes.len() != release.size || bytes.len() < 256 || !bytes.starts_with(b"MZ") {
        return false;
    }
    let pe = u32::from_le_bytes(bytes[60..64].try_into().unwrap()) as usize;
    bytes
        .get(pe..)
        .is_some_and(|header| header.starts_with(b"PE\0\0\x64\x86"))
        && digest(bytes).as_deref() == Some(release.hash.as_str())
}

pub struct Download {
    bytes: Vec<u8>,
    release: Release,
}

impl Download {
    // Keep the new image in memory until the UI is idle. Write only a newly
    // created sibling of the running EXE, never an existing installation file.
    pub fn restart(self) -> Result<(), String> {
        if cfg!(debug_assertions) {
            return Err("开发预览不替换程序文件。".into());
        }
        let original = std::env::current_exe().map_err(|e| e.to_string())?;
        let old_hash =
            digest(&fs::read(&original).map_err(|e| e.to_string())?).ok_or("无法验证当前版本")?;
        let stage = original.with_file_name(format!(
            ".stele-{}-{}.tmp",
            process::id(),
            self.release.version
        ));
        let mut cmd = powershell(include_str!("install_update.ps1"))?;
        cmd.env("STELE_UPDATE_PID", process::id().to_string())
            .env("STELE_UPDATE_FILE", &original)
            .env("STELE_UPDATE_STAGE", &stage)
            .env("STELE_UPDATE_OLD", old_hash)
            .env("STELE_UPDATE_HASH", &self.release.hash);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage)
            .map_err(|e| format!("无法在程序目录写入更新（{e}）"))?;
        let written = file.write_all(&self.bytes).and_then(|_| file.sync_all());
        drop(file);
        if let Err(e) = written.and_then(|_| cmd.spawn()) {
            let _ = fs::remove_file(stage);
            return Err(format!("无法启动更新（{e}）"));
        }
        Ok(())
    }
}

pub enum Event {
    Available(Release),
    Ready(Result<Download, String>),
}

#[derive(Default)]
pub struct Updater {
    receiver: Option<Receiver<Event>>,
    next: Option<Instant>,
    pub downloading: bool,
}

impl Updater {
    pub fn poll(&mut self) -> Option<Event> {
        if cfg!(debug_assertions) {
            return None;
        }
        if let Some(rx) = &self.receiver {
            let result = rx.try_recv();
            if matches!(result, Err(mpsc::TryRecvError::Empty)) {
                return None;
            }
            self.receiver = None;
            self.downloading = false;
            return result.ok();
        }
        if self.next.is_none_or(|time| Instant::now() >= time) {
            self.next = Some(Instant::now() + CHECK_INTERVAL);
            let (tx, rx) = mpsc::channel();
            self.receiver = Some(rx);
            std::thread::spawn(move || {
                if let Ok(data) = fetch(API, 2 * 1024 * 1024)
                    && let Some(release) = latest(&data)
                {
                    let _ = tx.send(Event::Available(release));
                }
            });
        }
        None
    }

    pub fn download(&mut self, release: Release) {
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        self.downloading = true;
        std::thread::spawn(move || {
            let result = fetch(&release.url, release.size).and_then(|bytes| {
                if valid_image(&bytes, &release) {
                    Ok(Download { bytes, release })
                } else {
                    Err("更新文件校验失败，已保留当前版本。".into())
                }
            });
            let _ = tx.send(Event::Ready(result));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(tag: &str, bytes: &[u8]) -> json::JsonValue {
        json::object! {
            tag_name:tag,draft:false,prerelease:false, assets:[{
                name:"Stele.exe",state:"uploaded",size:bytes.len(),
                browser_download_url:format!("{REPO}/releases/download/{tag}/Stele.exe"),
                digest:format!("sha256:{}",digest(bytes).unwrap())
            }]
        }
    }

    #[test]
    fn only_newer_stable_repo_assets_are_eligible() {
        assert_eq!(
            digest(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let parse = |v: &json::JsonValue| latest(v.dump().as_bytes());
        let sample = |tag: &str| fixture(tag, &[0; 512]);
        for tag in [
            "v0.0.0",
            CURRENT,
            env!("CARGO_PKG_VERSION"),
            "v999.1.0-rc.1",
            "../bad",
        ] {
            assert!(parse(&sample(tag)).is_none());
        }
        for field in ["draft", "prerelease"] {
            let mut item = sample("v999.1.0");
            item[field] = true.into();
            assert!(parse(&item).is_none());
        }
        for field in ["digest", "state", "name", "browser_download_url"] {
            let mut item = sample("v999.1.0");
            item["assets"][0][field] = "bad".into();
            assert!(parse(&item).is_none());
        }
        for tag in ["v999.1", "999.1", "v999.1.0"] {
            let release = parse(&sample(tag)).unwrap();
            assert_eq!(release.version, "999.1");
            assert!(release.url.ends_with(&format!("/{tag}/Stele.exe")));
        }
        assert!(latest(br#"{"message":"API rate limit exceeded"}"#).is_none());
    }

    #[test]
    fn reject_corrupt_truncated_or_foreign_binaries() {
        let mut data = vec![0u8; 512];
        data[..2].copy_from_slice(b"MZ");
        data[60] = 128;
        data[128..134].copy_from_slice(b"PE\0\0\x64\x86");
        let release = latest(fixture("v999.1.0", &data).dump().as_bytes()).unwrap();
        assert!(valid_image(&data, &release));
        assert!(!valid_image(&data[..511], &release));
        data[511] = 1;
        assert!(!valid_image(&data, &release));
        data[132] = 0;
        let release = latest(fixture("v999.1.0", &data).dump().as_bytes()).unwrap();
        assert!(!valid_image(&data, &release));
    }
}
