//! Display color gamut switching (Intel IGCL 3D LUT + Windows WCS/ICC profile).
//!
//! Works entirely without administrator privileges:
//! - Reads hardware 3D LUT calibration files (`.m3d`) from Xiaomi PC Manager /
//!   MiService if present and applies them via `ControlLib.dll` (`ctlPixelTransformationSetConfig`).
//! - Also switches the per-user Windows Color System default SDR ICC profile via
//!   `mscms.dll` (`WcsSetDefaultColorProfile`).
//! - Blocks switching whenever internal display HDR is active (`hdr下失效`).

use std::ffi::c_void;
use std::fs;
use std::mem::{size_of, zeroed};
use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Foundation::FreeLibrary;
use windows::Win32::Graphics::Gdi::{EnumDisplayDevicesW, DISPLAY_DEVICEW};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::config::GamutMode;

/// Internal panel color gamut option discovered on this machine.
#[derive(Clone, Debug)]
pub struct GamutProfileInfo {
    pub mode: GamutMode,
    pub label: String,
    pub description: String,
    pub icc_name: Option<String>,
    pub m3d_path: Option<PathBuf>,
}

/// Live gamut status of the internal display.
#[derive(Clone, Debug, Default)]
pub struct GamutStatus {
    pub internal_found: bool,
    pub panel_hw_id: String,
    pub hdr_enabled: bool,
    pub active_icc: String,
    pub igcl_3dlut_supported: bool,
}

#[derive(Clone, Debug)]
struct InternalMonitorInfo {
    panel_hw_id: String,
    device_key: String,
}

pub fn available_modes() -> &'static [GamutMode] {
    &[
        GamutMode::ProP3,
        GamutMode::Srgb,
        GamutMode::CinemaP3,
        GamutMode::Native,
        GamutMode::Ebook,
        GamutMode::Coding,
    ]
}

/// Inspect live HDR state, panel HW ID, current per-user ICC profile and IGCL capability.
pub fn probe_status() -> GamutStatus {
    let mut status = GamutStatus::default();
    let displays = crate::display::list();
    if let Some(internal) = displays.iter().find(|d| d.internal) {
        status.internal_found = true;
        status.hdr_enabled = internal.hdr_enabled;
    }

    if let Some(mon) = find_internal_monitor() {
        status.panel_hw_id = mon.panel_hw_id;
        if let Some(icc) = wcs_get_default_icc(&mon.device_key) {
            status.active_icc = icc;
        }
    }

    if !status.hdr_enabled {
        status.igcl_3dlut_supported = probe_igcl_active_supports_3dlut().unwrap_or(false);
    }

    status
}

/// Resolve descriptions, ICC profile names and `.m3d` paths for all gamut modes.
pub fn discover_profiles(panel_hw_id: &str) -> Vec<GamutProfileInfo> {
    available_modes()
        .iter()
        .map(|&mode| {
            let m3d_path = find_m3d_for_mode(mode, panel_hw_id);
            let icc_name = find_icc_for_mode(mode);
            GamutProfileInfo {
                mode,
                label: mode.label().to_string(),
                description: mode.description().to_string(),
                icc_name,
                m3d_path,
            }
        })
        .collect()
}

