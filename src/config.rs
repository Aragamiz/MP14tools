//! Persistent configuration.
//!
//! Stored as JSON at `%LOCALAPPDATA%\MP14Tools\config.json`. Every struct is
//! `#[serde(default)]` so a partially written or older file still loads.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::PathBuf;

/// Available display color gamut / calibration presets.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum GamutMode {
    #[default]
    ProP3,
    Srgb,
    CinemaP3,
    Native,
    Ebook,
    Coding,
}

impl GamutMode {
    pub fn label(self) -> &'static str {
        match self {
            GamutMode::ProP3 => "专业原色 (P3 校准)",
            GamutMode::Srgb => "网页/办公 (sRGB)",
            GamutMode::CinemaP3 => "影视 (P3-D65)",
            GamutMode::Native => "鲜艳 (Native 原生)",
            GamutMode::Ebook => "电子书模式",
            GamutMode::Coding => "编程模式",
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self {
            GamutMode::ProP3 => "P3 校准 · 推荐日常色彩",
            GamutMode::Srgb => "sRGB-D65 · 网页/办公标准色域",
            GamutMode::CinemaP3 => "DCI-P3 D65 · 影视观影",
            GamutMode::Native => "广色域原生直出 · 无 LUT 裁切",
            GamutMode::Ebook => "仿纸质护眼黑白灰阶",
            GamutMode::Coding => "代码阅读低蓝光调校",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            GamutMode::ProP3 => "对应电脑管家「专业原色（推荐）」，加载 P3_Cali.m3d 与 D65P3 ICC",
            GamutMode::Srgb => "对应电脑管家「网页/办公（sRGB-D65）」，加载 SRGB_Cali.m3d 与 sRGB ICC",
            GamutMode::CinemaP3 => "对应电脑管家「影视（P3-D65）」，加载 D65_P3_Cali.m3d 与 D65P3 ICC",
            GamutMode::Native => "对应电脑管家「鲜艳（Native）」，重置硬件 3D LUT 为原生直出",
            GamutMode::Ebook => "对应电脑管家「电子书模式」，加载面板专属 EBOOK_*.m3d",
            GamutMode::Coding => "对应电脑管家「编程模式」，加载 Coding.m3d",
        }
    }
}

/// Internal gamut command that can be bound to OEM keys, touchpad presses, or hotkeys.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(tag = "op", content = "mode", rename_all = "snake_case")]
pub enum GamutAction {
    Cycle,
    Set(GamutMode),
}

impl Default for GamutAction {
    fn default() -> Self {
        Self::Cycle
    }
}

/// Color gamut configuration & global hotkey settings.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct GamutConfig {
    /// Last active gamut mode applied by MP14Tools.
    pub current_mode: GamutMode,
    /// Ordered modes stepped through when `GamutAction::Cycle` or the global hotkey fires.
    pub cycle_modes: Vec<GamutMode>,
    /// Enable the global keyboard shortcut for cycling color gamut (`WM_HOTKEY`).
    pub hotkey_enabled: bool,
    /// Modifier names from [`crate::catalog::MODIFIERS`] (e.g. `["Ctrl", "Alt"]`).
    pub hotkey_modifiers: Vec<String>,
    /// Target key id from [`crate::catalog::key_options`] (e.g. `"KeyG"`).
    pub hotkey_target: String,
}

impl Default for GamutConfig {
    fn default() -> Self {
        Self {
            current_mode: GamutMode::ProP3,
            cycle_modes: vec![
                GamutMode::ProP3,
                GamutMode::Srgb,
                GamutMode::CinemaP3,
                GamutMode::Native,
            ],
            hotkey_enabled: false,
            hotkey_modifiers: vec!["Ctrl".to_string(), "Alt".to_string()],
            hotkey_target: "KeyG".to_string(),
        }
    }
}

impl GamutConfig {
    pub fn normalize(&mut self) {
        if self.cycle_modes.is_empty() {
            self.cycle_modes = vec![
                GamutMode::ProP3,
                GamutMode::Srgb,
                GamutMode::CinemaP3,
                GamutMode::Native,
            ];
        }
        if self.hotkey_target.trim().is_empty() {
            self.hotkey_target = "KeyG".to_string();
        }
    }
}

/// What to send when a trigger fires: zero or more modifiers plus one target.
///
/// `target` is an id from [`crate::catalog`] - either a keyboard key (`"KeyA"`,
/// `"F5"`, `"VolumeUp"`) or a mouse button (`"MouseMiddle"`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Action {
    pub modifiers: Vec<String>,
    pub target: Option<String>,
    /// Optional program to launch: `.exe` path, URI (`ms-settings:`), or UWP
    /// AppUserModelId (`shell:AppsFolder\...`). Takes priority when non-empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<String>,
    /// Optional arguments passed when launching an `.exe`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_args: Option<String>,
    /// Optional color gamut action (`Cycle` or specific `GamutMode`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gamut: Option<GamutAction>,
}

impl Action {
    /// True when no key/mouse target, program launch, or gamut action is configured.
    pub fn is_unset(&self) -> bool {
        let has_launch = self
            .launch
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        self.target.is_none() && !has_launch && self.gamut.is_none()
    }

