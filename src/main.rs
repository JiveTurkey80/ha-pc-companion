#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod autostart;
mod commands;
mod config;
mod gpu;
mod mqtt;
mod notifications;
mod sensors;
mod tray;

use crate::config::{load_or_create_config, log_dir, open_in_shell};
use crate::mqtt::{run_mqtt_loop, ConnectionState};
use std::fs::{self, OpenOptions};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

fn init_logging() -> std::path::PathBuf {
    let dir = log_dir();
    let _ = fs::create_dir_all(&dir);
    let log_file_path = dir.join("ha-pc-companion.log");

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    if cfg!(debug_assertions) {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    } else if let Ok(file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file_path)
    {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(file)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }

    dir
}

fn main() {
    if std::env::args().any(|a| a == "--snapshot") {
        let mut collector = sensors::SensorCollector::new(300);
        std::thread::sleep(std::time::Duration::from_millis(250));
        let snap = collector.collect();
        println!("{}", serde_json::to_string_pretty(&snap).unwrap());
        return;
    }

    if std::env::args().any(|a| a == "--self-test") {
        // Non-destructive: re-applies the *current* volume and output device to prove the setters work.
        let state = audio::read_state();
        println!("audio state: {state:?}");
        if let Some(v) = state.volume_pct {
            println!("set_volume({v}) -> {:?}", audio::set_volume(v).map_err(|e| e.to_string()));
        }
        if !state.output.is_empty() {
            println!(
                "set_output_device({:?}) -> {:?}",
                state.output,
                audio::set_output_device(&state.output).map_err(|e| e.to_string())
            );
        }
        let gpu = gpu::GpuMonitor::new();
        println!("gpu: {:?}", gpu.as_ref().map(|g| (g.name().to_string(), g.read())));
        return;
    }

    if std::env::args().any(|a| a == "--test-toast") {
        notifications::ensure_registered();
        notifications::show_notification(
            r#"{"title":"Home Assistant","message":"Branded toast test succeeded!"}"#,
            &config::HomeAssistantConfig::default(),
            "homeassistant.local",
        );
        std::thread::sleep(std::time::Duration::from_secs(2));
        return;
    }

    let logs = init_logging();
    info!("Starting ha-pc-companion v{}", env!("CARGO_PKG_VERSION"));
    notifications::ensure_registered();

    let (cfg, config_path, created_new) = match load_or_create_config() {
        Ok(res) => res,
        Err(e) => {
            error!("Failed to load configuration: {e:#}");
            return;
        }
    };

    info!("Loaded config from {}", config_path.display());
    if created_new {
        info!("Created new config file; opening it for user configuration");
        open_in_shell(&config_path);
    }

    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let (ctrl_tx, ctrl_rx) = mpsc::channel(16);
    let (status_tx, status_rx) = watch::channel(ConnectionState::Connecting);

    // Run Tokio + MQTT on a dedicated background thread so the main thread owns the Win32 + WebView2 loop.
    let mqtt_cfg = cfg.clone();
    let mqtt_shutdown = Arc::clone(&shutdown_flag);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed to build tokio runtime");
        rt.block_on(run_mqtt_loop(mqtt_cfg, ctrl_rx, status_tx, mqtt_shutdown));
    });

    // Note: tao::event_loop::EventLoop::run exits the process when ControlFlow::Exit is triggered;
    // give the MQTT thread a brief moment to flush its "offline" message on exit via tray's Quit handler.
    if let Err(e) = tray::run_app_loop(
        cfg,
        config_path,
        logs,
        ctrl_tx,
        status_rx,
        Arc::clone(&shutdown_flag),
    ) {
        error!("App loop exited with error: {e:#}");
    }
    info!("ha-pc-companion exited cleanly");
}
