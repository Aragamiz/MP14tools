//! Settings window.
//!
//! Built on `eframe`/`egui`, styled to sit comfortably next to Windows 11's own
//! settings pages: Segoe UI for Latin text with Microsoft YaHei as the CJK
//! fallback, rounded corners applied through DWM, and the same light/dark mode
//! the rest of the system is using.
//!
//! The UI thread is the only writer of the configuration file; the tray menu
//! communicates through flags.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::UI::WindowsAndMessaging::FindWindowW;

use crate::catalog;
use crate::config::{self, Action, Config, GamutAction, GamutMode, HapticsConfig, ProfileSwitchAction};
use crate::state::Shared;

const WINDOW_TITLE: &str = "MP14Tools";
/// `DWMWA_USE_IMMERSIVE_DARK_MODE`.
const DWMWA_DARK_MODE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(20);
/// `DWMWA_WINDOW_CORNER_PREFERENCE`.
const DWMWA_CORNER_PREFERENCE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(33);
/// `DWMWCP_ROUND`.
const DWMWCP_ROUND: i32 = 2;

const SAVE_DEBOUNCE: Duration = Duration::from_millis(450);

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Touchpad,
    OemKeys,
    Display,
    Gamut,
    Power,
    Nfc,
    Log,
    General,
    About,
}

enum NfcWorkerMsg {
    Read(Result<crate::nfc::TagReadResult, String>),
    Write(Result<crate::nfc::TagWriteReport, String>),
    Probe(Result<crate::nfc::SessionConfigStatus, String>),
    ExportFactory(Result<Vec<u8>, String>, std::path::PathBuf),
}

pub struct SettingsApp {
    shared: Arc<Shared>,
    /// Editable copy; pushed to `shared` and to disk after a short debounce.
    working: Config,
    tab: Tab,
    dirty_since: Option<Instant>,
    seen_generation: u64,
    status: String,
    autostart_enabled: bool,
    dark: bool,
    window_decorated: bool,
    /// Pressure thresholds as currently shown in the boxes. They only reach
    /// `working` once the matching "确定" button is pressed.
    light_pending: i32,
    deep_pending: i32,
    selected_oem_index: usize,
    uwp_apps: Option<Vec<(String, String)>>,
    uwp_filter: String,
    running_apps: Vec<crate::efficiency::RunningApp>,
    app_search: String,
    apps_windowed_only: bool,
    app_picker_open: bool,
    apps_rx: Option<std::sync::mpsc::Receiver<Vec<crate::efficiency::RunningApp>>>,
    update_rx: Option<std::sync::mpsc::Receiver<Result<crate::updater::ReleaseInfo, String>>>,
    update_result: Option<Result<crate::updater::ReleaseInfo, String>>,
    gamut_status: Option<crate::gamut::GamutStatus>,
    gamut_profiles: Vec<crate::gamut::GamutProfileInfo>,
    gamut_probe_at: Option<Instant>,
    nfc_status: Option<Result<crate::nfc::SessionConfigStatus, String>>,
    nfc_tag: Option<crate::nfc::TagReadResult>,
    nfc_write_kind: u8,
    nfc_text_lang: String,
    nfc_text_body: String,
    nfc_uri_body: String,
    nfc_show_hex: bool,
    nfc_busy: bool,
    nfc_rx: Option<std::sync::mpsc::Receiver<NfcWorkerMsg>>,
    nfc_op_message: String,
    nfc_backups: Option<crate::nfc::BackupOverview>,
}

impl SettingsApp {
    pub fn new(context: &eframe::CreationContext<'_>, shared: Arc<Shared>) -> Self {
        install_fonts(&context.egui_ctx);
        let dark = !system_uses_light_theme();
        apply_visuals(&context.egui_ctx, dark);

        // Let the tray thread nudge this event loop instead of the UI polling.
        let wake_context = context.egui_ctx.clone();
        shared.set_wake_ui(Box::new(move || wake_context.request_repaint()));

        let working = shared
            .config
            .read()
            .map(|config| config.clone())
            .unwrap_or_default();

        let light_pending = working.touchpad.light_press_threshold as i32;
        let deep_pending = working.touchpad.deep_press_threshold as i32;

        Self {
            shared,
            working,
            tab: Tab::Touchpad,
            dirty_since: None,
            seen_generation: 0,
            status: String::new(),
            autostart_enabled: crate::autostart::is_enabled(),
            dark,
            window_decorated: false,
            light_pending,
            deep_pending,
            selected_oem_index: 0,
            uwp_apps: None,
            uwp_filter: String::new(),
            running_apps: Vec::new(),
            app_search: String::new(),
            apps_windowed_only: true,
            app_picker_open: false,
            apps_rx: None,
            update_rx: None,
            update_result: None,
            gamut_status: None,
            gamut_profiles: Vec::new(),
            gamut_probe_at: None,
            nfc_status: None,
            nfc_tag: None,
            nfc_write_kind: 0,
            nfc_text_lang: "zh".to_string(),
            nfc_text_body: String::new(),
            nfc_uri_body: "https://".to_string(),
            nfc_show_hex: false,
            nfc_busy: false,
            nfc_rx: None,
            nfc_op_message: String::new(),
            nfc_backups: None,
        }
    }

    fn mark_dirty(&mut self) {
        self.dirty_since = Some(Instant::now());
    }

    /// Flush the working copy to `shared` and to disk.
    fn save(&mut self) {
        self.dirty_since = None;

        let text = match serde_json::to_string_pretty(&self.working) {
            Ok(text) => text,
            Err(error) => {
                self.status = format!("配置序列化失败：{error}");
                return;
            }
        };

        if let Err(error) = config::write_text(&config::config_path(), &text) {
            self.status = format!("配置写入失败：{error}");
            return;
        }

        // Tell the watcher this text is ours so it does not reload it back.
        if let Ok(mut applied) = self.shared.config_text.lock() {
            *applied = text;
        }
        if let Ok(mut slot) = self.shared.config.write() {
            *slot = self.working.clone();
        }

        crate::tray::apply_visibility(&self.shared);
        // The options that act outside this process take effect right away
        // instead of waiting for the next poll of the file.
        crate::apply_log_settings(&self.shared);
        crate::haptics::request_from(&self.shared);
        self.status = "已保存".to_string();
    }

    fn sync_from_disk(&mut self) {
        if let Ok(slot) = self.shared.config.read() {
            self.working = slot.clone();
        }
        self.light_pending = self.working.touchpad.light_press_threshold as i32;
        self.deep_pending = self.working.touchpad.deep_press_threshold as i32;
        self.autostart_enabled = crate::autostart::is_enabled();
        self.status = "已重新加载配置文件".to_string();
    }

