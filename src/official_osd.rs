//! Official Xiaomi OSD (`OSDUtility.exe`) detection, suspend/resume takeover,
//! and official-style status OSD decoding for Xiaomi Book Pro 14 2026.
//!
//! `XiaomiService` watches `OSDUtility.exe` and immediately respawns it via
//! `OSDLauncher.exe` if killed with `taskkill`. Suspending the process via
//! `NtSuspendProcess` keeps the process entry alive so `XiaomiService` does not
//! respawn it, while freezing its WMI/window handling (0% CPU) and allowing
//! instant resume via `NtResumeProcess`.

use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, NTSTATUS};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SUSPEND_RESUME};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::config::normalize_hex;
use crate::state::Shared;

const PROCESS_NAME: &str = "OSDUtility.exe";
const STOP_TASK_NAME: &str = "MP14Tools-StopOfficialOsd";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const POLL_INTERVAL: Duration = Duration::from_millis(2000);
const AUTO_STOP_COOLDOWN: Duration = Duration::from_secs(5);

const SYSTEM_PROCESS_INFORMATION_CLASS: u32 = 5;
const STATUS_INFO_LENGTH_MISMATCH: i32 = -1073741820; // 0xC0000004
const THREAD_STATE_WAIT: u32 = 5;
const WAIT_REASON_SUSPENDED: u32 = 5;

/// Runtime state of Xiaomi's official `OSDUtility.exe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OfficialOsdState {
    /// Not running at all.
    Stopped = 0,
    /// Running, but all threads are suspended (frozen by MP14Tools).
    Suspended = 1,
    /// Actively running (will handle OEM keys and show official popups).
    Running = 2,
}

impl OfficialOsdState {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Suspended,
            2 => Self::Running,
            _ => Self::Stopped,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Running)
    }
}

#[link(name = "ntdll")]
extern "system" {
    fn NtSuspendProcess(process_handle: HANDLE) -> NTSTATUS;
    fn NtResumeProcess(process_handle: HANDLE) -> NTSTATUS;
    fn NtQuerySystemInformation(
        system_information_class: u32,
        system_information: *mut c_void,
        system_information_length: u32,
        return_length: *mut u32,
    ) -> NTSTATUS;
}

/// Start the background watcher that tracks `OSDUtility.exe` and, when enabled
/// and authorized, suspends it automatically if it is running.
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
        let state = query_state();
        let prev = shared.official_osd_state.swap(state as u8, Ordering::Relaxed);

        if tick % 5 == 0 {
            let installed = is_auto_stop_task_installed();
            let prev_installed = shared.stop_task_installed.swap(installed, Ordering::Relaxed);
            if prev_installed != installed {
                shared.wake_ui();
            }
        }
        tick = tick.wrapping_add(1);

        if prev != state as u8 {
            shared.wake_ui();
        }

        let auto_stop = shared
            .config
            .read()
            .map(|cfg| cfg.oem_osd.auto_stop_official)
            .unwrap_or(false);

        if state == OfficialOsdState::Running
            && auto_stop
            && shared.stop_task_installed.load(Ordering::Relaxed)
        {
            let cooled_down = last_stop_attempt
                .map(|t| t.elapsed() >= AUTO_STOP_COOLDOWN)
                .unwrap_or(true);
            if cooled_down {
                last_stop_attempt = Some(Instant::now());
                if run_auto_stop_task() {
                    crate::log::line("official_osd: auto-suspended OSDUtility.exe via scheduled task");
                }
            }
        }

        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Inspect `OSDUtility.exe` state without requiring admin privileges.
pub fn query_state() -> OfficialOsdState {
    if let Some(state) = query_state_via_nt() {
        return state;
    }
    if find_pids().is_empty() {
        OfficialOsdState::Stopped
    } else {
        OfficialOsdState::Running
    }
}

/// Suspend all running `OSDUtility.exe` instances (requires elevated privileges).
pub fn suspend_all() -> usize {
    let mut count = 0;
    for pid in find_pids() {
        unsafe {
            if let Ok(handle) = OpenProcess(PROCESS_SUSPEND_RESUME, false, pid) {
                let status = NtSuspendProcess(handle);
                let _ = CloseHandle(handle);
                if status.0 >= 0 {
                    count += 1;
                }
            }
        }
    }
    count
}

/// Resume all suspended `OSDUtility.exe` instances (requires elevated privileges).
pub fn resume_all() -> usize {
    let mut count = 0;
    for pid in find_pids() {
        unsafe {
            if let Ok(handle) = OpenProcess(PROCESS_SUSPEND_RESUME, false, pid) {
                let status = NtResumeProcess(handle);
                let _ = CloseHandle(handle);
                if status.0 >= 0 {
                    count += 1;
                }
            }
        }
    }
    count
}

fn find_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return pids;
        };
        if snapshot == INVALID_HANDLE_VALUE {
            return pids;
        }

        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if name.eq_ignore_ascii_case(PROCESS_NAME) {
                    pids.push(entry.th32ProcessID);
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }

        let _ = CloseHandle(snapshot);
    }
    pids
}

