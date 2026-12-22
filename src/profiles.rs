//! Unified display switching: refresh rate, HDR and an optional command per
//! power state (internal panel only; external monitors are status-only).
//!
//! Reacts immediately to Windows power broadcasts (`WM_POWERBROADCAST` on AC/DC
//! change and sleep resume) as well as polling the Windows battery-saver flag.
//! Depending on `profiles.action`, transitions either apply directly (with an
//! OSD toast) or pop up an interactive notification with 60/120 Hz and HDR
//! toggle buttons for the internal panel.

use std::os::windows::process::CommandExt;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use crate::config::{Profile, ProfileSwitchAction};
use crate::display::{self, Display};
use crate::notice::{self, Choice, Notice};
use crate::state::Shared;

/// How long to wait before retrying a profile whose writes failed.
const RETRY_INTERVAL: Duration = Duration::from_secs(30);
/// Coalesce burst power broadcasts (e.g. resume + AC status change).
const COALESCE_WINDOW: Duration = Duration::from_millis(300);

/// External event waking the display profile loop immediately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeReason {
    PowerChange,
    Resume,
    Manual,
}

static EVENTS: OnceLock<Sender<WakeReason>> = OnceLock::new();

/// What is currently in effect, so a poll that changes nothing writes nothing.
struct Applied {
    name: &'static str,
    profile: Profile,
    /// Set when the last attempt failed: the earliest time to try again.
    retry_at: Option<Instant>,
}

/// Start the unified display switching thread.
pub fn spawn(shared: Arc<Shared>) {
    let (sender, receiver) = mpsc::channel::<WakeReason>();
    let _ = EVENTS.set(sender);

    let spawned = std::thread::Builder::new()
        .name("profiles".to_string())
        .spawn(move || run(shared, receiver));

    if let Err(error) = spawned {
        crate::log::line(&format!("profiles: could not start the thread ({error})"));
    }
}

/// Wake the display thread right away (from `WM_POWERBROADCAST` or UI).
pub fn request(reason: WakeReason) {
    if let Some(sender) = EVENTS.get() {
        let _ = sender.send(reason);
    }
}