    fn handle_shared_signals(&mut self, context: &egui::Context) {
        if self
            .shared
            .autostart_toggle_requested
            .swap(false, Ordering::SeqCst)
        {
            let target = !self.autostart_enabled;
            self.working.start_with_windows = target;
            self.autostart_enabled = target;
            self.apply_autostart(target);
            self.mark_dirty();
        }

        if self.shared.console_toggle_requested.swap(false, Ordering::SeqCst) {
            let target = !self.working.log.console;
            self.working.log.console = target;
            crate::console::sync(target);
            self.status = if target {
                "已打开命令提示符".to_string()
            } else {
                "已关闭命令提示符".to_string()
            };
            self.mark_dirty();
        }

        if self.shared.show_requested.swap(false, Ordering::SeqCst) {
            context.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            context.send_viewport_cmd(egui::ViewportCommand::Focus);
        }

        if self.shared.exit_requested.load(Ordering::SeqCst) {
            context.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        let generation = self.shared.config_generation.load(Ordering::SeqCst);
        if generation != self.seen_generation {
            self.seen_generation = generation;
            // Do not fight in-progress edits.
            if self.dirty_since.is_none() {
                self.sync_from_disk();
            }
        }
    }

    fn apply_autostart(&mut self, enabled: bool) {
        match crate::autostart::set_enabled(enabled) {
            Ok(()) => {
                self.status = if enabled {
                    "已设置开机自启".to_string()
                } else {
                    "已取消开机自启".to_string()
                };
            }
            Err(error) => self.status = format!("开机自启设置失败：{error}"),
        }
    }

    fn decorate_window(&mut self, context: &egui::Context) {
        if self.window_decorated {
            return;
        }

        context.request_repaint();
        let title = crate::win::wide(WINDOW_TITLE);
        unsafe {
            let Ok(window) = FindWindowW(None, PCWSTR(title.as_ptr())) else {
                return;
            };
            self.window_decorated = true;
            apply_dwm(window, DWMWA_CORNER_PREFERENCE, &DWMWCP_ROUND);
            let dark = BOOL::from(self.dark);
            apply_dwm(window, DWMWA_DARK_MODE, &dark);
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(16.0);
        ui.label(egui::RichText::new("MP14Tools").size(19.0).strong());
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                .size(12.0)
                .weak(),
        );
        ui.add_space(12.0);
        ui.separator();
        ui.add_space(10.0);

        let shared_update = self.shared.update_info();
        let has_update = matches!(
            self.update_result.as_ref().or(shared_update.as_ref()),
            Some(Ok(info)) if info.is_newer
        );
        let about_label = if has_update { "关于 (新版本)" } else { "关于" };

        for (tab, label) in [
            (Tab::Touchpad, "触摸板"),
            (Tab::OemKeys, "OEM 按键"),
            (Tab::Display, "显示"),
            (Tab::Gamut, "色域"),
            (Tab::Power, "省电"),
            (Tab::Nfc, "NFC 标签"),
            (Tab::Log, "日志"),
            (Tab::General, "通用"),
            (Tab::About, about_label),
        ] {
            if nav_item(ui, self.tab == tab, label).clicked() {
                self.tab = tab;
                self.status.clear();
            }
            ui.add_space(2.0);
        }

        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.add_space(12.0);
            let paused = self.shared.is_paused();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let color = if paused {
                    egui::Color32::from_rgb(0xD1, 0x74, 0x2B)
                } else {
                    status_color(true)
                };
                status_dot(ui, color, true);
                ui.label(
                    egui::RichText::new(if paused { "已暂停映射" } else { "运行中" })
                        .size(12.5)
                        .color(color),
                );
            });
            // bottom_up: this lands above the run-state line.
            let status = self.status.clone();
            if !status.is_empty() {
                ui.label(egui::RichText::new(status).size(12.0).weak());
                ui.add_space(4.0);
            }
        });
    }

    fn touchpad_tab(&mut self, ui: &mut egui::Ui) {
        page_header(ui, "触摸板", "把触摸板的重按映射成任意按键、鼠标键或组合键。");

        let mut changed = false;
        group(ui, |ui| {
            changed |= ui
                .checkbox(&mut self.working.touchpad.enabled, "启用重按检测")
                .changed();

            ui.add_space(8.0);
            pressure_readout(ui, &self.shared);
        });

        ui.add_space(10.0);

        // Edited on a copy and written back only when the matching "确定" is
        // pressed, so a half-typed number can never change the behaviour.
        let mut factory = self.working.touchpad.factory_values;
        let light = self.working.touchpad.light_press_threshold as i32;
        let deep = self.working.touchpad.deep_press_threshold as i32;
        let mut light_pending = self.light_pending;
        let mut deep_pending = self.deep_pending;
        let mut light_confirmed = false;
        let mut deep_confirmed = false;

        let min_light = config::MIN_LIGHT_PRESS_THRESHOLD as i32;
        let max_light = config::MAX_LIGHT_PRESS_THRESHOLD as i32;
        let max_deep = config::MAX_DEEP_PRESS_THRESHOLD as i32;

        card(ui, Some("按压力度阈值（HID 原始压力值，整数）"), |ui| {
            ui.label(
                egui::RichText::new("拖动滑条或在数值框里输入，按对应「确定」后生效。")
                    .size(12.0)
                    .weak(),
            );
            ui.add_space(10.0);

            ui.checkbox(&mut factory, "使用出厂值")
                .on_hover_text("勾选后两个阈值固定为出厂值，下面的编辑区不再生效");
            ui.label(
                egui::RichText::new(format!(
                    "出厂值就是这块触摸板原厂的判定点：轻按 {}、重按 {}。\
                     勾选表示一直使用它；取消勾选后可自行微调，两档之间至少相差 1。",
                    config::FACTORY_LIGHT_PRESS_THRESHOLD,
                    config::FACTORY_DEEP_PRESS_THRESHOLD,
                ))
                .size(12.0)
                .weak(),
            );

            if factory {
                return;
            }

            ui.add_space(14.0);

            // The light threshold only decides what counts as a press, so it has
            // to stay below the one that fires.
            let light_max = (deep - 1).clamp(min_light, max_light);
            light_confirmed = threshold_editor(
                ui,
                "light",
                "轻按",
                &format!("判定为有意按压的压力（{min_light}–{light_max}，整数）"),
                &mut light_pending,
                light,
                Scale::thresholds(min_light, light_max),
            );

            ui.add_space(16.0);

            deep_confirmed = threshold_editor(
                ui,
                "deep",
                "重按",
                &format!(
                    "达到该压力并保持两帧即触发动作（{}–{max_deep}，整数）",
                    light + 1
                ),
                &mut deep_pending,
                deep,
                Scale::thresholds(light + 1, max_deep),
            );
        });

        self.light_pending = light_pending;
        self.deep_pending = deep_pending;

        if factory != self.working.touchpad.factory_values {
            self.working.touchpad.factory_values = factory;
            // Normalising is what applies the factory values, and what brings the
            // editable copies back in line when the switch is turned off again.
            self.working.touchpad.normalize();
            self.light_pending = self.working.touchpad.light_press_threshold as i32;
            self.deep_pending = self.working.touchpad.deep_press_threshold as i32;
            changed = true;
        }

        if light_confirmed {
            self.working.touchpad.light_press_threshold = light_pending as u16;
        }
        if deep_confirmed {
            self.working.touchpad.deep_press_threshold = deep_pending as u16;
        }
        if light_confirmed || deep_confirmed {
            self.working.touchpad.normalize();
            self.light_pending = self.working.touchpad.light_press_threshold as i32;
            self.deep_pending = self.working.touchpad.deep_press_threshold as i32;
            changed = true;
        }

        ui.add_space(CARD_GAP);
        group(ui, |ui| {
            if haptics_editor(ui, &mut self.working.haptics, &self.shared) {
                changed = true;
            }
        });

        ui.add_space(CARD_GAP);
        let mut action = self.working.touchpad.action.clone();
        card(ui, Some("重按触发"), |ui| {
            ui.add_space(4.0);
            let mut tp_mode: u8 = if action.gamut.is_some() { 1 } else { 0 };
            ui.horizontal(|ui| {
                ui.label("触发动作类型");
                if ui.radio_value(&mut tp_mode, 0, "按键 / 组合键").clicked() {
                    action.gamut = None;
                    changed = true;
                }
                if ui.radio_value(&mut tp_mode, 1, "切换色域（HDR 下自动禁用）").clicked() {
                    action.target = None;
                    action.modifiers.clear();
                    action.launch = None;
                    action.launch_args = None;
                    if action.gamut.is_none() {
                        action.gamut = Some(GamutAction::Cycle);
                    }
                    changed = true;
                }
            });
            ui.add_space(6.0);
            if tp_mode == 1 {
                let cur = action.gamut.unwrap_or(GamutAction::Cycle);
                if gamut_action_picker(ui, "tp-gamut", &mut action.gamut, cur) {
                    changed = true;
                }
            } else if action_editor(ui, "touchpad", &mut action) {
                changed = true;
            }
        });
        self.working.touchpad.action = action;

        if changed {
            self.mark_dirty();
        }
    }

    fn oem_keys_tab(&mut self, ui: &mut egui::Ui) {
        page_header(ui, "OEM 按键", "厂商热键通过 WMI HID 事件上报，按报告前缀匹配。");

        let mut changed = false;
        let wmi_ready = self.shared.wmi_ready.load(Ordering::Relaxed);
        let official_state = crate::official_osd::OfficialOsdState::from_u8(
            self.shared.official_osd_state.load(Ordering::Relaxed),
        );
        let task_installed = self.shared.stop_task_installed.load(Ordering::Relaxed);
        let last_event = self.shared.last_oem_event();

        card(ui, Some("官方 OSD 接管"), |ui| {
            let (status_label, status_ok) = match official_state {
                crate::official_osd::OfficialOsdState::Running => (
                    "官方 OSD (OSDUtility.exe) 正在运行（小爱/管家键会弹官方窗口）",
                    false,
                ),
                crate::official_osd::OfficialOsdState::Suspended => (
                    "官方 OSD (OSDUtility.exe) 已冻结挂起，由 MP14Tools 接管",
                    true,
                ),
                crate::official_osd::OfficialOsdState::Stopped => (
                    "官方 OSD (OSDUtility.exe) 未运行，由 MP14Tools 接管",
                    true,
                ),
            };
            status_row(ui, status_label, status_ok);
            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        official_state == crate::official_osd::OfficialOsdState::Running,
                        egui::Button::new("手动冻结官方 OSD"),
                    )
                    .clicked()
                {
                    self.status = match crate::official_osd::suspend_once_elevated() {
                        Ok(()) => "已请求冻结官方 OSDUtility.exe".to_string(),
                        Err(error) => error,
                    };
                }

                if ui
                    .add_enabled(
                        official_state == crate::official_osd::OfficialOsdState::Suspended,
                        egui::Button::new("恢复官方 OSD"),
                    )
                    .clicked()
                {
                    match crate::official_osd::resume_once_elevated() {
                        Ok(()) => {
                            if self.working.oem_osd.auto_stop_official {
                                self.working.oem_osd.auto_stop_official = false;
                                self.mark_dirty();
                                self.status =
                                    "已请求恢复官方 OSDUtility.exe，并已关闭自动冻结".to_string();
                            } else {
                                self.status = "已请求恢复官方 OSDUtility.exe".to_string();
                            }
                        }
                        Err(error) => self.status = error,
                    }
                }

                if task_installed {
                    if ui.button("撤销自动冻结授权").clicked() {
                        self.status = match crate::official_osd::remove_auto_stop_task_elevated() {
                            Ok(()) => "已请求移除自动冻结计划任务".to_string(),
                            Err(error) => error,
                        };
                    }
                } else if ui.button("授权静默自动冻结（弹一次 UAC）").clicked() {
                    self.status = match crate::official_osd::install_auto_stop_task_elevated() {
                        Ok(()) => "已请求注册自动冻结计划任务".to_string(),
                        Err(error) => error,
                    };
                }
            });

            ui.add_space(6.0);
            changed |= ui
                .checkbox(
                    &mut self.working.oem_osd.auto_stop_official,
                    "自动冻结官方 OSD（程序启动或电脑管家重新拉起时自动静默冻结）",
                )
                .changed();
            if self.working.oem_osd.auto_stop_official && !task_installed {
                hint_warn(ui, "尚未授权：请先点击上方「授权静默自动冻结」完成一次性 UAC 授权。");
            }

            ui.horizontal_wrapped(|ui| {
                changed |= ui
                    .checkbox(
                        &mut self.working.oem_osd.builtin_status_osd,
                        "官方 OSD 冻结后，由本工具按官方设定显示状态 OSD（Fn+K / F7-F10 / 管家键 / 大小写 / Fn 锁 / 麦克风 / 背光）",
                    )
                    .changed();
                if ui.small_button("调整 OSD 时长 / 透明度 / 动画…").clicked() {
                    self.tab = Tab::General;
                }
            });

            ui.add_space(4.0);
            status_row(
                ui,
                if wmi_ready {
                    "WMI HID_EVENT20..23 订阅已就绪"
                } else {
                    "正在订阅 WMI HID_EVENT..."
                },
                wmi_ready,
            );
            if last_event.is_empty() {
                hint(ui, "最近收到：暂无（按下任意 OEM 热键可在此查看实际报告前缀）");
            } else {
                ui.label(egui::RichText::new(format!("最近收到：{last_event}")).size(12.0));
            }
        });
        ui.add_space(CARD_GAP);

        if self.working.oem_keys.is_empty() {
            hint(ui, "暂无 OEM 按键配置。");
        } else {
            if self.selected_oem_index >= self.working.oem_keys.len() {
                self.selected_oem_index = 0;
            }

            let available_w = ui.available_width();
            let col_gap = 12.0;
            let left_w = (available_w * 0.34).clamp(185.0, 230.0);
            let right_w = (available_w - left_w - col_gap).max(260.0);

            ui.horizontal(|ui| {
                if ui.button("全部设为使用官方功能").clicked() {
                    for key in &mut self.working.oem_keys {
                        key.action.target = None;
                        key.action.modifiers.clear();
                        key.action.launch = None;
                        key.action.launch_args = None;
                        key.action.gamut = None;
                    }
                    changed = true;
                }
            });
            ui.add_space(6.0);

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = col_gap;

                // Left column: selectable OEM key list
                ui.allocate_ui_with_layout(
                    egui::vec2(left_w, 390.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        card(ui, Some("选择按键"), |ui| {
                            ui.set_min_height(340.0);
                            egui::ScrollArea::vertical()
                                .id_salt("oem-left-list")
                                .max_height(330.0)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    for index in 0..self.working.oem_keys.len() {
                                        let key = &self.working.oem_keys[index];
                                        let title = if key.name.trim().is_empty() {
                                            format!("按键 {}", index + 1)
                                        } else {
                                            key.name.clone()
                                        };
                                        let summary = if key.enabled {
                                            crate::input::describe(&key.action)
                                        } else {
                                            "已停用".to_string()
                                        };
                                        let selected = self.selected_oem_index == index;
                                        if oem_key_item(ui, selected, &title, &summary).clicked() {
                                            self.selected_oem_index = index;
                                        }
                                        ui.add_space(3.0);
                                    }
                                });
                        });
                    },
                );

                // Right column: action editor for the selected OEM key
                let selected_idx = self.selected_oem_index;
                ui.allocate_ui_with_layout(
                    egui::vec2(right_w, 390.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        let key_title = self.working.oem_keys[selected_idx].name.clone();
                        let card_title = format!("按键功能：{key_title}");
                        card(ui, Some(&card_title), |ui| {
                            ui.set_min_height(340.0);
                            let key = &mut self.working.oem_keys[selected_idx];

                            ui.horizontal(|ui| {
                                changed |= ui.checkbox(&mut key.enabled, "启用此按键").changed();
                                ui.add_space(12.0);
                                changed |= ui
                                    .checkbox(&mut key.press_only, "仅在按下时触发")
                                    .changed();
                            });

                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    egui::vec2(64.0, 22.0),
                                    egui::Label::new("报告前缀"),
                                );
                                changed |= ui
                                    .add(
                                        egui::TextEdit::singleline(&mut key.report_hex)
                                            .desired_width(210.0)
                                            .hint_text("01-23-01"),
                                    )
                                    .changed();
                            });

                            ui.add_space(10.0);
                            ui.separator();
                            ui.add_space(8.0);

                            // Action mode: 0 = Official, 1 = Key/Combo, 2 = Launch Program/UWP, 3 = Color Gamut
                            let mut mode: u8 = if key.action.gamut.is_some() {
                                3
                            } else if key.action.is_launch() {
                                2
                            } else if key.action.target.is_some() {
                                1
                            } else {
                                0
                            };

                            ui.label(egui::RichText::new("动作类型").strong());
                            ui.add_space(2.0);
                            ui.horizontal_wrapped(|ui| {
                                if ui.radio_value(&mut mode, 0, "使用官方功能").clicked() {
                                    key.action.target = None;
                                    key.action.modifiers.clear();
                                    key.action.launch = None;
                                    key.action.launch_args = None;
                                    key.action.gamut = None;
                                    changed = true;
                                }
                                if ui.radio_value(&mut mode, 1, "按键 / 组合键").clicked() {
                                    key.action.launch = None;
                                    key.action.launch_args = None;
                                    key.action.gamut = None;
                                    if key.action.target.is_none() {
                                        key.action.target = Some("F13".to_string());
                                    }
                                    changed = true;
                                }
                                if ui.radio_value(&mut mode, 2, "打开程序 (EXE / UWP)").clicked() {
                                    key.action.target = None;
                                    key.action.modifiers.clear();
                                    key.action.gamut = None;
                                    if !key.action.is_launch() {
                                        key.action.launch = Some("notepad.exe".to_string());
                                    }
                                    changed = true;
                                }
                                if ui.radio_value(&mut mode, 3, "切换色域").clicked() {
                                    key.action.target = None;
                                    key.action.modifiers.clear();
                                    key.action.launch = None;
                                    key.action.launch_args = None;
                                    if key.action.gamut.is_none() {
                                        key.action.gamut = Some(GamutAction::Cycle);
                                    }
                                    changed = true;
                                }
                            });

                            ui.add_space(8.0);
                            match mode {
                                0 => {
                                    hint(
                                        ui,
                                        "当前使用官方原厂功能；冻结官方 OSD 后，状态键会自动显示内置状态 OSD，F8/F9 由本工具接管拉起。",
                                    );
                                }
                                1 => {
                                    let mut action = key.action.clone();
                                    if action_editor(ui, &format!("oem-{selected_idx}"), &mut action) {
                                        key.action = action;
                                        changed = true;
                                    }
                                }
                                3 => {
                                    let cur = key.action.gamut.unwrap_or(GamutAction::Cycle);
                                    if gamut_action_picker(
                                        ui,
                                        &format!("oem-gamut-{selected_idx}"),
                                        &mut key.action.gamut,
                                        cur,
                                    ) {
                                        changed = true;
                                    }
                                }
                                _ => {
                                    let mut launch = key.action.launch.clone().unwrap_or_default();
                                    let mut args =
                                        key.action.launch_args.clone().unwrap_or_default();

                                    ui.label("程序路径 / URI / UWP AppID");
                                    ui.horizontal(|ui| {
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(&mut launch)
                                                    .desired_width((ui.available_width() - 94.0).max(160.0))
                                                    .hint_text("如 C:\\App\\foo.exe、ms-settings: 或 shell:AppsFolder\\..."),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                        if ui.button("选择程序/脚本...").clicked() {
                                            if let Some(path) = crate::input::pick_program_file() {
                                                launch = path;
                                                changed = true;
                                            }
                                        }
                                    });

                                    ui.add_space(6.0);
                                    ui.horizontal(|ui| {
                                        ui.add_sized(
                                            egui::vec2(64.0, 22.0),
                                            egui::Label::new("启动参数"),
                                        );
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(&mut args)
                                                    .desired_width(210.0)
                                                    .hint_text("可选（UWP 应用留空）"),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    });

                                    ui.add_space(8.0);
                                    ui.horizontal_wrapped(|ui| {
                                        if ui.button("加载已安装 UWP / 开始菜单应用").clicked() {
                                            self.uwp_apps = Some(crate::input::list_start_apps());
                                        }
                                        if ui.button("测试启动").clicked() {
                                            let preview_action = config::Action {
                                                modifiers: Vec::new(),
                                                target: None,
                                                launch: Some(launch.clone()),
                                                launch_args: if args.trim().is_empty() {
                                                    None
                                                } else {
                                                    Some(args.clone())
                                                },
                                                gamut: None,
                                            };
                                            self.status = match crate::input::send(&preview_action) {
                                                Ok(msg) => format!("测试成功：{msg}"),
                                                Err(err) => err,
                                            };
                                        }
                                    });

                                    if let Some(apps) = &self.uwp_apps {
                                        ui.add_space(6.0);
                                        ui.horizontal(|ui| {
                                            ui.label("搜索应用");
                                            ui.add(
                                                egui::TextEdit::singleline(&mut self.uwp_filter)
                                                    .desired_width(180.0)
                                                    .hint_text("输入名称过滤..."),
                                            );
                                        });
                                        let filter = self.uwp_filter.trim().to_lowercase();
                                        egui::ScrollArea::vertical()
                                            .id_salt("uwp-app-list")
                                            .max_height(130.0)
                                            .show(ui, |ui| {
                                                for (app_name, app_target) in apps {
                                                    if !filter.is_empty()
                                                        && !app_name.to_lowercase().contains(&filter)
                                                    {
                                                        continue;
                                                    }
                                                    let is_cur = launch == *app_target;
                                                    if ui
                                                        .selectable_label(is_cur, app_name)
                                                        .clicked()
                                                    {
                                                        launch = app_target.clone();
                                                        args.clear();
                                                        changed = true;
                                                    }
                                                }
                                            });
                                    }

                                    key.action.launch = if launch.trim().is_empty() {
                                        None
                                    } else {
                                        Some(launch)
                                    };
                                    key.action.launch_args = if args.trim().is_empty() {
                                        None
                                    } else {
                                        Some(args)
                                    };
                                }
                            }
                        });
                    },
                );
            });
        }

        if changed {
            self.mark_dirty();
        }
    }

    /// "显示" page: unified automatic display switching (profiles + optional popup notice)
    /// and live monitor status (internal panel controlled; external monitors status-only).
    fn display_tab(&mut self, ui: &mut egui::Ui) {
        page_header(
            ui,
            "显示",
            "按电源状态自动调节内屏刷新率与 HDR，或弹出快捷切换通知；外接显示器仅提示状态。",
        );

        self.profiles_card(ui);
        ui.add_space(CARD_GAP);
        self.monitors_card(ui);
    }

    /// "省电" page: merged background process efficiency mode (EcoQoS) and
    /// individual P / E / LPE core scheduling.
    fn power_tab(&mut self, ui: &mut egui::Ui) {
        page_header(
            ui,
            "省电",
            "合并管理后台进程效率模式（EcoQoS）与异构核调度，支持针对个别耗电后台或游戏进行单独调度。",
        );

        self.efficiency_card(ui);
    }

    /// Unified automatic display switching card (direct switch or interactive notice).
    fn profiles_card(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let mut profiles = self.working.profiles.clone();
        let mut mode = profiles.mode;
        let mut action = profiles.action;
        let mode_text = match mode {
            config::ProfileMode::BatterySaver => "节电模式开关（默认）",
            config::ProfileMode::AcDc => "插拔电源",
        };
        let action_text = match action {
            ProfileSwitchAction::Direct => "直接切换（自动应用并弹 OSD）",
            ProfileSwitchAction::Notify => "弹出通知（显示 60/120 Hz 与 HDR 按钮）",
        };

        card(ui, Some("自动显示调节"), |ui| {
            hint(
                ui,
                "按电源状态自动调节内屏刷新率与 HDR；可选直接切换，或弹出通知手动一键切换（仅限内屏，外屏只提示状态）。",
            );
            ui.add_space(8.0);

            changed |= ui
                .checkbox(&mut profiles.enabled, "启用自动显示调节")
                .changed();
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                ui.label("自动切换模式");
                egui::ComboBox::from_id_salt("profile-switch-action")
                    .selected_text(action_text)
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for (value, label, detail) in [
                            (
                                ProfileSwitchAction::Direct,
                                "直接切换（自动应用并弹 OSD）",
                                "档位变化时直接把内屏切换到目标刷新率与 HDR，并显示 OSD 提示",
                            ),
                            (
                                ProfileSwitchAction::Notify,
                                "弹出通知（显示 60/120 Hz 与 HDR 按钮）",
                                "档位变化或唤醒时弹出底部通知，提供内屏 60/120 Hz 刷新率与 HDR 开关按钮；外屏仅展示状态",
                            ),
                        ] {
                            let selected = action == value;
                            if ui
                                .selectable_label(selected, label)
                                .on_hover_text(detail)
                                .clicked()
                                && !selected
                            {
                                action = value;
                                changed = true;
                            }
                        }
                    });
            });
            ui.add_space(10.0);

            egui::Grid::new("profiles-grid")
                .num_columns(3)
                .spacing(egui::vec2(20.0, 12.0))
                .show(ui, |ui| {
                    ui.label(egui::RichText::new("状态").size(12.0).weak());
                    ui.label(egui::RichText::new("内屏刷新率").size(12.0).weak());
                    ui.label(egui::RichText::new("内屏 HDR").size(12.0).weak());
                    ui.end_row();

                    profile_row(
                        ui,
                        "插电",
                        "插电时的档位（节电模式关闭）",
                        &mut profiles.high,
                        &mut changed,
                    );
                    profile_row(
                        ui,
                        "电池",
                        "使用电池、且节电模式关闭时的档位",
                        &mut profiles.medium,
                        &mut changed,
                    );
                    profile_row(
                        ui,
                        "节电模式",
                        "节电模式打开时的档位",
                        &mut profiles.eco,
                        &mut changed,
                    );
                });

            ui.add_space(10.0);
            changed |= ui
                .checkbox(
                    &mut profiles.high_only_on_ac,
                    "「插电」档只在插电时使用（避免电池上跑高刷 + HDR）",
                )
                .changed();

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("切换依据");
                egui::ComboBox::from_id_salt("profile-mode")
                    .selected_text(mode_text)
                    .width(170.0)
                    .show_ui(ui, |ui| {
                        for (value, label, detail) in [
                            (
                                config::ProfileMode::BatterySaver,
                                "节电模式开关（默认）",
                                "节电模式打开进「节电模式」档；否则插电用「插电」档、电池用「电池」档",
                            ),
                            (
                                config::ProfileMode::AcDc,
                                "插拔电源",
                                "插电即「插电」档；拔电后按节电模式在「节电模式」和「电池」之间选",
                            ),
                        ] {
                            let selected = mode == value;
                            if ui
                                .selectable_label(selected, label)
                                .on_hover_text(detail)
                                .clicked()
                                && !selected
                            {
                                mode = value;
                                changed = true;
                            }
                        }
                    });
            });

            ui.add_space(6.0);
            changed |= ui
                .checkbox(
                    &mut profiles.include_xiaomi_ec_saver,
                    "将小米 EC 省电模式（Fn+K / 电脑管家「续航省电 0x0A」）也判定为节电模式",
                )
                .on_hover_text(
                    "开启后，即使未打开 Windows 系统节电模式，只要通过 HID_EVENT20 捕获到小米 EC 进入「续航省电 (0x0A)」也会切入「节电模式」档",
                )
                .changed();

            if profiles.include_xiaomi_ec_saver {
                ui.indent("profile-xiaomi-ec-silent", |ui| {
                    changed |= ui
                        .checkbox(
                            &mut profiles.xiaomi_ec_silent_as_saver,
                            "同时将小米 EC「静谧 (0x02)」也视为节电模式",
                        )
                        .on_hover_text(
                            "插电时切到「静谧」通常只为降低风扇噪音，默认不触发降刷关 HDR；勾选后也会切入「节电模式」档",
                        )
                        .changed();
                });
            }

            ui.add_space(4.0);
            let win_saver = crate::display::battery_saver_on().unwrap_or(false);
            let xm_mode = self
                .shared
                .xiaomi_perf_mode
                .load(std::sync::atomic::Ordering::Relaxed);
            let eff_saver = profiles.effective_saver(win_saver, xm_mode);
            hint(
                ui,
                &format!(
                    "当前节电判定：Windows {}   ·   小米 EC：{}   ·   综合结果：{}",
                    if win_saver { "开" } else { "关" },
                    crate::state::xiaomi_perf_mode_label(xm_mode),
                    if eff_saver { "节电模式" } else { "非节电" }
                ),
            );

            ui.add_space(4.0);
            hint(
                ui,
                "「不动」表示该档不碰对应设置；所有自动调节与通知按钮均仅限内屏，外接显示器保持原样。",
            );
        });

        if changed {
            profiles.mode = mode;
            profiles.action = action;
            self.working.profiles = profiles;
            self.mark_dirty();
        }
    }

    /// Live monitor list plus the manual "run once" trigger.
    fn monitors_card(&mut self, ui: &mut egui::Ui) {
        card(ui, Some("当前显示器"), |ui| {
            hint(
                ui,
                "面板与 HDR 状态来自系统报告；外屏仅提示当前状态，不参与自动切换。",
            );
            ui.add_space(8.0);

            let displays = crate::display::list_cached();
            if displays.is_empty() {
                hint(ui, "没有读到活动显示器。");
            }
            for state in &displays {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(if state.internal { "内屏" } else { "外屏" })
                            .size(12.0)
                            .color(if state.internal {
                                egui::Color32::from_rgb(0x1F, 0x6F, 0xEB)
                            } else {
                                egui::Color32::from_rgb(0x2E, 0x9E, 0x5B)
                            }),
                    );
                    ui.label(egui::RichText::new(state.describe()).size(12.0));
                    if state.hdr_supported {
                        ui.label(
                            egui::RichText::new(if state.hdr_enabled {
                                "HDR 已开启"
                            } else {
                                "HDR 已关闭"
                            })
                            .size(12.0)
                            .color(if state.hdr_enabled {
                                egui::Color32::from_rgb(0xD1, 0x74, 0x2B)
                            } else {
                                egui::Color32::from_gray(150)
                            }),
                        );
                    } else {
                        ui.label(egui::RichText::new("不支持 HDR").size(12.0).weak());
                    }
                    if !state.internal {
                        ui.label(
                            egui::RichText::new("（仅提示状态）")
                                .size(11.5)
                                .weak(),
                        );
                    }
                });
            }

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("刷新列表").clicked() {
                    crate::display::invalidate();
                }
                let trigger_label = match self.working.profiles.action {
                    ProfileSwitchAction::Direct => "按当前电源状态执行一次",
                    ProfileSwitchAction::Notify => "按当前电源状态弹出通知",
                };
                if ui
                    .button(trigger_label)
                    .on_hover_text("不需要真的插拔电源就能验证自动切换或通知按钮效果")
                    .clicked()
                {
                    crate::profiles::request(crate::profiles::WakeReason::Manual);
                    self.status = "已请求执行一次显示状态检查".to_string();
                }
            });

            let last = self.shared.display_status();
            if !last.is_empty() {
                ui.add_space(6.0);
                hint(ui, &format!("最近一次：{last}"));
            }
        });
    }

    /// Merged Windows 11 efficiency mode (EcoQoS) + hybrid core scheduling.
    fn efficiency_card(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let mut efficiency = self.working.efficiency.clone();

        card(ui, Some("进程效率模式与核心调度"), |ui| {
            hint(
                ui,
                "统一管理后台进程效率模式（EcoQoS）与异构核（P / E / LPE）调度：\
                 自动将后台窗口压入低功耗模式并可优先使用 LPE 核，同时支持针对个别耗电后台或游戏进行单独调度。无需管理员权限。",
            );
            ui.add_space(6.0);

            changed |= ui
                .checkbox(&mut efficiency.enabled, "启用进程效率模式与核心调度")
                .changed();

            if efficiency.enabled {
                ui.add_space(4.0);
                changed |= ui
                    .checkbox(&mut efficiency.only_on_battery, "只在电池供电时启用")
                    .changed();

                ui.add_space(6.0);
                hint(
                    ui,
                    &format!(
                        "当前生效：EcoQoS 后台 {} 个进程   ·   单独核心调度 {} 个进程（含子进程）",
                        self.shared.efficiency_count(),
                        self.shared.core_rule_count(),
                    ),
                );

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);

                ui.label(egui::RichText::new("后台进程效率模式（EcoQoS）").strong());
                changed |= ui
                    .checkbox(
                        &mut efficiency.eco_qos_enabled,
                        "自动将不在前台的有窗口程序设为 Windows 11「效率模式」（回到前台立即恢复）",
                    )
                    .changed();

                if efficiency.eco_qos_enabled {
                    ui.indent("eco-qos-options", |ui| {
                        changed |= ui
                            .checkbox(
                                &mut efficiency.prefer_lpe_for_background,
                                "强制后台进程优先使用 LPE 核（切回前台自动恢复）",
                            )
                            .on_hover_text(
                                "在 EcoQoS 基础上叠加 CpuSets 软优先，把后台窗口程序集中到 LPE 核；已有单独核心规则的进程按规则优先",
                            )
                            .changed();
                        if efficiency.prefer_lpe_for_background {
                            ui.indent("lpe-trigger-cond", |ui| {
                                hint(ui, "触发条件（可多选共存；全不勾选 = 始终开启）：");
                                ui.horizontal_wrapped(|ui| {
                                    changed |= ui
                                        .checkbox(&mut efficiency.lpe_on_battery, "电池供电时")
                                        .changed();
                                    ui.add_space(8.0);
                                    changed |= ui
                                        .checkbox(
                                            &mut efficiency.lpe_on_battery_saver,
                                            "节电模式开启时",
                                        )
                                        .changed();
                                    ui.add_space(8.0);
                                    changed |= ui
                                        .checkbox(
                                            &mut efficiency.lpe_on_dc_power_saving,
                                            "拔电+省电双模式",
                                        )
                                        .on_hover_text(
                                            "拔掉电源且处于 Windows 节电模式或小米 Fn+K 续航/静谧模式时强制 LPE 优先",
                                        )
                                        .changed();
                                    ui.add_space(8.0);
                                    changed |= ui
                                        .checkbox(
                                            &mut efficiency.lpe_on_battery_below,
                                            "电量低于阈值时",
                                        )
                                        .changed();
                                });

                                if efficiency.lpe_on_battery_below {
                                    ui.horizontal(|ui| {
                                        ui.label("电量阈值");
                                        let mut pct = efficiency.lpe_battery_threshold as i32;
                                        if ui
                                            .add(egui::Slider::new(&mut pct, 5..=100).suffix(" %"))
                                            .changed()
                                        {
                                            efficiency.lpe_battery_threshold =
                                                pct.clamp(5, 100) as u8;
                                            changed = true;
                                        }
                                    });
                                }

                                ui.add_space(4.0);
                                changed |= ui
                                    .checkbox(
                                        &mut efficiency.include_xiaomi_ec_saver,
                                        "将小米 EC「续航省电 (0x0A)」也纳入「节电模式开启时」判定",
                                    )
                                    .on_hover_text(
                                        "未开 Windows 节电时，只要 Fn+K / 电脑管家切到小米 EC「续航省电」，也会视作节电模式开启",
                                    )
                                    .changed();
                                if efficiency.include_xiaomi_ec_saver {
                                    ui.indent("lpe-xiaomi-ec-silent", |ui| {
                                        changed |= ui
                                            .checkbox(
                                                &mut efficiency.xiaomi_ec_silent_as_saver,
                                                "同时将小米 EC「静谧 (0x02)」纳入节电判定",
                                            )
                                            .changed();
                                    });
                                }
                                let xm_mode = self
                                    .shared
                                    .xiaomi_perf_mode
                                    .load(std::sync::atomic::Ordering::Relaxed);
                                hint(
                                    ui,
                                    &format!(
                                        "当前小米 EC 模式：{}",
                                        crate::state::xiaomi_perf_mode_label(xm_mode)
                                    ),
                                );

                                let checked_count = efficiency.lpe_on_battery as u8
                                    + efficiency.lpe_on_battery_saver as u8
                                    + efficiency.lpe_on_dc_power_saving as u8
                                    + efficiency.lpe_on_battery_below as u8;
                                if checked_count >= 2 {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            egui::RichText::new("多条件关系").size(12.0).weak(),
                                        );
                                        if ui
                                            .radio_value(
                                                &mut efficiency.lpe_match_all,
                                                false,
                                                "满足任一条件即触发",
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                        if ui
                                            .radio_value(
                                                &mut efficiency.lpe_match_all,
                                                true,
                                                "需同时满足所有已选条件",
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    });
                                }
                            });
                        }

                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new("忽略列表（每行一个进程名，可省略 .exe）")
                                .size(12.0),
                        );
                        let mut text = efficiency.ignore.join("\n");
                        if ui
                            .add(
                                egui::TextEdit::multiline(&mut text)
                                    .desired_rows(3)
                                    .desired_width(360.0)
                                    .hint_text("例如：\nchrome\nwechat"),
                            )
                            .changed()
                        {
                            efficiency.ignore = text
                                .lines()
                                .map(|line| line.trim().to_string())
                                .filter(|line| !line.is_empty())
                                .collect();
                            changed = true;
                        }
                    });
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new("单独核心调度（针对个别耗电后台或游戏进行单独调度）")
                        .strong(),
                );
                hint(
                    ui,
                    &format!(
                        "针对个别耗电后台或游戏进行单独调度：可将高耗电后台（如管家、网盘、浏览器等）单独限制到 E / LPE 核省电，\
                         或将游戏与高负载程序指定到 P / P+E 核（配到 P 核的程序会自动豁免后台降频）。\n\
                         本机核心拓扑：{}。优先模式使用 CpuSets（推荐，满载可弹性借核）；硬绑定使用 AffinityMask（严格限制在目标核）。",
                        crate::efficiency::topology_summary(),
                    ),
                );
                ui.add_space(6.0);

                let mut remove_idx: Option<usize> = None;
                for (idx, rule) in efficiency.core_rules.iter_mut().enumerate() {
                    ui.horizontal_wrapped(|ui| {
                        changed |= ui.checkbox(&mut rule.enabled, "").changed();
                        changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut rule.process)
                                    .desired_width(130.0)
                                    .hint_text("进程名如 wechat"),
                            )
                            .changed();

                        let core_label = match rule.cores {
                            config::CoreGroup::P => "P 核",
                            config::CoreGroup::E => "E 核",
                            config::CoreGroup::Lpe => "LPE 核",
                            config::CoreGroup::PE => "P+E 核",
                            config::CoreGroup::ELpe => "E+LPE 核",
                        };
                        egui::ComboBox::from_id_salt(format!("core-group-{idx}"))
                            .selected_text(core_label)
                            .width(84.0)
                            .show_ui(ui, |ui| {
                                for (val, text) in [
                                    (config::CoreGroup::P, "P 核"),
                                    (config::CoreGroup::E, "E 核"),
                                    (config::CoreGroup::Lpe, "LPE 核"),
                                    (config::CoreGroup::PE, "P+E 核"),
                                    (config::CoreGroup::ELpe, "E+LPE 核"),
                                ] {
                                    if ui.selectable_value(&mut rule.cores, val, text).changed() {
                                        changed = true;
                                    }
                                }
                            });

                        let mode_label = match rule.mode {
                            config::CoreBindMode::Prefer => "优先",
                            config::CoreBindMode::Pin => "硬绑定",
                        };
                        egui::ComboBox::from_id_salt(format!("core-mode-{idx}"))
                            .selected_text(mode_label)
                            .width(72.0)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_value(
                                        &mut rule.mode,
                                        config::CoreBindMode::Prefer,
                                        "优先",
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                                if ui
                                    .selectable_value(
                                        &mut rule.mode,
                                        config::CoreBindMode::Pin,
                                        "硬绑定",
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            });

                        changed |= ui
                            .checkbox(&mut rule.include_children, "含子进程")
                            .changed();

                        if ui.button("删除").clicked() {
                            remove_idx = Some(idx);
                        }
                    });
                    ui.add_space(4.0);
                }
                if let Some(idx) = remove_idx {
                    efficiency.core_rules.remove(idx);
                    changed = true;
                }

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("+ 添加空白规则").clicked() {
                        efficiency.core_rules.push(config::CoreRule::default());
                        changed = true;
                    }
                    if ui.button("按应用添加（按 CPU 使用率排序）...").clicked() {
                        self.app_picker_open = true;
                        self.start_app_sampling();
                    }
                });
            }
        });

        if changed {
            self.working.efficiency = efficiency;
            self.mark_dirty();
        }
    }

    fn start_app_sampling(&mut self) {
        if self.apps_rx.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.apps_rx = Some(rx);
        let shared_wake = self.shared.clone();
        std::thread::spawn(move || {
            let apps = crate::efficiency::sample_running_apps();
            let _ = tx.send(apps);
            shared_wake.wake_ui();
        });
    }

    /// Dedicated modal window for picking running apps sorted by CPU usage.
    fn show_app_picker_window(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.apps_rx {
            if let Ok(apps) = rx.try_recv() {
                self.running_apps = apps;
                self.apps_rx = None;
            }
        }

        if !self.app_picker_open {
            return;
        }

        let mut open = self.app_picker_open;
        let mut added_any = false;
        let loading = self.apps_rx.is_some();

        egui::Window::new("选择运行中的应用（按 CPU 使用率排序）")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(egui::vec2(580.0, 440.0))
            .min_size(egui::vec2(440.0, 320.0))
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("搜索");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.app_search)
                            .desired_width(210.0)
                            .hint_text("输入应用窗口名或 .exe..."),
                    );
                    ui.checkbox(&mut self.apps_windowed_only, "仅显示有窗口的应用");
                    if ui
                        .add_enabled(
                            !loading,
                            egui::Button::new(if loading {
                                "采样中..."
                            } else {
                                "重新采样 CPU"
                            }),
                        )
                        .clicked()
                    {
                        self.start_app_sampling();
                    }
                });

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                if loading && self.running_apps.is_empty() {
                    hint(ui, "正在采样各应用实时 CPU 使用率（约 0.25 秒）...");
                } else {
                    let filter = self.app_search.trim().to_lowercase();
                    let list_height = (ui.available_height() - 36.0).max(200.0);
                    egui::ScrollArea::vertical()
                        .id_salt("modal-running-apps-list")
                        .max_height(list_height)
                        .show(ui, |ui| {
                            let mut shown = 0usize;
                            for app in &self.running_apps {
                                if self.apps_windowed_only && !app.has_window {
                                    continue;
                                }
                                if !filter.is_empty() {
                                    let exe_hit = app.exe_name.to_lowercase().contains(&filter);
                                    let title_hit = app
                                        .window_title
                                        .as_deref()
                                        .map(|t| t.to_lowercase().contains(&filter))
                                        .unwrap_or(false);
                                    if !exe_hit && !title_hit {
                                        continue;
                                    }
                                }
                                shown += 1;
                                let already = self.working.efficiency.core_rules.iter().any(|r| {
                                    r.process.eq_ignore_ascii_case(&app.exe_name)
                                        || r.process.eq_ignore_ascii_case(
                                            app.exe_name.strip_suffix(".exe").unwrap_or(&app.exe_name),
                                        )
                                });

                                ui.horizontal(|ui| {
                                    if already {
                                        ui.add_enabled(false, egui::Button::new("已添加").small());
                                    } else if ui.small_button("+ 添加").clicked() {
                                        self.working.efficiency.core_rules.push(config::CoreRule {
                                            process: app.exe_name.clone(),
                                            ..config::CoreRule::default()
                                        });
                                        added_any = true;
                                    }

                                    let cpu_text = format!("CPU {:4.1}%", app.cpu_percent);
                                    ui.label(
                                        egui::RichText::new(cpu_text)
                                            .monospace()
                                            .size(12.0)
                                            .strong(),
                                    );
                                    ui.label(
                                        egui::RichText::new(format!("{} 进程", app.proc_count))
                                            .size(11.5)
                                            .weak(),
                                    );
                                    let name_text = match &app.window_title {
                                        Some(title) => format!("{title}  ({})", app.exe_name),
                                        None => app.exe_name.clone(),
                                    };
                                    ui.label(egui::RichText::new(name_text).size(12.5));
                                });
                                ui.add_space(3.0);
                            }
                            if shown == 0 {
                                hint(
                                    ui,
                                    "没有匹配的应用（可取消勾选「仅显示有窗口的应用」或调整关键词）。",
                                );
                            }
                        });
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    hint(ui, "添加后可在主页面为每条规则选择 P / E / LPE 核与优先/硬绑定。");
                });
            });

        self.app_picker_open = open;
        if added_any {
            self.mark_dirty();
        }
    }

    /// Console window and log file location.
    fn log_tab(&mut self, ui: &mut egui::Ui) {
        page_header(ui, "日志", "运行日志既写入文件，也可以同时显示在一个实时窗口里。");

        let mut changed = false;
        let mut log = self.working.log.clone();

        group(ui, |ui| {
            let mut console = log.console;
            if ui
                .checkbox(&mut console, "显示命令提示符（实时日志窗口）")
                .on_hover_text("随程序一起弹出，内容与日志文件一致；关闭则只写文件")
                .changed()
            {
                log.console = console;
                // Applied immediately: waiting for the save debounce would make
                // the checkbox feel broken.
                crate::console::sync(console);
                changed = true;
            }
            ui.label(
                egui::RichText::new("排查按键、压力阈值、刷新率切换时打开。")
                    .size(12.0)
                    .weak(),
            );
        });

        ui.add_space(CARD_GAP);
        card(ui, Some("日志文件位置"), |ui| {
            ui.label(
                egui::RichText::new(format!("当前写入：{}", crate::log::path().display()))
                    .size(12.0)
                    .weak(),
            );
            ui.add_space(8.0);

            ui.horizontal(|ui| {
                changed |= ui
                    .add(
                        egui::TextEdit::singleline(&mut log.directory)
                            .desired_width(340.0)
                            .hint_text(r"留空 = %LOCALAPPDATA%\MP14Tools"),
                    )
                    .changed();
                if ui.button("浏览…").clicked() {
                    if let Some(folder) = pick_folder() {
                        log.directory = folder;
                        changed = true;
                    }
                }
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("使用默认位置").clicked() && !log.directory.is_empty() {
                    log.directory.clear();
                    changed = true;
                }
                if ui.button("打开日志目录").clicked() {
                    let directory = crate::log::path()
                        .parent()
                        .map(|parent| parent.display().to_string())
                        .unwrap_or_default();
                    open_in_explorer(&directory);
                }
                if ui.button("清空日志").clicked() {
                    crate::log::clear();
                    self.status = "已清空日志文件".to_string();
                    changed = true;
                }
            });

            ui.label(
                egui::RichText::new(
                    "改目录后立即生效，新目录里会新建 mp14tools.log；旧的日志文件不会被搬走，需要自己处理。",
                )
                .size(12.0)
                .weak(),
            );
        });

        if changed {
            self.working.log = log;
            self.mark_dirty();
        }
    }

    fn general_tab(&mut self, ui: &mut egui::Ui) {
        page_header(ui, "通用", "启动、托盘、OSD 与配置文件。");

        let mut changed = false;
        let mut autostart_after: Option<bool> = None;

        group(ui, |ui| {
            let mut autostart = self.autostart_enabled;
            if ui.checkbox(&mut autostart, "开机时自动启动").changed() {
                autostart_after = Some(autostart);
                changed = true;
            }

            changed |= ui
                .checkbox(&mut self.working.show_tray_icon, "显示托盘图标")
                .changed();
            changed |= ui
                .checkbox(&mut self.working.osd.enabled, "触发时显示 OSD 提示")
                .changed();

            if self.working.osd.enabled {
                ui.add_space(6.0);
                egui::Grid::new("osd-settings-grid")
                    .num_columns(2)
                    .spacing(egui::vec2(14.0, 8.0))
                    .show(ui, |ui| {
                        ui.label("显示时长");
                        let mut secs = (self.working.osd.duration_ms as f32 / 1000.0).clamp(
                            config::OSD_HOLD_RANGE.0 as f32 / 1000.0,
                            config::OSD_HOLD_RANGE.1 as f32 / 1000.0,
                        );
                        if ui
                            .add(
                                egui::Slider::new(
                                    &mut secs,
                                    (config::OSD_HOLD_RANGE.0 as f32 / 1000.0)
                                        ..=(config::OSD_HOLD_RANGE.1 as f32 / 1000.0),
                                )
                                .step_by(0.1)
                                .suffix(" 秒"),
                            )
                            .changed()
                        {
                            self.working.osd.duration_ms = (secs * 1000.0).round() as u32;
                            changed = true;
                        }
                        ui.end_row();

                        ui.label("不透明度");
                        let mut opacity = self.working.osd.opacity_percent as i32;
                        if ui
                            .add(
                                egui::Slider::new(
                                    &mut opacity,
                                    config::OSD_OPACITY_RANGE.0 as i32
                                        ..=config::OSD_OPACITY_RANGE.1 as i32,
                                )
                                .suffix(" %"),
                            )
                            .changed()
                        {
                            self.working.osd.opacity_percent = opacity as u8;
                            changed = true;
                        }
                        ui.end_row();

                        ui.label("动画方式");
                        let anim_text = match self.working.osd.animation {
                            config::OsdAnimation::Fade => "淡入淡出（默认）",
                            config::OsdAnimation::SlideFade => "上滑淡入 / 下滑淡出",
                            config::OsdAnimation::Instant => "无动画（瞬显瞬隐）",
                        };
                        egui::ComboBox::from_id_salt("osd-animation")
                            .selected_text(anim_text)
                            .width(190.0)
                            .show_ui(ui, |ui| {
                                for (val, label) in [
                                    (config::OsdAnimation::Fade, "淡入淡出（默认）"),
                                    (config::OsdAnimation::SlideFade, "上滑淡入 / 下滑淡出"),
                                    (config::OsdAnimation::Instant, "无动画（瞬显瞬隐）"),
                                ] {
                                    if ui
                                        .selectable_label(self.working.osd.animation == val, label)
                                        .clicked()
                                        && self.working.osd.animation != val
                                    {
                                        self.working.osd.animation = val;
                                        changed = true;
                                    }
                                }
                            });
                        ui.end_row();
                    });

                ui.add_space(6.0);
                if ui.button("预览 OSD 效果").clicked() {
                    self.save();
                    self.shared
                        .queue_osd("OSD 预览\n当前时长 · 透明度 · 动画效果".to_string());
                }
            }
        });

        ui.add_space(CARD_GAP);
        card(ui, Some("运行状态"), |ui| {
            ui.add_space(4.0);
            status_row(
                ui,
                "触摸板监听",
                self.shared.touchpad_registered.load(Ordering::SeqCst),
            );
            status_row(ui, "WMI 事件订阅", self.shared.wmi_ready.load(Ordering::SeqCst));

            let last = self.shared.last_trigger();
            ui.label(
                egui::RichText::new(if last.is_empty() {
                    "最近触发：暂无".to_string()
                } else {
                    format!("最近触发：{last}")
                })
                .size(12.0),
            );

            // Privacy-free "someone else touched our settings" indicator: the
            // watcher reloads whatever the file now says and never writes back
            // over it, so the only thing left to do is say that it happened.
            let notice = self.shared.config_notice();
            if !notice.is_empty() {
                ui.label(
                    egui::RichText::new(format!("⚠ {notice}"))
                        .size(12.0)
                        .color(egui::Color32::from_rgb(0xD1, 0x74, 0x2B)),
                );
            }
        });

        ui.add_space(CARD_GAP);
        card(ui, Some("文件"), |ui| {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(config::config_path().display().to_string())
                    .size(12.0)
                    .weak(),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("打开配置目录").clicked() {
                    open_in_explorer(&config::data_dir().display().to_string());
                }
                if ui.button("重新加载配置").clicked() {
                    self.sync_from_disk();
                }
            });
        });

        if changed {
            self.mark_dirty();
        }

        if let Some(enabled) = autostart_after {
            self.working.start_with_windows = enabled;
            self.autostart_enabled = enabled;
            self.apply_autostart(enabled);
        }
    }

    fn start_update_check(&mut self) {
        if self.update_rx.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.update_rx = Some(rx);
        self.update_result = None;
        let wake = self.shared.clone();
        std::thread::spawn(move || {
            let res = crate::updater::check_latest(env!("CARGO_PKG_VERSION"));
            let _ = tx.send(res);
            wake.wake_ui();
        });
    }

    fn about_tab(&mut self, ui: &mut egui::Ui) {
        if let Some(rx) = &self.update_rx {
            if let Ok(result) = rx.try_recv() {
                self.update_result = Some(result);
                self.update_rx = None;
            }
        }

        page_header(
            ui,
            "关于 MP14Tools",
            "为 Xiaomi Book Pro 14 2026 定制的轻量单进程硬件接管与省电调度工具。",
        );

        card(ui, Some("软件信息与开源地址"), |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("当前版本").strong());
                ui.label(concat!("v", env!("CARGO_PKG_VERSION")));
            });
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("核心拓扑").strong());
                ui.label(crate::efficiency::topology_summary());
            });
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("GitHub 仓库").strong());
                if ui.link(crate::updater::REPO_URL).clicked() {
                    crate::updater::open_url(crate::updater::REPO_URL);
                }
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("打开 GitHub 主页").clicked() {
                    crate::updater::open_url(crate::updater::REPO_URL);
                }
                if ui.button("打开 Releases 发布页").clicked() {
                    crate::updater::open_url(crate::updater::RELEASES_URL);
                }
            });
        });
        ui.add_space(CARD_GAP);

        card(ui, Some("检查更新（GitHub Releases）"), |ui| {
            if ui
                .checkbox(
                    &mut self.working.auto_check_updates,
                    "启动时自动检查 GitHub 最新版本（发现新版本时弹窗提醒）",
                )
                .changed()
            {
                self.mark_dirty();
            }
            ui.add_space(6.0);

            let checking = self.update_rx.is_some();
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !checking,
                        egui::Button::new(if checking {
                            "正在检查更新..."
                        } else {
                            "立即检查更新"
                        }),
                    )
                    .clicked()
                {
                    self.start_update_check();
                }
                hint(ui, "通过系统 WinHTTP 联网检查（自动遵循系统代理，不上传任何本地数据）。");
            });

            let shared_update = self.shared.update_info();
            let display_result = self.update_result.as_ref().or(shared_update.as_ref());
            if let Some(result) = display_result {
                ui.add_space(8.0);
                match result {
                    Ok(info) => {
                        if info.is_newer {
                            status_row(
                                ui,
                                &format!(
                                    "发现新版本 {}（发布日期：{}）",
                                    info.tag_name, info.published_at
                                ),
                                false,
                            );
                            ui.add_space(6.0);
                            if ui.button("前往 GitHub 下载新版本").clicked() {
                                crate::updater::open_url(&info.html_url);
                            }
                        } else {
                            status_row(
                                ui,
                                &format!("当前已是最新版本（线上最新：{}）", info.tag_name),
                                true,
                            );
                        }
                        if !info.body.trim().is_empty() {
                            ui.add_space(6.0);
                            egui::ScrollArea::vertical()
                                .id_salt("update-release-notes")
                                .max_height(150.0)
                                .show(ui, |ui| {
                                    ui.label(egui::RichText::new(info.body.trim()).size(12.0));
                                });
                        }
                    }
                    Err(err) => {
                        hint_warn(ui, &format!("检查更新失败：{err}"));
                    }
                }
            }
        });
        ui.add_space(CARD_GAP);

        card(ui, Some("开源许可与致谢"), |ui| {
            ui.label("本程序基于 GNU GPL-3.0 协议开源发布。");
            ui.add_space(4.0);
            hint(
                ui,
                "上游致谢：衍生自 leehyukshuai/Meow-Box；省电与显示切换思路受 YingQiu0871/MP14tools 启发并重写。",
            );
        });
    }

    fn refresh_gamut_probe(&mut self) {
        crate::display::invalidate();
        let status = crate::gamut::probe_status();
        let profiles = crate::gamut::discover_profiles(&status.panel_hw_id);
        self.gamut_status = Some(status);
        self.gamut_profiles = profiles;
        self.gamut_probe_at = Some(Instant::now());
    }

    fn gamut_tab(&mut self, ui: &mut egui::Ui) {
        page_header(
            ui,
            "色域切换",
            "参考电脑管家色彩风格切换面板色域（3D LUT + Windows ICC），切换时弹出 OSD 横幅；HDR 开启时自动失效保护。",
        );

        let need_refresh = self.gamut_status.is_none()
            || self
                .gamut_probe_at
                .map(|t| t.elapsed() >= Duration::from_secs(2))
                .unwrap_or(true);
        if need_refresh {
            self.refresh_gamut_probe();
        }
        let status = self.gamut_status.clone().unwrap_or_default();
        let hdr_locked = status.hdr_enabled;

        card(ui, Some("内置面板与 HDR 状态"), |ui| {
            ui.horizontal(|ui| {
                status_dot(
                    ui,
                    if hdr_locked {
                        egui::Color32::from_rgb(0xD1, 0x74, 0x2B)
                    } else if status.internal_found {
                        status_color(true)
                    } else {
                        egui::Color32::GRAY
                    },
                    true,
                );
                let txt = if !status.internal_found {
                    "未检测到内置屏幕".to_string()
                } else if hdr_locked {
                    "HDR 已开启 —— 色域切换已自动禁用（hdr下失效）".to_string()
                } else {
                    "SDR 模式就绪 —— 支持随时切换色域并弹出 OSD 横幅".to_string()
                };
                ui.label(egui::RichText::new(txt).strong());
            });
            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "面板型号：{}",
                    if status.panel_hw_id.is_empty() {
                        "未识别".to_string()
                    } else {
                        status.panel_hw_id.clone()
                    }
                ));
                ui.separator();
                ui.label(format!(
                    "硬件 3D LUT (IGCL)：{}",
                    if hdr_locked {
                        "HDR 模式下旁路"
                    } else if status.igcl_3dlut_supported {
                        "支持"
                    } else {
                        "不支持（仅用 ICC）"
                    }
                ));
                ui.separator();
                ui.label(format!(
                    "当前 ICC：{}",
                    if status.active_icc.is_empty() {
                        "系统默认"
                    } else {
                        &status.active_icc
                    }
                ));
            });

            if hdr_locked {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(
                        "提示：开启 HDR 后显示管线由系统接管为广色域 PQ 输出，此时色域切换与 3D LUT 均已锁定失效；请先在「显示」页或 Windows 设置关闭 HDR。",
                    )
                    .size(12.5)
                    .color(egui::Color32::from_rgb(0xD1, 0x74, 0x2B)),
                );
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("刷新状态").clicked() {
                    self.refresh_gamut_probe();
                }
                if hdr_locked && ui.button("前往显示设置关闭 HDR").clicked() {
                    self.tab = Tab::Display;
                }
            });
        });
        ui.add_space(CARD_GAP);

        card(ui, Some("色彩模式一键切换"), |ui| {
            ui.horizontal(|ui| {
                ui.label("当前记录模式：");
                ui.label(egui::RichText::new(self.working.gamut.current_mode.label()).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(!hdr_locked, egui::Button::new("循环切换到下一档"))
                        .clicked()
                    {
                        match crate::state::execute_gamut_action(
                            &self.shared,
                            GamutAction::Cycle,
                            "色域页面",
                        ) {
                            Ok(mode) => {
                                self.working.gamut.current_mode = mode;
                                self.status = format!("已切换色域：{}", mode.label());
                                self.refresh_gamut_probe();
                            }
                            Err(err) => self.status = err,
                        }
                    }
                });
            });
            ui.add_space(8.0);

            let profiles = self.gamut_profiles.clone();
            egui::Grid::new("gamut-mode-grid")
                .num_columns(2)
                .spacing(egui::vec2(10.0, 8.0))
                .show(ui, |ui| {
                    for (idx, p) in profiles.iter().enumerate() {
                        let is_current = self.working.gamut.current_mode == p.mode;
                        let ready_hint = if p.mode == GamutMode::Native {
                            "原生还原".to_string()
                        } else if p.m3d_path.is_some() && p.icc_name.is_some() {
                            "3D LUT + ICC 就绪".to_string()
                        } else if p.m3d_path.is_some() {
                            "3D LUT 就绪".to_string()
                        } else if p.icc_name.is_some() {
                            "仅 ICC 配置".to_string()
                        } else {
                            "未检测到配置文件".to_string()
                        };

                        ui.vertical(|ui| {
                            ui.set_min_width(240.0);
                            let btn_text = if is_current {
                                format!("✓ {} [当前]", p.label)
                            } else {
                                p.label.clone()
                            };
                            let resp = ui.add_enabled(
                                !hdr_locked,
                                egui::Button::selectable(is_current, btn_text)
                                    .min_size(egui::vec2(236.0, 30.0)),
                            );
                            if resp.clicked() {
                                match crate::state::execute_gamut_action(
                                    &self.shared,
                                    GamutAction::Set(p.mode),
                                    "色域页面",
                                ) {
                                    Ok(mode) => {
                                        self.working.gamut.current_mode = mode;
                                        self.status = format!("已切换色域：{}", mode.label());
                                        self.refresh_gamut_probe();
                                    }
                                    Err(err) => self.status = err,
                                }
                            }
                            ui.label(
                                egui::RichText::new(format!("{} · {ready_hint}", p.description))
                                    .size(11.5)
                                    .weak(),
                            );
                        });
                        if idx % 2 == 1 {
                            ui.end_row();
                        }
                    }
                });
        });
        ui.add_space(CARD_GAP);

        let mut changed = false;
        card(ui, Some("循环列表与 Fn / 组合键绑定"), |ui| {
            ui.label(egui::RichText::new("参与「循环切换」的色域档位：").strong());
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for &mode in crate::gamut::available_modes() {
                    let mut in_cycle = self.working.gamut.cycle_modes.contains(&mode);
                    if ui.checkbox(&mut in_cycle, mode.label()).changed() {
                        if in_cycle {
                            if !self.working.gamut.cycle_modes.contains(&mode) {
                                self.working.gamut.cycle_modes.push(mode);
                            }
                        } else if self.working.gamut.cycle_modes.len() > 1 {
                            self.working.gamut.cycle_modes.retain(|&m| m != mode);
                        }
                        changed = true;
                    }
                }
            });

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(8.0);

            changed |= ui
                .checkbox(
                    &mut self.working.gamut.hotkey_enabled,
                    "启用全局键盘组合键循环切换色域",
                )
                .changed();

            ui.add_space(4.0);
            ui.add_enabled_ui(self.working.gamut.hotkey_enabled, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("组合键修饰符");
                    for (mod_id, label, _) in catalog::MODIFIERS {
                        let mut on = self
                            .working
                            .gamut
                            .hotkey_modifiers
                            .iter()
                            .any(|v| v.eq_ignore_ascii_case(mod_id));
                        if ui.toggle_value(&mut on, *label).changed() {
                            self.working
                                .gamut
                                .hotkey_modifiers
                                .retain(|v| !v.eq_ignore_ascii_case(mod_id));
                            if on {
                                self.working
                                    .gamut
                                    .hotkey_modifiers
                                    .push((*mod_id).to_string());
                            }
                            changed = true;
                        }
                    }
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("主键");
                    let selected_label = catalog::label_of(&self.working.gamut.hotkey_target);
                    egui::ComboBox::from_id_salt("gamut-hotkey-target")
                        .selected_text(selected_label)
                        .width(180.0)
                        .show_ui(ui, |ui| {
                            for option in catalog::key_options() {
                                let selected = option
                                    .id
                                    .eq_ignore_ascii_case(&self.working.gamut.hotkey_target);
                                if ui.selectable_label(selected, option.label).clicked() {
                                    self.working.gamut.hotkey_target = option.id.to_string();
                                    changed = true;
                                }
                            }
                        });
                });
            });

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("前往 OEM 按键绑定 Fn 热键").clicked() {
                    self.tab = Tab::OemKeys;
                }
                hint(
                    ui,
                    "可在 OEM 按键页中将任意 Fn 键 / 管家键 / 触摸板重按设为「切换色域」。",
                );
            });
        });

        if changed {
            self.mark_dirty();
        }
    }

    fn poll_nfc_worker(&mut self) {
        let Some(rx) = &self.nfc_rx else {
            return;
        };
        if let Ok(msg) = rx.try_recv() {
            self.nfc_busy = false;
            self.nfc_rx = None;
            match msg {
                NfcWorkerMsg::Probe(res) => {
                    self.nfc_op_message = match &res {
                        Ok(s) => format!("设备就绪（CONFIG_1=0x{:02X}）", s.raw_config1),
                        Err(e) => e.clone(),
                    };
                    self.nfc_status = Some(res);
                }
                NfcWorkerMsg::Read(res) => match res {
                    Ok(tag) => {
                        self.nfc_status = tag.session.clone().map(Ok);
                        self.nfc_op_message = if tag.factory_backup_created {
                            format!("{}；已自动创建首次原厂备份", tag.note)
                        } else {
                            tag.note.clone()
                        };
                        self.nfc_tag = Some(tag);
                        self.nfc_backups = Some(crate::nfc::inspect_backups());
                    }
                    Err(e) => {
                        self.nfc_op_message = format!("读取失败：{e}");
                    }
                },
                NfcWorkerMsg::Write(res) => match res {
                    Ok(rep) => {
                        self.nfc_op_message = format!(
                            "写入并回读校验成功（修改 {} 个块，备份：{}）",
                            rep.changed_blocks,
                            rep.backup_path.display()
                        );
                        self.nfc_backups = Some(crate::nfc::inspect_backups());
                        self.start_nfc_read();
                    }
                    Err(e) => {
                        self.nfc_op_message = format!("写入失败：{e}");
                    }
                },
                NfcWorkerMsg::ExportFactory(res, dest) => match res {
                    Ok(bytes) => {
                        self.nfc_op_message = match crate::nfc::export_bin(&dest, &bytes) {
                            Ok(()) => format!("已备份原厂镜像至 {}", dest.display()),
                            Err(e) => e,
                        };
                        self.nfc_backups = Some(crate::nfc::inspect_backups());
                    }
                    Err(e) => {
                        self.nfc_op_message = format!("备份原厂失败：{e}");
                    }
                },
            }
        }
    }

    fn start_nfc_export_factory(&mut self, dest: std::path::PathBuf) {
        if self.nfc_busy {
            return;
        }
        self.nfc_busy = true;
        self.nfc_op_message = "正在准备并导出原厂 NFC 备份 (.bin)...".to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        self.nfc_rx = Some(rx);
        let wake = self.shared.clone();
        std::thread::spawn(move || {
            let res = crate::nfc::ensure_and_load_factory_backup();
            let _ = tx.send(NfcWorkerMsg::ExportFactory(res, dest));
            wake.wake_ui();
        });
    }

    fn start_nfc_probe(&mut self) {
        if self.nfc_busy {
            return;
        }
        self.nfc_busy = true;
        self.nfc_op_message = "正在检测 NTAG5332 设备...".to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        self.nfc_rx = Some(rx);
        let wake = self.shared.clone();
        std::thread::spawn(move || {
            let _ = tx.send(NfcWorkerMsg::Probe(crate::nfc::device_available()));
            wake.wake_ui();
        });
    }

    fn start_nfc_read(&mut self) {
        if self.nfc_busy {
            return;
        }
        self.nfc_busy = true;
        self.nfc_op_message = "正在读取 2044 字节 EEPROM...".to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        self.nfc_rx = Some(rx);
        let wake = self.shared.clone();
        std::thread::spawn(move || {
            let _ = tx.send(NfcWorkerMsg::Read(crate::nfc::read_tag()));
            wake.wake_ui();
        });
    }

    fn start_nfc_write_task<F>(&mut self, status_msg: &str, f: F)
    where
        F: FnOnce() -> Result<crate::nfc::TagWriteReport, String> + Send + 'static,
    {
        if self.nfc_busy {
            return;
        }
        self.nfc_busy = true;
        self.nfc_op_message = status_msg.to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        self.nfc_rx = Some(rx);
        let wake = self.shared.clone();
        std::thread::spawn(move || {
            let _ = tx.send(NfcWorkerMsg::Write(f()));
            wake.wake_ui();
        });
    }

    fn start_nfc_write_bytes(&mut self, bytes: Vec<u8>) {
        self.start_nfc_write_task("正在自动备份并差量写入 NTAG5332...", move || {
            crate::nfc::write_user_eeprom(&bytes)
        });
    }

    fn nfc_tab(&mut self, ui: &mut egui::Ui) {
        self.poll_nfc_worker();
        if self.nfc_busy {
            ui.ctx().request_repaint_after(Duration::from_millis(120));
        }
        if self.nfc_status.is_none() && !self.nfc_busy {
            self.start_nfc_probe();
        }

        page_header(
            ui,
            "NFC 标签 (NTAG5332)",
            "免权限读写内置 NXP NTAG5332 标签，支持备份原厂、写入自定义 NDEF Tag、恢复 .bin 与一键恢复原厂。",
        );

        if self.nfc_backups.is_none() {
            self.nfc_backups = Some(crate::nfc::inspect_backups());
        }
        let backups = self.nfc_backups.clone().unwrap_or_default();

        card(ui, Some("标签连接与备份恢复"), |ui| {
            ui.horizontal(|ui| {
                let ok = matches!(self.nfc_status, Some(Ok(_)));
                status_dot(
                    ui,
                    if self.nfc_busy {
                        egui::Color32::from_rgb(0xD1, 0x74, 0x2B)
                    } else {
                        status_color(ok)
                    },
                    true,
                );
                let label = match &self.nfc_status {
                    Some(Ok(s)) => {
                        if s.sram_mirror_mode {
                            format!(
                                "已连接 NTAG5332（SRAM Mirror 模式 CONFIG_1=0x{:02X}，写入已保护）",
                                s.raw_config1
                            )
                        } else {
                            format!(
                                "已连接 NTAG5332（用户区 2044 B，CONFIG_1=0x{:02X}）",
                                s.raw_config1
                            )
                        }
                    }
                    Some(Err(e)) => format!("未就绪：{e}"),
                    None => "正在探测设备...".to_string(),
                };
                ui.label(egui::RichText::new(label).strong());
            });

            if backups.factory_exists {
                ui.add_space(4.0);
                let preview = backups
                    .factory_records
                    .first()
                    .map(crate::nfc::NdefKind::summary)
                    .unwrap_or_else(|| format!("{} 字节镜像", backups.factory_bytes));
                ui.label(
                    egui::RichText::new(format!("原厂备份已就绪：{preview}"))
                        .size(12.0)
                        .weak(),
                );
            } else {
                ui.add_space(4.0);
                hint(
                    ui,
                    "尚未保存首次原厂备份；点击「读取标签」或「备份原厂 (.bin)」会自动留存。",
                );
            }

            if !self.nfc_op_message.is_empty() {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(&self.nfc_op_message).size(12.0).weak());
            }

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(!self.nfc_busy, |ui| {
                    if ui.button("读取标签").clicked() {
                        self.start_nfc_read();
                    }
                    if ui.button("备份原厂 (.bin)").clicked() {
                        if let Some(dest) = crate::input::pick_bin_file(true) {
                            self.start_nfc_export_factory(dest);
                        }
                    }
                    if ui.button("恢复 .bin").clicked() {
                        if let Some(path) = crate::input::pick_bin_file(false) {
                            self.start_nfc_write_task(
                                "正在从 .bin 恢复写入 NTAG5332...",
                                move || crate::nfc::import_and_write_bin(&path),
                            );
                        }
                    }
                    if ui
                        .add_enabled(backups.factory_exists, egui::Button::new("恢复原厂"))
                        .clicked()
                    {
                        self.start_nfc_write_task("正在恢复首次原厂备份...", || {
                            crate::nfc::restore_factory_backup()
                        });
                    }
                });
            });

            ui.add_space(6.0);
            hint(
                ui,
                "安全边界：仅读写用户区 0x0000..=0x01FE（禁止触碰 0x01FF/配置区）；每次写入前自动备份并回读校验。",
            );
        });
        ui.add_space(CARD_GAP);

        if let Some(ref tag) = self.nfc_tag {
            card(ui, Some("当前标签解析内容"), |ui| {
                if tag.records.is_empty() {
                    hint(ui, "未检测到标准 Type 5 NDEF 记录（可能是空标签或自定义原始数据）。");
                } else {
                    for (idx, rec) in tag.records.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(format!("#{}", idx + 1)).strong());
                            ui.label(rec.summary());
                        });
                    }
                }
                ui.add_space(6.0);
                ui.checkbox(&mut self.nfc_show_hex, "查看前 256 字节十六进制转储");
                if self.nfc_show_hex {
                    let preview_len = tag.raw.len().min(256);
                    let mut hex_lines = String::new();
                    for (row, chunk) in tag.raw[..preview_len].chunks(16).enumerate() {
                        use std::fmt::Write;
                        let _ = write!(hex_lines, "{:04X}: ", row * 16);
                        for b in chunk {
                            let _ = write!(hex_lines, "{b:02X} ");
                        }
                        let _ = write!(hex_lines, " ");
                        for &b in chunk {
                            let ch = if (0x20..=0x7E).contains(&b) {
                                b as char
                            } else {
                                '.'
                            };
                            hex_lines.push(ch);
                        }
                        hex_lines.push('\n');
                    }
                    egui::ScrollArea::vertical()
                        .id_salt("nfc-hex-view")
                        .max_height(150.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut hex_lines.as_str())
                                    .font(egui::TextStyle::Monospace)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                }
            });
            ui.add_space(CARD_GAP);
        }

        card(ui, Some("写入自定义 NDEF 数据"), |ui| {
            ui.horizontal(|ui| {
                ui.label("记录格式");
                ui.radio_value(&mut self.nfc_write_kind, 0, "文本 (NDEF Text)");
                ui.radio_value(&mut self.nfc_write_kind, 1, "网页 / URI (NDEF URI)");
            });
            ui.add_space(8.0);

            if self.nfc_write_kind == 0 {
                ui.horizontal(|ui| {
                    ui.label("语言代码");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.nfc_text_lang)
                            .desired_width(60.0)
                            .hint_text("zh / en"),
                    );
                });
                ui.add_space(4.0);
                ui.label("文本内容（UTF-8）");
                ui.add(
                    egui::TextEdit::multiline(&mut self.nfc_text_body)
                        .desired_width(f32::INFINITY)
                        .desired_rows(3)
                        .hint_text("输入要写入笔记本 NFC 区域的文本或口令..."),
                );
                ui.add_space(8.0);
                ui.add_enabled_ui(!self.nfc_busy, |ui| {
                    if ui.button("备份并写入文本到 NFC").clicked() {
                        match crate::nfc::encode_type5_text(
                            &self.nfc_text_lang,
                            &self.nfc_text_body,
                        ) {
                            Ok(bytes) => self.start_nfc_write_bytes(bytes),
                            Err(e) => self.nfc_op_message = e,
                        }
                    }
                });
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.label("快捷前缀：");
                    for prefix in ["https://", "http://", "tel:", "mailto:"] {
                        if ui.small_button(prefix).clicked() {
                            self.nfc_uri_body = prefix.to_string();
                        }
                    }
                });
                ui.add_space(4.0);
                ui.label("目标链接 / URI");
                ui.add(
                    egui::TextEdit::singleline(&mut self.nfc_uri_body)
                        .desired_width(f32::INFINITY)
                        .hint_text("如 https://github.com/Aragamiz/MP14tools"),
                );
                ui.add_space(8.0);
                ui.add_enabled_ui(!self.nfc_busy, |ui| {
                    if ui.button("备份并写入 URI 到 NFC").clicked() {
                        match crate::nfc::encode_type5_uri(&self.nfc_uri_body) {
                            Ok(bytes) => self.start_nfc_write_bytes(bytes),
                            Err(e) => self.nfc_op_message = e,
                        }
                    }
                });
            }
        });
    }
}

