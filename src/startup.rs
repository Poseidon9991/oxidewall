use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const TASK_NAME: &str = "OxideWallDaemon";
const RUN_KEY_PATH: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE_NAME: PCWSTR = w!("OxideWall");

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn system_schtasks_path() -> PathBuf {
    let mut buf = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    let base = if len > 0 && len < buf.len() {
        PathBuf::from(String::from_utf16_lossy(&buf[..len]))
    } else {
        PathBuf::from(r"C:\Windows\System32")
    };
    base.join("schtasks.exe")
}

fn delete_legacy_scheduled_task() {
    let _ = Command::new(system_schtasks_path())
        .args(["/Delete", "/TN", TASK_NAME, "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

fn set_registry_run(command_line: &str) -> Result<(), String> {
    let mut hkey = HKEY::default();
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY_PATH, 0, KEY_SET_VALUE, &mut hkey) };
    if status.is_err() {
        return Err(format!("RegOpenKeyExW failed: {:?}", status));
    }

    let wide = to_wide(command_line);
    let bytes = unsafe {
        std::slice::from_raw_parts(
            wide.as_ptr() as *const u8,
            wide.len() * std::mem::size_of::<u16>(),
        )
    };
    let set_status = unsafe { RegSetValueExW(hkey, RUN_VALUE_NAME, 0, REG_SZ, Some(bytes)) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if set_status.is_err() {
        return Err(format!("RegSetValueExW failed: {:?}", set_status));
    }
    Ok(())
}

fn delete_registry_run() {
    let mut hkey = HKEY::default();
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY_PATH, 0, KEY_SET_VALUE, &mut hkey) };
    if status.is_ok() {
        unsafe {
            let _ = RegDeleteValueW(hkey, RUN_VALUE_NAME);
            let _ = RegCloseKey(hkey);
        }
    }
}

pub fn is_start_on_boot_enabled() -> bool {
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY_PATH, 0, KEY_QUERY_VALUE, &mut hkey) }
        .is_err()
    {
        return false;
    }

    let mut data_len = 0u32;
    let exists = unsafe {
        RegQueryValueExW(hkey, RUN_VALUE_NAME, None, None, None, Some(&mut data_len)).is_ok()
    } && data_len > 0;
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    exists
}

/// Registers OxideWall under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
/// so it appears directly in Windows Task Manager -> Startup apps.
pub fn set_start_on_boot(enabled: bool) -> Result<(), String> {
    delete_legacy_scheduled_task();
    if enabled {
        let exe = std::env::current_exe()
            .map_err(|e| format!("failed to resolve current_exe: {e}"))?;
        let tr = format!("\"{}\" --daemon", exe.display());
        set_registry_run(&tr)
    } else {
        delete_registry_run();
        Ok(())
    }
}