/// Read `SYSTEM_PROCESS_INFORMATION` + `SYSTEM_THREAD_INFORMATION` (x64 layout)
/// to distinguish active vs fully-suspended `OSDUtility.exe` without admin rights.
fn query_state_via_nt() -> Option<OfficialOsdState> {
    // Fixed x64 offsets documented by Windows NT internals:
    // SYSTEM_PROCESS_INFORMATION (size 0x100 = 256 bytes on x64):
    //   0x00: NextEntryOffset (u32)
    //   0x04: NumberOfThreads (u32)
    //   0x38: ImageName (UNICODE_STRING: u16 Length, u16 MaxLength, pad 4, *const u16 Buffer)
    // SYSTEM_THREAD_INFORMATION (size 0x50 = 80 bytes on x64, immediately follows at +0x100):
    //   0x44: ThreadState (u32)
    //   0x48: WaitReason (u32)
    const SPI_SIZE: usize = 0x100;
    const STI_SIZE: usize = 0x50;

    let mut size: u32 = 512 * 1024;
    let mut buffer: Vec<u8>;
    loop {
        buffer = vec![0u8; size as usize];
        let mut needed: u32 = 0;
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_PROCESS_INFORMATION_CLASS,
                buffer.as_mut_ptr() as *mut c_void,
                size,
                &mut needed,
            )
        };
        if status.0 == STATUS_INFO_LENGTH_MISMATCH {
            size = needed.saturating_add(64 * 1024).max(size.saturating_mul(2));
            if size > 32 * 1024 * 1024 {
                return None;
            }
            continue;
        }
        if status.0 < 0 {
            return None;
        }
        break;
    }

    let mut found_any = false;
    let mut any_active = false;
    let mut offset: usize = 0;

    while offset + SPI_SIZE <= buffer.len() {
        let entry = &buffer[offset..];
        let next_offset = u32::from_ne_bytes(entry[0..4].try_into().ok()?) as usize;
        let thread_count = u32::from_ne_bytes(entry[4..8].try_into().ok()?) as usize;

        let name_len_bytes = u16::from_ne_bytes(entry[0x38..0x3A].try_into().ok()?) as usize;
        let name_ptr = usize::from_ne_bytes(entry[0x40..0x48].try_into().ok()?) as *const u16;

        if name_len_bytes > 0 && !name_ptr.is_null() {
            let slice = unsafe { std::slice::from_raw_parts(name_ptr, name_len_bytes / 2) };
            let name = String::from_utf16_lossy(slice);
            if name.eq_ignore_ascii_case(PROCESS_NAME) {
                found_any = true;
                if thread_count == 0 {
                    any_active = true;
                } else {
                    for i in 0..thread_count {
                        let t_off = offset + SPI_SIZE + i * STI_SIZE;
                        if t_off + STI_SIZE > buffer.len() {
                            break;
                        }
                        let t_state = u32::from_ne_bytes(
                            buffer[t_off + 0x44..t_off + 0x48].try_into().ok()?,
                        );
                        let wait_reason = u32::from_ne_bytes(
                            buffer[t_off + 0x48..t_off + 0x4C].try_into().ok()?,
                        );
                        if !(t_state == THREAD_STATE_WAIT && wait_reason == WAIT_REASON_SUSPENDED) {
                            any_active = true;
                            break;
                        }
                    }
                }
            }
        }

        if next_offset == 0 {
            break;
        }
        offset = offset.checked_add(next_offset)?;
    }

    if !found_any {
        Some(OfficialOsdState::Stopped)
    } else if any_active {
        Some(OfficialOsdState::Running)
    } else {
        Some(OfficialOsdState::Suspended)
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

/// Suspend `OSDUtility.exe` once via UAC by invoking this exe with `--suspend-official-osd`.
pub fn suspend_once_elevated() -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("无法获取当前程序路径：{e}"))?;
    shell_runas(&exe.to_string_lossy(), "--suspend-official-osd")
}

/// Resume `OSDUtility.exe` once via UAC by invoking this exe with `--resume-official-osd`.
pub fn resume_once_elevated() -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("无法获取当前程序路径：{e}"))?;
    shell_runas(&exe.to_string_lossy(), "--resume-official-osd")
}