impl eframe::App for SettingsApp {
    /// Runs before every `ui` pass, including while the window is hidden.
    fn logic(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        self.decorate_window(context);
        self.handle_shared_signals(context);

        // Closing the window only hides it: remapping keeps running from the
        // tray. The tray's "退出" entry is the one that really exits.
        if context.input(|input| input.viewport().close_requested())
            && !self.shared.exit_requested.load(Ordering::SeqCst)
        {
            context.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            context.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }

        if let Some(since) = self.dirty_since {
            if since.elapsed() >= SAVE_DEBOUNCE {
                self.save();
            } else {
                context.request_repaint_after(SAVE_DEBOUNCE);
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::left("navigation")
            .exact_size(196.0)
            .resizable(false)
            .show(ui, |ui| self.sidebar(ui));

        egui::CentralPanel::default_margins().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                Tab::Touchpad => self.touchpad_tab(ui),
                Tab::OemKeys => self.oem_keys_tab(ui),
                Tab::Display => self.display_tab(ui),
                Tab::Gamut => self.gamut_tab(ui),
                Tab::Power => self.power_tab(ui),
                Tab::Nfc => self.nfc_tab(ui),
                Tab::Log => self.log_tab(ui),
                Tab::General => self.general_tab(ui),
                Tab::About => self.about_tab(ui),
            });
        });

        self.show_app_picker_window(ui.ctx());

        // The live pressure readout needs a heartbeat, but only while a finger
        // is actually on the touchpad. A touchpad that keeps reporting idle
        // frames with zero pressure must not keep this loop awake, so the test
        // is "pressure above zero", not "a reading exists".
        if self.tab == Tab::Touchpad
            && self.shared.pressure().map(|value| value > 0).unwrap_or(false)
        {
            ui.ctx().request_repaint_after(Duration::from_millis(80));
        }

        // Slow heartbeat keeps display status & live efficiency counts fresh.
        if self.tab == Tab::Display || self.tab == Tab::Power || self.tab == Tab::Gamut {
            ui.ctx().request_repaint_after(Duration::from_secs(2));
        }
    }
}

