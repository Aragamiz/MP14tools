//! Background-process "Efficiency Mode" (Windows 11 EcoQoS) and hybrid
//! P / E / LPE core scheduling (soft CpuSets preference or hard affinity mask)
//! with recursive process-tree (child process) support.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, PROCESS_SET_LIMITED_INFORMATION,
    ProcessPowerThrottling, QueryFullProcessImageNameW, SetProcessInformation,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
};

use crate::config::{CoreBindMode, CoreGroup, CoreRule};
use crate::state::Shared;

#[link(name = "kernel32")]
extern "system" {
    fn GetSystemCpuSetInformation(
        information: *mut c_void,
        buffer_length: u32,
        returned_length: *mut u32,
        process: HANDLE,
        flags: u32,
    ) -> i32;
    fn SetProcessDefaultCpuSets(
        process: HANDLE,
        cpu_set_ids: *const u32,
        cpu_set_id_count: u32,
    ) -> i32;
    fn SetProcessAffinityMask(process: HANDLE, process_affinity_mask: usize) -> i32;
}

/// Never throttled by EcoQoS or accidentally pinned: the shell, session-critical
/// processes and anything whose slowdown would make the machine feel broken.
const SYSTEM_PROCESSES: &[&str] = &[
    "explorer",
    "dwm",
    "csrss",
    "winlogon",
    "wininit",
    "services",
    "lsass",
    "smss",
    "svchost",
    "taskhostw",
    "sihost",
    "ctfmon",
    "textinputhost",
    "startmenuexperiencehost",
    "searchhost",
    "searchexperiencehost",
    "shellexperiencehost",
    "runtimebroker",
    "applicationframehost",
    "systemsettings",
    "widgetservice",
    "widgets",
    "mp14tools",
    "energystarx",
];

#[derive(Clone, Copy, Debug)]
struct RawCpuSet {
    id: u32,
    logical_index: u8,
    llc_index: u8,
    efficiency_class: u8,
}

/// Detected P / E / LPE core topology of this CPU.
#[derive(Clone, Debug, Default)]
pub struct CpuTopology {
    pub p_ids: Vec<u32>,
    pub p_lps: Vec<u8>,
    pub e_ids: Vec<u32>,
    pub e_lps: Vec<u8>,
    pub lpe_ids: Vec<u32>,
    pub lpe_lps: Vec<u8>,
    pub all_mask: usize,
}

impl CpuTopology {
    fn from_raw(sets: &[RawCpuSet]) -> Self {
        let mut topo = Self::default();
        if sets.is_empty() {
            return topo;
        }

        for s in sets {
            if (s.logical_index as usize) < (usize::BITS as usize) {
                topo.all_mask |= 1usize << s.logical_index;
            }
        }

        let mut effs: Vec<u8> = sets.iter().map(|s| s.efficiency_class).collect();
        effs.sort_unstable();
        effs.dedup();

        if effs.len() >= 3 {
            // 3+ distinct EfficiencyClass levels: highest = P, lowest = LPE, middle = E.
            let max_eff = *effs.last().unwrap();
            let min_eff = effs[0];
            for s in sets {
                if s.efficiency_class == max_eff {
                    topo.p_ids.push(s.id);
                    topo.p_lps.push(s.logical_index);
                } else if s.efficiency_class == min_eff {
                    topo.lpe_ids.push(s.id);
                    topo.lpe_lps.push(s.logical_index);
                } else {
                    topo.e_ids.push(s.id);
                    topo.e_lps.push(s.logical_index);
                }
            }
        } else if effs.len() == 2 {
            // 2 EfficiencyClass levels (e.g. Intel Panther Lake / Meteor Lake / Arrow Lake):
            // P-cores have the higher EfficiencyClass and share the main L3 (LLC) with E-cores;
            // LPE-cores sit on a separate SoC-tile LLC.
            let max_eff = effs[1];
            let p_llcs: HashSet<u8> = sets
                .iter()
                .filter(|s| s.efficiency_class == max_eff)
                .map(|s| s.llc_index)
                .collect();

            for s in sets {
                if s.efficiency_class == max_eff {
                    topo.p_ids.push(s.id);
                    topo.p_lps.push(s.logical_index);
                } else if p_llcs.contains(&s.llc_index) {
                    topo.e_ids.push(s.id);
                    topo.e_lps.push(s.logical_index);
                } else {
                    topo.lpe_ids.push(s.id);
                    topo.lpe_lps.push(s.logical_index);
                }
            }
        } else {
            // Homogeneous CPU: put everything in P.
            for s in sets {
                topo.p_ids.push(s.id);
                topo.p_lps.push(s.logical_index);
            }
        }

        topo
    }