    pub fn is_launch(&self) -> bool {
        self.launch
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    }
}

/// Lightest pressure that can count as an intentional press.
pub const MIN_LIGHT_PRESS_THRESHOLD: u16 = 1;
/// Upper limit of the light-press threshold.
pub const MAX_LIGHT_PRESS_THRESHOLD: u16 = 500;
/// Upper limit of the deep-press threshold.
pub const MAX_DEEP_PRESS_THRESHOLD: u16 = 1000;
/// Factory light-press threshold of the reference machine.
pub const FACTORY_LIGHT_PRESS_THRESHOLD: u16 = 125;
/// Factory deep-press threshold of the reference machine.
pub const FACTORY_DEEP_PRESS_THRESHOLD: u16 = 500;

/// Clamp a pressure threshold into `min..=max`.
///
/// The thresholds are plain integers: the pressure in the HID report is an
/// integer, and rounding the user's number onto a fixed grid only made the typed
/// value disagree with what the touchpad actually reported.
pub fn clamp_threshold(value: u16, min: u16, max: u16) -> u16 {
    value.clamp(min, max)
}

/// Touchpad deep-press ("remap") settings.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct TouchpadConfig {
    pub enabled: bool,
    /// Keep both thresholds at the values the touchpad ships with, ignoring the
    /// two fields below. A switch rather than a one-off button: it has to stay
    /// true across restarts to be worth anything.
    pub factory_values: bool,
    /// Pressure at which a touch counts as an intentional press (raw HID units).
    /// Below it nothing is tracked at all, so lowering it makes the pad react to
    /// a softer touch.
    pub light_press_threshold: u16,
    /// Pressure that must be reached, and held for two frames, to fire.
    pub deep_press_threshold: u16,
    pub action: Action,
}

impl Default for TouchpadConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            factory_values: false,
            light_press_threshold: FACTORY_LIGHT_PRESS_THRESHOLD,
            deep_press_threshold: FACTORY_DEEP_PRESS_THRESHOLD,
            action: Action::default(),
        }
    }
}

impl TouchpadConfig {
    /// Clamp both thresholds into the supported range, keep the deep one above
    /// the light one, and honour the factory-value switch.
    pub fn normalize(&mut self) {
        if self.factory_values {
            self.light_press_threshold = FACTORY_LIGHT_PRESS_THRESHOLD;
            self.deep_press_threshold = FACTORY_DEEP_PRESS_THRESHOLD;
            return;
        }

        let light = clamp_threshold(
            self.light_press_threshold,
            MIN_LIGHT_PRESS_THRESHOLD,
            MAX_LIGHT_PRESS_THRESHOLD,
        );
        // One unit, not one grid step: a deep press at the same pressure as the
        // light one would fire on every touch.
        let deep = clamp_threshold(
            self.deep_press_threshold,
            light + 1,
            MAX_DEEP_PRESS_THRESHOLD,
        );

        self.light_press_threshold = light;
        self.deep_press_threshold = deep;
    }
}

/// Lowest haptic strength the firmware accepts.
///
/// The scale is not invented here: the touchpad takes each strength as a single
/// byte of the private HID payload, the vendor's own settings application caps
/// both values at 128, and every value it ever writes - 0, 56, 80, 104, 128 - is
/// a multiple of 8. That gives the window and the step below directly.
pub const MIN_HAPTIC_STRENGTH: u16 = 0;
/// Highest haptic strength the firmware accepts.
pub const MAX_HAPTIC_STRENGTH: u16 = 128;
/// Step of the strength slider, chosen so every documented value sits on a tick.
pub const HAPTIC_STRENGTH_STEP: u16 = 8;
/// Factory strength of the light ("normal") feedback - the value the touchpad
/// ships with, and therefore also the default here.
pub const DEFAULT_NORMAL_STRENGTH: u16 = 80;
/// Factory strength of the deep-press feedback.
pub const DEFAULT_DEEP_PRESS_STRENGTH: u16 = 104;

/// Snap a haptic strength onto [`HAPTIC_STRENGTH_STEP`] and clamp it.
pub fn snap_strength(value: u16) -> u16 {
    let step = HAPTIC_STRENGTH_STEP as u32;
    let snapped = (value as u32 + step / 2) / step * step;
    (snapped as u16).clamp(MIN_HAPTIC_STRENGTH, MAX_HAPTIC_STRENGTH)
}

/// Touchpad haptic ("vibration") strength.
///
/// The touchpad has a second, vendor-private HID collection that accepts the two
/// strengths the firmware uses: one for ordinary feedback, one for the deep
/// press. Writing to it is opt-in - until [`HapticsConfig::enabled`] is set the
/// tool stays exactly as read-only as it was before, and both values keep the
/// factory defaults, so switching the feature on changes nothing by itself.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct HapticsConfig {
    /// Allow writing the two strengths to the touchpad firmware.
    pub enabled: bool,
    /// Keep both strengths at the values the touchpad leaves the factory with.
    pub factory_values: bool,
    /// Strength of the light feedback (raw firmware units).
    pub normal_strength: u16,
    /// Strength of the deep-press feedback (raw firmware units).
    pub deep_press_strength: u16,
    /// Substring of the HID interface path that selects the private collection.
    /// Lower case, matched case-insensitively. Only needed when a machine exposes
    /// the touchpad under a different name; the log lists what it did find.
    pub device_marker: String,
}

