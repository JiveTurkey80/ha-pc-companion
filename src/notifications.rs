use crate::config::{log_dir, HomeAssistantConfig};
use serde::Deserialize;
use std::fs::{self, File};
use std::io::{BufWriter, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::{info, warn};
use winreg::enums::{HKEY_CURRENT_USER, KEY_WRITE};
use winreg::RegKey;
use winrt_notification::{Duration as ToastDuration, Toast};

pub const APP_USER_MODEL_ID: &str = "HAPcCompanion.Desktop";
const DISPLAY_NAME: &str = "Home Assistant Companion";
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024; // 10 MB

static AUMID_REGISTERED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Deserialize)]
struct NotificationPayload {
    title: Option<String>,
    message: Option<String>,
    #[serde(alias = "body")]
    text: Option<String>,
    #[serde(alias = "snapshot", alias = "url")]
    image: Option<String>,
    /// "hero" (default, large banner at top) or "inline" (below text)
    placement: Option<String>,
    /// "short" (default) or "long"
    duration: Option<String>,
    #[serde(default)]
    silent: bool,
}

/// Registers a per-user AppUserModelId in HKCU so Windows toast notifications display
/// "Home Assistant Companion" and our HA icon instead of "Windows PowerShell".
pub fn ensure_registered() {
    let icon_path = match write_app_icon_png() {
        Ok(p) => Some(p),
        Err(e) => {
            warn!("Failed to write toast app icon PNG: {e}");
            None
        }
    };

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let reg_path = format!("Software\\Classes\\AppUserModelId\\{APP_USER_MODEL_ID}");
    match hkcu.create_subkey_with_flags(&reg_path, KEY_WRITE) {
        Ok((key, _)) => {
            let _ = key.set_value("DisplayName", &DISPLAY_NAME);
            let _ = key.set_value("IconBackgroundColor", &"0");
            let _ = key.set_value("ShowInSettings", &1u32);
            if let Some(ref icon) = icon_path {
                let _ = key.set_value("IconUri", &icon.to_string_lossy().to_string());
            }
            AUMID_REGISTERED.store(true, Ordering::Relaxed);
            info!("Registered toast AppUserModelId '{APP_USER_MODEL_ID}'");
        }
        Err(e) => {
            warn!("Failed to register AppUserModelId in HKCU: {e}");
        }
    }
}

pub fn show_notification(raw_payload: &str, ha_cfg: &HomeAssistantConfig, mqtt_host: &str) {
    let trimmed = raw_payload.trim();
    if trimmed.is_empty() {
        return;
    }

    let raw = trimmed.to_string();
    let ha_cfg = ha_cfg.clone();
    let mqtt_host = mqtt_host.to_string();

    // Run on a background thread so downloading camera snapshots never blocks MQTT.
    std::thread::spawn(move || {
        show_notification_blocking(&raw, &ha_cfg, &mqtt_host);
    });
}

fn show_notification_blocking(raw: &str, ha_cfg: &HomeAssistantConfig, mqtt_host: &str) {
    let (title, body, image, placement, duration, silent) =
        match serde_json::from_str::<NotificationPayload>(raw) {
            Ok(parsed) => {
                let title = parsed
                    .title
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Home Assistant".to_string());
                let body = parsed.message.or(parsed.text).unwrap_or_default();
                (
                    title,
                    body,
                    parsed.image.filter(|s| !s.trim().is_empty()),
                    parsed.placement.unwrap_or_else(|| "hero".to_string()),
                    parsed.duration.unwrap_or_else(|| "short".to_string()),
                    parsed.silent,
                )
            }
            Err(_) => (
                "Home Assistant".to_string(),
                raw.to_string(),
                None,
                "hero".to_string(),
                "short".to_string(),
                false,
            ),
        };

    let app_id = if AUMID_REGISTERED.load(Ordering::Relaxed) {
        APP_USER_MODEL_ID
    } else {
        Toast::POWERSHELL_APP_ID
    };

    let mut toast = Toast::new(app_id).title(&title).text1(&body);

    if duration.eq_ignore_ascii_case("long") {
        toast = toast.duration(ToastDuration::Long);
    } else {
        toast = toast.duration(ToastDuration::Short);
    }

    if silent {
        toast = toast.sound(None);
    }

    if let Some(img_ref) = image {
        match resolve_image_to_local_file(&img_ref, ha_cfg, mqtt_host) {
            Ok(local_path) => {
                if placement.eq_ignore_ascii_case("inline") {
                    toast = toast.image(&local_path, "Notification image");
                } else {
                    toast = toast.hero(&local_path, "Notification image");
                }
            }
            Err(e) => {
                warn!("Could not attach toast image '{img_ref}': {e}");
            }
        }
    }

    info!("Showing toast notification: {title} - {body}");
    if let Err(e) = toast.show() {
        warn!("Failed to show Windows toast notification: {e}");
    }
}