fn gamut_action_picker(
    ui: &mut egui::Ui,
    id: &str,
    slot: &mut Option<GamutAction>,
    cur: GamutAction,
) -> bool {
    let mut changed = false;
    let label = match cur {
        GamutAction::Cycle => "循环切换已选色域".to_string(),
        GamutAction::Set(m) => format!("固定切换到：{}", m.label()),
    };
    ui.horizontal(|ui| {
        ui.label("色域目标");
        egui::ComboBox::from_id_salt(id)
            .selected_text(label)
            .width(240.0)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(cur == GamutAction::Cycle, "循环切换已选色域")
                    .clicked()
                {
                    *slot = Some(GamutAction::Cycle);
                    changed = true;
                }
                ui.separator();
                for &mode in crate::gamut::available_modes() {
                    let item = GamutAction::Set(mode);
                    if ui
                        .selectable_label(cur == item, format!("{}（{}）", mode.label(), mode.short_badge()))
                        .clicked()
                    {
                        *slot = Some(item);
                        changed = true;
                    }
                }
            });
    });
    ui.add_space(4.0);
    hint(
        ui,
        "触发时自动弹出 OSD 横幅显示切换结果；若当前已开启 HDR，则自动禁止切换并弹窗提示。",
    );
    changed
}

/// Modifier toggles plus a grouped target picker. Returns true when edited.
fn action_editor(ui: &mut egui::Ui, id: &str, action: &mut Action) -> bool {
    let mut changed = false;
    let mut target = action.target.clone();

    ui.horizontal(|ui| {
        ui.label("组合键");
        for (modifier_id, label, _) in catalog::MODIFIERS {
            let mut on = action
                .modifiers
                .iter()
                .any(|value| value.eq_ignore_ascii_case(modifier_id));
            if ui.toggle_value(&mut on, *label).changed() {
                action
                    .modifiers
                    .retain(|value| !value.eq_ignore_ascii_case(modifier_id));
                if on {
                    action.modifiers.push((*modifier_id).to_string());
                }
                changed = true;
            }
        }
    });

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label("目标");
        let selected_text = target
            .as_deref()
            .map(catalog::label_of)
            .unwrap_or_else(|| "未设置".to_string());

        egui::ComboBox::from_id_salt(format!("{id}-target"))
            .selected_text(selected_text)
            .width(240.0)
            .show_ui(ui, |ui| {
                if ui.selectable_label(target.is_none(), "未设置").clicked() {
                    target = None;
                }

                ui.separator();
                ui.label(egui::RichText::new("鼠标").size(12.0).weak());
                for (mouse_id, mouse_label) in catalog::MOUSE_IDS {
                    let selected = is_selected(&target, mouse_id);
                    if ui.selectable_label(selected, *mouse_label).clicked() {
                        target = Some((*mouse_id).to_string());
                    }
                }

                for group in catalog::GROUPS {
                    let options: Vec<_> = catalog::key_options()
                        .iter()
                        .filter(|option| option.group == *group)
                        .collect();
                    if options.is_empty() {
                        continue;
                    }

                    ui.separator();
                    ui.label(egui::RichText::new(*group).size(12.0).weak());
                    egui::Grid::new(format!("{id}-{group}"))
                        .num_columns(6)
                        .spacing(egui::vec2(4.0, 4.0))
                        .show(ui, |ui| {
                            for (position, option) in options.iter().enumerate() {
                                let selected = is_selected(&target, option.id);
                                if ui.selectable_label(selected, option.label).clicked() {
                                    target = Some(option.id.to_string());
                                }
                                if (position + 1) % 6 == 0 {
                                    ui.end_row();
                                }
                            }
                        });
                }
            });
    });

    if target != action.target {
        action.target = target;
        changed = true;
    }

    changed
}