    pub fn detect() -> &'static Self {
        static TOPO: OnceLock<CpuTopology> = OnceLock::new();
        TOPO.get_or_init(|| {
            let raw = query_cpu_sets();
            Self::from_raw(&raw)
        })
    }

    pub fn ids_for(&self, group: CoreGroup) -> Vec<u32> {
        let mut out = Vec::new();
        match group {
            CoreGroup::P => out.extend_from_slice(&self.p_ids),
            CoreGroup::E => out.extend_from_slice(&self.e_ids),
            CoreGroup::Lpe => out.extend_from_slice(&self.lpe_ids),
            CoreGroup::PE => {
                out.extend_from_slice(&self.p_ids);
                out.extend_from_slice(&self.e_ids);
            }
            CoreGroup::ELpe => {
                out.extend_from_slice(&self.e_ids);
                out.extend_from_slice(&self.lpe_ids);
            }
        }
        out
    }

    pub fn mask_for(&self, group: CoreGroup) -> usize {
        let mut mask = 0usize;
        let add = |mask: &mut usize, lps: &[u8]| {
            for &lp in lps {
                if (lp as usize) < (usize::BITS as usize) {
                    *mask |= 1usize << lp;
                }
            }
        };
        match group {
            CoreGroup::P => add(&mut mask, &self.p_lps),
            CoreGroup::E => add(&mut mask, &self.e_lps),
            CoreGroup::Lpe => add(&mut mask, &self.lpe_lps),
            CoreGroup::PE => {
                add(&mut mask, &self.p_lps);
                add(&mut mask, &self.e_lps);
            }
            CoreGroup::ELpe => {
                add(&mut mask, &self.e_lps);
                add(&mut mask, &self.lpe_lps);
            }
        }
        mask
    }

    pub fn summary(&self) -> String {
        let fmt = |label: &str, lps: &[u8]| -> Option<String> {
            if lps.is_empty() {
                return None;
            }
            let first = lps.first().copied().unwrap_or(0);
            let last = lps.last().copied().unwrap_or(0);
            Some(format!("{label} {} 核 ({first}-{last})", lps.len()))
        };
        let parts: Vec<String> = [
            fmt("P 核", &self.p_lps),
            fmt("E 核", &self.e_lps),
            fmt("LPE 核", &self.lpe_lps),
        ]
        .into_iter()
        .flatten()
        .collect();

        if parts.is_empty() {
            "未能探测到核心拓扑".to_string()
        } else {
            parts.join("   ·   ")
        }
    }
}

pub fn topology_summary() -> String {
    CpuTopology::detect().summary()
}

fn query_cpu_sets() -> Vec<RawCpuSet> {
    let mut len: u32 = 0;
    unsafe {
        let _ = GetSystemCpuSetInformation(
            std::ptr::null_mut(),
            0,
            &mut len,
            HANDLE::default(),
            0,
        );
    }
    if len == 0 {
        return Vec::new();
    }

    let mut buf = vec![0u8; len as usize];
    let ok = unsafe {
        GetSystemCpuSetInformation(
            buf.as_mut_ptr() as *mut c_void,
            len,
            &mut len,
            HANDLE::default(),
            0,
        )
    };
    if ok == 0 {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut off: usize = 0;
    let total = (len as usize).min(buf.len());
    while off + 24 <= total {
        let size = u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap_or([0; 4])) as usize;
        if size == 0 || off + size > total {
            break;
        }
        let info_type = u32::from_ne_bytes(buf[off + 4..off + 8].try_into().unwrap_or([0; 4]));
        if info_type == 0 {
            let id = u32::from_ne_bytes(buf[off + 8..off + 12].try_into().unwrap_or([0; 4]));
            let logical_index = buf[off + 14];
            let llc_index = buf[off + 16];
            let efficiency_class = buf[off + 18];
            out.push(RawCpuSet {
                id,
                logical_index,
                llc_index,
                efficiency_class,
            });
        }
        off += size;
    }
    out
}

