use crate::commands::execute_command;
use crate::config::AppConfig;
use crate::notifications::show_notification;
use crate::sensors::{SensorCollector, TelemetrySnapshot};
use rumqttc::{AsyncClient, Event, Incoming, LastWill, MqttOptions, QoS};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tracing::{error, info, warn};

#[derive(Debug, Clone)]
pub enum MqttControl {
    PublishNow,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    Connected,
    Disconnected(String),
}

pub async fn run_mqtt_loop(
    cfg: AppConfig,
    mut ctrl_rx: mpsc::Receiver<MqttControl>,
    status_tx: watch::Sender<ConnectionState>,
    shutdown_flag: Arc<AtomicBool>,
) {
    let prefix = cfg.topic_prefix();
    let status_topic = format!("{prefix}/status");
    let cmd_wildcard = format!("{prefix}/cmd/+");
    let cmd_prefix = format!("{prefix}/cmd/");
    let notify_topic = format!("{prefix}/notify");
    let ha_birth_topic = format!(
        "{}/status",
        cfg.mqtt.discovery_prefix.trim_end_matches('/')
    );

    let client_id = format!("ha_pc_companion_{}", cfg.node_id());
    let mut mqttoptions = MqttOptions::new(client_id, &cfg.mqtt.host, cfg.mqtt.port);
    mqttoptions.set_keep_alive(Duration::from_secs(30));
    mqttoptions.set_clean_session(true);
    mqttoptions.set_last_will(LastWill::new(
        &status_topic,
        "offline",
        QoS::AtLeastOnce,
        true,
    ));

    if !cfg.mqtt.username.is_empty() {
        mqttoptions.set_credentials(&cfg.mqtt.username, &cfg.mqtt.password);
    }

    let (client, mut eventloop) = AsyncClient::new(mqttoptions, 64);

    let mut collector = SensorCollector::new(cfg.polling.idle_threshold_secs);
    let mut last_outputs: Vec<String> = Vec::new();
    let mut poll_interval =
        tokio::time::interval(Duration::from_secs(cfg.polling.interval_secs.max(2)));
    poll_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut is_connected = false;
    let _ = status_tx.send(ConnectionState::Connecting);

    info!(
        "Starting MQTT client for {}:{} (device: {}, node_id: {})",
        cfg.mqtt.host,
        cfg.mqtt.port,
        cfg.device_name(),
        cfg.node_id()
    );

    loop {
        if shutdown_flag.load(Ordering::Relaxed) {
            break;
        }

        tokio::select! {
            ev = eventloop.poll() => {
                match ev {
                    Ok(Event::Incoming(Incoming::ConnAck(_))) => {
                        info!("Connected to MQTT broker {}:{}", cfg.mqtt.host, cfg.mqtt.port);
                        is_connected = true;
                        let _ = status_tx.send(ConnectionState::Connected);

                        if let Err(e) = subscribe_topics(&client, &cmd_wildcard, &notify_topic, &ha_birth_topic).await {
                            warn!("Failed to subscribe to MQTT topics: {e}");
                        }
                        publish_all(&client, &cfg, &mut collector, &mut last_outputs).await;
                    }
                    Ok(Event::Incoming(Incoming::Publish(p))) => {
                        let topic = p.topic.as_str();
                        let payload = String::from_utf8_lossy(&p.payload);

                        if topic == ha_birth_topic && payload.trim().eq_ignore_ascii_case("online") {
                            info!("Home Assistant came online; re-publishing discovery and state");
                            publish_all(&client, &cfg, &mut collector, &mut last_outputs).await;
                        } else if topic == notify_topic {
                            show_notification(&payload, &cfg.home_assistant, &cfg.mqtt.host);
                        } else if let Some(cmd_name) = topic.strip_prefix(&cmd_prefix) {
                            execute_command(cmd_name, payload.trim(), &cfg);
                            // Reflect the change (volume, mute, output device...) immediately.
                            publish_tick(&client, &cfg, &mut collector, &mut last_outputs).await;
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        if is_connected {
                            warn!("MQTT connection lost: {e}");
                        } else {
                            error!("MQTT connection error: {e}");
                        }
                        is_connected = false;
                        let _ = status_tx.send(ConnectionState::Disconnected(e.to_string()));
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                }
            }
            _ = poll_interval.tick() => {
                if is_connected {
                    publish_tick(&client, &cfg, &mut collector, &mut last_outputs).await;
                }
            }
            Some(ctrl) = ctrl_rx.recv() => {
                match ctrl {
                    MqttControl::PublishNow => {
                        if is_connected {
                            info!("Manual telemetry refresh requested");
                            publish_tick(&client, &cfg, &mut collector, &mut last_outputs).await;
                        }
                    }
                    MqttControl::Shutdown => {
                        info!("Shutting down MQTT client cleanly");
                        break;
                    }
                }
            }
        }
    }

    if is_connected {
        let _ = client
            .publish(&status_topic, QoS::AtLeastOnce, true, "offline")
            .await;
        let _ = client.disconnect().await;
        // Brief pause so the offline message flushes before exit.
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn subscribe_topics(
    client: &AsyncClient,
    cmd_wildcard: &str,
    notify_topic: &str,
    ha_birth_topic: &str,
) -> Result<(), rumqttc::ClientError> {
    client.subscribe(cmd_wildcard, QoS::AtLeastOnce).await?;
    client.subscribe(notify_topic, QoS::AtLeastOnce).await?;
    client.subscribe(ha_birth_topic, QoS::AtLeastOnce).await?;
    Ok(())
}

/// Full publish: discovery configs, availability, and a fresh state snapshot.
async fn publish_all(
    client: &AsyncClient,
    cfg: &AppConfig,
    collector: &mut SensorCollector,
    last_outputs: &mut Vec<String>,
) {
    let prefix = cfg.topic_prefix();
    let snap = collector.collect();
    let gpu_name = collector.gpu_name();
    if let Err(e) = publish_discovery(client, cfg, gpu_name.as_deref(), &snap.audio_outputs).await
    {
        warn!("Failed to publish HA discovery configs: {e}");
    }
    let _ = client
        .publish(format!("{prefix}/status"), QoS::AtLeastOnce, true, "online")
        .await;
    publish_snapshot(client, &format!("{prefix}/state"), &snap).await;
    *last_outputs = snap.audio_outputs;
}

/// Regular publish. If the set of audio output devices changed (USB DAC plugged in, etc.),
/// the select entity's option list is re-published too.
async fn publish_tick(
    client: &AsyncClient,
    cfg: &AppConfig,
    collector: &mut SensorCollector,
    last_outputs: &mut Vec<String>,
) {
    let prefix = cfg.topic_prefix();
    let snap = collector.collect();
    if !snap.audio_outputs.is_empty() && snap.audio_outputs != *last_outputs {
        info!("Audio output devices changed; updating select options");
        let gpu_name = collector.gpu_name();
        if let Err(e) =
            publish_discovery(client, cfg, gpu_name.as_deref(), &snap.audio_outputs).await
        {
            warn!("Failed to re-publish discovery: {e}");
        }
        *last_outputs = snap.audio_outputs.clone();
    }
    publish_snapshot(client, &format!("{prefix}/state"), &snap).await;
}

async fn publish_snapshot(client: &AsyncClient, state_topic: &str, snap: &TelemetrySnapshot) {
    match serde_json::to_string(snap) {
        Ok(json_str) => {
            if let Err(e) = client
                .publish(state_topic, QoS::AtMostOnce, false, json_str)
                .await
            {
                warn!("Failed to publish telemetry: {e}");
            }
        }
        Err(e) => warn!("Failed to serialize telemetry snapshot: {e}"),
    }
}

struct SensorDef {
    key: &'static str,
    name: &'static str,
    tmpl: &'static str,
    unit: Option<&'static str>,
    device_class: Option<&'static str>,
    state_class: Option<&'static str>,
    icon: &'static str,
}

const fn sensor(
    key: &'static str,
    name: &'static str,
    tmpl: &'static str,
    unit: Option<&'static str>,
    device_class: Option<&'static str>,
    state_class: Option<&'static str>,
    icon: &'static str,
) -> SensorDef {
    SensorDef {
        key,
        name,
        tmpl,
        unit,
        device_class,
        state_class,
        icon,
    }
}

const BASE_SENSORS: &[SensorDef] = &[
    sensor("active_window", "Active Window", "{{ value_json.active_window }}", None, None, None, "mdi:application"),
    sensor("active_process", "Active Process", "{{ value_json.active_process }}", None, None, None, "mdi:application-cog"),
    sensor("idle_time", "Idle Time", "{{ value_json.idle_secs }}", Some("s"), Some("duration"), Some("measurement"), "mdi:timer-sand"),
    sensor("cpu_usage", "CPU Usage", "{{ value_json.cpu_usage_pct }}", Some("%"), None, Some("measurement"), "mdi:cpu-64-bit"),
    sensor("memory_usage", "Memory Usage", "{{ value_json.memory_usage_pct }}", Some("%"), None, Some("measurement"), "mdi:memory"),
    sensor("memory_used", "Memory Used", "{{ value_json.memory_used_gb }}", Some("GB"), Some("data_size"), Some("measurement"), "mdi:memory"),
    sensor("disk_c_free", "Disk C Free", "{{ value_json.disk_c_free_pct }}", Some("%"), None, Some("measurement"), "mdi:harddisk"),
    sensor("disk_c_free_gb", "Disk C Free Space", "{{ value_json.disk_c_free_gb }}", Some("GB"), Some("data_size"), Some("measurement"), "mdi:harddisk"),
    sensor("uptime", "Uptime", "{{ value_json.uptime_secs }}", Some("s"), Some("duration"), Some("total_increasing"), "mdi:clock-outline"),
    sensor("net_down", "Network Download", "{{ value_json.net_down_mbps }}", Some("Mbit/s"), Some("data_rate"), Some("measurement"), "mdi:download-network"),
    sensor("net_up", "Network Upload", "{{ value_json.net_up_mbps }}", Some("Mbit/s"), Some("data_rate"), Some("measurement"), "mdi:upload-network"),
];

const GPU_SENSORS: &[SensorDef] = &[
    sensor("gpu_temp", "GPU Temperature", "{{ value_json.gpu_temp_c }}", Some("°C"), Some("temperature"), Some("measurement"), "mdi:thermometer"),
    sensor("gpu_usage", "GPU Usage", "{{ value_json.gpu_util_pct }}", Some("%"), None, Some("measurement"), "mdi:expansion-card"),
    sensor("gpu_memory_used", "GPU Memory Used", "{{ value_json.gpu_mem_used_gb }}", Some("GB"), Some("data_size"), Some("measurement"), "mdi:memory"),
    sensor("gpu_memory_usage", "GPU Memory Usage", "{{ value_json.gpu_mem_pct }}", Some("%"), None, Some("measurement"), "mdi:memory"),
    sensor("gpu_power", "GPU Power", "{{ value_json.gpu_power_w }}", Some("W"), Some("power"), Some("measurement"), "mdi:flash"),
    sensor("gpu_fan", "GPU Fan Speed", "{{ value_json.gpu_fan_pct }}", Some("%"), None, Some("measurement"), "mdi:fan"),
    sensor("gpu_clock", "GPU Clock", "{{ value_json.gpu_clock_mhz }}", Some("MHz"), Some("frequency"), Some("measurement"), "mdi:speedometer"),
];

async fn publish_discovery(
    client: &AsyncClient,
    cfg: &AppConfig,
    gpu_name: Option<&str>,
    audio_outputs: &[String],
) -> Result<(), rumqttc::ClientError> {
    let disc = cfg.mqtt.discovery_prefix.trim_end_matches('/');
    let node_id = cfg.node_id();
    let prefix = cfg.topic_prefix();
    let status_topic = format!("{prefix}/status");
    let state_topic = format!("{prefix}/state");

    let device = json!({
        "identifiers": [format!("ha_pc_companion_{node_id}")],
        "name": cfg.device_name(),
        "manufacturer": "Custom Rust Companion",
        "model": "Windows PC",
        "sw_version": env!("CARGO_PKG_VERSION"),
    });

    // Binary sensors
    let binary_sensors = [
        (
            "active",
            "Active",
            "{{ 'ON' if value_json.active else 'OFF' }}",
            Some("occupancy"),
            Some("mdi:account-check"),
        ),
        (
            "session_locked",
            "Session Locked",
            "{{ 'ON' if value_json.session_locked else 'OFF' }}",
            None,
            Some("mdi:monitor-lock"),
        ),
        (
            "mic_in_use",
            "Microphone In Use",
            "{{ 'ON' if value_json.mic_in_use else 'OFF' }}",
            None,
            Some("mdi:microphone"),
        ),
        (
            "webcam_in_use",
            "Webcam In Use",
            "{{ 'ON' if value_json.webcam_in_use else 'OFF' }}",
            None,
            Some("mdi:webcam"),
        ),
    ];

    for (key, name, tmpl, dev_class, icon) in binary_sensors {
        let mut payload = json!({
            "name": name,
            "unique_id": format!("{node_id}_{key}"),
            "state_topic": state_topic,
            "availability_topic": status_topic,
            "value_template": tmpl,
            "payload_on": "ON",
            "payload_off": "OFF",
            "device": device,
        });
        if let Some(dc) = dev_class {
            payload["device_class"] = Value::String(dc.to_string());
        }
        if let Some(ic) = icon {
            payload["icon"] = Value::String(ic.to_string());
        }
        let topic = format!("{disc}/binary_sensor/{node_id}/{key}/config");
        client
            .publish(topic, QoS::AtLeastOnce, true, payload.to_string())
            .await?;
    }

    // Sensors (GPU sensors only when an NVIDIA GPU was found via NVML)
    let mut sensors: Vec<&SensorDef> = BASE_SENSORS.iter().collect();
    if gpu_name.is_some() {
        sensors.extend(GPU_SENSORS.iter());
    }

    for s in sensors {
        let mut payload = json!({
            "name": s.name,
            "unique_id": format!("{node_id}_{}", s.key),
            "state_topic": state_topic,
            "availability_topic": status_topic,
            "value_template": s.tmpl,
            "icon": s.icon,
            "device": device,
        });
        if let Some(u) = s.unit {
            payload["unit_of_measurement"] = Value::String(u.to_string());
        }
        if let Some(dc) = s.device_class {
            payload["device_class"] = Value::String(dc.to_string());
        }
        if let Some(sc) = s.state_class {
            payload["state_class"] = Value::String(sc.to_string());
        }
        let topic = format!("{disc}/sensor/{node_id}/{}/config", s.key);
        client
            .publish(topic, QoS::AtLeastOnce, true, payload.to_string())
            .await?;
    }

    // Audio controls: volume slider, mute switch, output device selector
    let volume = json!({
        "name": "Volume",
        "unique_id": format!("{node_id}_volume"),
        "state_topic": state_topic,
        "command_topic": format!("{prefix}/cmd/volume"),
        "availability_topic": status_topic,
        "value_template": "{{ value_json.volume_pct }}",
        "min": 0,
        "max": 100,
        "step": 1,
        "mode": "slider",
        "unit_of_measurement": "%",
        "icon": "mdi:volume-high",
        "device": device,
    });
    client
        .publish(
            format!("{disc}/number/{node_id}/volume/config"),
            QoS::AtLeastOnce,
            true,
            volume.to_string(),
        )
        .await?;

    let mute = json!({
        "name": "Mute",
        "unique_id": format!("{node_id}_mute"),
        "state_topic": state_topic,
        "command_topic": format!("{prefix}/cmd/mute"),
        "availability_topic": status_topic,
        "value_template": "{{ 'ON' if value_json.muted else 'OFF' }}",
        "state_on": "ON",
        "state_off": "OFF",
        "payload_on": "ON",
        "payload_off": "OFF",
        "icon": "mdi:volume-mute",
        "device": device,
    });
    client
        .publish(
            format!("{disc}/switch/{node_id}/mute/config"),
            QoS::AtLeastOnce,
            true,
            mute.to_string(),
        )
        .await?;

    if !audio_outputs.is_empty() {
        let select = json!({
            "name": "Audio Output",
            "unique_id": format!("{node_id}_audio_output"),
            "state_topic": state_topic,
            "command_topic": format!("{prefix}/cmd/audio_output"),
            "availability_topic": status_topic,
            "value_template": "{{ value_json.audio_output }}",
            "options": audio_outputs,
            "icon": "mdi:speaker",
            "device": device,
        });
        client
            .publish(
                format!("{disc}/select/{node_id}/audio_output/config"),
                QoS::AtLeastOnce,
                true,
                select.to_string(),
            )
            .await?;
    }

    // Command buttons: (key, name, icon, requires commands.allow_shutdown)
    let mut buttons: Vec<(String, String, String, bool)> = vec![
        ("lock", "Lock PC", "mdi:lock", false),
        ("sleep", "Sleep PC", "mdi:power-sleep", false),
        ("hibernate", "Hibernate PC", "mdi:power-sleep", false),
        ("display_off", "Turn Off Monitors", "mdi:monitor-off", false),
        ("display_on", "Wake Monitors", "mdi:monitor", false),
        ("media_play_pause", "Media Play/Pause", "mdi:play-pause", false),
        ("media_next", "Media Next", "mdi:skip-next", false),
        ("media_prev", "Media Previous", "mdi:skip-previous", false),
        ("mute_toggle", "Mute Toggle", "mdi:volume-mute", false),
        ("restart", "Restart PC", "mdi:restart", true),
        ("shutdown", "Shutdown PC", "mdi:power", true),
        ("logoff", "Sign Out", "mdi:logout", true),
    ]
    .into_iter()
    .map(|(k, n, i, g)| (k.to_string(), n.to_string(), i.to_string(), g))
    .collect();

    for c in &cfg.custom_commands {
        buttons.push((
            format!("custom_{}", c.slug()),
            c.name.clone(),
            c.icon.clone().unwrap_or_else(|| "mdi:console".to_string()),
            false,
        ));
    }

    for (key, name, icon, gated) in buttons {
        let topic = format!("{disc}/button/{node_id}/{key}/config");
        if gated && !cfg.commands.allow_shutdown {
            // Remove a previously-registered entity when the user turns the gate off.
            client
                .publish(topic, QoS::AtLeastOnce, true, Vec::<u8>::new())
                .await?;
            continue;
        }
        let payload = json!({
            "name": name,
            "unique_id": format!("{node_id}_cmd_{key}"),
            "command_topic": format!("{prefix}/cmd/{key}"),
            "availability_topic": status_topic,
            "icon": icon,
            "device": device,
        });
        client
            .publish(topic, QoS::AtLeastOnce, true, payload.to_string())
            .await?;
    }

    info!(
        "Published Home Assistant MQTT Auto-Discovery configs for {node_id}{}",
        gpu_name.map(|g| format!(" (GPU: {g})")).unwrap_or_default()
    );
    Ok(())
}