/// Switch the internal display color gamut unless HDR is currently active.
pub fn apply_gamut(mode: GamutMode) -> Result<String, String> {
    // Always verify live HDR state before touching LUT or ICC profiles.
    crate::display::invalidate();
    let displays = crate::display::list();
    let internal = displays
        .iter()
        .find(|d| d.internal)
        .ok_or_else(|| "未检测到内置显示器".to_string())?;

    if internal.hdr_enabled {
        return Err("HDR 已开启，色域切换在 HDR 下不可用（请先关闭 HDR）".to_string());
    }

    let mon = find_internal_monitor();
    let hw_id = mon
        .as_ref()
        .map(|m| m.panel_hw_id.as_str())
        .unwrap_or("EDO4503");

    let m3d_path = find_m3d_for_mode(mode, hw_id);
    let icc_name = find_icc_for_mode(mode);

    let mut applied_parts = Vec::new();
    let mut warnings = Vec::new();

    // 1. Hardware 3D LUT via Intel IGCL (restore default for Native, custom LUT otherwise).
    match mode {
        GamutMode::Native => match igcl_restore_default_lut() {
            Ok(true) => applied_parts.push("3D LUT 已重置为原生"),
            Ok(false) => {}
            Err(err) => warnings.push(format!("IGCL: {err}")),
        },
        _ => {
            if let Some(ref path) = m3d_path {
                match parse_m3d_file(path).and_then(|lut| igcl_set_custom_3dlut(&lut)) {
                    Ok(()) => applied_parts.push("已加载硬件 3D LUT"),
                    Err(err) => warnings.push(format!("3D LUT 未生效({err})")),
                }
            }
        }
    }

    // 2. Windows per-user WCS/ICC default SDR profile via mscms.dll.
    if let (Some(ref m), Some(ref icc)) = (&mon, &icc_name) {
        match wcs_set_default_icc(&m.device_key, icc) {
            Ok(()) => applied_parts.push("已更新 ICC 色彩配置"),
            Err(err) => warnings.push(format!("ICC: {err}")),
        }
    }

    if applied_parts.is_empty() {
        return Err(if warnings.is_empty() {
            format!("未找到 {} 对应的 LUT 或 ICC 配置文件", mode.label())
        } else {
            warnings.join("；")
        });
    }

    let detail = if warnings.is_empty() {
        applied_parts.join(" + ")
    } else {
        format!("{}（{}）", applied_parts.join(" + "), warnings.join("; "))
    };
    crate::log::line(&format!("gamut: switched to {} ({detail})", mode.label()));
    Ok(detail)
}

/// Advance to the next enabled/main gamut mode in cycle order.
pub fn next_cycle_mode(current: GamutMode, cycle_list: &[GamutMode]) -> GamutMode {
    let list: &[GamutMode] = if cycle_list.is_empty() {
        &[GamutMode::ProP3, GamutMode::Srgb, GamutMode::CinemaP3, GamutMode::Native]
    } else {
        cycle_list
    };
    match list.iter().position(|&m| m == current) {
        Some(idx) => list[(idx + 1) % list.len()],
        None => list[0],
    }
}

fn m3d_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    dirs.push(PathBuf::from(
        r"C:\ProgramData\Timi Personal Computing\MiService\icc",
    ));

    if let Ok(entries) = fs::read_dir(r"C:\Program Files\MI\XiaomiPCManager") {
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("modules").join("svrc").join("icc"))
            .filter(|p| p.is_dir())
            .collect();
        versions.sort();
        versions.reverse();
        dirs.extend(versions);
    }

    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("MP14Tools").join("icc"));
    }
    dirs
}