/// Pids currently in EcoQoS efficiency mode because of this module.
static THROTTLED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Pids currently under a P/E/LPE core scheduling rule: `pid -> (CoreGroup, CoreBindMode)`.
fn core_bound() -> &'static Mutex<HashMap<u32, (CoreGroup, CoreBindMode)>> {
    static BOUND: OnceLock<Mutex<HashMap<u32, (CoreGroup, CoreBindMode)>>> = OnceLock::new();
    BOUND.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Start the watcher thread.
pub fn spawn(shared: Arc<Shared>) {
    let spawned = std::thread::Builder::new()
        .name("efficiency-watch".to_string())
        .spawn(move || run(shared));

    if let Err(error) = spawned {
        crate::log::line(&format!("efficiency: thread spawn failed: {error}"));
    }
}

fn run(shared: Arc<Shared>) {
    let mut active = false;
    loop {
        let (enabled, only_battery, interval_ms, ignore, core_rules) = match shared.config.read() {
            Ok(config) => (
                config.efficiency.enabled,
                config.efficiency.only_on_battery,
                config.efficiency.interval_ms,
                config.efficiency.ignore.clone(),
                config.efficiency.core_rules.clone(),
            ),
            Err(_) => (false, false, 2000, Vec::new(), Vec::new()),
        };

        std::thread::sleep(Duration::from_millis(interval_ms as u64));

        let on_battery = crate::display::on_battery().unwrap_or(false);
        if !enabled || (only_battery && !on_battery) {
            if active {
                active = false;
                let restored = clear_throttled();
                crate::log::line(&format!(
                    "efficiency: stopped, restored {restored} process(es)"
                ));
            }
            shared.set_efficiency_count(0);
            shared.set_core_rule_count(0);
            continue;
        }

        let (core_count, p_core_pids) = sweep_core_rules(&core_rules);
        shared.set_core_rule_count(core_count);

        let ignore: HashSet<String> = ignore.iter().map(|name| key_of(name)).collect();
        let count = sweep_eco_qos(&ignore, &p_core_pids);
        shared.set_efficiency_count(count);

        if !active {
            active = true;
            crate::log::line(&format!(
                "efficiency: watching background processes ({})",
                topology_summary()
            ));
        }
    }
}

struct ProcEntry {
    pid: u32,
    parent_pid: u32,
    key: String,
    display_name: String,
}