impl Default for HapticsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            factory_values: true,
            normal_strength: DEFAULT_NORMAL_STRENGTH,
            deep_press_strength: DEFAULT_DEEP_PRESS_STRENGTH,
            device_marker: "hid#bltp7853&col05".to_string(),
        }
    }
}

impl HapticsConfig {
    /// Snap both strengths onto the step grid and inside the firmware window,
    /// keep the deep-press feedback at least as strong as the light one, and
    /// honour the factory-value switch.
    pub fn normalize(&mut self) {
        if self.factory_values {
            self.normal_strength = DEFAULT_NORMAL_STRENGTH;
            self.deep_press_strength = DEFAULT_DEEP_PRESS_STRENGTH;
        }

        let normal = snap_strength(self.normal_strength);
        let deep = snap_strength(self.deep_press_strength).max(normal);

        self.normal_strength = normal;
        self.deep_press_strength = deep;

        if self.device_marker.trim().is_empty() {
            self.device_marker = HapticsConfig::default().device_marker;
        }
    }
}

/// Log output options.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct LogConfig {
    /// Show a console window with the log while the tool runs.
    pub console: bool,
    /// Where the log file goes. Empty means [`data_dir`].
    pub directory: String,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            console: false,
            directory: String::new(),
        }
    }
}

impl LogConfig {
    /// Directory the log actually goes to, with the default filled in.
    pub fn resolved_directory(&self) -> PathBuf {
        let trimmed = self.directory.trim();
        if trimmed.is_empty() {
            data_dir()
        } else {
            PathBuf::from(trimmed)
        }
    }
}

/// What to do when the machine switches to battery power.
/// The two modes the built-in panel is offered at.
pub const INTERNAL_RATES: [u32; 2] = [60, 120];

/// Snap a hand-edited value onto the two rates the panel is offered at.
pub fn nearest_internal_rate(value: u32) -> u32 {
    if value <= INTERNAL_RATES[0] + 30 {
        INTERNAL_RATES[0]
    } else {
        INTERNAL_RATES[1]
    }
}

/// One power profile for the built-in panel, plus an optional command to run
/// on entry.
///
/// External monitors are never modified by automatic profile switching; only
/// their live status is surfaced in the UI / notices.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Profile {
    /// Target refresh rate of the built-in panel, snapped to the rates the
    /// panel is offered at (60 or 120). `0` leaves the refresh rate alone.
    pub refresh: u32,
    /// HDR state to enforce on the built-in panel: `Some(true)` turns it on,
    /// `Some(false)` turns it off, `None` leaves HDR alone in this profile.
    pub hdr: Option<bool>,
    /// Optional command run on entering the profile, without a console window.
    ///
    /// This is the escape hatch for everything a no-admin tool cannot do
    /// itself, e.g. switching a Windows power scheme through a pre-created
    /// scheduled task: `schtasks /run /tn MP14Tools-EcoOn`.
    pub command: String,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            refresh: INTERNAL_RATES[0],
            hdr: Some(false),
            command: String::new(),
        }
    }
}

impl Profile {
    pub fn normalize(&mut self) {
        if self.refresh != 0 {
            self.refresh = nearest_internal_rate(self.refresh);
        }
        self.command = self.command.trim().to_string();
    }
}

/// Which switch decides between the three profiles.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProfileMode {
    /// Battery saver is the switch: saver on -> `eco`, otherwise `high` while
    /// plugged in and `medium` on battery (see
    /// [`ProfilesConfig::high_only_on_ac`]).
    #[default]
    BatterySaver,
    /// The power source is the switch: AC -> `high`, battery -> `eco` while
    /// battery saver is on, otherwise `medium`.
    AcDc,
}

/// How the unified display policy acts when a profile change requires
/// switching the internal panel's refresh rate or HDR.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProfileSwitchAction {
    /// Immediately switch the internal panel's refresh rate / HDR and show OSD.
    #[default]
    Direct,
    /// Pop up an interactive notification with 60/120 Hz and HDR buttons
    /// (internal panel only; external monitors are shown as read-only status).
    Notify,
}

fn default_true() -> bool {
    true
}