/// Register the one-time elevated scheduled task so `MP14Tools` can suspend
/// `OSDUtility.exe` silently whenever it is active.
pub fn install_auto_stop_task_elevated() -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("无法获取当前程序路径：{e}"))?;
    let tr = format!("\\\"{}\\\" --suspend-official-osd", exe.display());
    let args = format!(
        "/Create /TN {STOP_TASK_NAME} /TR \"{tr}\" /SC ONCE /ST 00:00 /RL HIGHEST /F"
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
        Some("Fn 锁定\n已开启")
    } else if norm.starts_with("010700") {
        Some("Fn 锁定\n已关闭")
    } else if norm.starts_with("010901") {
        Some("大写锁定\n已开启")
    } else if norm.starts_with("010900") {
        Some("大写锁定\n已关闭")
    } else if norm.starts_with("012100") {
        Some("麦克风\n已静音")
    } else if norm.starts_with("012101") {
        Some("麦克风\n已开启")
    } else if norm.starts_with("010500") {
        Some("键盘背光\n关闭")
    } else if norm.starts_with("010505") {
        Some("键盘背光\n低")
    } else if norm.starts_with("01050A") {
        Some("键盘背光\n高")
    } else if norm.starts_with("010580") {
        Some("键盘背光\n自动")
    } else if norm.starts_with("01160A") {
        Some("性能模式\n续航省电")
    } else if norm.starts_with("011602") {
        Some("性能模式\n静谧")
    } else if norm.starts_with("011609") {
        Some("性能模式\n智能")
    } else if norm.starts_with("011603") {
        Some("性能模式\n极速")
    } else if norm.starts_with("011604") {
        Some("性能模式\n狂暴")
    } else if norm.starts_with("012801") {
        Some("性能模式\n切换中...")
    } else if norm.starts_with("012501") {
        Some("小米电脑管家")
    } else if norm.starts_with("012301") {
        Some("小爱同学 (F7)")
    } else if norm.starts_with("0101") {
        Some("屏幕投影 (F8)")
    } else if norm.starts_with("011B") {
        Some("系统设置 (F9)")
    } else {
        None
    }
}

/// Official Windows fallback actions for OEM keys that are normally executed by
/// `OSDUtility.exe` in user space (rather than EC firmware). When `OSDUtility`
/// is frozen and the user selects "使用官方功能", MP14Tools executes these so
/// F8 (Projection) and F9 (Settings) keep working.
pub fn official_fallback_action(report_hex: &str) -> Option<crate::config::Action> {
    let norm = normalize_hex(report_hex);
    if norm.starts_with("0101") {
        Some(crate::config::Action {
            launch: Some("DisplaySwitch.exe".to_string()),
            ..Default::default()
        })
    } else if norm.starts_with("011B") {
        Some(crate::config::Action {
            launch: Some("ms-settings:".to_string()),
            ..Default::default()
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{official_fallback_action, status_osd_text};

    #[test]
    fn decodes_official_xiaomi_hid_status_reports() {
        assert_eq!(status_osd_text("01-07-01-00"), Some("Fn 锁定\n已开启"));
        assert_eq!(status_osd_text("01-07-00-00"), Some("Fn 锁定\n已关闭"));
        assert_eq!(status_osd_text("01-09-01-00"), Some("大写锁定\n已开启"));
        assert_eq!(status_osd_text("01-09-00-00"), Some("大写锁定\n已关闭"));
        assert_eq!(status_osd_text("01-21-00-00"), Some("麦克风\n已静音"));
        assert_eq!(status_osd_text("01-21-01-00"), Some("麦克风\n已开启"));
        assert_eq!(status_osd_text("01-05-00-00"), Some("键盘背光\n关闭"));
        assert_eq!(status_osd_text("01-05-05-00"), Some("键盘背光\n低"));
        assert_eq!(status_osd_text("01-05-0A-00"), Some("键盘背光\n高"));
        assert_eq!(status_osd_text("01-05-80-00"), Some("键盘背光\n自动"));
        assert_eq!(status_osd_text("01-16-0A-00"), Some("性能模式\n续航省电"));
        assert_eq!(status_osd_text("01-16-02-00"), Some("性能模式\n静谧"));
        assert_eq!(status_osd_text("01-16-09-00"), Some("性能模式\n智能"));
        assert_eq!(status_osd_text("01-16-03-00"), Some("性能模式\n极速"));
        assert_eq!(status_osd_text("01-16-04-00"), Some("性能模式\n狂暴"));
        assert_eq!(status_osd_text("01-28-01"), Some("性能模式\n切换中..."));
        assert_eq!(status_osd_text("01-25-01-00"), Some("小米电脑管家"));
        assert_eq!(status_osd_text("01-23-01-00"), Some("小爱同学 (F7)"));
        assert_eq!(status_osd_text("01-01-00-00"), Some("屏幕投影 (F8)"));
        assert_eq!(status_osd_text("01-1B-00-00"), Some("系统设置 (F9)"));
        assert_eq!(status_osd_text("01-24-01-00"), None);
    }

    #[test]
    fn provides_official_fallback_for_f8_and_f9() {
        assert_eq!(
            official_fallback_action("01-01-00-00").and_then(|a| a.launch),
            Some("DisplaySwitch.exe".to_string())
        );
        assert_eq!(
            official_fallback_action("01-1B-00-00").and_then(|a| a.launch),
            Some("ms-settings:".to_string())
        );
        assert!(official_fallback_action("01-07-01-00").is_none());
    }
}
