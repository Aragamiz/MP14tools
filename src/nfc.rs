//! Built-in NXP NTAG5332 (`\\.\SPBNFC01`) zero-admin EEPROM reader/writer and NDEF codec.
//!
//! Safety boundaries (verified against NXP NTAG5 I2C driver / `NTAG5Driver`):
//! - User EEPROM occupies blocks `0x0000..=0x01FE` (511 blocks * 4 bytes = 2044 bytes).
//! - Block `0x01FF` (RF/lock/config edge) and `>= 0x1000` (configuration/session registers)
//!   are strictly forbidden for writes.
//! - Every write creates an automatic pre-write backup under
//!   `%LOCALAPPDATA%\MP14Tools\nfc_backups\`, writes only changed 4-byte blocks,
//!   and re-reads written blocks to verify exact match.

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

pub const DEVICE_PATH: &str = r"\\.\SPBNFC01";

const IOCTL_NTAG5_OPEN: u32 = 0x0400_0400;
const IOCTL_NTAG5_CLOSE: u32 = 0x0400_0404;
const IOCTL_NTAG5_WRITE_READ: u32 = 0x0400_0410;

pub const FIRST_USER_BLOCK: u16 = 0x0000;
pub const LAST_USER_BLOCK: u16 = 0x01FE;
pub const USER_BLOCK_COUNT: usize = (LAST_USER_BLOCK as usize) + 1; // 511 blocks
pub const USER_EEPROM_BYTES: usize = USER_BLOCK_COUNT * 4; // 2044 bytes

const GENERIC_READ_FLAG: u32 = 0x8000_0000;
const GENERIC_WRITE_FLAG: u32 = 0x4000_0000;

