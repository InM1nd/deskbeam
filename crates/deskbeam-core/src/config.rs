//! `%LOCALAPPDATA%\DeskBeam\config.json`. Key names are camelCase and identical to DeskBeam 0.x
//! (.NET `JsonSerializerDefaults.Web`), so an update keeps the settings and the clientId. Pairings made before
//! protocol v3 are dropped: their secrets travelled in clear text, and v3 never uses them.

use serde::{Deserialize, Serialize};

use crate::hotkey::Hotkey;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PairedMac {
    pub device_id: String,
    pub device_name: String,
    /// Base64 of the DPAPI (CurrentUser, no entropy) protected UTF-8 sharedSecret.
    pub encrypted_secret: String,
    pub last_host: Option<String>,
    /// Kept as i32 like 0.x wrote it: an out-of-range value must not make the whole file unreadable.
    pub last_port: i32,
    /// Wire protocol the pairing was made with; anything but [`PAIRING_PROTOCOL`] is discarded on load.
    /// Missing (written before v3) means 0, not the struct default.
    #[serde(default)]
    pub protocol: u32,
}

/// Pairings made over protocol v3 (Noise) are the only ones used.
pub const PAIRING_PROTOCOL: u32 = 3;

impl Default for PairedMac {
    fn default() -> Self {
        PairedMac {
            device_id: String::new(),
            device_name: String::new(),
            encrypted_secret: String::new(),
            last_host: None,
            last_port: 0,
            protocol: PAIRING_PROTOCOL,
        }
    }
}

impl PairedMac {
    pub fn last_endpoint(&self) -> Option<(String, u16)> {
        let host = self.last_host.as_deref().filter(|h| !h.is_empty())?;
        let port = u16::try_from(self.last_port).ok().filter(|p| *p > 0)?;
        Some((host.to_string(), port))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    /// Persistent client UUID sent as clientId in hello/auth/pair.
    pub client_id: String,
    pub paired_macs: Vec<PairedMac>,
    /// Optional manual `host[:port]` (networks where mDNS is blocked, Tailscale, ...).
    pub manual_host: Option<String>,
    /// `\\.\DISPLAYn` device name of the viewer monitor; None = primary.
    #[serde(rename = "preferredMonitorDeviceName")]
    pub preferred_monitor: Option<String>,
    pub start_fullscreen: bool,
    /// Default scaling: false = Fit (letterbox), true = Fill (crop).
    pub fill_mode: bool,
    /// Remote control: Windows Ctrl is sent as Mac Cmd (and Win as Ctrl).
    pub swap_ctrl_cmd: bool,
    pub auto_update_check: bool,
    pub muted: bool,
    /// Shared text clipboard with the Mac (Protocol §2.8).
    pub sync_clipboard: bool,
    /// Open PC (Protocol §6): a paired Mac may show and control this PC.
    pub allow_open_pc: bool,
    /// TVs this PC's screen is shared to (Protocol §7), the last used one last. Apart from the Macs: nothing may
    /// dial a TV as if it were one.
    #[serde(rename = "pairedTvs")]
    pub paired_tvs: Vec<PairedMac>,
    /// The PC's sound goes to the TV with the picture.
    pub tv_sound: bool,
    /// ... and the PC itself is silent meanwhile.
    pub tv_mute_pc: bool,
    /// `\\.\DISPLAYn` shown on the TV; None = the primary one. Only ever what the user picked.
    pub tv_monitor: Option<String>,
    #[serde(flatten)]
    pub tv_picture: Picture,
    /// Frame rate and the like over the picture.
    pub tv_stats: bool,
    /// Starts and stops sharing to the TV, see [`Hotkey`].
    pub tv_hotkey: String,
    /// `ru`, `en`, or empty for the language of Windows.
    pub language: String,
}

/// What the picture on a TV costs and how it looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Picture {
    /// Lines at most: 1080, 1440 or 2160. The picture is never made larger than the screen it comes from.
    #[serde(rename = "tvHeight")]
    pub height: u32,
    #[serde(rename = "tvMbps")]
    pub mbps: u32,
    /// The encoder's finest mode instead of its quick one.
    #[serde(rename = "tvFine")]
    pub fine: bool,
}

impl Picture {
    pub const HEIGHTS: [u32; 3] = [1080, 1440, 2160];
    pub const MBPS: std::ops::RangeInclusive<u32> = 10..=100;
    pub const GAME: Picture = Picture { height: 1440, mbps: 30, fine: false };
    pub const QUALITY: Picture = Picture { height: 2160, mbps: 90, fine: true };
    pub const WEAK_WIFI: Picture = Picture { height: 1080, mbps: 15, fine: false };

