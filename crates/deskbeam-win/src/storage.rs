//! `%LOCALAPPDATA%\DeskBeam\config.json` (same file and keys as DeskBeam 0.x), DPAPI-protected
//! pairing secrets and the `HKCU\…\Run\DeskBeam` autostart entry.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use deskbeam_core::config::{Config, PairedMac};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HLOCAL};
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ};

pub struct Store {
    path: PathBuf,
    cfg: Mutex<Config>,
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("DeskBeam")
}

impl Store {
    pub fn load() -> Arc<Store> {
        let path = data_dir().join("config.json");
        let text = std::fs::read_to_string(&path).ok();
        // Pairings from before protocol v3 are about to go: keep the original once, for going back to DeskBeam 1.x.
        let backup = path.with_file_name("config.v1.bak.json");
        if text.as_deref().is_some_and(Config::drops_pairings) && !backup.exists() {
            let _ = std::fs::copy(&path, &backup);
        }
        let store = Arc::new(Store { cfg: Mutex::new(Config::from_json(text.as_deref().unwrap_or(""))), path });
        if text.is_none() {
            store.save(); // persist the new clientId right away
        }
        store
    }

    pub fn get(&self) -> Config {
        self.cfg.lock().unwrap().clone()
    }

    /// Mutates the config and writes it atomically (temp file + rename).
    pub fn update(&self, f: impl FnOnce(&mut Config)) {
        let json = {
            let mut c = self.cfg.lock().unwrap();
            f(&mut c);
            c.to_json()
        };
        self.write(&json);
    }

    pub fn save(&self) {
        let json = self.cfg.lock().unwrap().to_json();
        self.write(&json);
    }

    fn write(&self, json: &str) {
        // ponytail: concurrent writers serialize on the config mutex only for the snapshot; last write wins.
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }

    /// Decrypted sharedSecret of a paired Mac; None if unknown or not decryptable (other user / PC).
    pub fn secret(&self, device_id: &str) -> Option<String> {
        let enc = self.cfg.lock().unwrap().find_paired(device_id)?.encrypted_secret.clone();
        unprotect(&enc)
    }

    /// The Noise PSK of a paired Mac.
    pub fn psk(&self, device_id: &str) -> Option<[u8; 32]> {
        self.secret(device_id).and_then(|s| deskbeam_core::secure::secret_psk(&s))
    }

    pub fn upsert_paired(&self, device_id: &str, name: &str, secret: &str, host: &str, port: u16) {
        let Some(encrypted) = protect(secret) else { return };
        self.update(|c| {
            if c.find_paired(device_id).is_none() {
                c.paired_macs.push(PairedMac { device_id: device_id.to_string(), ..Default::default() });
            }
            let m = c.find_paired_mut(device_id).unwrap();
            m.device_name = name.to_string();
            m.encrypted_secret = encrypted;
            m.last_host = Some(host.to_string());
            m.last_port = port as i32;
            m.protocol = deskbeam_core::config::PAIRING_PROTOCOL;
        });
    }

    pub fn update_last_endpoint(&self, device_id: &str, name: Option<&str>, host: &str, port: u16) {
        self.update(|c| {
            if let Some(m) = c.find_paired_mut(device_id) {
                if let Some(n) = name.filter(|n| !n.trim().is_empty()) {
                    m.device_name = n.to_string();
                }
                m.last_host = Some(host.to_string());
                m.last_port = port as i32;
            }
        });
    }

}

// ------------------------------------------------------------------ DPAPI (CurrentUser, no entropy: same as .NET ProtectedData)

fn blob_to_vec(blob: &CRYPT_INTEGER_BLOB) -> Vec<u8> {
    let v = unsafe { std::slice::from_raw_parts(blob.pbData, blob.cbData as usize).to_vec() };
    unsafe {
        let _ = LocalFree(HLOCAL(blob.pbData as *mut _));
    }
    v
}

pub fn protect(secret: &str) -> Option<String> {
    let input = CRYPT_INTEGER_BLOB { cbData: secret.len() as u32, pbData: secret.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe { CryptProtectData(&input, PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()? };
    Some(B64.encode(blob_to_vec(&out)))
}

pub fn unprotect(encrypted_b64: &str) -> Option<String> {
    let bytes = B64.decode(encrypted_b64.trim()).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let input = CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe { CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()? };
    String::from_utf8(blob_to_vec(&out)).ok()
}

// ------------------------------------------------------------------ autostart: HKCU\Software\Microsoft\Windows\CurrentVersion\Run\DeskBeam

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("DeskBeam");

pub fn autostart_enabled() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
}

pub fn set_autostart(enabled: bool) {
    unsafe {
        if enabled {
            let Ok(exe) = std::env::current_exe() else { return };
            let value = HSTRING::from(format!("\"{}\"", exe.display()));
            let data = value.as_wide();
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, REG_SZ.0, Some(data.as_ptr() as *const _), ((data.len() + 1) * 2) as u32);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
        }
    }
}

/// Keeps the Run entry pointing at the current exe (moved by the user, or after an update).
pub fn refresh_autostart() {
    if autostart_enabled() {
        set_autostart(true);
    }
}

// ------------------------------------------------------------------ diagnostics log: %LOCALAPPDATA%\DeskBeam\deskbeam.log

static TO_STDERR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Headless modes (`--selftest-host`): log lines go to stderr, and deskbeam.log is never touched.
pub fn log_to_stderr() {
    TO_STDERR.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Appends one line (the file is reset once it passes 1 MB). There is no console window to print to.
pub fn log(msg: &str) {
    use std::io::Write;
    if TO_STDERR.load(std::sync::atomic::Ordering::Relaxed) {
        eprintln!("log: {msg}");
        return;
    }
    let path = data_dir().join("deskbeam.log");
    if std::fs::metadata(&path).map(|m| m.len() > 1 << 20).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "[{secs}] {msg}");
    }
}
