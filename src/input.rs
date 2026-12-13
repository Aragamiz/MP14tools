//! Turns an [`Action`] into real input via `SendInput`.
//!
//! Only keyboard keys and mouse buttons are supported, which is exactly what the
//! lite build promises: an OEM key or a touchpad deep press becomes "some key,
//! mouse button, or any combination of them".

use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOUSEINPUT, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

use crate::catalog::{self, MouseButton};
use crate::config::{Action, GamutAction};

/// `mouseData` values identifying the two extra mouse buttons.
const XBUTTON1_DATA: u32 = 0x0001;
const XBUTTON2_DATA: u32 = 0x0002;

/// Send `action` (keyboard/mouse combo or program/UWP launch).
/// Returns a description of what was executed, or a reason why not.
pub fn send(action: &Action) -> Result<String, String> {
    if let Some(gamut_action) = action.gamut {
        let mode = match gamut_action {
            GamutAction::Cycle => crate::config::GamutMode::ProP3,
            GamutAction::Set(m) => m,
        };
        crate::gamut::apply_gamut(mode)?;
        return Ok(describe(action));
    }

    if let Some(cmd) = action.launch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let args = action.launch_args.as_deref().unwrap_or("").trim();
        launch_program(cmd, args)?;
        return Ok(describe(action));
    }

    let Some(target) = action.target.as_deref() else {
        return Err("未设置目标动作".to_string());
    };

    let modifiers: Vec<u16> = action
        .modifiers
        .iter()
        .filter_map(|modifier| catalog::modifier_virtual_key(modifier))
        .collect();

    let mut inputs: Vec<INPUT> = Vec::with_capacity(modifiers.len() * 2 + 2);

    // Modifiers down (in declared order).
    for virtual_key in &modifiers {
        inputs.push(key_input(*virtual_key, false, false));
    }

    if let Some(button) = catalog::find_mouse(target) {
        inputs.push(mouse_input(button, true));
        inputs.push(mouse_input(button, false));
    } else if let Some(option) = catalog::find_key(target) {
        inputs.push(key_input(option.virtual_key, option.extended, false));
        inputs.push(key_input(option.virtual_key, option.extended, true));
    } else {
        return Err(format!("未知的目标按键: {target}"));
    }

    // Modifiers up, reversed so the chord unwinds in order.
    for virtual_key in modifiers.iter().rev() {
        inputs.push(key_input(*virtual_key, false, true));
    }

    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err("SendInput 被系统拒绝（可能被权限更高的窗口拦截）".to_string());
    }

    Ok(describe(action))
}

/// Human-readable summary such as `Ctrl + Shift + 鼠标中键` or `启动 notepad.exe`.
pub fn describe(action: &Action) -> String {
    if let Some(gamut_action) = action.gamut {
        return match gamut_action {
            GamutAction::Cycle => "色域：循环切换".to_string(),
            GamutAction::Set(m) => format!("色域：{}", m.label()),
        };
    }

    if let Some(cmd) = action.launch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return format!("启动 {}", short_launch_label(cmd));
    }

    let mut parts: Vec<String> = action
        .modifiers
        .iter()
        .filter_map(|modifier| {
            catalog::MODIFIERS
                .iter()
                .find(|(id, _, _)| id.eq_ignore_ascii_case(modifier))
                .map(|(_, label, _)| (*label).to_string())
        })
        .collect();

    match action.target.as_deref() {
        Some(target) => parts.push(catalog::label_of(target)),
        None => return "使用官方功能".to_string(),
    }

    parts.join(" + ")
}