/// Session register `CONFIG_1_REG` runtime state.
#[derive(Clone, Debug, Default)]
pub struct SessionConfigStatus {
    pub raw_config1: u8,
    pub sram_mirror_mode: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NdefKind {
    Text { lang: String, text: String },
    Uri { uri: String },
    External { type_name: String, preview: String },
    Other { tnf: u8, type_name: String, len: usize },
}

impl NdefKind {
    pub fn summary(&self) -> String {
        match self {
            NdefKind::Text { lang, text } => {
                if lang.is_empty() {
                    format!("文本：{text}")
                } else {
                    format!("文本 [{lang}]：{text}")
                }
            }
            NdefKind::Uri { uri } => format!("链接 / URI：{uri}"),
            NdefKind::External { type_name, preview } => {
                if preview.is_empty() {
                    format!("外部记录：{type_name}")
                } else {
                    format!("外部记录 ({type_name})：{preview}")
                }
            }
            NdefKind::Other {
                tnf,
                type_name,
                len,
            } => format!("其他记录 (TNF={tnf}, 类型={type_name}, {len} 字节)"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct TagReadResult {
    pub raw: Vec<u8>,
    pub session: Option<SessionConfigStatus>,
    pub records: Vec<NdefKind>,
    pub factory_backup_created: bool,
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct TagWriteReport {
    pub changed_blocks: usize,
    pub backup_path: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct BackupOverview {
    pub factory_exists: bool,
    pub factory_bytes: usize,
    pub factory_records: Vec<NdefKind>,
}

struct SpbNtag5 {
    handle: HANDLE,
    opened_session: bool,
}

impl SpbNtag5 {
    fn open() -> Result<Self, String> {
        let wide: Vec<u16> = DEVICE_PATH.encode_utf16().chain(Some(0)).collect();
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ_FLAG | GENERIC_WRITE_FLAG,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|e| format!("无法打开内置 NFC 设备 ({DEVICE_PATH})：{e}"))?;

        if handle == INVALID_HANDLE_VALUE {
            return Err(format!("无法打开内置 NFC 设备 ({DEVICE_PATH})"));
        }

        let mut dev = Self {
            handle,
            opened_session: false,
        };

        let mut bytes_ret = 0u32;
        unsafe {
            DeviceIoControl(
                dev.handle,
                IOCTL_NTAG5_OPEN,
                None,
                0,
                None,
                0,
                Some(&mut bytes_ret),
                None,
            )
        }
        .map_err(|e| format!("NTAG5 OPEN 失败：{e}"))?;
        dev.opened_session = true;
        Ok(dev)
    }

    fn read_session_config1(&self) -> Result<SessionConfigStatus, String> {
        let req = [0x10u8, 0xA1, 0x01];
        let mut out = [0u8; 4];
        let mut bytes_ret = 0u32;
        unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_NTAG5_WRITE_READ,
                Some(req.as_ptr().cast()),
                req.len() as u32,
                Some(out.as_mut_ptr().cast()),
                1,
                Some(&mut bytes_ret),
                None,
            )
        }
        .map_err(|e| format!("读取 CONFIG_1_REG 失败：{e}"))?;
        let raw = out[0];
        let sram_enabled = (raw & 0x02) != 0;
        let arbiter_mode = (raw >> 2) & 0x03;
        Ok(SessionConfigStatus {
            raw_config1: raw,
            sram_mirror_mode: sram_enabled && arbiter_mode == 1,
        })
    }

    fn read_block(&self, block: u16) -> Result<[u8; 4], String> {
        if block > LAST_USER_BLOCK {
            return Err(format!("读取块号 0x{block:04X} 超出用户 EEPROM 范围"));
        }
        let req = [(block >> 8) as u8, (block & 0xFF) as u8];
        let mut out = [0u8; 4];
        let mut bytes_ret = 0u32;
        unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_NTAG5_WRITE_READ,
                Some(req.as_ptr().cast()),
                req.len() as u32,
                Some(out.as_mut_ptr().cast()),
                out.len() as u32,
                Some(&mut bytes_ret),
                None,
            )
        }
        .map_err(|e| format!("读取块 0x{block:04X} 失败：{e}"))?;
        if bytes_ret < 4 {
            return Err(format!("块 0x{block:04X} 返回字节不足 ({bytes_ret})"));
        }
        Ok(out)
    }

    fn write_block(&self, block: u16, data: [u8; 4]) -> Result<(), String> {
        // Strict hardware protection: never touch config, session, or 0x01FF lock edge.
        if block > LAST_USER_BLOCK {
            return Err(format!(
                "安全拦截：禁止写入受保护块 0x{block:04X}（允许范围 0x{FIRST_USER_BLOCK:04X}..=0x{LAST_USER_BLOCK:04X}）"
            ));
        }
        let packet = [
            (block >> 8) as u8,
            (block & 0xFF) as u8,
            data[0],
            data[1],
            data[2],
            data[3],
        ];
        let mut written = 0u32;
        unsafe { WriteFile(self.handle, Some(&packet), Some(&mut written), None) }
            .map_err(|e| format!("写入块 0x{block:04X} 失败：{e}"))?;
        if written != packet.len() as u32 {
            return Err(format!("写入块 0x{block:04X} 长度异常 ({written})"));
        }
        thread::sleep(Duration::from_millis(8));
        Ok(())
    }

    fn read_all_user_eeprom(&self) -> Result<Vec<u8>, String> {
        let mut raw = Vec::with_capacity(USER_EEPROM_BYTES);
        for block in FIRST_USER_BLOCK..=LAST_USER_BLOCK {
            let chunk = self.read_block(block)?;
            raw.extend_from_slice(&chunk);
        }
        Ok(raw)
    }
}

impl Drop for SpbNtag5 {
    fn drop(&mut self) {
        if self.opened_session {
            let mut bytes_ret = 0u32;
            let _ = unsafe {
                DeviceIoControl(
                    self.handle,
                    IOCTL_NTAG5_CLOSE,
                    None,
                    0,
                    None,
                    0,
                    Some(&mut bytes_ret),
                    None,
                )
            };
        }
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Quick check whether `\\.\SPBNFC01` is accessible without elevation.
pub fn device_available() -> Result<SessionConfigStatus, String> {
    let dev = SpbNtag5::open()?;
    dev.read_session_config1()
}

pub fn app_nfc_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    base.join("MP14Tools").join("nfc_backups")
}

pub fn factory_backup_path() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    base.join("MP14Tools").join("nfc_factory_backup.bin")
}

/// Inspect saved factory backup on disk.
pub fn inspect_backups() -> BackupOverview {
    let factory_path = factory_backup_path();
    let mut overview = BackupOverview {
        factory_exists: factory_path.is_file(),
        factory_bytes: 0,
        factory_records: Vec::new(),
    };

    if let Ok(bytes) = fs::read(&factory_path) {
        overview.factory_bytes = bytes.len();
        overview.factory_records = parse_type5_ndef(&bytes);
    }

    overview
}

/// Read the entire 2044-byte NTAG5332 user EEPROM, parse NDEF records, and auto-create
/// `nfc_factory_backup.bin` if it does not exist yet.
pub fn read_tag() -> Result<TagReadResult, String> {
    let dev = SpbNtag5::open()?;
    let session = dev.read_session_config1().ok();
    let raw = dev.read_all_user_eeprom()?;
    let records = parse_type5_ndef(&raw);

    let factory_path = factory_backup_path();
    let mut factory_backup_created = false;
    if !factory_path.exists() {
        if let Some(parent) = factory_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if fs::write(&factory_path, &raw).is_ok() {
            factory_backup_created = true;
        }
    }

    let note = if let Some(ref s) = session {
        if s.sram_mirror_mode {
            format!(
                "注意：CONFIG_1=0x{:02X}（SRAM Mirror 模式），前 256 字节当前映射易失缓存",
                s.raw_config1
            )
        } else {
            format!(
                "已读取 {USER_EEPROM_BYTES} 字节 EEPROM（CONFIG_1=0x{:02X}，正常存储模式）",
                s.raw_config1
            )
        }
    } else {
        format!("已读取 {USER_EEPROM_BYTES} 字节用户 EEPROM")
    };

    crate::log::line(&format!(
        "nfc: read {USER_EEPROM_BYTES} bytes, {} NDEF record(s)",
        records.len()
    ));

    Ok(TagReadResult {
        raw,
        session,
        records,
        factory_backup_created,
        note,
    })
}

/// Read current tag to ensure `nfc_factory_backup.bin` exists, then return its raw bytes
/// for user `.bin` export. Never overwrites an existing factory backup.
pub fn ensure_and_load_factory_backup() -> Result<Vec<u8>, String> {
    let factory_path = factory_backup_path();
    if factory_path.is_file() {
        return fs::read(&factory_path).map_err(|e| format!("读取原厂备份失败：{e}"));
    }
    let res = read_tag()?;
    Ok(res.raw)
}

/// Write a full (or shorter, zero-padded) EEPROM buffer safely with automatic backup,
/// diff-only block writes, and read-back verification.
pub fn write_user_eeprom(new_image: &[u8]) -> Result<TagWriteReport, String> {
    if new_image.len() > USER_EEPROM_BYTES {
        return Err(format!(
            "数据长度 {} 字节超过最大用户区 {USER_EEPROM_BYTES} 字节",
            new_image.len()
        ));
    }
    let mut target = vec![0u8; USER_EEPROM_BYTES];
    target[..new_image.len()].copy_from_slice(new_image);

    let dev = SpbNtag5::open()?;
    if let Ok(s) = dev.read_session_config1() {
        if s.sram_mirror_mode {
            return Err(format!(
                "当前芯片处于 SRAM Mirror 模式 (CONFIG_1=0x{:02X})，为防止写入易失区已拒绝写入",
                s.raw_config1
            ));
        }
    }

    let current = dev.read_all_user_eeprom()?;

    // Ensure factory backup exists before any modification, plus save timestamped backup.
    let factory_path = factory_backup_path();
    if !factory_path.exists() {
        if let Some(parent) = factory_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(&factory_path, &current)
            .map_err(|e| format!("无法保存首次原厂备份：{e}"))?;
    }

    let backup_dir = app_nfc_dir();
    fs::create_dir_all(&backup_dir).map_err(|e| format!("无法创建备份目录：{e}"))?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let backup_path = backup_dir.join(format!("nfc_prewrite_{ts}.bin"));
    fs::write(&backup_path, &current).map_err(|e| format!("保存写入前备份失败：{e}"))?;

    let mut changed_blocks = Vec::new();
    for block in FIRST_USER_BLOCK..=LAST_USER_BLOCK {
        let off = (block as usize) * 4;
        let old_chunk = &current[off..off + 4];
        let new_chunk = &target[off..off + 4];
        if old_chunk != new_chunk {
            let chunk: [u8; 4] = [new_chunk[0], new_chunk[1], new_chunk[2], new_chunk[3]];
            dev.write_block(block, chunk)?;
            changed_blocks.push((block, chunk));
        }
    }

    // Re-read and verify every modified block byte-for-byte.
    for (block, expected) in &changed_blocks {
        let actual = dev.read_block(*block)?;
        if actual != *expected {
            return Err(format!(
                "回读校验失败：块 0x{block:04X} 写入 {:02X?}，实际读回 {:02X?}",
                expected, actual
            ));
        }
    }

    crate::log::line(&format!(
        "nfc: wrote {} modified block(s), verified OK, backup={}",
        changed_blocks.len(),
        backup_path.display()
    ));

    Ok(TagWriteReport {
        changed_blocks: changed_blocks.len(),
        backup_path,
    })
}

pub fn restore_factory_backup() -> Result<TagWriteReport, String> {
    let path = factory_backup_path();
    let bytes = fs::read(&path)
        .map_err(|e| format!("未找到原厂备份文件 ({})：{e}", path.display()))?;
    write_user_eeprom(&bytes)
}

pub fn export_bin(path: &Path, raw: &[u8]) -> Result<(), String> {
    fs::write(path, raw).map_err(|e| format!("导出 {} 失败：{e}", path.display()))
}

pub fn import_and_write_bin(path: &Path) -> Result<TagWriteReport, String> {
    let bytes = fs::read(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
    if bytes.is_empty() || bytes.len() > USER_EEPROM_BYTES {
        return Err(format!(
            "无效的 .bin 文件大小 {}（需在 1..={USER_EEPROM_BYTES} 字节内）",
            bytes.len()
        ));
    }
    write_user_eeprom(&bytes)
}

// ============================================================================
// NFC Forum Type 5 NDEF Codec (CC + TLV + RTD-Text / RTD-URI / External)
// ============================================================================

const URI_PREFIXES: &[&str] = &[
    "",                        // 0x00
    "http://www.",             // 0x01
    "https://www.",            // 0x02
    "http://",                 // 0x03
    "https://",                // 0x04
    "tel:",                    // 0x05
    "mailto:",                 // 0x06
    "ftp://anonymous:anonymous@",
    "ftp://ftp.",
    "ftps://",
    "sftp://",
    "smb://",
    "nfs://",
    "ftp://",
    "dav://",
    "news:",
    "telnet://",
    "imap:",
    "rtsp://",
    "urn:",
    "pop:",
    "sip:",
    "sips:",
    "tftp:",
    "btspp://",
    "btl2cap://",
    "btgoep://",
    "tcpobex://",
    "irdaobex://",
    "file://",
    "urn:epc:id:",
    "urn:epc:tag:",
    "urn:epc:pat:",
    "urn:epc:raw:",
    "urn:epc:",
    "urn:nfc:",
];

pub fn encode_type5_text(lang: &str, text: &str) -> Result<Vec<u8>, String> {
    let lang_bytes = lang.as_bytes();
    if lang_bytes.len() > 63 {
        return Err("语言代码过长（最多 63 字节）".to_string());
    }
    let text_bytes = text.as_bytes();
    let mut payload = Vec::with_capacity(1 + lang_bytes.len() + text_bytes.len());
    payload.push(lang_bytes.len() as u8); // UTF-8 flag bit7 = 0
    payload.extend_from_slice(lang_bytes);
    payload.extend_from_slice(text_bytes);

    let ndef = encode_single_ndef_record(0x01, b"T", &payload);
    wrap_type5_tlv(&ndef)
}

pub fn encode_type5_uri(uri: &str) -> Result<Vec<u8>, String> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return Err("URI 不能为空".to_string());
    }
    let (prefix_code, suffix) = find_best_uri_prefix(trimmed);
    let mut payload = Vec::with_capacity(1 + suffix.len());
    payload.push(prefix_code);
    payload.extend_from_slice(suffix.as_bytes());