/// Refresh-rate / HDR profiles for the built-in panel, and how transitions are applied.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct ProfilesConfig {
    /// Master switch for automatic display switching.
    pub enabled: bool,
    pub mode: ProfileMode,
    /// Direct switch or interactive popup notification.
    pub action: ProfileSwitchAction,
    /// Plugged in, battery saver off: 120 Hz and HDR on by default.
    pub high: Profile,
    /// On battery, battery saver off: 60 Hz and HDR off by default.
    pub medium: Profile,
    /// Battery saver on: 60 Hz, HDR off, and whatever `command` does.
    pub eco: Profile,
    /// Only enter `high` while plugged in. Guards against running 120 Hz + HDR
    /// on battery just because battery saver happens to be off.
    pub high_only_on_ac: bool,
    /// Also treat Xiaomi EC power-saving performance mode (`0x0A` 续航省电 via
    /// `HID_EVENT20` `01-16-0A`) as Battery Saver for display profile selection.
    #[serde(default = "default_true")]
    pub include_xiaomi_ec_saver: bool,
    /// When [`Self::include_xiaomi_ec_saver`] is enabled, also treat Xiaomi EC
    /// Silent mode (`0x02` 静谧) as Battery Saver.
    #[serde(default)]
    pub xiaomi_ec_silent_as_saver: bool,
    /// How often the power source and the battery-saver flag are polled.
    /// `GetSystemPowerStatus` reads a handful of bytes, so a short interval is
    /// cheap; power broadcasts also wake the thread immediately.
    pub poll_ms: u64,
}

impl Default for ProfilesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: ProfileMode::BatterySaver,
            action: ProfileSwitchAction::Direct,
            high: Profile {
                refresh: INTERNAL_RATES[1],
                hdr: Some(true),
                command: String::new(),
            },
            medium: Profile::default(),
            eco: Profile::default(),
            high_only_on_ac: true,
            include_xiaomi_ec_saver: true,
            xiaomi_ec_silent_as_saver: false,
            poll_ms: 2000,
        }
    }
}

impl ProfilesConfig {
    pub fn normalize(&mut self) {
        self.high.normalize();
        self.medium.normalize();
        self.eco.normalize();
        self.poll_ms = self.poll_ms.clamp(500, 60000);
    }

    /// Combine Windows Battery Saver with optional Xiaomi EC power-saving detection.
    pub fn effective_saver(&self, win_saver: bool, xm_perf_mode: u8) -> bool {
        win_saver
            || (self.include_xiaomi_ec_saver
                && crate::state::is_xiaomi_ec_saver(xm_perf_mode, self.xiaomi_ec_silent_as_saver))
    }

    /// The profile for the current state, with its name for the log and the UI.
    ///
    /// Only ever called with a state the machine actually reported: when the
    /// power source is unknown the profile thread skips instead of guessing,
    /// exactly like the original battery policy does.
    pub fn select(&self, on_ac: bool, saver_on: bool) -> (&Profile, &'static str) {
        match self.mode {
            ProfileMode::AcDc => {
                if on_ac {
                    (&self.high, "high")
                } else if saver_on {
                    (&self.eco, "eco")
                } else {
                    (&self.medium, "medium")
                }
            }
            ProfileMode::BatterySaver => {
                if saver_on {
                    (&self.eco, "eco")
                } else if on_ac || !self.high_only_on_ac {
                    (&self.high, "high")
                } else {
                    (&self.medium, "medium")
                }
            }
        }
    }
}

/// One OEM/vendor hotkey, identified by a HID report prefix from WMI.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct OemKey {
    /// Shown in the settings window.
    pub name: String,
    pub enabled: bool,
    /// Hex prefix matched against the `EventDetail` byte array, e.g. `"01-28-01"`.
    pub report_hex: String,
    /// Only fire while the key is held (`Active == true`), not on release.
    pub press_only: bool,
    pub action: Action,
}

impl Default for OemKey {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            report_hex: String::new(),
            press_only: true,
            action: Action::default(),
        }
    }
}

impl OemKey {
    /// Normalised (upper case, separator-free) hex prefix used for matching.
    pub fn normalized_prefix(&self) -> String {
        normalize_hex(&self.report_hex)
    }
}

/// Strip `-`, spaces and case so `"01-28-01"` and `"012801"` compare equal.
pub fn normalize_hex(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_hexdigit())
        .map(|character| character.to_ascii_uppercase())
        .collect()
}

/// Target CPU core tier for hybrid Intel/AMD processors (e.g. Panther Lake
/// 4P + 8E + 4LPE).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CoreGroup {
    P,
    E,
    #[default]
    Lpe,
    PE,
    ELpe,
}

/// Soft preference (`SetProcessDefaultCpuSets`) vs hard pinning
/// (`SetProcessAffinityMask`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CoreBindMode {
    #[default]
    Prefer,
    Pin,
}

/// Per-application core scheduling rule, optionally covering all descendant
/// child processes in its process tree.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct CoreRule {
    pub enabled: bool,
    /// Executable name (case-insensitive, `.exe` optional).
    pub process: String,
    pub cores: CoreGroup,
    pub mode: CoreBindMode,
    /// Apply the same rule recursively to all child processes spawned by this app.
    pub include_children: bool,
}

impl Default for CoreRule {
    fn default() -> Self {
        Self {
            enabled: true,
            process: String::new(),
            cores: CoreGroup::Lpe,
            mode: CoreBindMode::Prefer,
            include_children: true,
        }
    }
}