fn is_selected(target: &Option<String>, id: &str) -> bool {
    target
        .as_deref()
        .map(|value| value.eq_ignore_ascii_case(id))
        .unwrap_or(false)
}

/// Description of a slider's scale: the grid the value moves on plus the ticks
/// drawn under it.
///
/// Two very different scales are in use - a pressure threshold is a plain
/// integer, a haptic strength lives on the firmware's own 8-unit grid - so the
/// tick spacing is stated per scale instead of being derived from the step.
#[derive(Clone, Copy)]
struct Scale {
    min: i32,
    max: i32,
    /// Value change per slider step.
    step: i32,
    /// One tick every `tick` units.
    tick: i32,
    /// A full-length tick every `emphasis` units.
    emphasis: i32,
}

impl Scale {
    /// Pressure thresholds: integers, ruled every 25 with a long tick every 100,
    /// so a value can still be read off the scale at a glance.
    fn thresholds(min: i32, max: i32) -> Self {
        Self {
            min,
            max,
            step: 1,
            tick: 25,
            emphasis: 100,
        }
    }

    /// Haptic strengths: the firmware's own grid of 8, long tick every 40.
    fn haptics(min: i32, max: i32) -> Self {
        Self {
            min,
            max,
            step: config::HAPTIC_STRENGTH_STEP as i32,
            tick: config::HAPTIC_STRENGTH_STEP as i32,
            emphasis: 40,
        }
    }
}

