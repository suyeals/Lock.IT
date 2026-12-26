//! Settings, protected apps, trusted devices and the PIN hash. Reads the
//! original Python version's `config.json` as is.

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use subtle::ConstantTimeEq;

const CONFIG_VERSION: u32 = 7;
const PBKDF2_ITERATIONS: u32 = 310_000;
/// Choices for how long a trusted device may be silent before apps lock.
pub const AWAY_SECONDS: [u32; 5] = [15, 30, 60, 120, 300];
pub const INTERVALS: [u32; 4] = [250, 350, 500, 1000];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub close_to_tray: bool,
    pub start_hidden_at_startup: bool,
    pub confirm_remove: bool,
    pub enable_global_hotkey: bool,
    pub hide_notifications: bool,
    pub monitor_ms: u32,
    pub away_seconds: u32,
    pub theme: Theme,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            start_hidden_at_startup: true,
            confirm_remove: true,
            enable_global_hotkey: true,
            hide_notifications: true,
            monitor_ms: 350,
            away_seconds: 30,
            theme: Theme::System,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct App {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub path: String,
    #[serde(default = "yes")]
    pub relock_on_close: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub address: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PinRecord {
    pub algorithm: String,
    pub iterations: u32,
    pub salt: String,
    pub hash: String,
}

impl PinRecord {
    pub fn create(pin: &str) -> Self {
        let mut salt = [0u8; 16];
        getrandom::fill(&mut salt).expect("Windows random generator unavailable");
        Self {
            algorithm: "pbkdf2_hmac_sha256".into(),
            iterations: PBKDF2_ITERATIONS,
            salt: B64.encode(salt),
            hash: B64.encode(derive(pin, &salt, PBKDF2_ITERATIONS)),
        }
    }

    pub fn verify(&self, pin: &str) -> bool {
        let (Ok(salt), Ok(expected)) = (B64.decode(&self.salt), B64.decode(&self.hash)) else {
            return false;
        };
        self.iterations > 0 && bool::from(derive(pin, &salt, self.iterations).ct_eq(&expected[..]))
    }
}

fn derive(pin: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    pbkdf2::pbkdf2_hmac_array::<sha2::Sha256, 32>(pin.as_bytes(), salt, iterations)
}

pub fn valid_pin(pin: &str) -> bool {
    (4..=12).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Config {
    pub config_version: u32,
    /// Opens protected apps.
    pub pin: Option<PinRecord>,
    /// Opens the Lock.IT window, and is needed to exit from the tray.
    pub app_pin: Option<PinRecord>,
    pub protected_apps: Vec<App>,
    pub start_with_windows: bool,
    pub settings: Settings,
    pub trusted_devices: Vec<TrustedDevice>,
    /// Apps locked by hand that still need the PIN, kept across restarts.
    pub pin_required: Vec<String>,
}

pub fn new_id() -> String {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).expect("Windows random generator unavailable");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `LOCKIT_CONFIG_DIR` keeps test runs away from the real configuration.
pub fn dir() -> PathBuf {
    if let Some(d) = std::env::var_os("LOCKIT_CONFIG_DIR") {
        return d.into();
    }
    app_data().join("Lock.IT")
}

fn app_data() -> PathBuf {
    std::env::var_os("APPDATA").unwrap_or_default().into()
}

/// First run after Window Guard 1.0: take over its PIN, apps, devices and
/// settings. The old folder is left as it was.
pub fn import_window_guard() {
    let (old, new) = (app_data().join("WindowGuard"), dir());
    if std::env::var_os("LOCKIT_CONFIG_DIR").is_some()
        || new.join("config.json").exists()
        || !old.join("config.json").exists()
    {
        return;
    }
    let _ = std::fs::create_dir_all(&new);
    for f in ["hidden.json", "config.json"] {
        let _ = std::fs::copy(old.join(f), new.join(f));
    }
}

impl Config {
    pub fn load(dir: &Path) -> Self {
        let file = dir.join("config.json");
        // Another program, such as a backup, may hold the file for a moment.
        // Taking that for "no configuration" would lose the PIN at the next save.
        let bytes = match retry(|| std::fs::read(&file)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Self {
                    config_version: CONFIG_VERSION,
                    ..Self::default()
                };
            }
            r => r.unwrap_or_default(),
        };
        let text = String::from_utf8_lossy(&bytes);
        match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
            Ok(v) if v.is_object() => Self::from_value(&v),
            _ => {
                // Keep the damaged file so the PIN and app list can be recovered.
                let _ = std::fs::copy(&file, dir.join("config.damaged.json"));
                Self {
                    config_version: CONFIG_VERSION,
                    ..Self::default()
                }
            }
        }
    }

    /// Takes each part on its own, so one bad entry doesn't discard the rest.
    fn from_value(v: &Value) -> Self {
        fn part<T: serde::de::DeserializeOwned>(v: &Value, key: &str) -> Option<T> {
            serde_json::from_value(v.get(key)?.clone()).ok()
        }
        fn items<T: serde::de::DeserializeOwned>(v: &Value, key: &str) -> Vec<T> {
            v.get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|x| serde_json::from_value(x.clone()).ok())
                .collect()
        }
        let mut apps: Vec<App> = items(v, "protected_apps");
        if apps.is_empty() {
            // Pre-0.3 files held a single target.
            if let Some(path) = v.get("target_path").and_then(Value::as_str) {
                apps.push(App {
                    id: String::new(),
                    name: String::new(),
                    path: path.trim().into(),
                    relock_on_close: true,
                });
            }
        }
        for a in &mut apps {
            if a.name.trim().is_empty() {
                a.name = file_name(&a.path);
            }
            if a.id.is_empty() {
                a.id = new_id();
            }
        }
        apps.retain(|a| !a.name.trim().is_empty());
        let mut settings: Settings = part(v, "settings").unwrap_or_default();
        if !INTERVALS.contains(&settings.monitor_ms) {
            settings.monitor_ms = 350;
        }
        // Debug builds accept any value so that tests don't take minutes.
        if !cfg!(debug_assertions) && !AWAY_SECONDS.contains(&settings.away_seconds) {
            settings.away_seconds = 30;
        }
        Self {
            config_version: CONFIG_VERSION,
            pin: part(v, "pin"),
            app_pin: part(v, "app_pin"),
            protected_apps: apps,
            start_with_windows: part(v, "start_with_windows").unwrap_or(false),
            settings,
            trusted_devices: items(v, "trusted_devices"),
            pin_required: items(v, "pin_required"),
        }
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        write_atomic(
            &dir.join("config.json"),
            &serde_json::to_string_pretty(self)?,
        )
    }
}

