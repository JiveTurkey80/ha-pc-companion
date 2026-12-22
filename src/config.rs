use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use sysinfo::System;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub mqtt: MqttConfig,
    #[serde(default)]
    pub home_assistant: HomeAssistantConfig,
    #[serde(default)]
    pub dashboard: DashboardConfig,
    #[serde(default)]
    pub device: DeviceConfig,
    #[serde(default)]
    pub polling: PollingConfig,
    #[serde(default)]
    pub commands: CommandsConfig,
    #[serde(default)]
    pub custom_commands: Vec<CustomCommand>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardConfig {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub open_on_startup: bool,
    #[serde(default = "default_dash_width")]
    pub width: u32,
    #[serde(default = "default_dash_height")]
    pub height: u32,
    /// Seconds after hiding the dashboard window before calling WebView2 TrySuspend (0 = disable).
    #[serde(default = "default_suspend_after_secs")]
    pub suspend_after_secs: u64,
    #[serde(default)]
    pub links: Vec<DashboardLink>,
}

impl Default for DashboardConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            open_on_startup: false,
            width: default_dash_width(),
            height: default_dash_height(),
            suspend_after_secs: default_suspend_after_secs(),
            links: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardLink {
    pub name: String,
    pub url: String,
}

fn default_dash_width() -> u32 {
    1440
}

fn default_dash_height() -> u32 {
    920
}

fn default_suspend_after_secs() -> u64 {
    5
}

/// A user-defined command exposed to Home Assistant as a button.
/// Defined in config.toml only; MQTT can trigger it by id but never change what it runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomCommand {
    pub name: String,
    #[serde(default)]
    pub id: Option<String>,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
}

