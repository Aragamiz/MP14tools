<div align="center">

<img src="../assets/mp14tools.ico" width="84" height="84" alt="MP14Tools Logo" />

# MP14Tools

**Lightweight single-process hardware remapper & power-saving scheduler for Xiaomi Book Pro 14 2026**

[简体中文](../README.md) | **English (Current)**

Touchpad Deep-Press & Haptics · Official `OSDUtility` Takeover & Dual-Line Status OSD · OEM Key Workbench · Dedicated Display Gamut Switcher (HDR-Locked) · Unified Display Switching · Windows 11 EcoQoS & Hybrid-Core Scheduling · Built-in `NTAG5332` NFC Tag Reader/Writer

[**Releases**](https://github.com/Aragamiz/MP14tools/releases) · [**v0.9.6 Release Notes**](./releases/v0.9.6.md) · [**Build Report**](./BUILD-REPORT.md) · [**Issues**](https://github.com/Aragamiz/MP14tools/issues)

<p>
  <a href="https://github.com/Aragamiz/MP14tools/releases"><img src="https://img.shields.io/github/v/release/Aragamiz/MP14tools?style=flat-square&color=3186ff&label=Release" alt="Latest Release" /></a>
  <img src="https://img.shields.io/badge/Version-0.9.6-0f172a?style=flat-square" alt="Version 0.9.6" />
  <img src="https://img.shields.io/badge/Platform-Windows%2010%20%7C%2011%20x64-1e293b?style=flat-square" alt="Platform" />
  <img src="https://img.shields.io/badge/Stack-Rust%20%2B%20egui%20%2B%20Win32-334155?style=flat-square" alt="Tech Stack" />
  <a href="../LICENSE"><img src="https://img.shields.io/badge/License-GPL--3.0-2563eb?style=flat-square" alt="License: GPL-3.0" /></a>
</p>

</div>

> **Non-Affiliation & Trademark Disclaimer**
>
> **MP14Tools is an independent open-source project and is not affiliated with, sponsored by, or endorsed by Xiaomi Inc.**
> References to "Xiaomi Book Pro 14 2026", `OSDUtility.exe`, and Xiaomi PC Manager are strictly for hardware and software compatibility descriptions.

---

## Highlights

- **Touchpad Deep-Press & Firmware Haptic Tuning**: Reads Raw HID pressure frames in real time, remapping deep presses to keyboard keys, mouse buttons, or chords with exact integer thresholds (`125 / 500` factory preset) and optional two-stage haptic feedback tuning (`0–128`, step `8`, off by default).
- **Official OSD Takeover & Sleep-Safe WMI Resubscription**: Suspends/resumes `OSDUtility.exe` cleanly to bypass `XiaomiService` respawn, provides built-in dual-line status OSD banners, restores **F8 (`DisplaySwitch.exe`)** and **F9 (`ms-settings:`)** official fallbacks when frozen, and automatically re-subscribes to WMI `HID_EVENT20..23` after sleep/resume.
- **Left-Right OEM Key Workbench**: Aligned two-column editor supporting **Official Action**, **Key / Chord**, and **Launch Program (`EXE / URI / UWP Apps`)**, live `HID_EVENT` prefix capture, and one-click reset to official actions.
- **Unified Internal Display Switching (`Display` Tab)**: Combines 3-state power profiles (*AC / Battery / Battery Saver*) with **Direct (OSD)** or **Interactive Notice** mode (popup with internal `60 / 120 Hz` & `HDR` buttons, plus `Apply All` and `Ignore`). External monitors are never altered and are shown as read-only status.
- **Merged EcoQoS & Hybrid-Core Scheduling (`Power` Tab)**: Combines Windows 11 background Efficiency Mode (`EcoQoS`), multi-condition LPE background preference (`Battery`, `Battery Saver`, `DC + Power Saving`, `Charge <= Threshold`, OR/AND), and **per-app P / E / LPE core rules** (*for targeting power-hungry background apps or games*) with recursive child-process trees and a live CPU%-sorted app picker.
- **Dedicated `Gamut` Tab & Hotkey Switching (Disabled under HDR)**: Mirrors Xiaomi PC Manager's panel presets (`Pro P3` / `sRGB` / `Cinema P3` / `Native` / `eBook` / `Coding`) without admin rights via Intel IGCL 3D LUT (`.m3d`) + Windows WCS/ICC, with OSD banner feedback, OEM/Fn key or global shortcut binding, and automatic HDR lock.
- **Built-in `NTAG5332` NFC Tag Management (`NFC` Tab)**: Zero-admin EEPROM reader/writer over `\\.\SPBNFC01` restricted strictly to user blocks `0x0000..=0x01FE`, featuring NDEF Text/URI writing, factory Xiaomi tag backup (`.bin`), restore from `.bin`, one-click factory restore, and read-back verification.

---

## Quick Start

1. Download **`mp14tools.exe`** from [**GitHub Releases**](https://github.com/Aragamiz/MP14tools/releases/latest) — single-file, portable, no admin rights required (a one-time UAC prompt is only used if you authorize the silent `OSDUtility` auto-freeze scheduled task).
2. Or build from source with the GNU Rust toolchain:
   ```powershell
   .\tools\install-mingw.ps1
   .\build.cmd -Release
   ```

---

## License & Credits

- Licensed under **[GNU GPL-3.0](../LICENSE)**.
- Derived from [`leehyukshuai/Meow-Box`](https://github.com/leehyukshuai/Meow-Box).
- Power-saving display switching and EcoQoS architecture in `0.9.1` was inspired by [`YingQiu0871/MP14tools`](https://github.com/YingQiu0871/MP14tools) ([@YingQiu0871](https://github.com/YingQiu0871)), rewritten and unified with the OEM hotkey fixes in this release.