fn resolve_image_to_local_file(
    img_ref: &str,
    ha_cfg: &HomeAssistantConfig,
    mqtt_host: &str,
) -> Result<PathBuf, String> {
    let trimmed = img_ref.trim();

    // Local file path on disk
    let candidate = Path::new(trimmed);
    if candidate.is_absolute() && candidate.exists() {
        return Ok(candidate.to_path_buf());
    }

    // Build full URL if a relative Home Assistant path was passed (e.g. /api/camera_proxy/...)
    let (url, attach_ha_token) = if trimmed.starts_with("http://") || trimmed.starts_with("https://")
    {
        let matches_ha = !ha_cfg.url.trim().is_empty()
            && trimmed.starts_with(ha_cfg.url.trim().trim_end_matches('/'));
        (trimmed.to_string(), matches_ha)
    } else if trimmed.starts_with('/') {
        let base = if !ha_cfg.url.trim().is_empty() {
            ha_cfg.url.trim().trim_end_matches('/').to_string()
        } else {
            format!("http://{mqtt_host}:8123")
        };
        (format!("{base}{trimmed}"), true)
    } else {
        return Err(format!("unsupported image path or URL: {trimmed}"));
    };

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(8))
        .build();

    let mut req = agent.get(&url);
    if attach_ha_token && !ha_cfg.token.trim().is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", ha_cfg.token.trim()));
    }

    let resp = req
        .call()
        .map_err(|e| format!("HTTP request to {url} failed: {e}"))?;

    let content_type = resp
        .header("Content-Type")
        .unwrap_or("image/jpeg")
        .to_ascii_lowercase();
    let ext = if content_type.contains("png") {
        "png"
    } else if content_type.contains("webp") {
        "webp"
    } else if content_type.contains("gif") {
        "gif"
    } else if content_type.contains("bmp") {
        "bmp"
    } else {
        "jpg"
    };

    let mut bytes = Vec::new();
    resp.into_reader()
        .take(MAX_IMAGE_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("failed reading image body: {e}"))?;

    if bytes.is_empty() {
        return Err("downloaded image was empty".to_string());
    }

    let cache_dir = log_dir().join("toast_cache");
    fs::create_dir_all(&cache_dir).map_err(|e| format!("failed creating cache dir: {e}"))?;
    prune_old_cache_files(&cache_dir, 5);

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let out_path = cache_dir.join(format!("toast_{ts}.{ext}"));
    fs::write(&out_path, &bytes).map_err(|e| format!("failed writing cached image: {e}"))?;
    Ok(out_path)
}

fn prune_old_cache_files(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            if meta.is_file() {
                let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                Some((mtime, e.path()))
            } else {
                None
            }
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by_key(|(t, _)| *t);
    let to_remove = files.len().saturating_sub(keep);
    for (_, path) in files.into_iter().take(to_remove) {
        let _ = fs::remove_file(path);
    }
}

/// Generates a crisp 64x64 Home Assistant blue house PNG for the Windows toast header icon.
fn write_app_icon_png() -> Result<PathBuf, String> {
    const SIZE: u32 = 64;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];

    let set_px = |buf: &mut [u8], x: u32, y: u32, r: u8, g: u8, b: u8, a: u8| {
        if x < SIZE && y < SIZE {
            let idx = ((y * SIZE + x) * 4) as usize;
            buf[idx] = r;
            buf[idx + 1] = g;
            buf[idx + 2] = b;
            buf[idx + 3] = a;
        }
    };

    // Rounded HA-blue square (#18BCF2)
    for y in 4..60 {
        for x in 4..60 {
            let dx = if x < 14 {
                14 - x
            } else if x > 49 {
                x - 49
            } else {
                0
            };
            let dy = if y < 14 {
                14 - y
            } else if y > 49 {
                y - 49
            } else {
                0
            };
            if dx * dx + dy * dy <= 100 {
                set_px(&mut rgba, x, y, 24, 188, 242, 255);
            }
        }
    }

    // Crisp white house silhouette
    for y in 14..32 {
        let half = y - 12;
        for x in (32 - half)..=(32 + half) {
            set_px(&mut rgba, x, y, 255, 255, 255, 255);
        }
    }
    for y in 32..48 {
        for x in 18..47 {
            set_px(&mut rgba, x, y, 255, 255, 255, 255);
        }
    }
    // Door cutout
    for y in 38..48 {
        for x in 28..37 {
            set_px(&mut rgba, x, y, 24, 188, 242, 255);
        }
    }

    let dir = log_dir();
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("app_icon.png");

    let file = File::create(&path).map_err(|e| e.to_string())?;
    let w = BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, SIZE, SIZE);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&rgba).map_err(|e| e.to_string())?;
    Ok(path)
}