    let ndef = encode_single_ndef_record(0x01, b"U", &payload);
    wrap_type5_tlv(&ndef)
}

fn find_best_uri_prefix(uri: &str) -> (u8, &str) {
    let mut best_idx = 0usize;
    let mut best_len = 0usize;
    for (idx, prefix) in URI_PREFIXES.iter().enumerate().skip(1) {
        if !prefix.is_empty() && uri.starts_with(prefix) && prefix.len() > best_len {
            best_idx = idx;
            best_len = prefix.len();
        }
    }
    (best_idx as u8, &uri[best_len..])
}

fn encode_single_ndef_record(tnf: u8, type_bytes: &[u8], payload: &[u8]) -> Vec<u8> {
    let short_record = payload.len() <= 255;
    let mut header = 0x80 | 0x40 | (tnf & 0x07); // MB=1, ME=1
    if short_record {
        header |= 0x10;
    }

    let mut out = Vec::new();
    out.push(header);
    out.push(type_bytes.len() as u8);
    if short_record {
        out.push(payload.len() as u8);
    } else {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    }
    out.extend_from_slice(type_bytes);
    out.extend_from_slice(payload);
    out
}

fn wrap_type5_tlv(ndef_msg: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(USER_EEPROM_BYTES);
    // Standard 4-byte Type 5 Capability Container (E1 40 FF 00)
    out.extend_from_slice(&[0xE1, 0x40, 0xFF, 0x00]);
    out.push(0x03); // NDEF Message TLV
    if ndef_msg.len() < 0xFF {
        out.push(ndef_msg.len() as u8);
    } else if ndef_msg.len() <= u16::MAX as usize {
        out.push(0xFF);
        out.extend_from_slice(&(ndef_msg.len() as u16).to_be_bytes());
    } else {
        return Err("NDEF 消息过大".to_string());
    }
    out.extend_from_slice(ndef_msg);
    out.push(0xFE); // Terminator TLV

    if out.len() > USER_EEPROM_BYTES {
        return Err(format!(
            "生成的镜像 ({} 字节) 超出最大用户区 {USER_EEPROM_BYTES} 字节",
            out.len()
        ));
    }
    out.resize(USER_EEPROM_BYTES, 0);
    Ok(out)
}

pub fn parse_type5_ndef(raw: &[u8]) -> Vec<NdefKind> {
    let mut out = Vec::new();
    if raw.len() < 6 || (raw[0] != 0xE1 && raw[0] != 0xE2) {
        return out;
    }

    let mut pos = if raw[0] == 0xE2 { 8 } else { 4 };
    while pos < raw.len() {
        let tag = raw[pos];
        pos += 1;
        match tag {
            0x00 => continue, // NULL TLV
            0xFE => break,    // Terminator TLV
            _ => {
                if pos >= raw.len() {
                    break;
                }
                let len = if raw[pos] == 0xFF {
                    if pos + 2 >= raw.len() {
                        break;
                    }
                    let l = u16::from_be_bytes([raw[pos + 1], raw[pos + 2]]) as usize;
                    pos += 3;
                    l
                } else {
                    let l = raw[pos] as usize;
                    pos += 1;
                    l
                };
                if pos + len > raw.len() {
                    break;
                }
                if tag == 0x03 {
                    decode_ndef_message(&raw[pos..pos + len], &mut out);
                }
                pos += len;
            }
        }
    }
    out
}

fn decode_ndef_message(msg: &[u8], out: &mut Vec<NdefKind>) {
    let mut pos = 0usize;
    while pos + 3 <= msg.len() {
        let hdr = msg[pos];
        let me = (hdr & 0x40) != 0;
        let sr = (hdr & 0x10) != 0;
        let il = (hdr & 0x08) != 0;
        let tnf = hdr & 0x07;
        pos += 1;

        if pos >= msg.len() {
            break;
        }
        let type_len = msg[pos] as usize;
        pos += 1;

        let payload_len = if sr {
            if pos >= msg.len() {
                break;
            }
            let l = msg[pos] as usize;
            pos += 1;
            l
        } else {
            if pos + 4 > msg.len() {
                break;
            }
            let l = u32::from_be_bytes([msg[pos], msg[pos + 1], msg[pos + 2], msg[pos + 3]])
                as usize;
            pos += 4;
            l
        };

        let id_len = if il {
            if pos >= msg.len() {
                break;
            }
            let l = msg[pos] as usize;
            pos += 1;
            l
        } else {
            0
        };

        if pos + type_len + id_len + payload_len > msg.len() {
            break;
        }
        let type_bytes = &msg[pos..pos + type_len];
        pos += type_len + id_len;
        let payload = &msg[pos..pos + payload_len];
        pos += payload_len;

        let type_str = String::from_utf8_lossy(type_bytes).to_string();
        if tnf == 0x01 && type_bytes == b"T" && !payload.is_empty() {
            let status = payload[0];
            let utf16 = (status & 0x80) != 0;
            let lang_len = (status & 0x3F) as usize;
            if 1 + lang_len <= payload.len() {
                let lang = String::from_utf8_lossy(&payload[1..1 + lang_len]).to_string();
                let text_bytes = &payload[1 + lang_len..];
                let text = if utf16 {
                    let units: Vec<u16> = text_bytes
                        .chunks_exact(2)
                        .map(|c| u16::from_be_bytes([c[0], c[1]]))
                        .collect();
                    String::from_utf16_lossy(&units)
                } else {
                    String::from_utf8_lossy(text_bytes).to_string()
                };
                out.push(NdefKind::Text { lang, text });
            }
        } else if tnf == 0x01 && type_bytes == b"U" && !payload.is_empty() {
            let code = payload[0] as usize;
            let prefix = URI_PREFIXES.get(code).copied().unwrap_or("");
            let rest = String::from_utf8_lossy(&payload[1..]);
            out.push(NdefKind::Uri {
                uri: format!("{prefix}{rest}"),
            });
        } else if tnf == 0x04 {
            let preview = summarize_external_payload(payload);
            out.push(NdefKind::External {
                type_name: type_str,
                preview,
            });
        } else {
            out.push(NdefKind::Other {
                tnf,
                type_name: type_str,
                len: payload.len(),
            });
        }

        if me {
            break;
        }
    }
}

fn summarize_external_payload(payload: &[u8]) -> String {
    // Try length-prefixed ASCII chunks first (matches Xiaomi Mi Connect Protobuf fields
    // without picking up adjacent wire-tag bytes like '8', 'e', 'y').
    let mut tokens: Vec<String> = Vec::new();
    let mut i = 1usize;
    while i < payload.len() {
        let len = payload[i - 1] as usize;
        if (4..=64).contains(&len) && i + len <= payload.len() {
            let slice = &payload[i..i + len];
            if slice.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
                tokens.push(String::from_utf8_lossy(slice).to_string());
                i += len + 1;
                continue;
            }
        }
        i += 1;
    }