/// Background-process efficiency mode: Windows 11's "Efficiency Mode"
/// (EcoQoS) applied to whatever is not in the foreground, plus optional
/// per-process P/E/LPE core scheduling rules.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct EfficiencyConfig {
    /// Master switch for the unified efficiency & core scheduling engine.
    pub enabled: bool,
    /// Enable automatic Windows 11 Efficiency Mode (EcoQoS) for background
    /// windowed processes.
    pub eco_qos_enabled: bool,
    /// Only run efficiency & core scheduling while the machine is on battery.
    pub only_on_battery: bool,
    /// Also set `SetProcessDefaultCpuSets` to LPE cores for every background
    /// windowed process throttled by EcoQoS (restored when returning to foreground).
    pub prefer_lpe_for_background: bool,
    /// Coexisting conditions for `prefer_lpe_for_background`. When all are
    /// false, LPE preference is always active while enabled.
    pub lpe_on_battery: bool,
    pub lpe_on_battery_saver: bool,
    /// Also treat Xiaomi EC power-saving mode (`0x0A` 续航省电) as Battery Saver
    /// when evaluating `lpe_on_battery_saver`.
    #[serde(default = "default_true")]
    pub include_xiaomi_ec_saver: bool,
    /// When [`Self::include_xiaomi_ec_saver`] is enabled, also treat Xiaomi EC
    /// Silent mode (`0x02` 静谧) as Battery Saver.
    #[serde(default)]
    pub xiaomi_ec_silent_as_saver: bool,
    /// Dual-mode condition: unplugged (on battery) AND in power-saving mode
    /// (Windows Battery Saver OR Xiaomi EC Battery/Silent mode).
    pub lpe_on_dc_power_saving: bool,
    pub lpe_on_battery_below: bool,
    /// Battery percentage threshold used when `lpe_on_battery_below` is true.
    pub lpe_battery_threshold: u8,
    /// When multiple LPE conditions are checked: `false` = any checked condition
    /// triggers (OR), `true` = all checked conditions must hold (AND).
    pub lpe_match_all: bool,
    /// Process names that are never touched (case-insensitive, ".exe"
    /// optional).
    pub ignore: Vec<String>,
    /// How often foreground/background state is re-checked.
    pub interval_ms: u32,
    /// Per-process (and process-tree) P/E/LPE core preference or hard affinity rules.
    #[serde(default)]
    pub core_rules: Vec<CoreRule>,
}

impl Default for EfficiencyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            eco_qos_enabled: true,
            only_on_battery: false,
            prefer_lpe_for_background: false,
            lpe_on_battery: false,
            lpe_on_battery_saver: false,
            include_xiaomi_ec_saver: true,
            xiaomi_ec_silent_as_saver: false,
            lpe_on_dc_power_saving: false,
            lpe_on_battery_below: false,
            lpe_battery_threshold: 50,
            lpe_match_all: false,
            ignore: Vec::new(),
            interval_ms: 2000,
            core_rules: Vec::new(),
        }
    }
}

impl EfficiencyConfig {
    pub fn normalize(&mut self) {
        self.interval_ms = self.interval_ms.clamp(1000, 30_000);
        self.lpe_battery_threshold = self.lpe_battery_threshold.clamp(5, 100);
        self.ignore = self
            .ignore
            .iter()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .collect();
        for rule in &mut self.core_rules {
            rule.process = rule.process.trim().to_string();
        }
    }
}

/// Animation style for the on-screen display banner.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum OsdAnimation {
    /// Smooth fade-in and fade-out.
    #[default]
    Fade,
    /// Slide up from the bottom while fading in, then slide down while fading out.
    SlideFade,
    /// Appear and disappear immediately with no transition.
    Instant,
}

/// On-screen display preferences.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct OsdConfig {
    pub enabled: bool,
    /// How long the banner stays visible before hiding/fading (ms).
    pub duration_ms: u32,
    /// Peak opacity in percent (20–100).
    pub opacity_percent: u8,
    /// Transition animation style.
    pub animation: OsdAnimation,
}

impl Default for OsdConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            duration_ms: OSD_HOLD_DEFAULT_MS,
            opacity_percent: 85,
            animation: OsdAnimation::Fade,
        }
    }
}

/// Time the banner stays visible before fading out.
pub const OSD_HOLD_DEFAULT_MS: u32 = 2_000;
/// Shortest and longest hold time allowed.
pub const OSD_HOLD_RANGE: (u32, u32) = (300, 15_000);
pub const OSD_OPACITY_RANGE: (u8, u8) = (20, 100);

impl OsdConfig {
    pub fn normalize(&mut self) {
        self.duration_ms = self
            .duration_ms
            .clamp(OSD_HOLD_RANGE.0, OSD_HOLD_RANGE.1);
        self.opacity_percent = self
            .opacity_percent
            .clamp(OSD_OPACITY_RANGE.0, OSD_OPACITY_RANGE.1);
    }
}

