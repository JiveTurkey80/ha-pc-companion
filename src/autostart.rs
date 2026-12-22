use anyhow::Result;
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
use winreg::RegKey;

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const APP_VALUE_NAME: &str = "HA_PC_Companion";

pub fn is_enabled() -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(key) = hkcu.open_subkey_with_flags(RUN_SUBKEY, KEY_READ) else {
        return false;
    };
    key.get_value::<String, _>(APP_VALUE_NAME).is_ok()
}

pub fn set_enabled(enable: bool) -> Result<()> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu.create_subkey_with_flags(RUN_SUBKEY, KEY_WRITE)?;
    if enable {
        let exe = std::env::current_exe()?;
        let quoted = format!("\"{}\"", exe.display());
        key.set_value(APP_VALUE_NAME, &quoted)?;
    } else {
        let _ = key.delete_value(APP_VALUE_NAME);
    }
    Ok(())
}