    /// As it comes out of a screen with this many lines: the smallest height that already covers it.
    pub fn on(self, lines: u32) -> Picture {
        let most = Self::HEIGHTS.into_iter().find(|h| *h >= lines).unwrap_or(2160);
        Picture { height: self.height.min(most), ..self }
    }
}

impl Default for Picture {
    fn default() -> Self {
        Picture::GAME
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            client_id: new_client_id(),
            paired_macs: Vec::new(),
            manual_host: None,
            preferred_monitor: None,
            start_fullscreen: true,
            fill_mode: false,
            swap_ctrl_cmd: false,
            auto_update_check: true,
            muted: false,
            sync_clipboard: true,
            allow_open_pc: true,
            paired_tvs: Vec::new(),
            tv_sound: true,
            tv_mute_pc: false,
            tv_monitor: None,
            tv_picture: Picture::default(),
            tv_stats: false,
            tv_hotkey: Hotkey::default().to_string(),
            language: String::new(),
        }
    }
}

pub fn new_client_id() -> String {
    uuid::Uuid::new_v4().hyphenated().to_string()
}

impl Config {
    /// Always returns a valid config: a fresh one for empty/corrupt JSON.
    pub fn from_json(json: &str) -> Config {
        let mut c: Config = serde_json::from_str(json).unwrap_or_default();
        if uuid::Uuid::parse_str(&c.client_id).is_err() {
            c.client_id = new_client_id();
        }
        c.paired_macs.retain(|m| !m.device_id.is_empty() && m.protocol == PAIRING_PROTOCOL);
        c.paired_tvs.retain(|t| !t.device_id.is_empty() && t.protocol == PAIRING_PROTOCOL);
        if c.manual_host.as_deref().is_some_and(|h| h.trim().is_empty()) {
            c.manual_host = None;
        }
        let p = &mut c.tv_picture;
        if !Picture::HEIGHTS.contains(&p.height) {
            p.height = Picture::default().height;
        }
        p.mbps = p.mbps.clamp(*Picture::MBPS.start(), *Picture::MBPS.end());
        c.tv_hotkey = c.tv_hotkey.parse::<Hotkey>().unwrap_or_default().to_string();
        c
    }

    /// True when [`Config::from_json`] would drop pairings an older DeskBeam still uses: the caller keeps a copy of
    /// the file, so that going back to that version does not mean pairing again.
    pub fn drops_pairings(json: &str) -> bool {
        serde_json::from_str::<Config>(json).is_ok_and(|c| c.paired_macs.iter().any(|m| !m.device_id.is_empty() && m.protocol != PAIRING_PROTOCOL))
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("config serializes")
    }

    pub fn find_paired(&self, device_id: &str) -> Option<&PairedMac> {
        self.paired_macs.iter().find(|m| m.device_id.eq_ignore_ascii_case(device_id))
    }