/// Official Xiaomi OSD (`OSDUtility.exe`) takeover settings.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct OemOsdConfig {
    /// Automatically stop `OSDUtility.exe` when detected running (uses the
    /// one-time elevated scheduled task so no UAC prompt appears afterward).
    pub auto_stop_official: bool,
    /// Show MP14Tools' built-in status OSD for Xiaomi hardware status keys
    /// (Caps Lock, Fn Lock, Mic Mute, Keyboard Backlight, Fn+K) while official
    /// `OSDUtility.exe` is stopped.
    pub builtin_status_osd: bool,
}

impl Default for OemOsdConfig {
    fn default() -> Self {
        Self {
            auto_stop_official: false,
            builtin_status_osd: true,
        }
    }
}

/// Root configuration object.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    /// Log output options (console window and log file location).
    pub log: LogConfig,
    pub start_with_windows: bool,
    pub show_tray_icon: bool,
    pub auto_check_updates: bool,
    pub osd: OsdConfig,
    /// Official Xiaomi OSD takeover & built-in status OSD settings.
    pub oem_osd: OemOsdConfig,
    /// Efficiency mode for background processes.
    pub efficiency: EfficiencyConfig,
    pub touchpad: TouchpadConfig,
    pub haptics: HapticsConfig,
    /// Refresh-rate / HDR profiles for the built-in panel.
    pub profiles: ProfilesConfig,
    /// Color gamut switching & global shortcut configuration.
    pub gamut: GamutConfig,
    pub oem_keys: Vec<OemKey>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: 1,
            log: LogConfig::default(),
            start_with_windows: false,
            show_tray_icon: true,
            auto_check_updates: true,
            osd: OsdConfig::default(),
            oem_osd: OemOsdConfig::default(),
            efficiency: EfficiencyConfig::default(),
            touchpad: TouchpadConfig::default(),
            haptics: HapticsConfig::default(),
            profiles: ProfilesConfig::default(),
            gamut: GamutConfig::default(),
            oem_keys: default_oem_keys(),
        }
    }
}

impl Config {
    /// Bring a freshly loaded configuration into the supported range.
    ///
    /// Runs after every load - from disk at startup and from the file watcher -
    /// so a hand-edited file can never push a threshold out of bounds.
    pub fn normalize(&mut self) {
        self.osd.normalize();
        self.efficiency.normalize();
        self.touchpad.normalize();
        self.haptics.normalize();
        self.profiles.normalize();
        self.gamut.normalize();
        for key in &mut self.oem_keys {
            if let Some(short) = legacy_overlong_oem_prefix(&key.report_hex) {
                key.report_hex = short.to_string();
            }
        }
    }
}

/// The two options that have to be known before the first log line, read with a
/// minimal schema instead of a full [`Config`] parse.
///
/// They cannot wait for the normal load: the console must exist before the first
/// `println!` (the standard handles are cached on first use), and the log file is
/// opened on the first line written.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct StartupPreview {
    log: LogConfig,
}

impl StartupPreview {
    pub fn console(&self) -> bool {
        self.log.console
    }

    pub fn log_directory(&self) -> PathBuf {
        self.log.resolved_directory()
    }
}

/// Read [`StartupPreview`] from the configuration file, falling back to defaults.
pub fn startup_preview() -> StartupPreview {
    fs::read_to_string(config_path())
        .ok()
        .and_then(|text| serde_json::from_str::<StartupPreview>(&text).ok())
        .unwrap_or_default()
}

/// Vendor hotkeys of the reference machine (Xiaomi Book Pro 14 2026).
///
/// These report prefixes match `HID_EVENT20` events. They are only a starting
/// point - any OEM key can be added by copying a line and editing `report_hex`
/// (a prefix, so `"01-2B"` matches every report starting with those bytes).
fn default_oem_keys() -> Vec<OemKey> {
    fn key(name: &str, report_hex: &str) -> OemKey {
        OemKey {
            name: name.to_string(),
            enabled: true,
            report_hex: report_hex.to_string(),
            press_only: true,
            action: Action::default(),
        }
    }

    vec![
        key("PC Manager", "01-25-01"),
        key("XiaoAi", "01-23-01"),
        key("Settings", "01-1B"),
        key("Projection", "01-01"),
        key("Performance mode (Fn+K)", "01-28-01"),
        key("Fn Lock", "01-07"),
        key("Caps Lock", "01-09"),
        key("Microphone mute (on)", "01-21-00"),
        key("Microphone unmute", "01-21-01"),
        key("Keyboard backlight", "01-05"),
    ]
}

/// Earlier releases padded some default OEM prefixes with 31 `00` bytes (33-34
/// bytes total), which fails to prefix-match 32-byte hardware HID reports.
fn legacy_overlong_oem_prefix(report_hex: &str) -> Option<&'static str> {
    const LEGACY_31_ZEROS: &str =
        "00000000000000000000000000000000000000000000000000000000000000";
    let norm = normalize_hex(report_hex);
    for short in ["012501", "012301", "011B", "0101", "012100", "012101"] {
        if norm.len() == short.len() + LEGACY_31_ZEROS.len()
            && norm.starts_with(short)
            && norm[short.len()..] == *LEGACY_31_ZEROS
        {
            return Some(match short {
                "012501" => "01-25-01",
                "012301" => "01-23-01",
                "011B" => "01-1B",
                "0101" => "01-01",
                "012100" => "01-21-00",
                "012101" => "01-21-01",
                _ => unreachable!(),
            });
        }
    }
    None
}

