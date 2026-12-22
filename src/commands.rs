use crate::audio;
use crate::config::AppConfig;
use std::os::windows::process::CommandExt;
use std::process::Command;
use tracing::{info, warn};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    MOUSEEVENTF_MOVE, MOUSEINPUT, VIRTUAL_KEY, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE,
    VK_MEDIA_PREV_TRACK, VK_VOLUME_MUTE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SC_MONITORPOWER, SMTO_ABORTIFHUNG, WM_SYSCOMMAND,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Executes a command received on `<prefix>/cmd/<cmd>`. `payload` carries the value for
/// commands that take one (volume, mute, audio_output); buttons just send "PRESS".
pub fn execute_command(cmd: &str, payload: &str, cfg: &AppConfig) {
    let allow_power = cfg.commands.allow_shutdown;
    match cmd {
        "lock" => {
            info!("Executing command: lock workstation");
            unsafe {
                if let Err(e) = LockWorkStation() {
                    warn!("LockWorkStation failed: {e}");
                }
            }
        }
        "sleep" => {
            info!("Executing command: sleep");
            unsafe {
                // hibernate=false, force=false, wakeup_events_disabled=false
                SetSuspendState(false, false, false);
            }
        }
        "hibernate" => {
            info!("Executing command: hibernate");
            unsafe {
                // Falls back to sleep if hibernation is disabled in Windows (powercfg /hibernate on).
                SetSuspendState(true, false, false);
            }
        }
        "display_off" => {
            info!("Executing command: turn off monitors");
            monitor_power(2);
        }
        "display_on" => {
            info!("Executing command: wake monitors");
            monitor_power(-1);
            nudge_mouse();
        }
        "media_play_pause" => send_virtual_key(VK_MEDIA_PLAY_PAUSE),
        "media_next" => send_virtual_key(VK_MEDIA_NEXT_TRACK),
        "media_prev" => send_virtual_key(VK_MEDIA_PREV_TRACK),
        "mute_toggle" => {
            if let Err(e) = audio::toggle_mute() {
                warn!("Mute toggle via Core Audio failed ({e}); falling back to media key");
                send_virtual_key(VK_VOLUME_MUTE);
            }
        }
        "volume" => match payload.parse::<f32>() {
            Ok(v) => {
                if let Err(e) = audio::set_volume(v) {
                    warn!("Failed to set volume: {e}");
                }
            }
            Err(_) => warn!("Ignoring invalid volume payload '{payload}'"),
        },
        "mute" => {
            let result = match payload.to_ascii_uppercase().as_str() {
                "ON" | "TRUE" | "1" => audio::set_mute(true),
                "OFF" | "FALSE" | "0" => audio::set_mute(false),
                "TOGGLE" => audio::toggle_mute(),
                other => {
                    warn!("Ignoring invalid mute payload '{other}'");
                    Ok(())
                }
            };
            if let Err(e) = result {
                warn!("Failed to change mute state: {e}");
            }
        }
        "audio_output" => {
            if let Err(e) = audio::set_output_device(payload) {
                warn!("Failed to switch audio output: {e}");
            }
        }
        "shutdown" | "restart" | "logoff" => {
            if !allow_power {
                warn!("Ignored '{cmd}' because commands.allow_shutdown is false");
                return;
            }
            info!("Executing command: {cmd}");
            let args: &[&str] = match cmd {
                "shutdown" => &["/s", "/t", "5"],
                "restart" => &["/r", "/t", "5"],
                _ => &["/l"],
            };
            let _ = Command::new("shutdown")
                .args(args)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        }
        other => {
            if let Some(id) = other.strip_prefix("custom_") {
                run_custom_command(id, cfg);
            } else {
                warn!("Unknown command received: {other}");
            }
        }
    }
}

fn run_custom_command(id: &str, cfg: &AppConfig) {
    // Only commands defined in config.toml can run; MQTT merely selects one by id.
    let Some(c) = cfg.custom_commands.iter().find(|c| c.slug() == id) else {
        warn!("No custom command with id '{id}' in config.toml");
        return;
    };
    info!("Executing custom command '{}': {}", c.name, c.program);
    let mut command = Command::new(&c.program);
    command.args(&c.args).creation_flags(CREATE_NO_WINDOW);
    if let Some(dir) = &c.working_dir {
        command.current_dir(dir);
    }
    if let Err(e) = command.spawn() {
        warn!("Custom command '{}' failed to start: {e}", c.name);
    }
}

fn monitor_power(state: isize) {
    unsafe {
        let mut _result: usize = 0;
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SYSCOMMAND,
            WPARAM(SC_MONITORPOWER as usize),
            LPARAM(state),
            SMTO_ABORTIFHUNG,
            1000,
            Some(&mut _result),
        );
    }
}

fn nudge_mouse() {
    let make = |dx: i32| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy: 0,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [make(1), make(-1)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_virtual_key(vk: VIRTUAL_KEY) {
    unsafe {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        dwFlags: KEYEVENTF_KEYUP,
                        ..Default::default()
                    },
                },
            },
        ];
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}