fn snapshot_processes() -> Vec<ProcEntry> {
    let mut list = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return list;
        };
        if snapshot == INVALID_HANDLE_VALUE {
            return list;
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
                if entry.th32ProcessID != 0 && !name.is_empty() {
                    let key = key_of(&name);
                    list.push(ProcEntry {
                        pid: entry.th32ProcessID,
                        parent_pid: entry.th32ParentProcessID,
                        key,
                        display_name: name,
                    });
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    list
}

/// Deduplicated sorted list of currently running non-system executable names
/// for the UI rule picker.
pub fn list_user_processes() -> Vec<String> {
    let mut names: Vec<String> = snapshot_processes()
        .into_iter()
        .filter(|p| !SYSTEM_PROCESSES.contains(&p.key.as_str()))
        .map(|p| p.display_name)
        .collect();
    names.sort_by_key(|n| n.to_ascii_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    names
}

/// Apply all enabled P/E/LPE core rules (with recursive child-process discovery)
/// and restore any process that no longer matches.
/// Returns `(managed_count, p_core_pids_to_exempt_from_eco_qos)`.
fn sweep_core_rules(rules: &[CoreRule]) -> (usize, HashSet<u32>) {
    let active_rules: Vec<&CoreRule> = rules
        .iter()
        .filter(|r| r.enabled && !r.process.trim().is_empty())
        .collect();

    if active_rules.is_empty() {
        clear_core_bound();
        return (0, HashSet::new());
    }

    let topo = CpuTopology::detect();
    let procs = snapshot_processes();

    let mut children_map: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut pid_key: HashMap<u32, &str> = HashMap::with_capacity(procs.len());
    for p in &procs {
        children_map.entry(p.parent_pid).or_default().push(p.pid);
        pid_key.insert(p.pid, p.key.as_str());
    }

    let mut desired: HashMap<u32, (CoreGroup, CoreBindMode)> = HashMap::new();
    let mut p_exempt: HashSet<u32> = HashSet::new();

    for rule in active_rules {
        let target_key = key_of(&rule.process);
        if target_key.is_empty() || SYSTEM_PROCESSES.contains(&target_key.as_str()) {
            continue;
        }

        let mut queue: VecDeque<u32> = procs
            .iter()
            .filter(|p| p.key == target_key)
            .map(|p| p.pid)
            .collect();

        let mut visited: HashSet<u32> = HashSet::new();
        while let Some(pid) = queue.pop_front() {
            if !visited.insert(pid) {
                continue;
            }
            if let Some(k) = pid_key.get(&pid) {
                if SYSTEM_PROCESSES.contains(k) {
                    continue;
                }
            }
            desired.insert(pid, (rule.cores, rule.mode));
            if matches!(rule.cores, CoreGroup::P | CoreGroup::PE) {
                p_exempt.insert(pid);
            }
            if rule.include_children {
                if let Some(kids) = children_map.get(&pid) {
                    for &kid in kids {
                        if !visited.contains(&kid) {
                            queue.push_back(kid);
                        }
                    }
                }
            }
        }
    }

    let mut next_bound: HashMap<u32, (CoreGroup, CoreBindMode)> = HashMap::new();
    if let Ok(mut guard) = core_bound().lock() {
        for (&pid, &(group, mode)) in &desired {
            let already_same = guard.get(&pid) == Some(&(group, mode));
            if already_same {
                next_bound.insert(pid, (group, mode));
                continue;
            }
            // If switching mode (e.g. Pin -> Prefer), restore old mode first.
            if let Some(&(_, prev_mode)) = guard.get(&pid) {
                if prev_mode != mode {
                    restore_core_binding(pid, prev_mode, topo.all_mask);
                }
            }
            if apply_core_binding(pid, group, mode, topo) {
                next_bound.insert(pid, (group, mode));
            }
        }

        // Restore any PID that used to be bound but no longer matches.
        for (&pid, &(_, prev_mode)) in guard.iter() {
            if !next_bound.contains_key(&pid) {
                restore_core_binding(pid, prev_mode, topo.all_mask);
            }
        }

        let count = next_bound.len();
        *guard = next_bound;
        (count, p_exempt)
    } else {
        (0, p_exempt)
    }
}

fn apply_core_binding(pid: u32, group: CoreGroup, mode: CoreBindMode, topo: &CpuTopology) -> bool {
    match mode {
        CoreBindMode::Prefer => {
            let ids = topo.ids_for(group);
            if ids.is_empty() {
                return false;
            }
            unsafe {
                let Ok(handle) = OpenProcess(PROCESS_SET_LIMITED_INFORMATION, false, pid) else {
                    return false;
                };
                let ok = SetProcessDefaultCpuSets(handle, ids.as_ptr(), ids.len() as u32) != 0;
                let _ = CloseHandle(handle);
                ok
            }
        }
        CoreBindMode::Pin => {
            let mask = topo.mask_for(group);
            if mask == 0 {
                return false;
            }
            unsafe {
                let Ok(handle) = OpenProcess(PROCESS_SET_INFORMATION, false, pid) else {
                    return false;
                };
                let ok = SetProcessAffinityMask(handle, mask) != 0;
                let _ = CloseHandle(handle);
                ok
            }
        }
    }
}

fn restore_core_binding(pid: u32, prev_mode: CoreBindMode, all_mask: usize) {
    match prev_mode {
        CoreBindMode::Prefer => unsafe {
            if let Ok(handle) = OpenProcess(PROCESS_SET_LIMITED_INFORMATION, false, pid) {
                let _ = SetProcessDefaultCpuSets(handle, std::ptr::null(), 0);
                let _ = CloseHandle(handle);
            }
        },
        CoreBindMode::Pin => {
            if all_mask == 0 {
                return;
            }
            unsafe {
                if let Ok(handle) = OpenProcess(PROCESS_SET_INFORMATION, false, pid) {
                    let _ = SetProcessAffinityMask(handle, all_mask);
                    let _ = CloseHandle(handle);
                }
            }
        }
    }
}

fn clear_core_bound() -> usize {
    let all_mask = CpuTopology::detect().all_mask;
    let mut restored = 0;
    if let Ok(mut guard) = core_bound().lock() {
        for (pid, (_, prev_mode)) in guard.drain() {
            restore_core_binding(pid, prev_mode, all_mask);
            restored += 1;
        }
    }
    restored
}

/// One EcoQoS pass: throttle background windowed processes, skipping foreground,
/// ignored processes, system processes, and P-core-assigned processes.
fn sweep_eco_qos(ignore: &HashSet<String>, p_exempt: &HashSet<u32>) -> usize {
    let foreground = foreground_pid();
    let mut wanted: Vec<u32> = Vec::new();

    for pid in window_processes() {
        if Some(pid) == foreground || p_exempt.contains(&pid) {
            continue;
        }
        let Some(name) = process_name(pid) else {
            continue;
        };
        let key = key_of(&name);
        if ignore.contains(&key) || SYSTEM_PROCESSES.contains(&key.as_str()) {
            continue;
        }
        wanted.push(pid);
    }

    let mut applied = Vec::new();
    for pid in &wanted {
        if set_throttle(*pid, true) {
            applied.push(*pid);
        }
    }

    if let Ok(mut throttled) = THROTTLED.lock() {
        let previous = std::mem::replace(&mut *throttled, applied);
        for pid in previous {
            if !throttled.contains(&pid) {
                set_throttle(pid, false);
            }
        }
        throttled.len()
    } else {
        wanted.len()
    }
}

/// Restore every process this module throttled or core-bound (feature switched
/// off, or the program is exiting).
pub fn clear_throttled() -> usize {
    let mut restored = clear_core_bound();
    if let Ok(mut throttled) = THROTTLED.lock() {
        for pid in throttled.drain(..) {
            set_throttle(pid, false);
            restored += 1;
        }
    }
    restored
}

/// Turn efficiency mode on or off for one process.
fn set_throttle(pid: u32, on: bool) -> bool {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_SET_INFORMATION, false, pid) else {
            return false;
        };
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: if on {
                PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            } else {
                0
            },
        };
        let result = SetProcessInformation(
            handle,
            ProcessPowerThrottling,
            &state as *const PROCESS_POWER_THROTTLING_STATE as *const core::ffi::c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        let _ = CloseHandle(handle);
        result.is_ok()
    }
}