/// One pressure threshold: an exact-value box with its own "确定" button, and a
/// full-width slider ruled with ticks.
///
/// Returns true only when the user confirmed the value, so nothing here can leak
/// a half-finished edit into the configuration.
fn threshold_editor(
    ui: &mut egui::Ui,
    id: &str,
    title: &str,
    hint: &str,
    pending: &mut i32,
    applied: i32,
    scale: Scale,
) -> bool {
    let mut value = *pending;

    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(title).strong());
        ui.label(egui::RichText::new(hint).size(12.0).weak());
    });
    ui.add_space(6.0);

    let mut confirmed = false;
    ui.horizontal(|ui| {
        ui.add(
            egui::DragValue::new(&mut value)
                .range(scale.min..=scale.max)
                .speed(1.0),
        );
        ui.add_space(8.0);

        // Only worth pressing when the number differs from what is running.
        let edited = value != applied;
        if ui
            .add_enabled(edited, egui::Button::new("确定"))
            .on_hover_text("把左侧数值写入配置并立即生效")
            .clicked()
        {
            value = config::clamp_threshold(
                value as u16,
                scale.min as u16,
                scale.max as u16,
            ) as i32;
            confirmed = true;
        }

        ui.add_space(10.0);
        if edited {
            ui.label(
                egui::RichText::new(format!("未生效，当前为 {applied}"))
                    .size(12.0)
                    .color(egui::Color32::from_rgb(0xD1, 0x74, 0x2B)),
            );
        } else {
            ui.label(
                egui::RichText::new(format!("已生效：{applied}"))
                    .size(12.0)
                    .weak(),
            );
        }
    });

    ui.add_space(8.0);
    ticked_slider(ui, id, &mut value, scale);

    *pending = value;
    confirmed
}

