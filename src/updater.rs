//! Lightweight GitHub Releases update checker built on Windows native WinHTTP.
//!
//! Uses `WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY` so system proxy settings work
//! automatically without bundling external HTTP/TLS crates.

use std::ffi::c_void;

use serde::Deserialize;
use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts, INTERNET_DEFAULT_HTTPS_PORT,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// GitHub repository coordinates for this application.
pub const REPO_OWNER: &str = "Aragamiz";
pub const REPO_NAME: &str = "MP14tools";
pub const REPO_URL: &str = "https://github.com/Aragamiz/MP14tools";
pub const RELEASES_URL: &str = "https://github.com/Aragamiz/MP14tools/releases";

const MAX_RESPONSE_BYTES: usize = 512 * 1024;

/// Information about the latest GitHub Release.
#[derive(Clone, Debug)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub html_url: String,
    pub published_at: String,
    pub body: String,
    pub is_newer: bool,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    body: String,
}

/// Background startup update check: waits briefly so startup stays instant,
/// queries GitHub Releases if `auto_check_updates` is enabled, stores the
/// outcome in `Shared`, and pops up an interactive notice if a newer release exists.
pub fn spawn_auto_check(shared: std::sync::Arc<crate::state::Shared>) {
    let _ = std::thread::Builder::new()
        .name("auto-update-check".to_string())
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(3));
            let enabled = shared
                .config
                .read()
                .map(|c| c.auto_check_updates)
                .unwrap_or(true);
            if !enabled {
                return;
            }
            let res = check_latest(env!("CARGO_PKG_VERSION"));
            if let Ok(ref info) = res {
                crate::log::line(&format!(
                    "updater: latest={}, newer={}",
                    info.tag_name, info.is_newer
                ));
                if info.is_newer {
                    let notice = crate::notice::Notice::new(
                        format!(
                            "MP14Tools 发现新版本 {}（发布于 {}）",
                            info.tag_name, info.published_at
                        ),
                        "前往下载",
                    );
                    if crate::notice::ask(notice) == crate::notice::Choice::First {
                        open_url(&info.html_url);
                    }
                }
            }
            shared.set_update_info(res);
        });
}

/// Query GitHub Releases `/latest` and compare against `current_version`.
pub fn check_latest(current_version: &str) -> Result<ReleaseInfo, String> {
    let path = format!("/repos/{REPO_OWNER}/{REPO_NAME}/releases/latest");
    let raw = https_get("api.github.com", &path)?;
    let release: GitHubRelease =
        serde_json::from_slice(&raw).map_err(|e| format!("解析 GitHub 响应失败：{e}"))?;

    let is_newer = is_newer_version(&release.tag_name, current_version);
    Ok(ReleaseInfo {
        tag_name: release.tag_name,
        html_url: release.html_url,
        published_at: release
            .published_at
            .split('T')
            .next()
            .unwrap_or("")
            .to_string(),
        body: release.body,
        is_newer,
    })
}

/// Open an HTTP(S) URL in the user's default browser.
pub fn open_url(url: &str) {
    let verb = crate::win::wide("open");
    let target = crate::win::wide(url);
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn https_get(host: &str, path: &str) -> Result<Vec<u8>, String> {
    unsafe {
        let agent = crate::win::wide(&format!("MP14Tools/{}", env!("CARGO_PKG_VERSION")));
        let session = WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err("初始化 WinHTTP 会话失败".to_string());
        }

        let host_w = crate::win::wide(host);
        let connect = WinHttpConnect(
            session,
            PCWSTR(host_w.as_ptr()),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        );
        if connect.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err(format!("连接 {host} 失败"));
        }

        let path_w = crate::win::wide(path);
        let request = WinHttpOpenRequest(
            connect,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request.is_null() {
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err("创建 HTTPS 请求失败".to_string());
        }

        let _ = WinHttpSetTimeouts(request, 6000, 6000, 8000, 8000);
        let headers = crate::win::wide(
            "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n",
        );
        let _ = WinHttpAddRequestHeaders(
            request,
            &headers[..headers.len().saturating_sub(1)],
            WINHTTP_ADDREQ_FLAG_ADD,
        );

        let send_ok = WinHttpSendRequest(request, None, None, 0, 0, 0).is_ok()
            && WinHttpReceiveResponse(request, std::ptr::null_mut()).is_ok();
        if !send_ok {
            let _ = WinHttpCloseHandle(request);
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err("请求 GitHub 失败（请检查网络连接或代理）".to_string());
        }

        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        );
        if status != 200 {
            let _ = WinHttpCloseHandle(request);
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err(format!("GitHub 返回状态码 HTTP {status}"));
        }

        let mut body = Vec::new();
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(request, &mut avail).is_err() || avail == 0 {
                break;
            }
            let remaining = MAX_RESPONSE_BYTES.saturating_sub(body.len());
            if remaining == 0 {
                break;
            }
            let to_read = (avail as usize).min(remaining);
            let start = body.len();
            body.resize(start + to_read, 0);
            let mut read: u32 = 0;
            if WinHttpReadData(
                request,
                body[start..].as_mut_ptr() as *mut c_void,
                to_read as u32,
                &mut read,
            )
            .is_err()
            {
                body.truncate(start);
                break;
            }
            body.truncate(start + read as usize);
            if read == 0 {
                break;
            }
        }

        let _ = WinHttpCloseHandle(request);
        let _ = WinHttpCloseHandle(connect);
        let _ = WinHttpCloseHandle(session);
        Ok(body)
    }
}

/// Compare two SemVer-like strings (`v0.9.2`, `0.9.1`, `0.9.0-a1`).
/// Returns `true` when `candidate` is strictly newer than `current`.
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    let parse = |s: &str| -> ((u32, u32, u32), bool, String) {
        let trimmed = s.trim().trim_start_matches(['v', 'V']);
        let (core, pre) = match trimmed.split_once('-') {
            Some((c, p)) => (c, p.to_string()),
            None => (trimmed, String::new()),
        };
        let mut nums = core.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
        let major = nums.next().unwrap_or(0);
        let minor = nums.next().unwrap_or(0);
        let patch = nums.next().unwrap_or(0);
        // Stable release (`pre.is_empty() == true`) sorts higher than pre-release of same x.y.z.
        ((major, minor, patch), pre.is_empty(), pre)
    };

    parse(candidate) > parse(current)
}

#[cfg(test)]
mod tests {
    use super::is_newer_version;

    #[test]
    fn compares_semver_and_prerelease_correctly() {
        assert!(is_newer_version("v0.9.2", "0.9.1"));
        assert!(is_newer_version("0.10.0", "0.9.9"));
        assert!(is_newer_version("v0.9.0", "0.9.0-a1"));
        assert!(!is_newer_version("v0.9.2", "0.9.2"));
        assert!(!is_newer_version("v0.9.1", "0.9.2"));
        assert!(!is_newer_version("v0.9.2-a1", "0.9.2"));
    }
}
