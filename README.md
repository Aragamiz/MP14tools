<div align="center">

<img src="assets/mp14tools.ico" width="84" height="84" alt="MP14Tools Logo" />

# MP14Tools

**为 Xiaomi Book Pro 14 2026 定制的轻量单进程硬件接管与省电调度工具**

**简体中文（当前）** | [English](./docs/README.en.md)

触摸板重按映射 & 震动力度调校 · 官方 `OSDUtility` 冻结接管 & 双行状态 OSD · OEM 热键重映射（按键 / EXE / 脚本 / 色域）· 独立「色域」切换（HDR 下禁用）· 内屏智能显示切换 · Windows 11 EcoQoS & 混合核调度 · 内置 `NTAG5332` NFC 标签读写与备份恢复

[**版本发布 (Releases)**](https://github.com/Aragamiz/MP14tools/releases) · [**v0.9.7 更新日志**](./docs/releases/v0.9.7.md) · [**编译报告**](./docs/BUILD-REPORT.md) · [**问题反馈 (Issues)**](https://github.com/Aragamiz/MP14tools/issues)

<p>
  <a href="https://github.com/Aragamiz/MP14tools/releases"><img src="https://img.shields.io/github/v/release/Aragamiz/MP14tools?style=flat-square&color=3186ff&label=Release" alt="Latest Release" /></a>
  <img src="https://img.shields.io/badge/Version-0.9.7-0f172a?style=flat-square" alt="Version 0.9.7" />
  <img src="https://img.shields.io/badge/Platform-Windows%2010%20%7C%2011%20x64-1e293b?style=flat-square" alt="Platform" />
  <img src="https://img.shields.io/badge/Stack-Rust%20%2B%20egui%20%2B%20Win32-334155?style=flat-square" alt="Tech Stack" />
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-GPL--3.0-2563eb?style=flat-square" alt="License: GPL-3.0" /></a>
</p>

</div>

> **非官方声明与商标边界**
>
> **MP14Tools 是独立开源项目，与小米集团（Xiaomi Inc.）没有任何官方关联、赞助或背书关系。**
> 文中提及的“Xiaomi Book Pro 14 2026”、“小米电脑管家”、“小爱同学”及 `OSDUtility.exe` 仅用于硬件与系统兼容性说明。使用前请阅读文末完整的 [**五维免责声明与安全边界**](#免责声明与安全边界)。

---

## 核心亮点

- **触摸板重按映射与固件震动调校**：通过 Raw HID 实时监测触摸板按压压力，将重按映射为任意键盘键、鼠标键或组合键；支持「使用出厂值」（`125 / 500`）与精确整数阈值拖动/输入，并可安全调节轻触 / 重按两级固件震动力度（`0–128`，步进 `8`，默认关闭，不启用时不写硬件）。
- **官方 OSD 冻结接管与休眠自动重订**：通过挂起 / 恢复 `OSDUtility.exe` 绕过 `XiaomiService` 守护进程的自启拉起，彻底接管 Fn+K、F7–F10、管家键、大写锁、Fn 锁、麦克风与键盘背光；内置双行圆角状态 OSD，自动在冻结后为 **F8（屏幕投影）** 与 **F9（系统设置）** 兜底拉起 `DisplaySwitch.exe` 与 `ms-settings:`，并在睡眠/休眠唤醒后自动重订 WMI `HID_EVENT20..23`。
- **左右分栏 OEM 热键工作台**：左侧左对齐双行列表直观预览每个热键状态，右侧支持「**使用官方功能**」「**按键 / 组合键**」「**打开程序（EXE / URI / 已安装 UWP 应用列表）**」三种动作模式；支持实时 `HID_EVENT` 报告前缀抓包、「全部设为使用官方功能」一键重置与测试启动。
- **统一显示切换（直切 + 交互通知，仅限内屏）**：合并原有多套显示策略，支持按 **插电 / 电池 / 节电模式** 三档自动管理内屏刷新率（`60 / 120 Hz`）与 HDR；可选 **直接切换（自动应用并弹 OSD）** 或 **弹出通知（底部半透明交互浮窗，提供内屏 `60/120 Hz` 与 `HDR` 快捷切换按钮及「全部切换 / 忽略」）**。外接显示器不作修改，仅只读提示当前状态。
- **融合式省电调度：EcoQoS + 混合核（P / E / LPE）单独调度**：
  - 自动将不在前台的有窗口进程压入 Windows 11 **效率模式（EcoQoS）**，切回前台秒级恢复（支持单独开关与忽略列表）；
  - 支持多条件共存的 **强制后台优先 LPE 核**（`电池供电时` / `节电模式开启时` / `拔电+省电双模式` / `电量低于阈值时`，支持 OR/AND 组合）；
  - **单独核心调度（针对个别耗电后台或游戏进行单独调度）**：基于 `GetSystemCpuSetInformation` + LLC 域精准识别 Panther Lake `P / E / LPE` 核心拓扑，支持 `CpuSets` 软优先与 `AffinityMask` 硬绑定、递归子进程树控制、P 核规则自动豁免 EcoQoS，并附带**按实时 CPU 使用率排序的可搜索应用选择器弹窗**。
- **独立「色域」菜单与硬件 3D LUT + ICC 切换（HDR 下自动失效）**：参考小米电脑管家 `color_style.data` 预设（`专业原色 P3` / `sRGB` / `影视 P3-D65` / `Native 原生` / `电子书` / `编程`），免权限通过 Intel IGCL `ControlLib.dll` 与 Windows WCS/ICC 协同生效；支持绑定至 **Fn/OEM 热键**、**触摸板重按**或**全局组合键**并在切换时弹出 OSD 横幅；HDR 开启时自动锁定禁用。
- **内置 NFC 标签读写与原厂备份恢复（`NTAG5332`）**：免管理员直连 `\\.\SPBNFC01`，严格锁死用户区（`0x0000..=0x01FE`，2044 字节）避免误写配置/锁定位；支持读取当前 NDEF 与小米 Protobuf 外部记录预览、写入自定义 NDEF 文本/URI、备份原厂 `.bin`、导入 `.bin` 写回以及一键恢复首次原厂备份（每次写入前自动备份并逐块回读校验）。
- **单进程极简原生架构**：纯 Rust + `eframe`/`egui` + `windows-rs` 编写，编译为约 `5–6 MB` 的单文件 `mp14tools.exe`，无外部运行时依赖；支持 Windows 11 DWM 圆角与浅/深色主题自适应、托盘运行、`config.json` 热重载（外部修改不覆盖）以及可选实时日志控制台。

---

## 功能概览

### 1. 六大一级界面模块

| 菜单页 | 核心能力 | 权限要求 |
|---|---|---|
| **触摸板** | 实时压力读数监视、两级按压阈值调整、重按输出映射、轻触/重按震动力度（`0–128`） | 普通权限 |
| **OEM 按键** | 官方 `OSDUtility.exe` 冻结/恢复/一次性计划任务授权、WMI 实时抓包、左右分栏按键编辑（官方功能 / 键鼠组合 / EXE & UWP 启动） | 仅注册静默自动冻结计划任务时弹一次 UAC |
| **显示** | 统一「自动显示调节」（插电 / 电池 / 节电三档，直切 OSD 或弹出 60/120Hz+HDR 通知）与「当前显示器」（内屏可控、外屏仅提示状态） | 普通权限 |
| **色域** | 面板色域切换（专业原色 P3 / sRGB / P3-D65 / Native / 电子书 / 编程）、循环序列、全局组合键及 HDR 自动锁定保护 | 普通权限 |
| **省电** | 「进程效率模式与核心调度」：EcoQoS 后台降频、多条件后台 LPE 优先、忽略列表、针对个别耗电后台或游戏的 P/E/LPE 单独核心调度（含 CPU 排序应用选择器） | 普通权限 |
| **NFC 标签** | 内置 `NTAG5332` 标签读取、备份原厂（`.bin`）、写入自定义 NDEF（文本 / 网址）、恢复 `.bin` 与一键恢复原厂 | 普通权限 |
| **日志** | 可选控制台实时输出窗口、日志目录选择（即时生效）与配置文件目录快捷跳转 | 普通权限 |
| **通用** | 开机自启（`HKCU\...\Run`）、托盘图标开关、OSD 启用与停留时长（`1–20s` + 1 秒淡出） | 普通权限 |
| **关于** | 版本与拓扑信息、GitHub 仓库直达链接、WinHTTP 一键检查 GitHub Releases 更新 | 普通权限 |

### 2. 参考机型默认 OEM 热键与内置状态 OSD（Xiaomi Book Pro 14 2026）

| 按键 / 组合键 | WMI 报告前缀 | 冻结官方 OSD 后内置表现 |
|---|---|---|
| **管家键** | `01-25-01` | 默认可自定义或保留官方；未自定义时弹出状态 OSD |
| **小爱同学 (F7)** | `01-23-01` | 提示「小爱同学 (F7)」（支持自定义为任意程序/按键） |
| **屏幕投影 (F8)** | `01-01` | 提示「屏幕投影 (F8)」并自动兜底启动 `DisplaySwitch.exe` |
| **系统设置 (F9)** | `01-1B` | 提示「系统设置 (F9)」并自动兜底启动 `ms-settings:` |
| **性能模式 (Fn+K)** | `01-28-01` / `01-16-XX` | 自动解码 5 档 EC 状态：`续航省电 (0x0A)` / `静谧 (0x02)` / `智能 (0x09)` / `极速 (0x03)` / `狂暴 (0x04)` |
| **Fn 锁定 / 大写锁定 / 麦克风 / 键盘背光** | `01-07` / `01-09` / `01-21` / `01-05` | 实时显示双行状态 OSD（如 `Fn 锁定 / 已开启`、`键盘背光 / 自动` 等） |

<details>
<summary><strong>技术细节：运行时线程模型、硬件交互与配置文件 Schema（点击展开）</strong></summary>

#### 运行时架构
`src/main.rs` 启动单实例互斥锁（`MP14Tools.SingleInstance`）并初始化 DPI 感知后，拉起以下协作线程，通过 `state::Shared` 通信：
- **UI 主线程（`ui.rs`）**：`eframe`/`egui` 设置窗口（关闭窗口隐藏至托盘，托盘「退出」时清理所有节流与核心绑定后退出），唯一负责写回 `config.json`（450 ms 防抖）。
- **Shell 线程（`tray.rs` + `osd.rs` + `notice.rs`）**：托盘菜单、无焦点穿透圆角双行 OSD、半透明三按钮交互通知浮窗，并监听 `WM_POWERBROADCAST`（电源切换与休眠唤醒）。
- **原始输入 & 震动（`touchpad.rs` + `haptics.rs`）**：Raw Input (`0x0D / 0x05`) 压力捕获与厂商私有 HID 集合（`hid#bltp7853&col05`）震动输出报告写入。
- **WMI OEM 监听 & 官方接管（`oemkeys.rs` + `official_osd.rs`）**：异步订阅 `ROOT\WMI` 下的 `HID_EVENT20..23`，休眠唤醒后自动重连 WMI；通过挂起线程状态控制 `OSDUtility.exe`。
- **显示切换线程（`profiles.rs` + `display.rs`）**：混合事件唤醒（`WM_POWERBROADCAST`）与低开销轮询，统一执行直切或弹窗确认（仅调节内屏，外屏只读展示）。
- **效率模式与混合核调度线程（`efficiency.rs`）**：周期扫描前台焦点窗口、进程树与 `GetSystemCpuSetInformation` 拓扑，结合 `SetProcessInformation(ProcessPowerThrottling)`、`SetProcessDefaultCpuSets` 与 `SetProcessAffinityMask` 调度进程；退出或停用时完整还原。
- **配置热重载监视（`main.rs`）**：每 `1.5 s` 比对磁盘文本，外部修改自动生效且不覆盖用户手工编辑。

#### 配置文件（`%LOCALAPPDATA%\MP14Tools\config.json`）

```jsonc
{
  "version": 1,
  "log": {
    "console": false,
    "directory": ""
  },
  "start_with_windows": false,
  "show_tray_icon": true,
  "osd": {
    "enabled": true,
    "duration_ms": 5000
  },
  "oem_osd": {
    "auto_stop_official": false,          // 需在界面先授权一次计划任务
    "builtin_status_osd": true
  },
  "efficiency": {
    "enabled": true,
    "eco_qos_enabled": true,
    "only_on_battery": false,
    "prefer_lpe_for_background": false,
    "lpe_on_battery": false,
    "lpe_on_battery_saver": false,
    "lpe_on_dc_power_saving": false,      // 拔电且 Windows 节电或小米 0x0A/0x02 模式
    "lpe_on_battery_below": false,
    "lpe_battery_threshold": 50,
    "lpe_match_all": false,               // false = 任一满足(OR)，true = 全部满足(AND)
    "ignore": [],
    "interval_ms": 2000,
    "core_rules": [
      // { "enabled": true, "process": "XiaomiPCManager.exe", "cores": "lpe", "mode": "prefer", "include_children": true }
    ]
  },
  "touchpad": {
    "enabled": true,
    "factory_values": false,
    "light_press_threshold": 125,
    "deep_press_threshold": 500,
    "action": { "modifiers": [], "target": "F13", "launch": null, "launch_args": null }
  },
  "haptics": {
    "enabled": false,
    "factory_values": true,
    "normal_strength": 80,
    "deep_press_strength": 104,
    "device_marker": "hid#bltp7853&col05"
  },
  "profiles": {
    "enabled": true,
    "mode": "battery_saver",              // battery_saver | ac_dc
    "action": "direct",                   // direct | notify
    "high_only_on_ac": true,
    "poll_ms": 2000,
    "high":   { "refresh": 120, "hdr": true,  "command": "" },
    "medium": { "refresh": 60,  "hdr": false, "command": "" },
    "eco":    { "refresh": 60,  "hdr": false, "command": "" }
  },
  "oem_keys": [
    {
      "name": "Settings",
      "enabled": true,
      "report_hex": "01-1B",
      "press_only": true,
      "action": { "modifiers": [], "target": null, "launch": null, "launch_args": null }
    }
  ]
}
```

</details>

---

## 快速开始

### 方式 A：直接下载预编译单文件（推荐）

前往 [**GitHub Releases**](https://github.com/Aragamiz/MP14tools/releases/latest) 下载单文件 **`mp14tools.exe`**：
1. 无需安装、无需额外运行时、无需管理员权限（仅当你在「OEM 按键」页勾选「授权静默自动冻结官方 OSD」时，需弹一次 UAC 创建计划任务）。
2. 双击运行即打开设置面板；关闭窗口后留在系统托盘持续生效。
3. **首次运行安全提示说明**：由于开源构建目前未使用商业 EV 代码签名证书，Windows SmartScreen 首次拦截时点击 **「更多信息 → 仍要运行」** 即可（也可对照 Release 页面由 CI 生成的 SHA-256 校验值验证文件完整性）。

### 方式 B：从源码构建（GNU 工具链，全程免管理员）

前置条件：Windows 10 1809+ / Windows 11 (x64) 与 Rust 工具链（推荐 GNU，亦可直接使用 MSVC + VS Build Tools）。

```powershell
# 1. 安装 GNU Rust 工具链（若尚未安装）
$dir = "$env:TEMP\rustup-install"; New-Item -ItemType Directory -Force $dir | Out-Null
Invoke-WebRequest 'https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-msvc/rustup-init.exe' -OutFile "$dir\rustup-init.exe"
& "$dir\rustup-init.exe" -y --no-modify-path --profile minimal --default-host x86_64-pc-windows-gnu --default-toolchain none
& "$env:USERPROFILE\.cargo\bin\rustup.exe" toolchain install stable --profile minimal
& "$env:USERPROFILE\.cargo\bin\rustup.exe" component add rust-mingw --toolchain stable-x86_64-pc-windows-gnu
& "$env:USERPROFILE\.cargo\bin\rustup.exe" default stable-x86_64-pc-windows-gnu

# 2. 准备 dlltool / as / windres（仅 GNU 工具链需要，落盘在 build/toolchain）
.\tools\install-mingw.ps1

# 3. 构建并运行（若脚本执行策略受限，改用 build.cmd）
.\build.cmd -Release
.\build.cmd -Release -Run
```

> 产物路径：`build\obj\release\mp14tools.exe`。推送 `v*` 标签后，[`.github/workflows/release.yml`](./.github/workflows/release.yml) 会自动校验 `Cargo.toml` 版本、Git 标签与内嵌 `FileVersion` 一致性并构建发布。

---

## 常见问题与仓库结构

- **如果同时保留了小米电脑管家，`MiSmartTuning.exe` 会和省电调度冲突吗？**
  小米电脑管家自带的 `MiSmartTuning.exe` 同样会以 `SYSTEM` 权限调用 `SetProcessInformation(ProcessPowerThrottling)` 与 `SetProcessAffinityMask`。若你希望完全由 `MP14Tools` 接管后台 EcoQoS 与 P/E/LPE 核心绑定，建议停用/冻结官方 AI 调度；若希望共存，可将 `MP14Tools` 规则聚焦于管家未覆盖的应用并优先使用 `CpuSets` 软优先模式。
- **为什么外接显示器不会在省电切换时跟着改刷新率？**
  `0.9.1` 起显示切换逻辑专注服务笔记本**内屏**（真正主导移动续航与 HDR 功耗的部分），外接显示器仅在「当前显示器」与弹出通知中**只读提示状态**，不再强行改写外接桌面显示器分辨率/刷新率。
- **在没有电池信息的台式机或虚拟机上运行会怎样？**
  程序检测不到电源来源时会在日志中记录并跳过自动显示切换，不会误改显示器配置。
- **震动力度为什么有时检测不到第三方修改？**
  该触摸板固件仅支持写入震动输出报告而不支持回读，本工具仅在写失败或 `config.json` 被外部更改时提示冲突。

<details>
<summary><strong>目录结构与脚本工具（点击展开）</strong></summary>

```text
mp14tools-main/
├── Cargo.toml / Cargo.lock        # 项目清单与依赖锁（v0.9.1）
├── build.rs                       # 编译期嵌入图标与 FileVersion 资源块
├── build.ps1 / build.cmd          # 本地构建脚本（自动停止锁住产物的旧进程）
├── assets/                        # 应用图标与 .rc 资源脚本
├── .github/workflows/release.yml  # Tag 自动发布 CI（校验版本一致并附带 SHA256）
├── docs/
│   ├── README.en.md               # 英文说明文档
│   ├── releases/                  # 各版本 Release 说明（CI 自动读取对应 tag.md）
│   └── BUILD-REPORT.md / REPORT.md
├── tools/
│   ├── install-mingw.ps1          # 安装局部 GNU 构建所需的 windres/dlltool/as
│   ├── mp14-display-test.ps1      # 只读显示器能力诊断脚本
│   ├── diagnose.ps1 / measure.ps1 # 环境诊断与资源占用测量
│   └── make-icon.ps1 / capture-screenshot.ps1
└── src/
    ├── main.rs                    # 单实例入口、线程编排、config.json 热重载监视
    ├── config.rs                  # 配置读写、默认值回填、范围夹紧与单元测试
    ├── state.rs                   # 线程间共享状态与动作分发
    ├── ui.rs                      # 6 大页面设置窗口（触摸板/OEM/显示/省电/日志/通用）
    ├── tray.rs / osd.rs / notice.rs # 托盘菜单、双行 OSD 横幅与交互通知浮窗
    ├── touchpad.rs / haptics.rs   # Raw Input 触摸板重按检测与固件震动调节
    ├── oemkeys.rs / official_osd.rs # WMI 事件订阅、OSDUtility 接管与 F8/F9 兜底
    ├── profiles.rs / display.rs   # 统一内屏显示切换（直切 / 通知）与显示器能力枚举
    ├── efficiency.rs              # EcoQoS、多条件 LPE 后台优先与 P/E/LPE 核心调度
    ├── input.rs / catalog.rs      # SendInput 键鼠合成、EXE/URI/UWP 启动与按键目录
    └── autostart.rs / console.rs / log.rs / win.rs # 自启、控制台、日志与 Win32 封装
```

</details>

---

## 开源许可、致谢与衍生说明

### 1. 开源许可证（`GNU GPL-3.0`）
本项目依据 **[GNU General Public License v3.0](./LICENSE)** 开源发布。任何分发、修改或二次开发均须保持相同 GPL-3.0 协议、公开对应源码，并保留 `LICENSE` 及上游署名链。

### 2. 上游灵感与致谢
1. **[`leehyukshuai/Meow-Box`](https://github.com/leehyukshuai/Meow-Box)** — 本项目的原始上游起点，奠定了触摸板重按、OEM 热键捕获与基础 Win32 托盘架构。
2. **[`YingQiu0871/MP14tools`](https://github.com/YingQiu0871/MP14tools)**（[@YingQiu0871](https://github.com/YingQiu0871)） — 提供了按电源状态自动切换显示配置与 Windows 11 后台效率模式的重要灵感；本仓库 `0.9.1` 据此重新设计并重写了「显示」与「省电」核心模块。

```bibtex
@software{aragamiz_mp14tools_2026,
  author       = {Aragamiz},
  title        = {{MP14Tools: Lightweight Touchpad, OEM Hotkey, Display & Hybrid-Core Power Utility for Xiaomi Book Pro 14 2026}},
  year         = {2026},
  version      = {0.9.1},
  license      = {GPL-3.0-only},
  url          = {https://github.com/Aragamiz/MP14tools}
}
```

---

## 免责声明与安全边界

1. **非官方归属与商标边界**：本工具为独立社区开源软件（`GPL-3.0`），与小米集团、Microsoft 或任何硬件 OEM 厂商均无官方关联或背书关系。
2. **GPL-3.0 无担保条款（“AS IS”）**：软件按“现状”提供，不作任何明示或暗示的担保；因系统更新、驱动变化或硬件差异导致的兼容性变动由使用者自行评估承担。
3. **纯用户态设计边界**：除用户主动点击授权的一次性 `OSDUtility.exe` 冻结计划任务外，本程序不安装任何内核驱动、不修改 BIOS/EC 固件、不篡改系统关键进程，退出或关闭开关时会自动恢复被调度的进程属性。
4. **供应链与下载安全**：请仅从官方 [**`Aragamiz/MP14tools` Releases**](https://github.com/Aragamiz/MP14tools/releases) 下载预编译可执行文件，或直接检视源码本地编译，并在运行前核对 CI 输出的 SHA-256 校验值。
5. **自定义动作责任**：用户在 OEM 按键或档位配置中填写的外部可执行路径、参数或命令由用户自行配置并承担对应执行风险。