fn foreground_pid() -> Option<u32> {
    let window = unsafe { GetForegroundWindow() };
    if window.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

fn window_processes() -> Vec<u32> {
    let mut pids: Vec<u32> = Vec::new();
    unsafe {
        let _ = EnumWindows(
            Some(collect_window_pid),
            LPARAM((&mut pids as *mut Vec<u32>) as isize),
        );
    }
    pids.sort_unstable();
    pids.dedup();
    pids
}

unsafe extern "system" fn collect_window_pid(window: HWND, lparam: LPARAM) -> BOOL {
    let pids = unsafe { &mut *(lparam.0 as *mut Vec<u32>) };
    if unsafe { IsWindowVisible(window).as_bool() } {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        if pid != 0 {
            pids.push(pid);
        }
    }
    BOOL(1)
}

pub(crate) fn process_name(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 512];
        let mut length = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(handle);
        result.ok()?;
        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        let name = path.rsplit(['\\', '/']).next()?;
        (!name.is_empty()).then(|| name.to_string())
    }
}

fn key_of(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    lower
        .strip_suffix(".exe")
        .map(str::to_string)
        .unwrap_or(lower)
}

#[cfg(test)]
mod tests {
    use super::{CpuTopology, RawCpuSet};
    use crate::config::CoreGroup;

    #[test]
    fn classifies_panther_lake_4p_8e_4lpe_by_eff_and_llc() {
        let mut raw = Vec::new();
        for i in 0..4u8 {
            raw.push(RawCpuSet { id: 256 + i as u32, logical_index: i, llc_index: 0, efficiency_class: 1 });
        }
        for i in 4..12u8 {
            raw.push(RawCpuSet { id: 256 + i as u32, logical_index: i, llc_index: 0, efficiency_class: 0 });
        }
        for i in 12..16u8 {
            raw.push(RawCpuSet { id: 256 + i as u32, logical_index: i, llc_index: 12, efficiency_class: 0 });
        }

        let topo = CpuTopology::from_raw(&raw);
        assert_eq!(topo.p_lps, vec![0, 1, 2, 3]);
        assert_eq!(topo.e_lps, vec![4, 5, 6, 7, 8, 9, 10, 11]);
        assert_eq!(topo.lpe_lps, vec![12, 13, 14, 15]);
        assert_eq!(topo.mask_for(CoreGroup::P), 0x000F);
        assert_eq!(topo.mask_for(CoreGroup::E), 0x0FF0);
        assert_eq!(topo.mask_for(CoreGroup::Lpe), 0xF000);
        assert_eq!(topo.mask_for(CoreGroup::ELpe), 0xFFF0);
        assert_eq!(topo.all_mask, 0xFFFF);
    }
}
