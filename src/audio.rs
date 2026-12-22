//! Windows Core Audio helpers: master volume, mute, and default output device selection.
#![allow(non_snake_case)]
//!
//! Volume/mute/enumeration use the documented MMDevice + IAudioEndpointVolume APIs.
//! Switching the default output device uses `IPolicyConfig`, the COM interface that the
//! Windows Sound settings UI itself uses (it has no public header, so it is declared here).

use anyhow::{anyhow, Result};
use std::ffi::c_void;
use tracing::{debug, info, warn};
use windows::core::{interface, IUnknown, IUnknown_Vtbl, GUID, HRESULT, PCWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::BOOL;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eCommunications, eConsole, eMultimedia, eRender, ERole, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};

const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    // Only SetDefaultEndpoint is ever called; the others exist to keep the vtable layout correct.
    unsafe fn GetMixFormat(&self, a: PCWSTR, b: *mut *mut c_void) -> HRESULT;
    unsafe fn GetDeviceFormat(&self, a: PCWSTR, b: i32, c: *mut *mut c_void) -> HRESULT;
    unsafe fn ResetDeviceFormat(&self, a: PCWSTR) -> HRESULT;
    unsafe fn SetDeviceFormat(&self, a: PCWSTR, b: *mut c_void, c: *mut c_void) -> HRESULT;
    unsafe fn GetProcessingPeriod(&self, a: PCWSTR, b: i32, c: *mut i64, d: *mut i64) -> HRESULT;
    unsafe fn SetProcessingPeriod(&self, a: PCWSTR, b: *mut i64) -> HRESULT;
    unsafe fn GetShareMode(&self, a: PCWSTR, b: *mut c_void) -> HRESULT;
    unsafe fn SetShareMode(&self, a: PCWSTR, b: *mut c_void) -> HRESULT;
    unsafe fn GetPropertyValue(
        &self,
        a: PCWSTR,
        b: i32,
        c: *const c_void,
        d: *mut c_void,
    ) -> HRESULT;
    unsafe fn SetPropertyValue(
        &self,
        a: PCWSTR,
        b: i32,
        c: *const c_void,
        d: *mut c_void,
    ) -> HRESULT;
    unsafe fn SetDefaultEndpoint(&self, device_id: PCWSTR, role: ERole) -> HRESULT;
    unsafe fn SetEndpointVisibility(&self, a: PCWSTR, b: i32) -> HRESULT;
}

/// Initialises COM for the current thread and balances it on drop.
struct ComGuard(bool);

impl ComGuard {
    fn new() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ComGuard(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AudioState {
    pub volume_pct: Option<f32>,
    pub muted: Option<bool>,
    pub output: String,
    pub outputs: Vec<String>,
}

pub fn read_state() -> AudioState {
    let _com = ComGuard::new();
    match read_state_inner() {
        Ok(s) => s,
        Err(e) => {
            debug!("audio state unavailable: {e}");
            AudioState::default()
        }
    }
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { Ok(CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?) }
}

fn friendly_name(dev: &IMMDevice) -> Result<String> {
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ)?;
        let pv = store.GetValue(&PKEY_Device_FriendlyName)?;
        Ok(pv.to_string())
    }
}

fn read_state_inner() -> Result<AudioState> {
    unsafe {
        let en = enumerator()?;
        let default = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let ep: IAudioEndpointVolume = default.Activate(CLSCTX_ALL, None)?;
        let volume = ep.GetMasterVolumeLevelScalar()?;
        let muted = ep.GetMute()?.as_bool();
        let output = friendly_name(&default).unwrap_or_default();

        let mut outputs = Vec::new();
        let coll = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..coll.GetCount()? {
            if let Ok(dev) = coll.Item(i) {
                if let Ok(name) = friendly_name(&dev) {
                    if !outputs.contains(&name) {
                        outputs.push(name);
                    }
                }
            }
        }

        Ok(AudioState {
            volume_pct: Some((volume * 100.0).round()),
            muted: Some(muted),
            output,
            outputs,
        })
    }
}

fn default_endpoint_volume() -> Result<IAudioEndpointVolume> {
    unsafe {
        let en = enumerator()?;
        let default = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        Ok(default.Activate(CLSCTX_ALL, None)?)
    }
}

pub fn set_volume(pct: f32) -> Result<()> {
    let _com = ComGuard::new();
    let ep = default_endpoint_volume()?;
    let scalar = (pct / 100.0).clamp(0.0, 1.0);
    unsafe { ep.SetMasterVolumeLevelScalar(scalar, std::ptr::null())? };
    info!("Volume set to {:.0}%", scalar * 100.0);
    Ok(())
}

pub fn set_mute(muted: bool) -> Result<()> {
    let _com = ComGuard::new();
    let ep = default_endpoint_volume()?;
    unsafe { ep.SetMute(BOOL::from(muted), std::ptr::null())? };
    info!("Mute set to {muted}");
    Ok(())
}

pub fn toggle_mute() -> Result<()> {
    let _com = ComGuard::new();
    let ep = default_endpoint_volume()?;
    unsafe {
        let now = ep.GetMute()?.as_bool();
        ep.SetMute(BOOL::from(!now), std::ptr::null())?;
    }
    Ok(())
}

/// Makes the active playback device with this friendly name the default for all roles.
pub fn set_output_device(name: &str) -> Result<()> {
    let _com = ComGuard::new();
    unsafe {
        let en = enumerator()?;
        let coll = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let mut found: Option<IMMDevice> = None;
        for i in 0..coll.GetCount()? {
            if let Ok(dev) = coll.Item(i) {
                if friendly_name(&dev).map(|n| n == name).unwrap_or(false) {
                    found = Some(dev);
                    break;
                }
            }
        }
        let dev = found.ok_or_else(|| anyhow!("no active output device named '{name}'"))?;
        let id = dev.GetId()?;

        let policy: IPolicyConfig =
            CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)?;
        let mut result = Ok(());
        for role in [eConsole, eMultimedia, eCommunications] {
            if let Err(e) = policy.SetDefaultEndpoint(PCWSTR(id.0), role).ok() {
                result = Err(anyhow!("SetDefaultEndpoint failed: {e}"));
                break;
            }
        }
        CoTaskMemFree(Some(id.0 as *const c_void));
        if result.is_ok() {
            info!("Default audio output switched to '{name}'");
        } else {
            warn!("Failed to switch audio output to '{name}'");
        }
        result
    }
}
