use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub audio: AudioConfig,
    pub silence_trim: SilenceTrimConfig,
    pub eq: EqConfig,
    pub lyrics: LyricsConfig,
    pub stream: StreamConfig,
    pub ui: UiConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub device: String, // "default" or WASAPI endpoint ID
    pub crossfade_ms: u32,
    pub volume: f32,
    pub remember_device_profiles: bool,
    pub auto_switch_device: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SilenceTrimConfig {
    pub enabled: bool,
    pub threshold_db: f32,
    pub min_silence_ms: u64,
    pub tail_pad_ms: u64,
    pub fade_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EqConfig {
    pub enabled: bool,
    pub preset: String,
    pub gains_db: [f32; 10],
    pub manual_preamp_db: f32,
    pub auto_preamp: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LyricsConfig {
    pub auto_fetch: bool,
    pub save_sidecar: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamConfig {
    pub check_update_on_launch: bool,
    pub js_runtime: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub theme: String, // "dark" | "light" | "system"
    pub language: String,
    pub window_width: u32,
    pub window_height: u32,
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub right_panel_visible: bool,
    pub minimize_to_tray: bool,
    pub visualizer_enabled: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            audio: AudioConfig::default(),
            silence_trim: SilenceTrimConfig::default(),
            eq: EqConfig::default(),
            lyrics: LyricsConfig::default(),
            stream: StreamConfig::default(),
            ui: UiConfig::default(),
        }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            device: "default".to_string(),
            crossfade_ms: 3000,
            volume: 0.8,
            remember_device_profiles: true,
            auto_switch_device: false,
        }
    }
}

impl Default for SilenceTrimConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_db: -50.0,
            min_silence_ms: 4000,
            tail_pad_ms: 500,
            fade_ms: 300,
        }
    }
}

impl Default for EqConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: "Flat".to_string(),
            gains_db: [0.0; 10],
            manual_preamp_db: 0.0,
            auto_preamp: true,
        }
    }
}

impl Default for LyricsConfig {
    fn default() -> Self {
        Self {
            auto_fetch: true,
            save_sidecar: false,
        }
    }
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            check_update_on_launch: true,
            js_runtime: "quickjs".to_string(),
        }
    }
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: "dark".to_string(),
            language: "id".to_string(),
            window_width: 1080,
            window_height: 680,
            window_x: None,
            window_y: None,
            right_panel_visible: true,
            minimize_to_tray: false,
            visualizer_enabled: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub roaming_dir: PathBuf,
    pub local_dir: PathBuf,
    pub config_file: PathBuf,
    pub db_file: PathBuf,
    pub bin_dir: PathBuf,
    pub logs_dir: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Self {
        let roaming = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| roaming.clone());

        let roaming_dir = roaming.join("Oplos");
        let local_dir = local.join("Oplos");
        Self {
            config_file: roaming_dir.join("config.toml"),
            db_file: local_dir.join("oplos.db"),
            bin_dir: local_dir.join("bin"),
            logs_dir: local_dir.join("logs"),
            roaming_dir,
            local_dir,
        }
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.roaming_dir)?;
        fs::create_dir_all(&self.local_dir)?;
        fs::create_dir_all(&self.bin_dir)?;
        fs::create_dir_all(&self.logs_dir)?;
        Ok(())
    }
}

impl AppConfig {
    pub fn load_or_default(paths: &AppPaths) -> Self {
        match fs::read_to_string(&paths.config_file) {
            Ok(raw) => toml::from_str(&raw).unwrap_or_default(),
            Err(_) => {
                let cfg = Self::default();
                let _ = cfg.save(paths);
                cfg
            }
        }
    }

    pub fn save(&self, paths: &AppPaths) -> Result<(), String> {
        paths
            .ensure_dirs()
            .map_err(|e| format!("gagal membuat folder konfigurasi: {e}"))?;
        let text = toml::to_string_pretty(self)
            .map_err(|e| format!("gagal serialisasi config.toml: {e}"))?;
        fs::write(&paths.config_file, text)
            .map_err(|e| format!("gagal menulis {:?}: {e}", paths.config_file))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_ui_config_defaults_visualizer_enabled() {
        let raw = r#"
            [ui]
            theme = "light"
            minimize_to_tray = true
        "#;
        let parsed: AppConfig = toml::from_str(raw).expect("valid legacy config");
        assert_eq!(parsed.ui.theme, "light");
        assert!(parsed.ui.minimize_to_tray);
        assert!(parsed.ui.visualizer_enabled);
    }
}