impl CustomCommand {
    pub fn slug(&self) -> String {
        sanitize_slug(self.id.as_deref().unwrap_or(&self.name))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HomeAssistantConfig {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttConfig {
    pub host: String,
    #[serde(default = "default_mqtt_port")]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default = "default_discovery_prefix")]
    pub discovery_prefix: String,
    #[serde(default = "default_base_topic")]
    pub base_topic: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeviceConfig {
    pub name: Option<String>,
    pub node_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PollingConfig {
    #[serde(default = "default_interval_secs")]
    pub interval_secs: u64,
    #[serde(default = "default_idle_threshold_secs")]
    pub idle_threshold_secs: u64,
}

impl Default for PollingConfig {
    fn default() -> Self {
        Self {
            interval_secs: default_interval_secs(),
            idle_threshold_secs: default_idle_threshold_secs(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CommandsConfig {
    #[serde(default)]
    pub allow_shutdown: bool,
}

fn default_mqtt_port() -> u16 {
    1883
}

fn default_discovery_prefix() -> String {
    "homeassistant".to_string()
}

fn default_base_topic() -> String {
    "ha_pc_companion".to_string()
}

fn default_interval_secs() -> u64 {
    10
}

fn default_idle_threshold_secs() -> u64 {
    300
}

impl AppConfig {
    pub fn device_name(&self) -> String {
        if let Some(name) = &self.device.name {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        System::host_name().unwrap_or_else(|| "Windows PC".to_string())
    }

    pub fn node_id(&self) -> String {
        let raw = self
            .device
            .node_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.device_name());
        sanitize_slug(&raw)
    }

    pub fn topic_prefix(&self) -> String {
        format!(
            "{}/{}",
            self.mqtt.base_topic.trim_end_matches('/'),
            self.node_id()
        )
    }

    pub fn dashboard_home_url(&self) -> String {
        let configured = self.dashboard.url.trim();
        if !configured.is_empty() {
            return configured.to_string();
        }
        let ha = self.home_assistant.url.trim();
        if !ha.is_empty() {
            return ha.to_string();
        }
        format!("http://{}/", self.mqtt.host.trim())
    }

    pub fn effective_dashboard_links(&self) -> Vec<DashboardLink> {
        if !self.dashboard.links.is_empty() {
            return self.dashboard.links.clone();
        }
        let home = self.dashboard_home_url();
        // Extract scheme://authority if possible for sensible sibling view shortcuts
        let origin = extract_origin(&home)
            .unwrap_or_else(|| format!("http://{}", self.mqtt.host.trim()));
        vec![
            DashboardLink {
                name: "Home".to_string(),
                url: home,
            },
            DashboardLink {
                name: "Overview".to_string(),
                url: format!("{origin}/lovelace/0"),
            },
            DashboardLink {
                name: "History".to_string(),
                url: format!("{origin}/history"),
            },
            DashboardLink {
                name: "HA Settings".to_string(),
                url: format!("{origin}/config/dashboard"),
            },
        ]
    }
}

fn extract_origin(url: &str) -> Option<String> {
    let scheme_end = url.find("://")?;
    let rest = &url[scheme_end + 3..];
    let host_end = rest.find('/').unwrap_or(rest.len());
    Some(url[..scheme_end + 3 + host_end].to_string())
}

pub fn sanitize_slug(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_underscore = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_underscore = false;
        } else if !last_underscore && !out.is_empty() {
            out.push('_');
            last_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        "windows_pc".to_string()
    } else {
        out
    }
}

pub fn app_data_dir() -> PathBuf {
    if let Some(proj) = ProjectDirs::from("", "", "ha-pc-companion") {
        proj.config_dir().to_path_buf()
    } else {
        PathBuf::from(".")
    }
}

pub fn log_dir() -> PathBuf {
    if let Some(proj) = ProjectDirs::from("", "", "ha-pc-companion") {
        proj.data_local_dir().to_path_buf()
    } else {
        PathBuf::from(".")
    }
}

pub fn resolve_config_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let local = dir.join("config.toml");
            if local.exists() {
                return local;
            }
        }
    }
    let cwd_local = PathBuf::from("config.toml");
    if cwd_local.exists() {
        return cwd_local;
    }
    app_data_dir().join("config.toml")
}

pub fn load_or_create_config() -> Result<(AppConfig, PathBuf, bool)> {
    let path = resolve_config_path();
    if !path.exists() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create config dir {}", parent.display()))?;
        }
        let template = default_config_template();
        fs::write(&path, template)
            .with_context(|| format!("failed to write default config to {}", path.display()))?;
        let cfg: AppConfig = toml::from_str(&default_config_template())?;
        return Ok((cfg, path, true));
    }

    let raw = fs::read_to_string(&path)
        .with_context(|| format!("failed to read config at {}", path.display()))?;
    let cfg: AppConfig = toml::from_str(&raw)
        .with_context(|| format!("failed to parse TOML in {}", path.display()))?;
    Ok((cfg, path, false))
}

pub fn open_in_shell(path: &Path) {
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", &path.to_string_lossy()])
        .spawn();
}

fn default_config_template() -> String {
    let host = System::host_name().unwrap_or_else(|| "Windows PC".to_string());
    let slug = sanitize_slug(&host);
    format!(
        r#"# Home Assistant PC Companion Configuration
# Edit your Mosquitto broker details below and restart the app.

[mqtt]
host = "homeassistant.local"
port = 1883
username = ""
password = ""
discovery_prefix = "homeassistant"
base_topic = "ha_pc_companion"

[device]
name = "{host}"
node_id = "{slug}"

[home_assistant]
# Optional: used for relative camera snapshot URLs like "/api/camera_proxy/camera.front_door"
url = ""
token = ""

[dashboard]
# Built-in native WebView2 dashboard window (left-click tray icon to toggle)
url = "http://homeassistant.local:8123"
open_on_startup = false
width = 1440
height = 920

[polling]
interval_secs = 10
idle_threshold_secs = 300

[commands]
# Set to true to also expose Shutdown and Restart buttons in Home Assistant
allow_shutdown = false
"#
    )
}