/// A full-width slider ruled with ticks, so a value can be read off the scale
/// instead of guessed from where the handle happens to sit.
fn ticked_slider(ui: &mut egui::Ui, id: &str, value: &mut i32, scale: Scale) {
    let Scale {
        min,
        max,
        step,
        tick,
        emphasis,
    } = scale;

    ui.push_id(id, |ui| {
        // A taller rail leaves room for the ticks and gives the handle a size
        // that is actually comfortable to hit.
        ui.spacing_mut().interact_size.y = 26.0;
        ui.spacing_mut().slider_width = ui.available_width().max(240.0);

        let response = ui.add(
            egui::Slider::new(value, min..=max)
                .step_by(step as f64)
                .show_value(false),
        );

        // Same geometry egui derives for the rail and the handle, so every tick
        // sits exactly on the value it marks.
        let rect = response.rect;
        let track = rect.x_range().shrink(rect.height() / 2.5);
        let rail_bottom = rect.center().y + ui.spacing().slider_rail_height / 2.0;
        let length = rect.bottom() - rail_bottom;
        let color = ui.visuals().weak_text_color();

        let painter = ui.painter();
        for tick in (min..=max).step_by(tick.max(1) as usize) {
            let ratio = (tick - min) as f32 / (max - min).max(1) as f32;
            let x = egui::lerp(track, ratio);
            // The emphasised ticks carry the readable scale, so the in-between
            // ones only need half the length.
            let height = if emphasis > 0 && tick % emphasis == 0 {
                length
            } else {
                length * 0.5
            };
            painter.line_segment(
                [egui::pos2(x, rail_bottom), egui::pos2(x, rail_bottom + height)],
                egui::Stroke::new(1.0, color),
            );
        }
    });
}

/// Haptic ("vibration") strength of the touchpad.
///
/// Both values go straight to the firmware, so this group deliberately has no
/// "确定" button: the feedback has to be felt to be tuned, and the writer thread
/// collapses a whole drag into one sequence. The scale is the firmware's own -
/// see [`config::MAX_HAPTIC_STRENGTH`] for where 0..=128 and the step come from.
///
/// Returns true when edited.
fn haptics_editor(ui: &mut egui::Ui, haptics: &mut HapticsConfig, shared: &Arc<Shared>) -> bool {
    let mut changed = false;

    ui.label(egui::RichText::new("震动力度（触摸板硬件反馈）").strong());
    ui.label(
        egui::RichText::new(format!(
            "刻度 {}，范围 {}–{}，与触摸板固件一致；出厂值：轻触 {} / 重按 {}。",
            config::HAPTIC_STRENGTH_STEP,
            config::MIN_HAPTIC_STRENGTH,
            config::MAX_HAPTIC_STRENGTH,
            config::DEFAULT_NORMAL_STRENGTH,
            config::DEFAULT_DEEP_PRESS_STRENGTH,
        ))
        .size(12.0)
        .weak(),
    );
    ui.add_space(8.0);

    changed |= ui
        .checkbox(&mut haptics.enabled, "启用震动力度写入")
        .on_hover_text("关闭时不触碰触摸板固件，本工具保持只读")
        .changed();

    if !haptics.enabled {
        return changed;
    }

    ui.add_space(8.0);
    changed |= ui
        .checkbox(&mut haptics.factory_values, "使用出厂值")
        .on_hover_text("勾选后两个力度固定为出厂值，下面的滑条不再生效")
        .changed();

    if haptics.factory_values {
        haptics.normalize();
        return changed;
    }

    let min = config::MIN_HAPTIC_STRENGTH as i32;
    let max = config::MAX_HAPTIC_STRENGTH as i32;
    let scale = Scale::haptics(min, max);

    let mut normal = haptics.normal_strength as i32;
    let mut deep = haptics.deep_press_strength as i32;

    ui.add_space(12.0);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("轻触反馈").strong());
        changed |= ui
            .add(egui::DragValue::new(&mut normal).range(min..=max).speed(1.0))
            .changed();
        ui.label(
            egui::RichText::new("手指落在触摸板上时的反馈强度")
                .size(12.0)
                .weak(),
        );
    });
    ui.add_space(6.0);
    ticked_slider(ui, "haptic-normal", &mut normal, scale);

    ui.add_space(14.0);
    // The deep press is the stronger event, so its feedback never drops below
    // the light one - raising the light value therefore drags it along.
    deep = deep.max(normal);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("重按反馈").strong());
        changed |= ui
            .add(egui::DragValue::new(&mut deep).range(normal..=max).speed(1.0))
            .changed();
        ui.label(
            egui::RichText::new("重按被识别时的反馈强度，不低于轻触")
                .size(12.0)
                .weak(),
        );
    });
    ui.add_space(6.0);
    ticked_slider(
        ui,
        "haptic-deep",
        &mut deep,
        Scale {
            min: normal,
            ..scale
        },
    );

    ui.add_space(12.0);
    status_row(
        ui,
        "震动写入",
        shared
            .haptics_ready
            .load(std::sync::atomic::Ordering::SeqCst),
    );

    if shared.haptics_conflict() {
        ui.label(
            egui::RichText::new(
                "⚠ 触摸板已不再响应本工具的写入（可能被其他程序接管）。\
                 已暂停写入，保留当前硬件设置。",
            )
            .size(12.0)
            .color(egui::Color32::from_rgb(0xD1, 0x74, 0x2B)),
        );
    }

    let status = shared.haptics_status();
    if !status.is_empty() {
        ui.label(egui::RichText::new(status).size(12.0).weak());
    }

    if normal != haptics.normal_strength as i32 || deep != haptics.deep_press_strength as i32 {
        haptics.normal_strength = normal as u16;
        haptics.deep_press_strength = deep as u16;
        haptics.normalize();
        changed = true;
    }

    changed
}

fn pressure_readout(ui: &mut egui::Ui, shared: &Arc<Shared>) {
    let reading = shared.pressure();
    let (light, deep) = shared
        .config
        .read()
        .map(|config| {
            (
                config.touchpad.light_press_threshold as i32,
                config.touchpad.deep_press_threshold as i32,
            )
        })
        .unwrap_or((125, 500));

    ui.horizontal(|ui| {
        ui.label("当前压力");
        match reading {
            Some(pressure) => {
                ui.label(
                    egui::RichText::new(pressure.to_string())
                        .strong()
                        .color(if pressure >= deep {
                            egui::Color32::from_rgb(0x2E, 0x9E, 0x5B)
                        } else {
                            egui::Color32::from_gray(160)
                        }),
                );
                ui.label(
                    egui::RichText::new(format!("（轻按 {light} / 重按 {deep}）"))
                        .size(12.0)
                        .weak(),
                );

                // Shows the configured thresholds doing their job: the pressure
                // has to pass the light one before a press is tracked at all.
                let (state, color) = if pressure >= deep {
                    ("重按已触发", egui::Color32::from_rgb(0x2E, 0x9E, 0x5B))
                } else if pressure >= light {
                    ("轻按已触发", egui::Color32::from_rgb(0x1F, 0x6F, 0xEB))
                } else {
                    ("未达轻按阈值", egui::Color32::from_gray(150))
                };
                ui.label(egui::RichText::new(state).size(12.0).color(color));
            }
            None => {
                ui.label(egui::RichText::new("—").weak());
                ui.label(
                    egui::RichText::new("手指按住触摸板即可看到读数")
                        .size(12.0)
                        .weak(),
                );
            }
        }
    });

    // Only drawn while a finger is down: an always-present bar would keep the
    // widget animating (and the window repainting) for nothing.
    if let Some(pressure) = reading {
        let span = (deep as f32 * 1.2).max(1.0);
        let response = ui.add(
            egui::ProgressBar::new((pressure.max(0) as f32 / span).clamp(0.0, 1.0))
                .desired_width(ui.available_width().min(420.0))
                .desired_height(8.0),
        );

        // Mark where both thresholds sit on the bar.
        let rect = response.rect;
        for (threshold, color) in [
            (light as f32, egui::Color32::from_rgb(0x1F, 0x6F, 0xEB)),
            (deep as f32, egui::Color32::from_rgb(0x2E, 0x9E, 0x5B)),
        ] {
            let position = (threshold / span).clamp(0.0, 1.0);
            let x = egui::lerp(rect.x_range(), position);
            ui.painter().line_segment(
                [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                egui::Stroke::new(1.5, color),
            );
        }
    }
}

/// Vertical gap between two cards on a page.
const CARD_GAP: f32 = 12.0;

/// Page title plus a one-line description, like the Windows 11 settings pages.
fn page_header(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(egui::RichText::new(title).size(21.0).strong());
    ui.add_space(3.0);
    ui.label(egui::RichText::new(subtitle).size(12.5).weak());
    ui.add_space(14.0);
}

/// Secondary text under a control.
fn hint(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(12.0).weak());
}