fn key_input(virtual_key: u16, extended: bool, key_up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }

    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(virtual_key),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn mouse_input(button: MouseButton, down: bool) -> INPUT {
    let (flags, data) = match (button, down) {
        (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (MouseButton::X1, true) => (MOUSEEVENTF_XDOWN, XBUTTON1_DATA),
        (MouseButton::X1, false) => (MOUSEEVENTF_XUP, XBUTTON1_DATA),
        (MouseButton::X2, true) => (MOUSEEVENTF_XDOWN, XBUTTON2_DATA),
        (MouseButton::X2, false) => (MOUSEEVENTF_XUP, XBUTTON2_DATA),
    };

    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Launch an `.exe`, `.ps1`, `.bat`/`.cmd`, `.lnk`, URI scheme, or UWP app (`shell:AppsFolder\...`).
fn launch_program(target: &str, args: &str) -> Result<(), String> {
    launch_with_options(target, args, false)
}

/// Launch a program or PowerShell/batch script, optionally hiding console windows.
pub fn launch_with_options(target: &str, args: &str, hide_window: bool) -> Result<(), String> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("未填写程序或脚本路径".to_string());
    }

    let ext = Path::new(trimmed)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "ps1" {
        let mut cmd = std::process::Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", trimmed]);
        for arg in split_command_args(args) {
            cmd.arg(arg);
        }
        if hide_window {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.spawn()
            .map_err(|e| format!("启动 PowerShell 脚本失败：{e}"))?;
        return Ok(());
    }

    if (ext == "bat" || ext == "cmd") && hide_window {
        let trimmed_args = args.trim();
        let command_line = if trimmed_args.is_empty() {
            format!("\"{trimmed}\"")
        } else {
            format!("\"{trimmed}\" {trimmed_args}")
        };
        let mut cmd = std::process::Command::new("cmd.exe");
        cmd.args(["/C", &command_line]);
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.spawn()
            .map_err(|e| format!("后台启动批处理脚本失败：{e}"))?;
        return Ok(());
    }

    let verb = crate::win::wide("open");
    let (file_w, params_w) = if trimmed
        .get(..17)
        .map(|p| p.eq_ignore_ascii_case("shell:AppsFolder\\"))
        .unwrap_or(false)
    {
        (crate::win::wide("explorer.exe"), crate::win::wide(trimmed))
    } else {
        (crate::win::wide(trimmed), crate::win::wide(args))
    };

    let params_ptr = if params_w.len() > 1 {
        PCWSTR(params_w.as_ptr())
    } else {
        PCWSTR::null()
    };

    let show = if hide_window { SW_HIDE } else { SW_SHOWNORMAL };
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file_w.as_ptr()),
            params_ptr,
            PCWSTR::null(),
            show,
        )
    };
    let code = result.0 as isize;
    if code <= 32 {
        return Err(format!("启动失败（ShellExecute 代码 {code}）"));
    }
    Ok(())
}

fn split_command_args(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in input.trim().chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn short_launch_label(cmd: &str) -> String {
    let trimmed = cmd.trim();
    if let Some(rest) = trimmed
        .strip_prefix("shell:AppsFolder\\")
        .or_else(|| trimmed.strip_prefix("shell:appsfolder\\"))
    {
        let before_bang = rest.split('!').next().unwrap_or(rest);
        return Path::new(before_bang)
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| before_bang.to_string());
    }
    Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| trimmed.to_string())
}

/// Enumerate installed Start-menu / UWP apps as `(DisplayName, "shell:AppsFolder\\<AppID>")`.
pub fn list_start_apps() -> Vec<(String, String)> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Get-StartApps | Sort-Object Name | ForEach-Object { \"$($_.Name)`t$($_.AppID)\" }",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (name, app_id) = line.split_once('\t')?;
            let name = name.trim();
            let app_id = app_id.trim();
            if name.is_empty() || app_id.is_empty() {
                None
            } else {
                Some((name.to_string(), format!("shell:AppsFolder\\{app_id}")))
            }
        })
        .collect()
}

/// Open a native Windows file picker for `.exe` / `.lnk` / `.bat` / `.cmd`.
pub fn pick_program_file() -> Option<String> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = concat!(
        "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8;",
        "Add-Type -AssemblyName System.Windows.Forms;",
        "$d = New-Object System.Windows.Forms.OpenFileDialog;",
        "$d.Title = '选择要启动的程序或脚本';",
        "$d.Filter = '程序与脚本 (*.exe;*.ps1;*.bat;*.cmd;*.lnk)|*.exe;*.ps1;*.bat;*.cmd;*.lnk|所有文件 (*.*)|*.*';",
        "if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $d.FileName }"
    );
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-STA", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path.is_empty() {
        None
    } else {
        Some(path)
    }
}

/// Open or save a `.bin` file for NFC EEPROM backup/restore.
pub fn pick_bin_file(save: bool) -> Option<std::path::PathBuf> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = if save {
        concat!(
            "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8;",
            "Add-Type -AssemblyName System.Windows.Forms;",
            "$d = New-Object System.Windows.Forms.SaveFileDialog;",
            "$d.Title = '导出 NFC 镜像 (.bin)';",
            "$d.Filter = 'NFC 镜像文件 (*.bin)|*.bin|所有文件 (*.*)|*.*';",
            "$d.FileName = 'nfc_backup.bin';",
            "if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $d.FileName }"
        )
    } else {
        concat!(
            "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8;",
            "Add-Type -AssemblyName System.Windows.Forms;",
            "$d = New-Object System.Windows.Forms.OpenFileDialog;",
            "$d.Title = '选择要写入的 NFC 镜像 (.bin)';",
            "$d.Filter = 'NFC 镜像文件 (*.bin)|*.bin|所有文件 (*.*)|*.*';",
            "if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $d.FileName }"
        )
    };
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-STA", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path.is_empty() {
        None
    } else {
        Some(std::path::PathBuf::from(path))
    }
}