    pub fn find_paired_mut(&mut self, device_id: &str) -> Option<&mut PairedMac> {
        self.paired_macs.iter_mut().find(|m| m.device_id.eq_ignore_ascii_case(device_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Literal config written by DeskBeam 0.2.0 (C#).
    const V020: &str = r#"{
  "clientId": "6f1c1e9e-6a55-4a8e-9a49-0c2a3b4c5d6e",
  "pairedMacs": [
    {
      "deviceId": "0a1b2c3d4e5f",
      "deviceName": "MacBook Pro",
      "encryptedSecret": "AQAAANCMnd8BFdERjHoAwE/Cl+s=",
      "lastHost": "192.168.1.42",
      "lastPort": 57820
    },
    { "deviceId": "", "deviceName": "broken", "encryptedSecret": "", "lastHost": null, "lastPort": 0 }
  ],
  "manualHost": null,
  "preferredMonitorDeviceName": "\\\\.\\DISPLAY2",
  "startFullscreen": false,
  "autoUpdateCheck": true,
  "swapCtrlCmd": true
}"#;

    #[test]
    fn reads_v020_config_but_drops_its_pairings() {
        let c = Config::from_json(V020);
        assert_eq!(c.client_id, "6f1c1e9e-6a55-4a8e-9a49-0c2a3b4c5d6e");
        assert!(c.paired_macs.is_empty(), "v2 pairings must not be used");
        assert!(c.allow_open_pc, "missing key defaults to on");
        assert!(Config::drops_pairings(V020));
        assert!(!Config::drops_pairings(&c.to_json()) && !Config::drops_pairings("") && !Config::drops_pairings("{"));
        assert_eq!(c.preferred_monitor.as_deref(), Some(r"\\.\DISPLAY2"));
        assert!(!c.start_fullscreen);
        assert!(c.swap_ctrl_cmd);
        assert!(c.auto_update_check);
        assert!(!c.fill_mode);
        assert!(!c.muted);
        assert!(c.sync_clipboard, "missing key defaults to on");
    }

    #[test]
    fn keeps_v3_pairings() {
        let json = V020.replace(r#""lastPort": 57820"#, r#""lastPort": 57820, "protocol": 3"#);
        let c = Config::from_json(&json);
        assert_eq!(c.paired_macs.len(), 1);
        let m = c.find_paired("0A1B2C3D4E5F").unwrap();
        assert_eq!(m.device_name, "MacBook Pro");
        assert_eq!(m.encrypted_secret, "AQAAANCMnd8BFdERjHoAwE/Cl+s=");
        assert_eq!(m.last_endpoint(), Some(("192.168.1.42".to_string(), 57820)));
        assert_eq!(Config::from_json(&json.replace(r#""protocol": 3"#, r#""protocol": 2"#)).paired_macs.len(), 0);
    }

    #[test]
    fn round_trips_with_same_keys() {
        let c = Config::from_json(&V020.replace(r#""lastPort": 57820"#, r#""lastPort": 57820, "protocol": 3"#));
        assert_eq!(c.paired_macs.len(), 1);
        let json = c.to_json();
        for key in ["clientId", "pairedMacs", "deviceId", "encryptedSecret", "lastHost", "lastPort", "preferredMonitorDeviceName", "startFullscreen", "swapCtrlCmd", "autoUpdateCheck", "fillMode", "muted", "syncClipboard", "allowOpenPc", "protocol", "pairedTvs", "tvSound", "tvMutePc", "tvMonitor", "tvHeight", "tvMbps", "tvFine", "tvStats", "tvHotkey", "language"] {
            assert!(json.contains(&format!("\"{key}\"")), "missing {key}");
        }
        assert_eq!(Config::from_json(&json), c);
    }

    #[test]
    fn tvs_are_not_macs() {
        let mut c = Config::default();
        c.paired_tvs.push(PairedMac { device_id: "0a1b2c3d4e5f".into(), ..Default::default() });
        let c = Config::from_json(&c.to_json());
        assert_eq!(c.paired_tvs.len(), 1);
        assert!(c.find_paired("0a1b2c3d4e5f").is_none());
        assert!(Config::from_json(V020).tv_sound, "missing key defaults to on");
    }

    #[test]
    fn picture_settings() {
        let c = Config::from_json(V020);
        assert_eq!((c.tv_picture, c.tv_hotkey.as_str(), c.tv_monitor.is_none()), (Picture::GAME, "Ctrl+Alt+T", true), "missing keys");
        let c = Config::from_json(r#"{"tvHeight":999,"tvMbps":5000,"tvFine":true,"tvHotkey":"T"}"#);
        assert_eq!(c.tv_picture, Picture { height: 1440, mbps: 100, fine: true });
        assert_eq!(c.tv_hotkey, "Ctrl+Alt+T", "a bare letter would be taken from every program");
        assert_eq!(Picture::QUALITY.on(1440).height, 1440);
        assert_eq!(Picture::QUALITY.on(1600).height, 2160);
        assert_eq!(Picture::GAME.on(768).height, 1080);
        assert_eq!(Picture::WEAK_WIFI.on(2160), Picture::WEAK_WIFI);
    }

    #[test]
    fn corrupt_or_empty_gives_fresh_config() {
        for j in ["", "nope", "[]", r#"{"clientId":"not-a-uuid"}"#] {
            let c = Config::from_json(j);
            assert!(uuid::Uuid::parse_str(&c.client_id).is_ok());
            assert!(c.start_fullscreen && c.auto_update_check && c.sync_clipboard);
            assert!(c.paired_macs.is_empty());
        }
    }

    #[test]
    fn sync_clipboard_can_be_turned_off() {
        let c = Config::from_json(r#"{"syncClipboard":false}"#);
        assert!(!c.sync_clipboard);
        assert!(!Config::from_json(&c.to_json()).sync_clipboard);
    }

    #[test]
    fn bad_port_does_not_lose_pairing() {
        let c = Config::from_json(r#"{"pairedMacs":[{"deviceId":"abc","lastHost":"h","lastPort":70000,"protocol":3}]}"#);
        assert_eq!(c.paired_macs.len(), 1);
        assert_eq!(c.paired_macs[0].last_endpoint(), None);
    }
}