/// A hint that has to be read: warnings and conflicts.
fn hint_warn(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .size(12.0)
            .color(egui::Color32::from_rgb(0xD1, 0x74, 0x2B)),
    );
}

/// Card background and border for the current theme.
fn card_colors(ui: &egui::Ui) -> (egui::Color32, egui::Color32) {
    if ui.visuals().dark_mode {
        (
            egui::Color32::from_rgb(0x2A, 0x2A, 0x2A),
            egui::Color32::from_rgb(0x3C, 0x3C, 0x3C),
        )
    } else {
        (
            egui::Color32::WHITE,
            egui::Color32::from_rgb(0xE4, 0xE4, 0xE4),
        )
    }
}

/// The frame every card (and every grouped box on the other pages) is drawn in.
fn group_frame(ui: &egui::Ui) -> egui::Frame {
    let (fill, stroke) = card_colors(ui);
    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, stroke))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::same(14))
}

/// A grouped box that fills the page width - the plain pages' equivalent of
/// [`card`], for the boxes that have no title of their own.
fn group<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    group_frame(ui)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// One settings card: a rounded panel that visually groups related controls.
fn card<R>(
    ui: &mut egui::Ui,
    title: Option<&str>,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    group_frame(ui)
        .show(ui, |ui| {
            // Cards fill the page width instead of shrinking to their content.
            ui.set_min_width(ui.available_width());
            if let Some(title) = title {
                ui.label(egui::RichText::new(title).strong().size(14.0));
                ui.add_space(5.0);
            }
            add(ui)
        })
        .inner
}
/// One row of the profile grid: the state's name on the left, the internal
/// panel's refresh-rate and HDR pickers on the right.
fn profile_row(
    ui: &mut egui::Ui,
    name: &str,
    tooltip: &str,
    profile: &mut crate::config::Profile,
    changed: &mut bool,
) {
    ui.vertical(|ui| {
        ui.set_min_width(76.0);
        ui.add_space(4.0);
        ui.label(egui::RichText::new(name).strong().size(12.5))
            .on_hover_text(tooltip);
        ui.add_space(4.0);
    });

    ui.horizontal(|ui| {
        for (value, label) in [(0u32, "不动"), (60, "60 Hz"), (120, "120 Hz")] {
            let selected = profile.refresh == value;
            if ui.selectable_label(selected, label).clicked() && !selected {
                profile.refresh = value;
                *changed = true;
            }
        }
    });

    ui.horizontal(|ui| {
        for (value, label) in [(None, "不动"), (Some(true), "开"), (Some(false), "关")] {
            let selected = profile.hdr == value;
            if ui.selectable_label(selected, label).clicked() && !selected {
                profile.hdr = value;
                *changed = true;
            }
        }
    });

    ui.end_row();
}

/// Left-aligned two-line selectable item for the OEM key list.
fn oem_key_item(ui: &mut egui::Ui, selected: bool, title: &str, summary: &str) -> egui::Response {
    let width = (ui.available_width() - 4.0).max(120.0);
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(width, 46.0), egui::Sense::click());

    if ui.is_rect_visible(rect) {
        let radius = egui::CornerRadius::same(6);
        let visuals = ui.style().interact_selectable(&response, selected);
        if selected {
            ui.painter()
                .rect_filled(rect, radius, ui.visuals().selection.bg_fill);
            let bar = egui::Rect::from_center_size(
                rect.left_center() + egui::vec2(4.0, 0.0),
                egui::vec2(3.0, 22.0),
            );
            ui.painter()
                .rect_filled(bar, egui::CornerRadius::same(2), egui::Color32::WHITE);
        } else if response.hovered() {
            ui.painter()
                .rect_filled(rect, radius, visuals.weak_bg_fill);
        }

        let title_color = if selected {
            egui::Color32::WHITE
        } else {
            ui.visuals().text_color()
        };
        let summary_color = if selected {
            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 215)
        } else {
            ui.visuals().weak_text_color()
        };

        let clipped = ui.painter().with_clip_rect(rect.shrink2(egui::vec2(10.0, 0.0)));
        let text_left = rect.left() + 12.0;
        clipped.text(
            egui::pos2(text_left, rect.top() + 7.0),
            egui::Align2::LEFT_TOP,
            title,
            egui::FontId::proportional(13.0),
            title_color,
        );
        clipped.text(
            egui::pos2(text_left, rect.top() + 25.0),
            egui::Align2::LEFT_TOP,
            summary,
            egui::FontId::proportional(11.5),
            summary_color,
        );
    }

    response
}

/// One left-aligned, full-width navigation row, Windows 11 style.
fn nav_item(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 34.0),
        egui::Sense::click(),
    );

    if ui.is_rect_visible(rect) {
        let radius = egui::CornerRadius::same(6);
        let visuals = ui.style().interact_selectable(&response, selected);
        if selected {
            ui.painter()
                .rect_filled(rect, radius, ui.visuals().selection.bg_fill);
        } else if response.hovered() {
            ui.painter()
                .rect_filled(rect, radius, visuals.weak_bg_fill);
        }

        if selected {
            // Windows 11's little accent pill on the active entry.
            let bar = egui::Rect::from_center_size(
                rect.left_center() + egui::vec2(4.0, 0.0),
                egui::vec2(3.0, 16.0),
            );
            ui.painter()
                .rect_filled(bar, egui::CornerRadius::same(2), egui::Color32::WHITE);
        }

        let color = if selected {
            egui::Color32::WHITE
        } else {
            ui.visuals().text_color()
        };
        ui.painter().text(
            rect.left_center() + egui::vec2(14.0, 0.0),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(13.0),
            color,
        );
    }

    response
}

/// Green when `ok`, muted red when not; shared by every status indicator.
fn status_color(ok: bool) -> egui::Color32 {
    if ok {
        egui::Color32::from_rgb(0x2E, 0x9E, 0x5B)
    } else {
        egui::Color32::from_rgb(0xB0, 0x50, 0x50)
    }
}

/// A small painted dot. Drawn instead of typed as "●" so it lines up with the
/// text whatever font the CJK fallback picked.
fn status_dot(ui: &mut egui::Ui, color: egui::Color32, filled: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 14.0), egui::Sense::hover());
    let center = rect.center();
    if filled {
        ui.painter().circle_filled(center, 4.0, color);
    } else {
        ui.painter()
            .circle_stroke(center, 3.5, egui::Stroke::new(1.5, color));
    }
}

fn status_row(ui: &mut egui::Ui, label: &str, ok: bool) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        status_dot(ui, status_color(ok), ok);
        ui.label(egui::RichText::new(label).size(12.5));
    });
}

fn open_in_explorer(path: &str) {
    let operation = w!("open");
    let file = crate::win::wide(path);
    unsafe {
        let _ = windows::Win32::UI::Shell::ShellExecuteW(
            None,
            operation,
            PCWSTR(file.as_ptr()),
            None,
            None,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        );
    }
}

/// Ask for a directory with the shell's own folder picker.
///
/// `None` when the user cancels or the shell refuses, so a failed pick can never
/// clear a path that already worked.
fn pick_folder() -> Option<String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        SHBrowseForFolderW, SHGetPathFromIDListW, BIF_EDITBOX, BIF_NEWDIALOGSTYLE,
        BIF_RETURNONLYFSDIRS, BROWSEINFOW,
    };

    let title = crate::win::wide("选择文件夹");
    let mut display_name = [0u16; 260];

    let browse = BROWSEINFOW {
        hwndOwner: windows::Win32::Foundation::HWND(std::ptr::null_mut()),
        pidlRoot: std::ptr::null_mut(),
        pszDisplayName: windows::core::PWSTR(display_name.as_mut_ptr()),
        lpszTitle: PCWSTR(title.as_ptr()),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_EDITBOX,
        lpfn: None,
        lParam: windows::Win32::Foundation::LPARAM(0),
        iImage: 0,
    };

    unsafe {
        let list = SHBrowseForFolderW(&browse);
        if list.is_null() {
            return None;
        }

        let mut buffer = [0u16; 260];
        let ok = SHGetPathFromIDListW(list, &mut buffer).as_bool();
        // The shell allocated the item id list with the task allocator.
        CoTaskMemFree(Some(list as *const core::ffi::c_void));

        if !ok {
            return None;
        }
        let path = crate::win::from_wide(&buffer);
        (!path.is_empty()).then_some(path)
    }
}

unsafe fn apply_dwm(
    window: windows::Win32::Foundation::HWND,
    attribute: DWMWINDOWATTRIBUTE,
    value: &impl Sized,
) {
    let _ = DwmSetWindowAttribute(
        window,
        attribute,
        value as *const _ as *const core::ffi::c_void,
        std::mem::size_of_val(value) as u32,
    );
}

/// Windows' own light/dark preference for apps.
fn system_uses_light_theme() -> bool {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    };

    unsafe {
        let mut key = HKEY::default();
        let path = crate::win::wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            None,
            KEY_QUERY_VALUE,
            &mut key,
        ) != windows::Win32::Foundation::ERROR_SUCCESS
        {
            return false;
        }

        let name = crate::win::wide("AppsUseLightTheme");
        let mut value = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            None,
            Some(&mut value as *mut u32 as *mut u8),
            Some(&mut size),
        );
        let _ = RegCloseKey(key);

        status == windows::Win32::Foundation::ERROR_SUCCESS && value != 0
    }
}

/// Prefer Segoe UI for Latin text and Microsoft YaHei for CJK, matching what the
/// rest of Windows 11 looks like. Falls back silently when neither is present.
fn install_fonts(context: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut installed = Vec::new();

    for (key, path, cjk) in [
        ("segoe", r"C:\Windows\Fonts\segoeui.ttf", false),
        ("cjk", r"C:\Windows\Fonts\msyh.ttc", true),
        ("cjk", r"C:\Windows\Fonts\Deng.ttf", true),
        ("cjk", r"C:\Windows\Fonts\simhei.ttf", true),
    ] {
        if fonts.font_data.contains_key(key) {
            continue;
        }

        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        // Font collections need the right face index, and the face must actually
        // contain CJK glyphs or every Chinese label would render as boxes.
        let index = match pick_face(&bytes, cjk) {
            Some(index) => index,
            None => continue,
        };

        let mut data = egui::FontData::from_owned(bytes);
        data.index = index;
        fonts.font_data.insert(key.to_string(), Arc::new(data));
        installed.push(key);
    }

    if installed.is_empty() {
        return;
    }

    let proportional = fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default();
    for key in installed.iter().rev() {
        proportional.insert(0, (*key).to_string());
    }

    context.set_fonts(fonts);
}

/// Face index inside a font file that covers the requested script.
fn pick_face(bytes: &[u8], needs_cjk: bool) -> Option<u32> {
    for index in 0..4u32 {
        let Ok(face) = ttf_parser::Face::parse(bytes, index) else {
            continue;
        };
        if !needs_cjk || face.glyph_index('按').is_some() {
            return Some(index);
        }
    }
    None
}

fn apply_visuals(context: &egui::Context, dark: bool) {
    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    // Slightly softer background than egui's default, so the white/dark cards
    // read as cards instead of blending into the page.
    let window = if dark {
        egui::Color32::from_rgb(0x1E, 0x1E, 0x1E)
    } else {
        egui::Color32::from_rgb(0xF2, 0xF4, 0xF8)
    };
    visuals.panel_fill = window;
    visuals.window_fill = window;
    visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(6);
    visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(6);
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(6);
    visuals.widgets.active.corner_radius = egui::CornerRadius::same(6);
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(
        1.0,
        if dark {
            egui::Color32::from_rgb(0x3A, 0x3A, 0x3A)
        } else {
            egui::Color32::from_rgb(0xD9, 0xDD, 0xE3)
        },
    );
    visuals.selection.bg_fill = egui::Color32::from_rgb(0x1F, 0x6F, 0xEB);
    // Selected widgets draw their text with this stroke; the light theme's
    // default is a dark navy that all but disappears on the blue fill.
    visuals.selection.stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    // The unfilled part of a slider stays visible as a rail, Windows style.
    visuals.slider_trailing_fill = true;
    // Hints and secondary text, readable instead of washed out - the default
    // alpha-derived grey was too faint on both backgrounds.
    visuals.weak_text_color = Some(if dark {
        egui::Color32::from_gray(176)
    } else {
        egui::Color32::from_gray(92)
    });
    // No outlines on hover/press: Windows 11 feedback is the fill change, and
    // an outline around a selected pill reads as a rendering artefact.
    visuals.widgets.hovered.bg_stroke = egui::Stroke::NONE;
    visuals.widgets.active.bg_stroke = egui::Stroke::NONE;
    // Checked boxes: a visible box with a bright tick, instead of a dark glyph
    // on a same-tone box.
    if dark {
        visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(0x35, 0x35, 0x35);
        visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.5, egui::Color32::from_rgb(0xE8, 0xE8, 0xE8));
    } else {
        visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.5, egui::Color32::from_rgb(0x2B, 0x2B, 0x2B));
    }

    context.set_visuals(visuals);

    // Same spacing on either theme; the visuals above only cover whichever
    // theme is in use.
    context.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 7.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.interact_size.y = 24.0;
        style.spacing.slider_width = 240.0;
    });
}

/// Run the settings window. Blocks until the window closes.
pub fn run(shared: Arc<Shared>) -> eframe::Result<()> {
    // The very same icon the tray uses: Windows takes the window icon for the
    // title bar, the taskbar button and Alt-Tab, so all three agree by
    // construction.
    let icon = egui::IconData {
        rgba: crate::icon::rgba(64),
        width: 64,
        height: 64,
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(WINDOW_TITLE)
            .with_icon(icon)
            .with_inner_size([920.0, 660.0])
            .with_min_inner_size([780.0, 540.0]),
        ..Default::default()
    };

    eframe::run_native(
        WINDOW_TITLE,
        options,
        Box::new(move |context| Ok(Box::new(SettingsApp::new(context, shared)))),
    )
}
