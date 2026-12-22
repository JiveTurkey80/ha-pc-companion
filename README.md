# HA PC Companion

A lightweight, native Windows system-tray companion app for **Home Assistant** written in **Rust**, using **MQTT Auto-Discovery** and a **native WebView2 dashboard window**. Runs quietly in the background with minimal RAM and CPU overhead.

## Download

Grab the standalone `ha-pc-companion.exe` from the [**Releases**](https://github.com/JiveTurkey80/ha-pc-companion/releases) page.

---

## Quick Start

1. Download `ha-pc-companion.exe` and place it anywhere you like (e.g. `C:\Tools\ha-pc-companion\`).
2. Run `ha-pc-companion.exe`. On first launch, it automatically creates `%APPDATA%\ha-pc-companion\config\config.toml` and opens it in your editor (or place a `config.toml` next to the `.exe` for portable mode; see [config.example.toml](config.example.toml)).
3. Fill in your MQTT broker (`host`, `username`, `password`) and `[dashboard]` URL, then restart the app from the tray menu.
4. Your PC will appear automatically in Home Assistant under **Settings → Devices & Services → MQTT**.
5. Right-click the tray icon and enable **Start with Windows** if you want it to launch automatically at login.

---

## Features

### Built-in Native Dashboard Window (WebView2 + Auto Memory Trim)
- **Instant Tray Toggle:** Left-click the tray icon to pop open or hide your Home Assistant dashboard instantly.
- **Automatic RAM Reclamation (`TrySuspend`):** Drops WebView2 to low memory usage when hidden and suspends it after `suspend_after_secs` (default `5s`), waking instantaneously on tray click.
- **Native Desktop Integration:** Embedded Home Assistant icon and metadata, persistent login session, remembered window bounds across reboots, customizable **Quick Views** tray submenu, `F11` fullscreen (`Esc` to exit), and `F5` / `Ctrl+R` reload.

### Home Assistant MQTT Auto-Discovery
Publishes a single HA device with LWT (`online`/`offline`) availability, auto-reconnect, and automatic re-discovery when Home Assistant restarts:
- **Binary Sensors:** `Active` (`occupancy`, ON when unlocked & not idle), `Session Locked`, `Microphone In Use`, `Webcam In Use`.
- **System & Network Sensors:** `Active Window`, `Active Process`, `Idle Time`, `CPU Usage`, `Memory Usage` (%) & `Memory Used` (GB), `Disk C Free` (%) & `Disk C Free Space` (GB), `Network Download` & `Network Upload` (Mbit/s), `Uptime`.
- **NVIDIA GPU Telemetry (NVML, auto-detected):** `GPU Temperature`, `GPU Usage`, `GPU Memory Used` & `GPU Memory Usage`, `GPU Power`, `GPU Fan Speed`, `GPU Clock`.

### Audio, Power, Media & Custom Commands
- **System Audio Controls:** `Volume` (`number` 0–100%), `Mute` (`switch`), and `Audio Output` (`select` dropdown of active playback devices, updated automatically when headsets/DACs connect).
- **Power, Display & Media Buttons:** `Lock PC`, `Sleep PC`, `Hibernate PC`, `Turn Off Monitors`, `Wake Monitors`, `Media Play/Pause`, `Media Next`, `Media Previous`, `Mute Toggle`, plus optional `Restart PC`, `Shutdown PC`, and `Sign Out` (when `commands.allow_shutdown = true`).
- **Custom Commands:** Define `[[custom_commands]]` in `config.toml` to expose custom buttons to Home Assistant safely (MQTT can trigger by ID, never alter the command).

### Branded Windows Toast Notifications (+ Camera Snapshots)
Publish plain text or JSON to `ha_pc_companion/<node_id>/notify` (supports relative HA camera proxy URLs when `[home_assistant]` `url` and `token` are configured):

```json
{
  "title": "Front Door",
  "message": "Motion detected",
  "image": "/api/camera_proxy/camera.front_door",
  "placement": "hero",
  "duration": "long",
  "silent": false
}
```

---

## CLI Diagnostics

- `ha-pc-companion.exe --snapshot` — prints one JSON telemetry snapshot and exits (debug builds).
- `ha-pc-companion.exe --self-test` — verifies NVML GPU and Core Audio volume/output APIs non-destructively.
- `ha-pc-companion.exe --test-toast` — fires a local branded test toast notification.

---

## Building from Source

### Prerequisites
- Windows 10 / 11 (x64) with WebView2 Runtime
- [Rust toolchain](https://rustup.rs/) (`cargo` 1.77+)

```powershell
cargo build --release
```

The standalone executable is output to `target\release\ha-pc-companion.exe`.