/// `%LOCALAPPDATA%\MP14Tools`
pub fn data_dir() -> PathBuf {
    local_app_data().join("MP14Tools")
}

/// Directory used before the tool was renamed from MeowBox Lite.
fn legacy_data_dir() -> PathBuf {
    local_app_data().join("MeowBoxLite")
}

fn local_app_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

/// Take over the configuration written by the pre-rename build, once.
///
/// The data directory changed together with the product name, so without this
/// the first start after the rename would look like a fresh install and the user
/// would silently lose their mappings.
pub fn adopt_legacy_config() {
    let legacy = legacy_data_dir().join("config.json");
    if config_path().exists() || !legacy.exists() {
        return;
    }

    if fs::create_dir_all(data_dir()).is_err() {
        return;
    }

    match fs::copy(&legacy, config_path()) {
        Ok(_) => crate::log::line(&format!(
            "configuration adopted from {}",
            legacy.display()
        )),
        Err(error) => crate::log::line(&format!("could not adopt the old configuration: {error}")),
    }
}

/// Read the configuration, falling back to defaults on any error.
///
/// The offending file is left untouched so the user can fix it by hand.
pub fn load() -> Config {
    let mut config = match fs::read_to_string(config_path()) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
            crate::log::line(&format!("config parse failed, using defaults: {error}"));
            Config::default()
        }),
        Err(_) => Config::default(),
    };

    config.normalize();
    config
}

/// Write the configuration, creating the data directory when needed.
pub fn save(config: &Config) -> io::Result<()> {
    let text = serde_json::to_string_pretty(config)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    write_text(&config_path(), &text)
}