fn find_m3d_for_mode(mode: GamutMode, panel_hw_id: &str) -> Option<PathBuf> {
    let candidates: Vec<String> = match mode {
        GamutMode::Native => return None,
        GamutMode::ProP3 => vec![
            "P3_Cali.m3d".into(),
            format!("Protect00_SDR_{panel_hw_id}.m3d"),
        ],
        GamutMode::Srgb => vec![
            "SRGB_Cali.m3d".into(),
            format!("Protect01_SDR_{panel_hw_id}.m3d"),
        ],
        GamutMode::CinemaP3 => vec![
            "D65_P3_Cali.m3d".into(),
            format!("Protect99_SDR_{panel_hw_id}.m3d"),
        ],
        GamutMode::Ebook => {
            let mut v = Vec::new();
            if !panel_hw_id.is_empty() {
                v.push(format!("EBOOK_{panel_hw_id}.m3d"));
                v.push(format!("AMD_EBOOK_{panel_hw_id}.m3d"));
            }
            v.push("EBOOK_EDO4503.m3d".into());
            v
        }
        GamutMode::Coding => vec!["Coding.m3d".into(), "AMD_Coding.m3d".into()],
    };

    let dirs = m3d_search_dirs();
    for name in candidates {
        for dir in &dirs {
            let p = dir.join(&name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn find_icc_for_mode(mode: GamutMode) -> Option<String> {
    let spool = Path::new(r"C:\Windows\System32\spool\drivers\color");
    let candidates: &[&str] = match mode {
        GamutMode::Srgb => &["xiaomi_sRGB_base.icc", "sRGB Color Space Profile.icm"],
        GamutMode::ProP3
        | GamutMode::CinemaP3
        | GamutMode::Native
        | GamutMode::Ebook
        | GamutMode::Coding => &["xiaomi_D65P3_base.icc", "sRGB Color Space Profile.icm"],
    };
    for name in candidates {
        if spool.join(name).is_file() {
            return Some((*name).to_string());
        }
    }
    None
}

fn parse_m3d_str(content: &str, label: &str) -> Result<Vec<CtlPixtx3dLutSample>, String> {
    let mut samples = Vec::with_capacity(4913);
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim_start_matches('\u{FEFF}').trim();
        if trimmed.is_empty() {
            continue;
        }
        if idx == 0 && (trimmed.starts_with("XIAOMI") || trimmed.starts_with('#')) {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let (Some(r), Some(g), Some(b)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let rf: f64 = r.parse().map_err(|_| format!("{label} 格式无效"))?;
        let gf: f64 = g.parse().map_err(|_| format!("{label} 格式无效"))?;
        let bf: f64 = b.parse().map_err(|_| format!("{label} 格式无效"))?;
        samples.push(CtlPixtx3dLutSample {
            red: rf.clamp(0.0, 1.0),
            green: gf.clamp(0.0, 1.0),
            blue: bf.clamp(0.0, 1.0),
        });
    }
    if samples.len() != 17 * 17 * 17 {
        return Err(format!(
            "{label} 采样点数为 {}，预期 4913",
            samples.len()
        ));
    }
    Ok(samples)
}

/// Parse a Xiaomi 17x17x17 `.m3d` file (with optional UTF-8 BOM and `XIAOMI 3DLUT ...` header)
/// into 4913 RGB double triplets.
fn parse_m3d_file(path: &Path) -> Result<Vec<CtlPixtx3dLutSample>, String> {
    let content =
        fs::read_to_string(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
    parse_m3d_str(&content, &path.display().to_string())
}

// ============================================================================
// Internal monitor discovery + mscms.dll WCS per-user ICC switching
// ============================================================================

fn find_internal_monitor() -> Option<InternalMonitorInfo> {
    const DISPLAY_DEVICE_ACTIVE: u32 = 0x0000_0001;
    let mut adapter_idx = 0u32;
    loop {
        let mut adapter: DISPLAY_DEVICEW = unsafe { zeroed() };
        adapter.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        if !unsafe { EnumDisplayDevicesW(None, adapter_idx, &mut adapter, 0) }.as_bool() {
            break;
        }
        adapter_idx += 1;
        if (adapter.StateFlags.0 & DISPLAY_DEVICE_ACTIVE) == 0 {
            continue;
        }

        let mut mon_idx = 0u32;
        loop {
            let mut mon: DISPLAY_DEVICEW = unsafe { zeroed() };
            mon.cb = size_of::<DISPLAY_DEVICEW>() as u32;
            if !unsafe {
                EnumDisplayDevicesW(
                    PCWSTR(adapter.DeviceName.as_ptr()),
                    mon_idx,
                    &mut mon,
                    0,
                )
            }
            .as_bool()
            {
                break;
            }
            mon_idx += 1;
            if (mon.StateFlags.0 & DISPLAY_DEVICE_ACTIVE) == 0 {
                continue;
            }
            let dev_key = utf16_z(&mon.DeviceKey);
            let dev_id = utf16_z(&mon.DeviceID);
            let hw_id = extract_panel_hw_id(&dev_id).unwrap_or_default();
            if !dev_key.is_empty() {
                return Some(InternalMonitorInfo {
                    panel_hw_id: hw_id,
                    device_key: dev_key,
                });
            }
        }
    }
    None
}

fn extract_panel_hw_id(device_id: &str) -> Option<String> {
    // Expected form: `MONITOR\EDO4503\{4d36e96e-...}\0003`
    let mut parts = device_id.split('\\');
    let _prefix = parts.next()?;
    let hw = parts.next()?.trim();
    if hw.is_empty() {
        None
    } else {
        Some(hw.to_string())
    }
}

fn utf16_z(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

type FnWcsGetDefault = unsafe extern "system" fn(
    scope: u32,
    device_name: *const u16,
    profile_type: u32,
    sub_type: u32,
    profile_id: u32,
    cb_profile_name: u32,
    profile_name: *mut u16,
) -> i32;

type FnWcsSetDefault = unsafe extern "system" fn(
    scope: u32,
    device_name: *const u16,
    profile_type: u32,
    sub_type: u32,
    profile_id: u32,
    profile_name: *const u16,
) -> i32;

type FnWcsAssociate =
    unsafe extern "system" fn(scope: u32, profile_name: *const u16, device_name: *const u16) -> i32;

const WCS_SCOPE_CURRENT_USER: u32 = 1;
const CPT_ICC: u32 = 0;
const CPST_STANDARD_DISPLAY_COLOR_MODE: u32 = 7;

fn wcs_get_default_icc(device_key: &str) -> Option<String> {
    let dll = to_wide("mscms.dll");
    let h = unsafe { LoadLibraryW(PCWSTR(dll.as_ptr())) }.ok()?;
    let proc = unsafe {
        GetProcAddress(
            h,
            windows::core::PCSTR(b"WcsGetDefaultColorProfile\0".as_ptr()),
        )
    };
    let res = proc.and_then(|p| {
        let f: FnWcsGetDefault = unsafe { std::mem::transmute(p) };
        let key_w = to_wide(device_key);
        let mut buf = [0u16; 260];
        let ok = unsafe {
            f(
                WCS_SCOPE_CURRENT_USER,
                key_w.as_ptr(),
                CPT_ICC,
                CPST_STANDARD_DISPLAY_COLOR_MODE,
                0,
                (buf.len() * 2) as u32,
                buf.as_mut_ptr(),
            )
        };
        if ok != 0 {
            let s = utf16_z(&buf);
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        } else {
            None
        }
    });
    unsafe {
        let _ = FreeLibrary(h);
    }
    res
}

fn wcs_set_default_icc(device_key: &str, icc_filename: &str) -> Result<(), String> {
    let dll = to_wide("mscms.dll");
    let h = unsafe { LoadLibraryW(PCWSTR(dll.as_ptr())) }
        .map_err(|e| format!("无法加载 mscms.dll ({e})"))?;

    let get_proc = |name: &[u8]| unsafe {
        GetProcAddress(h, windows::core::PCSTR(name.as_ptr()))
    };

    let result = (|| {
        let set_p = get_proc(b"WcsSetDefaultColorProfile\0")
            .ok_or_else(|| "缺少 WcsSetDefaultColorProfile".to_string())?;
        let set_fn: FnWcsSetDefault = unsafe { std::mem::transmute(set_p) };
        let key_w = to_wide(device_key);
        let icc_w = to_wide(icc_filename);

        if let Some(assoc_p) = get_proc(b"WcsAssociateColorProfileWithDevice\0") {
            let assoc_fn: FnWcsAssociate = unsafe { std::mem::transmute(assoc_p) };
            unsafe {
                let _ = assoc_fn(WCS_SCOPE_CURRENT_USER, icc_w.as_ptr(), key_w.as_ptr());
            }
        }

        let ok = unsafe {
            set_fn(
                WCS_SCOPE_CURRENT_USER,
                key_w.as_ptr(),
                CPT_ICC,
                CPST_STANDARD_DISPLAY_COLOR_MODE,
                0,
                icc_w.as_ptr(),
            )
        };
        if ok == 0 {
            Err("WcsSetDefaultColorProfile 调用失败".to_string())
        } else {
            Ok(())
        }
    })();

    unsafe {
        let _ = FreeLibrary(h);
    }
    result
}

// ============================================================================
// Intel ControlLib.dll (IGCL) 3D LUT hardware pipeline bindings
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CtlApplicationId {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct CtlInitArgs {
    size: u32,
    version: u8,
    app_version: u32,
    flags: u32,
    supported_version: u32,
    application_uid: CtlApplicationId,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CtlGenericVoid {
    p_data: *mut c_void,
    size: u32,
}

#[repr(C)]
union CtlOsDisplayEncoderId {
    windows_display_encoder_id: u32,
    display_encoder_id: CtlGenericVoid,
}

#[repr(C)]
struct CtlRevision {
    major: u8,
    minor: u8,
    revision: u8,
}

#[repr(C)]
struct CtlDisplayTiming {
    size: u32,
    version: u8,
    pixel_clock: u64,
    h_active: u32,
    v_active: u32,
    h_total: u32,
    v_total: u32,
    h_blank: u32,
    v_blank: u32,
    h_sync: u32,
    v_sync: u32,
    refresh_rate: f32,
    signal_standard: i32,
    vic_id: u8,
}

#[repr(C)]
struct CtlDisplayProperties {
    size: u32,
    version: u8,
    os_display_encoder_handle: CtlOsDisplayEncoderId,
    display_type: i32,
    attached_display_mux_type: i32,
    protocol_converter_output: i32,
    supported_spec: CtlRevision,
    supported_output_bpc_flags: u32,
    protocol_converter_type: u32,
    display_config_flags: u32,
    feature_enabled_flags: u32,
    feature_supported_flags: u32,
    advanced_feature_enabled_flags: u32,
    advanced_feature_supported_flags: u32,
    display_timing_info: CtlDisplayTiming,
    reserved_fields: [u32; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CtlPixtxColorPrimaries {
    size: u32,
    version: u8,
    x_r: f64,
    y_r: f64,
    x_g: f64,
    y_g: f64,
    x_b: f64,
    y_b: f64,
    x_w: f64,
    y_w: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CtlPixtxPixelFormat {
    size: u32,
    version: u8,
    bits_per_color: u32,
    is_float: bool,
    encoding_type: i32,
    color_space: i32,
    color_model: i32,
    color_primaries: CtlPixtxColorPrimaries,
    max_brightness: f64,
    min_brightness: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CtlPixtx1dLutConfig {
    size: u32,
    version: u8,
    sampling_type: i32,
    num_samples_per_channel: u32,
    num_channels: u32,
    p_sample_values: *mut f64,
    p_sample_positions: *mut f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CtlPixtxMatrixConfig {
    size: u32,
    version: u8,
    pre_offsets: [f64; 3],
    post_offsets: [f64; 3],
    matrix: [[f64; 3]; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CtlPixtx3dLutSample {
    red: f64,
    green: f64,
    blue: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CtlPixtx3dLutConfig {
    size: u32,
    version: u8,
    num_samples_per_channel: u32,
    p_sample_values: *mut CtlPixtx3dLutSample,
}

#[repr(C)]
#[derive(Clone, Copy)]
union CtlPixtxConfigUnion {
    one_d: CtlPixtx1dLutConfig,
    three_d: CtlPixtx3dLutConfig,
    matrix: CtlPixtxMatrixConfig,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CtlPixtxBlockConfig {
    size: u32,
    version: u8,
    block_id: u32,
    block_type: i32,
    config: CtlPixtxConfigUnion,
}

#[repr(C)]
struct CtlPixtxPipeGetConfig {
    size: u32,
    version: u8,
    query_type: i32,
    input_pixel_format: CtlPixtxPixelFormat,
    output_pixel_format: CtlPixtxPixelFormat,
    num_blocks: u32,
    p_block_configs: *mut CtlPixtxBlockConfig,
}

#[repr(C)]
struct CtlPixtxPipeSetConfig {
    size: u32,
    version: u8,
    operation_type: i32,
    flags: u32,
    num_blocks: u32,
    p_block_configs: *mut CtlPixtxBlockConfig,
}

const CTL_PIXTX_BLOCK_TYPE_3D_LUT: i32 = 2;
const CTL_PIXTX_CONFIG_QUERY_CAPABILITY: i32 = 0;
const CTL_PIXTX_OP_RESTORE_DEFAULT: i32 = 1;
const CTL_PIXTX_OP_SET_CUSTOM: i32 = 2;
const CTL_PIXTX_FLAG_PERSIST_POWER: u32 = 1;
const CTL_DISPLAY_FLAG_ACTIVE: u32 = 1;

struct IgclSession {
    module: windows::Win32::Foundation::HMODULE,
    api: *mut c_void,
    fn_close: unsafe extern "system" fn(*mut c_void) -> i32,
    fn_enum_devices: unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut c_void) -> i32,
    fn_enum_displays: unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut c_void) -> i32,
    fn_get_disp_props: unsafe extern "system" fn(*mut c_void, *mut CtlDisplayProperties) -> i32,
    fn_pixtx_get: unsafe extern "system" fn(*mut c_void, *mut CtlPixtxPipeGetConfig) -> i32,
    fn_pixtx_set: unsafe extern "system" fn(*mut c_void, *mut CtlPixtxPipeSetConfig) -> i32,
}

impl Drop for IgclSession {
    fn drop(&mut self) {
        if !self.api.is_null() {
            unsafe {
                let _ = (self.fn_close)(self.api);
            }
        }
        unsafe {
            let _ = FreeLibrary(self.module);
        }
    }
}

impl IgclSession {
    fn open() -> Result<Self, String> {
        let dll = to_wide("ControlLib.dll");
        let module = unsafe { LoadLibraryW(PCWSTR(dll.as_ptr())) }
            .map_err(|_| "未加载 Intel ControlLib.dll".to_string())?;

        macro_rules! load_fn {
            ($name:literal) => {
                match unsafe { GetProcAddress(module, windows::core::PCSTR($name.as_ptr())) } {
                    Some(p) => unsafe { std::mem::transmute(p) },
                    None => {
                        unsafe {
                            let _ = FreeLibrary(module);
                        }
                        return Err(format!("ControlLib 缺少符号"));
                    }
                }
            };
        }

        let fn_init: unsafe extern "system" fn(*mut CtlInitArgs, *mut *mut c_void) -> i32 =
            load_fn!(b"ctlInit\0");
        let fn_close = load_fn!(b"ctlClose\0");
        let fn_enum_devices = load_fn!(b"ctlEnumerateDevices\0");
        let fn_enum_displays = load_fn!(b"ctlEnumerateDisplayOutputs\0");
        let fn_get_disp_props = load_fn!(b"ctlGetDisplayProperties\0");
        let fn_pixtx_get = load_fn!(b"ctlPixelTransformationGetConfig\0");
        let fn_pixtx_set = load_fn!(b"ctlPixelTransformationSetConfig\0");

        let mut init: CtlInitArgs = unsafe { zeroed() };
        init.size = size_of::<CtlInitArgs>() as u32;
        init.version = 0;
        init.app_version = 1 << 16;
        let mut api: *mut c_void = std::ptr::null_mut();
        let rc = unsafe { fn_init(&mut init, &mut api) };
        if rc != 0 || api.is_null() {
            unsafe {
                let _ = FreeLibrary(module);
            }
            return Err(format!("ctlInit 失败 (0x{:X})", rc as u32));
        }

        Ok(Self {
            module,
            api,
            fn_close,
            fn_enum_devices,
            fn_enum_displays,
            fn_get_disp_props,
            fn_pixtx_get,
            fn_pixtx_set,
        })
    }

    fn find_active_3dlut_target(&self) -> Result<Option<(*mut c_void, u32)>, String> {
        let mut dev_count = 0u32;
        let rc = unsafe { (self.fn_enum_devices)(self.api, &mut dev_count, std::ptr::null_mut()) };
        if rc != 0 || dev_count == 0 {
            return Ok(None);
        }
        let mut devs = vec![std::ptr::null_mut(); dev_count as usize];
        let rc = unsafe { (self.fn_enum_devices)(self.api, &mut dev_count, devs.as_mut_ptr()) };
        if rc != 0 {
            return Ok(None);
        }

        for dev in devs {
            let mut disp_count = 0u32;
            let rc =
                unsafe { (self.fn_enum_displays)(dev, &mut disp_count, std::ptr::null_mut()) };
            if rc != 0 || disp_count == 0 {
                continue;
            }
            let mut disps = vec![std::ptr::null_mut(); disp_count as usize];
            let rc = unsafe { (self.fn_enum_displays)(dev, &mut disp_count, disps.as_mut_ptr()) };
            if rc != 0 {
                continue;
            }

            for dh in disps {
                let mut props: CtlDisplayProperties = unsafe { zeroed() };
                props.size = size_of::<CtlDisplayProperties>() as u32;
                let rc = unsafe { (self.fn_get_disp_props)(dh, &mut props) };
                if rc != 0 || (props.display_config_flags & CTL_DISPLAY_FLAG_ACTIVE) == 0 {
                    continue;
                }

                // Prefer internal DisplayPort (eDP) display output, type == 1.
                let mut get_cfg: CtlPixtxPipeGetConfig = unsafe { zeroed() };
                get_cfg.size = size_of::<CtlPixtxPipeGetConfig>() as u32;
                get_cfg.query_type = CTL_PIXTX_CONFIG_QUERY_CAPABILITY;
                let rc = unsafe { (self.fn_pixtx_get)(dh, &mut get_cfg) };
                if rc != 0 || get_cfg.num_blocks == 0 {
                    continue;
                }
                let mut blocks: Vec<CtlPixtxBlockConfig> = (0..get_cfg.num_blocks)
                    .map(|_| {
                        let mut b: CtlPixtxBlockConfig = unsafe { zeroed() };
                        b.size = size_of::<CtlPixtxBlockConfig>() as u32;
                        b
                    })
                    .collect();
                get_cfg.p_block_configs = blocks.as_mut_ptr();
                let rc = unsafe { (self.fn_pixtx_get)(dh, &mut get_cfg) };
                if rc != 0 {
                    continue;
                }
                for blk in &blocks {
                    if blk.block_type == CTL_PIXTX_BLOCK_TYPE_3D_LUT {
                        return Ok(Some((dh, blk.block_id)));
                    }
                }
            }
        }
        Ok(None)
    }
}

fn probe_igcl_active_supports_3dlut() -> Result<bool, String> {
    let sess = IgclSession::open()?;
    Ok(sess.find_active_3dlut_target()?.is_some())
}

fn igcl_restore_default_lut() -> Result<bool, String> {
    let sess = IgclSession::open()?;
    let Some((dh, _block_id)) = sess.find_active_3dlut_target()? else {
        return Ok(false);
    };
    let mut set_cfg: CtlPixtxPipeSetConfig = unsafe { zeroed() };
    set_cfg.size = size_of::<CtlPixtxPipeSetConfig>() as u32;
    set_cfg.operation_type = CTL_PIXTX_OP_RESTORE_DEFAULT;
    set_cfg.flags = CTL_PIXTX_FLAG_PERSIST_POWER;
    set_cfg.num_blocks = 0;
    set_cfg.p_block_configs = std::ptr::null_mut();

    let rc = unsafe { (sess.fn_pixtx_set)(dh, &mut set_cfg) };
    if rc != 0 {
        return Err(format!("还原 LUT 失败 (0x{:X})", rc as u32));
    }
    Ok(true)
}

fn igcl_set_custom_3dlut(samples: &[CtlPixtx3dLutSample]) -> Result<(), String> {
    let sess = IgclSession::open()?;
    let Some((dh, block_id)) = sess.find_active_3dlut_target()? else {
        return Err("当前显示管道不支持 3D LUT 硬件块".to_string());
    };

    let mut owned = samples.to_vec();
    let mut block: CtlPixtxBlockConfig = unsafe { zeroed() };
    block.size = size_of::<CtlPixtxBlockConfig>() as u32;
    block.block_id = block_id;
    block.block_type = CTL_PIXTX_BLOCK_TYPE_3D_LUT;
    block.config.three_d = CtlPixtx3dLutConfig {
        size: size_of::<CtlPixtx3dLutConfig>() as u32,
        version: 0,
        num_samples_per_channel: 17,
        p_sample_values: owned.as_mut_ptr(),
    };

    let mut set_cfg: CtlPixtxPipeSetConfig = unsafe { zeroed() };
    set_cfg.size = size_of::<CtlPixtxPipeSetConfig>() as u32;
    set_cfg.operation_type = CTL_PIXTX_OP_SET_CUSTOM;
    set_cfg.flags = CTL_PIXTX_FLAG_PERSIST_POWER;
    set_cfg.num_blocks = 1;
    set_cfg.p_block_configs = &mut block;

    let rc = unsafe { (sess.fn_pixtx_set)(dh, &mut set_cfg) };
    if rc != 0 {
        return Err(format!("设置 3D LUT 失败 (0x{:X})", rc as u32));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_panel_id_from_monitor_device_id() {
        assert_eq!(
            extract_panel_hw_id(r"MONITOR\EDO4503\{4d36e96e-e325-11ce-bfc1-08002be10318}\0003"),
            Some("EDO4503".to_string())
        );
        assert_eq!(extract_panel_hw_id(""), None);
    }

    #[test]
    fn next_cycle_wraps_cleanly() {
        let list = [GamutMode::ProP3, GamutMode::Srgb, GamutMode::Native];
        assert_eq!(next_cycle_mode(GamutMode::ProP3, &list), GamutMode::Srgb);
        assert_eq!(next_cycle_mode(GamutMode::Native, &list), GamutMode::ProP3);
        assert_eq!(next_cycle_mode(GamutMode::Coding, &list), GamutMode::ProP3);
    }

    #[test]
    fn parse_m3d_handles_utf8_bom_and_header() {
        let mut text = String::from("\u{FEFF}XIAOMI 3DLUT V003 Intel 4913\r\n");
        for _ in 0..(17 * 17 * 17) {
            text.push_str("0.1\t0.2\t0.3\r\n");
        }
        let samples = parse_m3d_str(&text, "test.m3d").unwrap();
        assert_eq!(samples.len(), 4913);
        assert!((samples[0].red - 0.1).abs() < 1e-6);
    }
}