    if !tokens.is_empty() {
        return tokens.join(" · ");
    }

    let mut cur = String::new();
    for &b in payload {
        if (0x20..=0x7E).contains(&b) {
            cur.push(b as char);
        } else if !cur.is_empty() {
            if cur.len() >= 4 {
                tokens.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.len() >= 4 {
        tokens.push(cur);
    }
    if !tokens.is_empty() {
        tokens.join(" · ")
    } else {
        format!("{} 字节二进制数据", payload.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_record_roundtrip() {
        let img = encode_type5_text("zh", "你好 MP14Tools").unwrap();
        assert_eq!(img.len(), USER_EEPROM_BYTES);
        let parsed = parse_type5_ndef(&img);
        assert_eq!(
            parsed,
            vec![NdefKind::Text {
                lang: "zh".to_string(),
                text: "你好 MP14Tools".to_string(),
            }]
        );
    }

    #[test]
    fn uri_record_roundtrip_uses_https_prefix_code() {
        let img = encode_type5_uri("https://github.com/Aragamiz/MP14tools").unwrap();
        assert_eq!(img.len(), USER_EEPROM_BYTES);
        // Header 4B (CC) + TLV 2B (03 len) + NDEF D1 01 payload_len U 04 ...
        assert_eq!(img[10], 0x04); // https:// prefix code
        let parsed = parse_type5_ndef(&img);
        assert_eq!(
            parsed,
            vec![NdefKind::Uri {
                uri: "https://github.com/Aragamiz/MP14tools".to_string(),
            }]
        );
    }

    #[test]
    fn parses_xiaomi_external_ndef_header() {
        let mut img = vec![0u8; USER_EEPROM_BYTES];
        let payload = b"xiaomi_payload";
        let ext = b"com.xiaomi.mi_connect_service:externaltype";
        // D4 = MB|ME|SR|TNF=4, type_len, payload_len
        let mut msg = vec![0xD4, ext.len() as u8, payload.len() as u8];
        msg.extend_from_slice(ext);
        msg.extend_from_slice(payload);
        img[0..4].copy_from_slice(&[0xE1, 0x40, 0x80, 0x09]);
        img[4] = 0x03;
        img[5] = msg.len() as u8;
        img[6..6 + msg.len()].copy_from_slice(&msg);
        img[6 + msg.len()] = 0xFE;

        let parsed = parse_type5_ndef(&img);
        assert_eq!(parsed.len(), 1);
        match &parsed[0] {
            NdefKind::External { type_name, preview } => {
                assert_eq!(type_name, "com.xiaomi.mi_connect_service:externaltype");
                assert_eq!(preview, "xiaomi_payload");
            }
            other => panic!("unexpected parsed kind: {other:?}"),
        }
    }

    #[test]
    fn parses_xiaomi_protobuf_external_strings_without_tag_bleed() {
        let raw_payload: &[u8] = &[
            0x0a, 0x4e, 0x08, 0x01, 0x10, 0x0d, 0x22, 0x01, 0x03, 0x2a, 0x09, b'M', b'I', b'-',
            b'N', b'F', b'C', b'T', b'A', b'G', 0x38, 0x0f, 0x4a, 0x34, 0x27, 0x17, 0x00, 0x00,
            0x00, 0x03, 0x00, 0x0e, b'T', b'A', b'G', b'_', b'D', b'I', b'S', b'C', b'O', b'V',
            b'E', b'R', b'E', b'D', 0x65, 0x06, b'M', b'I', b'R', b'R', b'O', b'R', 0x01, 0x11,
            b'A', b'8', b':', b'7', b'2', b':', b'4', b'D', b':', b'4', b'6', b':', b'4', b'3',
            b':', b'D', b'E', 0x79, 0x01, 0x01,
        ];
        assert_eq!(
            summarize_external_payload(raw_payload),
            "MI-NFCTAG · TAG_DISCOVERED · MIRROR · A8:72:4D:46:43:DE"
        );
    }
}