/// Replace `path` with `text` in one step.
///
/// The text lands in a sibling temporary file first and is then moved over the
/// destination, so a concurrent reader (the config watcher, the settings
/// window) never observes a half-written document, and a crash mid-write
/// cannot truncate the previous file.
pub fn write_text(path: &std::path::Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, text)?;
    fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normalized(json: &str) -> Config {
        let mut config: Config = serde_json::from_str(json).expect("valid configuration");
        config.normalize();
        config
    }

    #[test]
    fn empty_and_partial_files_fall_back_to_defaults() {
        let empty = normalized("{}");
        let defaults = Config::default();
        assert_eq!(empty.profiles, defaults.profiles);
        assert_eq!(empty.efficiency, defaults.efficiency);
        assert_eq!(empty.oem_keys.len(), defaults.oem_keys.len());

        // An older file that only knows a few fields keeps them and gains the rest.
        let partial = normalized(r#"{ "touchpad": { "deep_press_threshold": 300 } }"#);
        assert_eq!(partial.touchpad.deep_press_threshold, 300);
        assert_eq!(partial.touchpad.light_press_threshold, FACTORY_LIGHT_PRESS_THRESHOLD);
        assert!(partial.profiles.enabled);
    }

    #[test]
    fn defaults_survive_a_save_and_load_round_trip() {
        let text = serde_json::to_string_pretty(&Config::default()).unwrap();
        let loaded = normalized(&text);
        let defaults = Config::default();
        assert_eq!(loaded.profiles, defaults.profiles);
        assert_eq!(loaded.haptics, defaults.haptics);
        assert_eq!(loaded.efficiency, defaults.efficiency);
    }

    #[test]
    fn touchpad_thresholds_are_clamped_and_ordered() {
        let mut touchpad = TouchpadConfig {
            light_press_threshold: 0,
            deep_press_threshold: 5000,
            ..TouchpadConfig::default()
        };
        touchpad.normalize();
        assert_eq!(touchpad.light_press_threshold, MIN_LIGHT_PRESS_THRESHOLD);
        assert_eq!(touchpad.deep_press_threshold, MAX_DEEP_PRESS_THRESHOLD);

        // The deep press always ends up strictly above the light one.
        let mut touchpad = TouchpadConfig {
            light_press_threshold: 400,
            deep_press_threshold: 200,
            ..TouchpadConfig::default()
        };
        touchpad.normalize();
        assert_eq!(touchpad.deep_press_threshold, 401);

        let mut touchpad = TouchpadConfig {
            factory_values: true,
            light_press_threshold: 7,
            deep_press_threshold: 8,
            ..TouchpadConfig::default()
        };
        touchpad.normalize();
        assert_eq!(touchpad.light_press_threshold, FACTORY_LIGHT_PRESS_THRESHOLD);
        assert_eq!(touchpad.deep_press_threshold, FACTORY_DEEP_PRESS_THRESHOLD);
    }

    #[test]
    fn haptic_strengths_snap_to_the_firmware_grid() {
        assert_eq!(snap_strength(0), 0);
        assert_eq!(snap_strength(3), 0);
        assert_eq!(snap_strength(4), 8);
        assert_eq!(snap_strength(83), 80);
        assert_eq!(snap_strength(500), MAX_HAPTIC_STRENGTH);

        let mut haptics = HapticsConfig {
            factory_values: false,
            normal_strength: 100,
            deep_press_strength: 20,
            device_marker: "  ".to_string(),
            ..HapticsConfig::default()
        };
        haptics.normalize();
        assert_eq!(haptics.normal_strength, 104);
        assert_eq!(haptics.deep_press_strength, 104);
        assert_eq!(haptics.device_marker, HapticsConfig::default().device_marker);
    }

    #[test]
    fn refresh_rates_snap_to_the_panel_modes() {
        assert_eq!(nearest_internal_rate(48), 60);
        assert_eq!(nearest_internal_rate(90), 60);
        assert_eq!(nearest_internal_rate(91), 120);
        assert_eq!(nearest_internal_rate(165), 120);

        let mut profile = Profile {
            refresh: 0,
            command: "  schtasks /run /tn MP14Tools-EcoOn  ".to_string(),
            ..Profile::default()
        };
        profile.normalize();
        // 0 means "leave the refresh rate alone" and must not be snapped to 60.
        assert_eq!(profile.refresh, 0);
        assert_eq!(profile.command, "schtasks /run /tn MP14Tools-EcoOn");
    }

    #[test]
    fn battery_saver_mode_selects_profiles() {
        let profiles = ProfilesConfig::default();
        assert_eq!(profiles.select(true, false).1, "high");
        assert_eq!(profiles.select(false, false).1, "medium");
        assert_eq!(profiles.select(true, true).1, "eco");
        assert_eq!(profiles.select(false, true).1, "eco");

        assert!(profiles.effective_saver(false, 0x0A));
        assert!(!profiles.effective_saver(false, 0x02));
        assert!(!profiles.effective_saver(false, 0x09));

        let profiles = ProfilesConfig {
            high_only_on_ac: false,
            xiaomi_ec_silent_as_saver: true,
            ..ProfilesConfig::default()
        };
        assert_eq!(profiles.select(false, false).1, "high");
        assert!(profiles.effective_saver(false, 0x02));

        let disabled_ec = ProfilesConfig {
            include_xiaomi_ec_saver: false,
            xiaomi_ec_silent_as_saver: true,
            ..ProfilesConfig::default()
        };
        assert!(!disabled_ec.effective_saver(false, 0x0A));
        assert!(!disabled_ec.effective_saver(false, 0x02));
        assert!(disabled_ec.effective_saver(true, 0x00));
    }

    #[test]
    fn ac_dc_mode_selects_profiles() {
        let profiles = ProfilesConfig {
            mode: ProfileMode::AcDc,
            ..ProfilesConfig::default()
        };
        // On AC the saver flag does not matter.
        assert_eq!(profiles.select(true, true).1, "high");
        assert_eq!(profiles.select(false, false).1, "medium");
        assert_eq!(profiles.select(false, true).1, "eco");
    }

    #[test]
    fn hand_edited_values_are_clamped() {
        let config = normalized(
            r#"{
                "osd": { "duration_ms": 0 },
                "efficiency": { "interval_ms": 10, "ignore": [" chrome.exe ", "", "  "] },
                "profiles": { "poll_ms": 1, "high": { "refresh": 144 } }
            }"#,
        );
        assert_eq!(config.osd.duration_ms, OSD_HOLD_RANGE.0);
        assert_eq!(config.efficiency.interval_ms, 1000);
        assert!(config.efficiency.eco_qos_enabled);
        assert_eq!(config.efficiency.ignore, vec!["chrome.exe".to_string()]);
        assert_eq!(config.profiles.poll_ms, 500);
        assert_eq!(config.profiles.high.refresh, 120);
    }

    #[test]
    fn enum_values_use_their_documented_spelling() {
        let config = normalized(
            r#"{
                "profiles": { "mode": "ac_dc", "action": "notify" },
                "efficiency": { "eco_qos_enabled": false }
            }"#,
        );
        assert_eq!(config.profiles.mode, ProfileMode::AcDc);
        assert_eq!(config.profiles.action, ProfileSwitchAction::Notify);
        assert!(!config.efficiency.eco_qos_enabled);
    }

    #[test]
    fn oem_prefixes_ignore_case_and_separators() {
        assert_eq!(normalize_hex("01-28-0a"), "01280A");
        assert_eq!(normalize_hex(" 01 28 0A "), "01280A");
        let key = OemKey {
            report_hex: "01-2b".to_string(),
            ..OemKey::default()
        };
        assert_eq!(key.normalized_prefix(), "012B");
    }

    #[test]
    fn legacy_overlong_oem_prefixes_are_trimmed_on_normalize() {
        let config = normalized(
            r#"{
                "oem_keys": [
                    { "name": "XiaoAi", "report_hex": "01-23-01-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00" },
                    { "name": "Settings", "report_hex": "01-1B-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00-00" }
                ]
            }"#,
        );
        assert_eq!(config.oem_keys[0].report_hex, "01-23-01");
        assert_eq!(config.oem_keys[1].report_hex, "01-1B");
    }
}