fn run(shared: Arc<Shared>, receiver: Receiver<WakeReason>) {
    let mut applied: Option<Applied> = None;
    let mut reported_missing = false;
    let mut first_pass = true;

    loop {
        let config = match shared.config.read() {
            Ok(config) => config.profiles.clone(),
            Err(_) => return,
        };
        let interval = Duration::from_millis(config.poll_ms);

        let mut manual = false;
        let mut resume = false;
        let mut power_event = false;

        if !first_pass {
            match receiver.recv_timeout(interval) {
                Ok(reason) => {
                    match reason {
                        WakeReason::Manual => manual = true,
                        WakeReason::Resume => resume = true,
                        WakeReason::PowerChange => power_event = true,
                    }
                    // Coalesce burst notifications without stalling manual clicks.
                    if !manual {
                        let deadline = Instant::now() + COALESCE_WINDOW;
                        while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
                            match receiver.recv_timeout(rem) {
                                Ok(WakeReason::Manual) => {
                                    manual = true;
                                    break;
                                }
                                Ok(WakeReason::Resume) => resume = true,
                                Ok(WakeReason::PowerChange) => power_event = true,
                                Err(RecvTimeoutError::Timeout) => break,
                                Err(RecvTimeoutError::Disconnected) => return,
                            }
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        first_pass = false;

        // Re-read config after waking so a fresh UI save is always seen.
        let config = match shared.config.read() {
            Ok(config) => config.profiles.clone(),
            Err(_) => return,
        };

        if !config.enabled {
            if manual {
                shared.set_display_status("自动显示调节未启用".to_string());
            }
            applied = None;
            continue;
        }

        if manual || resume || power_event {
            display::invalidate();
        }

        // A machine that cannot report a power source - a desktop, some VMs -
        // must not have its display switched at all.
        let battery = match display::on_battery() {
            Some(battery) => {
                reported_missing = false;
                battery
            }
            None => {
                if !reported_missing {
                    crate::log::line(
                        "profiles: this machine does not report a power source; display switching stays off",
                    );
                    reported_missing = true;
                }
                if manual {
                    shared.set_display_status("本机没有电池信息，自动显示调节不适用".to_string());
                }
                applied = None;
                continue;
            }
        };

        let on_ac = !battery;
        let win_saver_on = display::battery_saver_on().unwrap_or(false);
        let raw_xm_mode = shared
            .xiaomi_perf_mode
            .load(std::sync::atomic::Ordering::Relaxed);
        let xm_mode = crate::state::effective_xiaomi_perf_mode(raw_xm_mode, battery);
        if xm_mode != raw_xm_mode {
            let _ = shared.xiaomi_perf_mode.compare_exchange(
                raw_xm_mode,
                xm_mode,
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        let saver_on = config.effective_saver(win_saver_on, xm_mode);
        let (profile, name) = config.select(on_ac, saver_on);

        let state_changed = match &applied {
            Some(previous) => {
                previous.name != name
                    || previous.profile != *profile
                    || previous
                        .retry_at
                        .map(|at| Instant::now() >= at)
                        .unwrap_or(false)
            }
            None => true,
        };

        if state_changed || manual || resume {
            crate::log::line(&format!(
                "profiles: {name} (AC={on_ac}, win_saver={win_saver_on}, ec=0x{xm_mode:02X}, saver={saver_on}, action={:?}, manual={manual}, resume={resume})",
                config.action
            ));
            let written = evaluate(
                &shared,
                name,
                profile,
                config.action,
                manual,
                state_changed,
            );
            applied = Some(Applied {
                name,
                profile: profile.clone(),
                retry_at: if written {
                    None
                } else {
                    Some(Instant::now() + RETRY_INTERVAL)
                },
            });
        }
    }
}

/// Evaluate and apply (or notify for) the active profile on the internal panel.
/// External monitors are never modified; only their live status is reported.
fn evaluate(
    shared: &Arc<Shared>,
    name: &str,
    profile: &Profile,
    switch_action: ProfileSwitchAction,
    manual: bool,
    state_changed: bool,
) -> bool {
    let displays = display::list();
    let internal = displays.iter().find(|d| d.internal);
    let externals: Vec<&Display> = displays.iter().filter(|d| !d.internal).collect();
    let ext_summary = format_external_summary(&externals);

    let label_cn = match name {
        "high" => "插电档",
        "medium" => "电池档",
        "eco" => "节电模式档",
        _ => name,
    };

    if state_changed || manual {
        run_command(profile);
    }

    match switch_action {
        ProfileSwitchAction::Direct => {
            apply_direct(shared, label_cn, profile, internal, ext_summary.as_deref())
        }
        ProfileSwitchAction::Notify => {
            apply_notify(shared, label_cn, profile, internal, ext_summary.as_deref(), manual)
        }
    }
}

fn format_external_summary(externals: &[&Display]) -> Option<String> {
    if externals.is_empty() {
        return None;
    }
    let items: Vec<String> = externals
        .iter()
        .map(|d| {
            let hdr = if d.hdr_supported && d.hdr_enabled {
                " · HDR 开"
            } else if d.hdr_supported {
                " · HDR 关"
            } else {
                ""
            };
            format!("{} {} Hz{hdr}", d.label, d.refresh)
        })
        .collect();
    Some(items.join("；"))
}

fn desired_internal_rate(profile: &Profile, internal: &Display) -> Option<u32> {
    if profile.refresh == 0 {
        None
    } else {
        display::rate_at_most(
            &internal.adapter,
            internal.width,
            internal.height,
            profile.refresh,
        )
    }
}

fn apply_direct(
    shared: &Arc<Shared>,
    label_cn: &str,
    profile: &Profile,
    internal: Option<&Display>,
    ext_summary: Option<&str>,
) -> bool {
    let mut written = true;
    let mut notes: Vec<String> = Vec::new();

    if let Some(screen) = internal {
        if let Some(target) = desired_internal_rate(profile, screen) {
            if target != screen.refresh {
                match display::set_rate(&screen.adapter, target) {
                    Ok(()) => notes.push(format!("内屏 → {target} Hz")),
                    Err(error) => {
                        written = false;
                        crate::log::line(&format!("profiles: {error}"));
                    }
                }
            }
        } else if profile.refresh != 0 {
            written = false;
        }

        if screen.hdr_supported {
            if let Some(want) = profile.hdr {
                if screen.hdr_enabled != want {
                    match display::set_hdr(screen, want) {
                        Ok(()) => notes.push(format!(
                            "内屏 HDR {}",
                            if want { "开" } else { "关" }
                        )),
                        Err(error) => {
                            written = false;
                            crate::log::line(&format!("profiles: {error}"));
                        }
                    }
                }
            }
        }
    }

    let mut summary = if internal.is_none() {
        format!("档位切换：{label_cn}（未检测到内屏）")
    } else if notes.is_empty() {
        format!("档位切换：{label_cn}（内屏无需调整）")
    } else {
        format!("档位切换：{label_cn}（{}）", notes.join("，"))
    };

    if let Some(ext) = ext_summary {
        summary.push_str(&format!("｜外屏：{ext}（仅提示）"));
    }

    crate::log::line(&format!("profiles: {summary}"));
    shared.set_display_status(summary.clone());

    if shared
        .config
        .read()
        .map(|config| config.osd.enabled)
        .unwrap_or(false)
    {
        shared.queue_osd(summary);
    }

    display::invalidate();
    written
}

fn apply_notify(
    shared: &Arc<Shared>,
    label_cn: &str,
    profile: &Profile,
    internal: Option<&Display>,
    ext_summary: Option<&str>,
    manual: bool,
) -> bool {
    let Some(screen) = internal else {
        let mut msg = format!("档位切换：{label_cn}（未检测到内屏）");
        if let Some(ext) = ext_summary {
            msg.push_str(&format!("｜外屏：{ext}（仅提示）"));
        }
        shared.set_display_status(msg.clone());
        if manual
            && shared
                .config
                .read()
                .map(|c| c.osd.enabled)
                .unwrap_or(false)
        {
            shared.queue_osd(msg);
        }
        return true;
    };

    let target_rate = desired_internal_rate(profile, screen);
    let rate_differs = target_rate.map(|r| r != screen.refresh).unwrap_or(false);

    let target_hdr = if screen.hdr_supported {
        profile.hdr
    } else {
        None
    };
    let hdr_differs = target_hdr.map(|w| w != screen.hdr_enabled).unwrap_or(false);

    if !manual && !rate_differs && !hdr_differs {
        let mut status = format!("档位切换：{label_cn}（内屏已符合，无需调整）");
        if let Some(ext) = ext_summary {
            status.push_str(&format!("｜外屏：{ext}（仅提示）"));
        }
        crate::log::line(&format!("profiles: {status}"));
        shared.set_display_status(status);
        return true;
    }

    // Refresh rate button (always 60 Hz <-> 120 Hz for the internal panel).
    let btn_rate = if rate_differs {
        target_rate
    } else {
        let wanted = if screen.refresh > 60 { 60 } else { 120 };
        display::rate_at_most(&screen.adapter, screen.width, screen.height, wanted)
            .filter(|&r| r != screen.refresh)
    };

    // HDR button (when supported on internal panel).
    let btn_hdr = if screen.hdr_supported {
        if hdr_differs {
            target_hdr
        } else {
            Some(!screen.hdr_enabled)
        }
    } else {
        None
    };

    let hdr_state_text = if !screen.hdr_supported {
        "不支持 HDR"
    } else if screen.hdr_enabled {
        "HDR 已开启"
    } else {
        "HDR 已关闭"
    };

    let prefix = if manual {
        format!("当前为「{label_cn}」")
    } else {
        format!("已切换到「{label_cn}」")
    };
    let mut text = format!(
        "{prefix}：内屏当前 {} Hz · {hdr_state_text}",
        screen.refresh
    );
    if let Some(ext) = ext_summary {
        text.push_str(&format!("\n外屏状态：{ext}（仅提示，不自动切换）"));
    }

    #[derive(Clone, Copy)]
    enum ActionStep {
        Rate(u32),
        Hdr(bool),
        Both(u32, bool),
    }

    let mut actions: Vec<(String, ActionStep)> = Vec::new();
    if let Some(r) = btn_rate {
        actions.push((format!("内屏切到 {r} Hz"), ActionStep::Rate(r)));
    }
    if let Some(h) = btn_hdr {
        let label = if h {
            "内屏开启 HDR"
        } else {
            "内屏关闭 HDR"
        };
        actions.push((label.to_string(), ActionStep::Hdr(h)));
    }
    if rate_differs && hdr_differs {
        if let (Some(r), Some(h)) = (btn_rate, btn_hdr) {
            actions.push(("全部切换".to_string(), ActionStep::Both(r, h)));
        }
    }

    if actions.is_empty() {
        shared.set_display_status(format!("{prefix}（内屏无可用切换项）"));
        return true;
    }

    let mut notice = Notice::new(text, actions[0].0.clone());
    if let Some((label, _)) = actions.get(1) {
        notice = notice.with_second(label.clone());
    }
    if let Some((label, _)) = actions.get(2) {
        notice = notice.with_third(label.clone());
    }

    let chosen = match notice::ask(notice) {
        Choice::First => actions.first().map(|(_, s)| *s),
        Choice::Second => actions.get(1).map(|(_, s)| *s),
        Choice::Third => actions.get(2).map(|(_, s)| *s),
        Choice::Dismissed => None,
    };

    let mut applied_notes = Vec::new();
    let mut ok = true;
    match chosen {
        Some(ActionStep::Rate(r)) => match display::set_rate(&screen.adapter, r) {
            Ok(()) => applied_notes.push(format!("内屏 → {r} Hz")),
            Err(error) => {
                ok = false;
                crate::log::line(&format!("profiles: {error}"));
            }
        },
        Some(ActionStep::Hdr(h)) => match display::set_hdr(screen, h) {
            Ok(()) => applied_notes.push(format!("内屏 HDR {}", if h { "开" } else { "关" })),
            Err(error) => {
                ok = false;
                crate::log::line(&format!("profiles: {error}"));
            }
        },
        Some(ActionStep::Both(r, h)) => {
            match display::set_rate(&screen.adapter, r) {
                Ok(()) => applied_notes.push(format!("内屏 → {r} Hz")),
                Err(error) => {
                    ok = false;
                    crate::log::line(&format!("profiles: {error}"));
                }
            }
            match display::set_hdr(screen, h) {
                Ok(()) => applied_notes.push(format!("内屏 HDR {}", if h { "开" } else { "关" })),
                Err(error) => {
                    ok = false;
                    crate::log::line(&format!("profiles: {error}"));
                }
            }
        }
        None => {
            let mut status = format!("{prefix}（已忽略通知）");
            if let Some(ext) = ext_summary {
                status.push_str(&format!("｜外屏：{ext}（仅提示）"));
            }
            shared.set_display_status(status);
            return true;
        }
    }

    display::invalidate();
    let mut status = if applied_notes.is_empty() {
        format!("{prefix}（切换失败，详见日志）")
    } else {
        format!("{prefix}：{}", applied_notes.join("，"))
    };
    if let Some(ext) = ext_summary {
        status.push_str(&format!("｜外屏：{ext}（仅提示）"));
    }
    crate::log::line(&format!("profiles: {status}"));
    shared.set_display_status(status);
    ok
}

/// Run the profile's command, if it has one, without a console window.
fn run_command(profile: &Profile) {
    let command = profile.command.trim();
    if command.is_empty() {
        return;
    }

    /// A child console window would flash on every transition, and this process
    /// has no console of its own to inherit.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    crate::log::line(&format!("profiles: running '{command}'"));
    let spawned = std::process::Command::new("cmd.exe")
        .arg("/C")
        .raw_arg(command)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();

    match spawned {
        Ok(mut child) => {
            std::thread::spawn(move || match child.wait() {
                Ok(status) if !status.success() => {
                    crate::log::line(&format!("profiles: command exited with {status}"));
                }
                Err(error) => {
                    crate::log::line(&format!("profiles: could not wait for the command ({error})"));
                }
                _ => {}
            });
        }
        Err(error) => crate::log::line(&format!("profiles: could not run the command ({error})")),
    }
}