pub fn write_atomic(file: &Path, text: &str) -> std::io::Result<()> {
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = file.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?; // or a power cut could leave an empty file behind
    drop(f);
    retry(|| std::fs::rename(&tmp, file))
}

fn retry<T>(f: impl Fn() -> std::io::Result<T>) -> std::io::Result<T> {
    for _ in 0..10 {
        match f() {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            r => return r,
        }
    }
    f()
}

/// Added to window class and mutex names, so that test runs of a debug build
/// don't meet each other or the copy that is really in use.
pub fn instance_name(base: &str) -> windows::core::HSTRING {
    let suffix = if cfg!(debug_assertions) {
        std::env::var("LOCKIT_INSTANCE").unwrap_or_default()
    } else {
        String::new()
    };
    format!("{base}{suffix}").into()
}

pub fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `firefox.exe` reads better as `firefox`.
pub fn display_name(exe: &str) -> &str {
    match exe.len().checked_sub(4) {
        Some(n) if n > 0 && exe.is_char_boundary(n) && exe[n..].eq_ignore_ascii_case(".exe") => {
            &exe[..n]
        }
        _ => exe,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_a_pin_hashed_by_the_python_version() {
        // hashlib.pbkdf2_hmac("sha256", b"4821", bytes(range(16)), 310000)
        let rec = PinRecord {
            algorithm: "pbkdf2_hmac_sha256".into(),
            iterations: 310_000,
            salt: "AAECAwQFBgcICQoLDA0ODw==".into(),
            hash: "tcGJWSbmlzI2X58BbZmcDsxiKNmEVEuKIKIOSzrs11w=".into(),
        };
        assert!(rec.verify("4821"));
        assert!(!rec.verify("4822"));
    }

    #[test]
    fn new_pins_round_trip() {
        let rec = PinRecord::create("123456");
        assert!(rec.verify("123456") && !rec.verify("123457") && !rec.verify(""));
        assert!(
            valid_pin("1234")
                && !valid_pin("123")
                && !valid_pin("12a4")
                && !valid_pin("1234567890123")
        );
    }

    #[test]
    fn imports_original_config_and_survives_bad_entries() {
        let v = serde_json::json!({
            "config_version": 5, "pin": null, "start_with_windows": true,
            "protected_apps": [{"id":"x","name":"firefox.exe","path":"C:\\f\\firefox.exe","relock_on_close":true}, 7, {"path":"C:\\a\\b.exe"}],
            "settings": {"close_to_tray": false, "enable_global_hotkey": false, "monitor_ms": 123}
        });
        let c = Config::from_value(&v);
        assert_eq!(c.protected_apps.len(), 2);
        assert_eq!(c.protected_apps[0].id, "x");
        assert_eq!(c.protected_apps[1].name, "b.exe");
        assert!(!c.settings.close_to_tray && !c.settings.enable_global_hotkey);
        assert_eq!(c.settings.monitor_ms, 350);
        assert!(c.trusted_devices.is_empty() && c.start_with_windows);
    }

    #[test]
    fn away_times_survive_a_reload() {
        for s in AWAY_SECONDS {
            let c = Config {
                settings: Settings {
                    away_seconds: s,
                    ..Default::default()
                },
                ..Default::default()
            };
            assert_eq!(
                Config::from_value(&serde_json::to_value(&c).unwrap())
                    .settings
                    .away_seconds,
                s
            );
        }
        assert!(AWAY_SECONDS.contains(&Settings::default().away_seconds));
    }

    #[test]
    fn damaged_files_are_kept_and_saving_replaces_them() {
        let dir = std::env::temp_dir().join(format!("lockit-test-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), [0u8, 0xff, 0]).unwrap();
        assert!(Config::load(&dir).pin.is_none());
        assert_eq!(
            std::fs::read(dir.join("config.damaged.json")).unwrap(),
            [0u8, 0xff, 0]
        );
        let c = Config {
            start_with_windows: true,
            ..Default::default()
        };
        c.save(&dir).unwrap();
        assert!(Config::load(&dir).start_with_windows);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn display_names() {
        assert_eq!(display_name("firefox.EXE"), "firefox");
        assert_eq!(display_name(".exe"), ".exe");
        assert_eq!(display_name("é.x"), "é.x");
    }
}
