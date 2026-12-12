//! Official Xiaomi OSD (`OSDUtility.exe`) detection, manual/automatic stop, and
//! official-style status OSD decoding for Xiaomi Book Pro 14 2026.

use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::config::normalize_hex;
use crate::state::Shared;

const PROCESS_NAME: &str = "OSDUtility.exe";
const STOP_TASK_NAME: &str = "MP14Tools-StopOfficialOsd";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const POLL_INTERVAL: Duration = Duration::from_millis(2500);
const AUTO_STOP_COOLDOWN: Duration = Duration::from_secs(5);

/// Start the background watcher that tracks `OSDUtility.exe` and, when enabled
/// and authorized, stops it automatically if Xiaomi PC Manager relaunches it.
pub fn spawn(shared: Arc<Shared>) {
    let spawned = std::thread::Builder::new()
        .name("official-osd".to_string())
        .spawn(move || run(shared));

    if let Err(error) = spawned {
        crate::log::line(&format!("official_osd: thread spawn failed: {error}"));
    }
}

fn run(shared: Arc<Shared>) {
    let mut last_stop_attempt: Option<Instant> = None;
    let mut tick: u32 = 0;

    loop {
        let running = is_running();
        let prev_running = shared.official_osd_running.swap(running, Ordering::Relaxed);

        // Refresh scheduled-task presence on startup and every ~10 seconds.
        if tick % 4 == 0 {
            let installed = is_auto_stop_task_installed();
            let prev_installed = shared.stop_task_installed.swap(installed, Ordering::Relaxed);
            if prev_installed != installed {
                shared.wake_ui();
            }
        }
        tick = tick.wrapping_add(1);

        if prev_running != running {
            shared.wake_ui();
        }

        let auto_stop = shared
            .config
            .read()
            .map(|cfg| cfg.oem_osd.auto_stop_official)
            .unwrap_or(false);

        if running && auto_stop && shared.stop_task_installed.load(Ordering::Relaxed) {
            let cooled_down = last_stop_attempt
                .map(|t| t.elapsed() >= AUTO_STOP_COOLDOWN)
                .unwrap_or(true);
            if cooled_down {
                last_stop_attempt = Some(Instant::now());
                if run_auto_stop_task() {
                    crate::log::line("official_osd: auto-stopped OSDUtility.exe via scheduled task");
                }
            }
        }

        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Returns `true` if `OSDUtility.exe` is currently running (no admin needed).
pub fn is_running() -> bool {
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }

        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        let mut found = false;
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if name.eq_ignore_ascii_case(PROCESS_NAME) {
                    found = true;
                    break;
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }

        let _ = CloseHandle(snapshot);
        found
    }
}

/// Returns `true` if the elevated scheduled task `MP14Tools-StopOfficialOsd` exists.
pub fn is_auto_stop_task_installed() -> bool {
    Command::new("schtasks.exe")
        .args(["/Query", "/TN", STOP_TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

/// Stop `OSDUtility.exe` once via UAC (`ShellExecuteW("runas", "taskkill.exe", ...)`).
pub fn stop_once_elevated() -> Result<(), String> {
    shell_runas("taskkill.exe", &format!("/F /IM {PROCESS_NAME}"))
}

/// Register the one-time elevated scheduled task so `MP14Tools` can stop
/// `OSDUtility.exe` silently whenever it restarts (e.g., via Xiaomi PC Manager).
pub fn install_auto_stop_task_elevated() -> Result<(), String> {
    let args = format!(
        "/Create /TN {STOP_TASK_NAME} /TR \"taskkill.exe /F /IM {PROCESS_NAME}\" /SC ONCE /ST 00:00 /RL HIGHEST /F"
    );
    shell_runas("schtasks.exe", &args)
}

/// Remove the elevated scheduled task.
pub fn remove_auto_stop_task_elevated() -> Result<(), String> {
    let args = format!("/Delete /TN {STOP_TASK_NAME} /F");
    shell_runas("schtasks.exe", &args)
}

/// Silently trigger the pre-authorized scheduled task (no UAC, no console window).
pub fn run_auto_stop_task() -> bool {
    Command::new("schtasks.exe")
        .args(["/Run", "/TN", STOP_TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn shell_runas(exe: &str, params: &str) -> Result<(), String> {
    let verb = crate::win::wide("runas");
    let file = crate::win::wide(exe);
    let args = crate::win::wide(params);

    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(args.as_ptr()),
            PCWSTR::null(),
            SW_HIDE,
        )
    };

    let code = result.0 as isize;
    if code <= 32 {
        return Err(format!("UAC 提权取消或失败（代码 {code}）"));
    }
    Ok(())
}

/// Decode official Xiaomi Book Pro 14 2026 `HID_EVENT20` status reports into
/// concise Chinese OSD labels matching the official OSD semantics.
pub fn status_osd_text(report_hex: &str) -> Option<&'static str> {
    let norm = normalize_hex(report_hex);
    if norm.starts_with("010701") {
        Some("Fn 锁定  已开启")
    } else if norm.starts_with("010700") {
        Some("Fn 锁定  已关闭")
    } else if norm.starts_with("010901") {
        Some("大写锁定  已开启")
    } else if norm.starts_with("010900") {
        Some("大写锁定  已关闭")
    } else if norm.starts_with("012100") {
        Some("麦克风  已静音")
    } else if norm.starts_with("012101") {
        Some("麦克风  已开启")
    } else if norm.starts_with("010500") {
        Some("键盘背光  关闭")
    } else if norm.starts_with("010505") {
        Some("键盘背光  低")
    } else if norm.starts_with("01050A") {
        Some("键盘背光  高")
    } else if norm.starts_with("010580") {
        Some("键盘背光  自动")
    } else if norm.starts_with("012801") {
        Some("性能模式切换 (Fn+K)")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::status_osd_text;

    #[test]
    fn decodes_official_xiaomi_hid_status_reports() {
        assert_eq!(status_osd_text("01-07-01-00"), Some("Fn 锁定  已开启"));
        assert_eq!(status_osd_text("01-07-00-00"), Some("Fn 锁定  已关闭"));
        assert_eq!(status_osd_text("01-09-01-00"), Some("大写锁定  已开启"));
        assert_eq!(status_osd_text("01-09-00-00"), Some("大写锁定  已关闭"));
        assert_eq!(status_osd_text("01-21-00-00"), Some("麦克风  已静音"));
        assert_eq!(status_osd_text("01-21-01-00"), Some("麦克风  已开启"));
        assert_eq!(status_osd_text("01-05-00-00"), Some("键盘背光  关闭"));
        assert_eq!(status_osd_text("01-05-05-00"), Some("键盘背光  低"));
        assert_eq!(status_osd_text("01-05-0A-00"), Some("键盘背光  高"));
        assert_eq!(status_osd_text("01-05-80-00"), Some("键盘背光  自动"));
        assert_eq!(status_osd_text("01-28-01"), Some("性能模式切换 (Fn+K)"));
        assert_eq!(status_osd_text("01-23-01-00"), None);
    }
}
