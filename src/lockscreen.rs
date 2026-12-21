use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;

use windows::core::PCWSTR;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_RESIZETOFIT,
    SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SPI_SETDESKWALLPAPER,
};

use crate::config::{config_dir, validate_local_video_path};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn lockscreen_image_path() -> PathBuf {
    config_dir().join("lockscreen.bmp")
}

fn system_powershell_path() -> PathBuf {
    let mut buf = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    let base = if len > 0 && len < buf.len() {
        PathBuf::from(String::from_utf16_lossy(&buf[..len]))
    } else {
        PathBuf::from(r"C:\Windows\System32")
    };
    base.join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe")
}

fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// Extract a full-HD frame from `video_path` using Windows Shell and write a 24-bit BMP.
/// Avoids allocating a 4K software readback buffer inside the video engine.
pub fn extract_frame_and_apply_async(
    video_path: PathBuf,
    sync_lockscreen: bool,
    sync_desktop: bool,
) {
    if !sync_lockscreen && !sync_desktop {
        return;
    }
    thread::spawn(move || {
        let Ok(safe_video) = validate_local_video_path(&video_path) else {
            return;
        };
        let out_path = lockscreen_image_path();
        if let Some(parent) = out_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        if extract_shell_frame_bmp(&safe_video, &out_path).is_ok() {
            if sync_desktop {
                apply_desktop_wallpaper_sync(&out_path);
            }
            if sync_lockscreen {
                apply_lockscreen_image_sync(&out_path);
            }
        }
    });
}

fn apply_desktop_wallpaper_sync(image_path: &Path) {
    let Ok(canon_img) = std::fs::canonicalize(image_path) else {
        return;
    };
    let clean = canon_img
        .to_string_lossy()
        .strip_prefix(r"\\?\")
        .map(str::to_owned)
        .unwrap_or_else(|| canon_img.to_string_lossy().into_owned());
    let wide = to_wide(OsStr::new(&clean));
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            Some(wide.as_ptr() as *mut _),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        );
    }
}

fn extract_shell_frame_bmp(video_path: &Path, out_path: &Path) -> Result<(), String> {
    unsafe {
        let com_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| -> Result<(), String> {
            let wide = to_wide(video_path.as_os_str());
            let factory: IShellItemImageFactory =
                SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)
                    .map_err(|e| format!("SHCreateItemFromParsingName: {e}"))?;
            let hbitmap: HBITMAP = factory
                .GetImage(
                    SIZE { cx: 1920, cy: 1080 },
                    SIIGBF_THUMBNAILONLY | SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK,
                )
                .map_err(|e| format!("GetImage: {e}"))?;

            let mut bmp = BITMAP::default();
            let got = GetObjectW(
                HGDIOBJ(hbitmap.0),
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut bmp as *mut BITMAP as *mut _),
            );
            if got == 0 || bmp.bmWidth <= 0 || bmp.bmHeight <= 0 {
                let _ = DeleteObject(HGDIOBJ(hbitmap.0));
                return Err("empty bitmap".to_string());
            }

            let w = bmp.bmWidth as usize;
            let h = bmp.bmHeight as usize;
            let row_stride = ((w * 3 + 3) / 4) * 4;
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: bmp.bmWidth,
                    biHeight: bmp.bmHeight, // bottom-up standard BMP
                    biPlanes: 1,
                    biBitCount: 24,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut pixels = vec![0u8; row_stride * h];
            let hdc = CreateCompatibleDC(None);
            let lines = if !hdc.is_invalid() {
                let n = GetDIBits(
                    hdc,
                    hbitmap,
                    0,
                    bmp.bmHeight as u32,
                    Some(pixels.as_mut_ptr() as *mut _),
                    &mut info,
                    DIB_RGB_COLORS,
                );
                let _ = DeleteDC(hdc);
                n
            } else {
                0
            };
            let _ = DeleteObject(HGDIOBJ(hbitmap.0));
            if lines == 0 {
                return Err("GetDIBits failed".to_string());
            }

            let pixel_bytes = pixels.len() as u32;
            let file_size = 14u32 + 40u32 + pixel_bytes;
            let mut out = Vec::with_capacity(file_size as usize);
            // BITMAPFILEHEADER (14 bytes)
            out.extend_from_slice(b"BM");
            out.extend_from_slice(&file_size.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&54u32.to_le_bytes());
            // BITMAPINFOHEADER (40 bytes)
            out.extend_from_slice(&40u32.to_le_bytes());
            out.extend_from_slice(&bmp.bmWidth.to_le_bytes());
            out.extend_from_slice(&bmp.bmHeight.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&24u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&pixel_bytes.to_le_bytes());
            out.extend_from_slice(&0i32.to_le_bytes());
            out.extend_from_slice(&0i32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&pixels);

            let tmp_path = out_path.with_extension("bmp.tmp");
            std::fs::write(&tmp_path, out).map_err(|e| format!("write temp bmp: {e}"))?;
            if let Err(e) = std::fs::rename(&tmp_path, out_path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(format!("finalize bmp: {e}"));
            }
            Ok(())
        })();
        if com_hr.is_ok() {
            CoUninitialize();
        }
        result
    }
}

fn apply_lockscreen_image_sync(image_path: &Path) {
    let Ok(canon_img) = std::fs::canonicalize(image_path) else {
        return;
    };
    let Ok(meta) = std::fs::metadata(&canon_img) else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    if let Ok(canon_dir) = std::fs::canonicalize(config_dir()) {
        if !canon_img.starts_with(&canon_dir) {
            return;
        }
    }

    let ps_path = canon_img
        .to_string_lossy()
        .strip_prefix(r"\\?\")
        .map(str::to_owned)
        .unwrap_or_else(|| canon_img.to_string_lossy().into_owned());

    let script = "\
        $ErrorActionPreference = 'Stop'; \
        $imgPath = $env:OXIDEWALL_LOCKSCREEN_PATH; \
        if (-not $imgPath -or -not (Test-Path -LiteralPath $imgPath -PathType Leaf)) { exit 1 }; \
        Add-Type -AssemblyName System.Runtime.WindowsRuntime; \
        $asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | \
          Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and \
          $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]; \
        Function Await($WinRtTask, $ResultType) { \
          $asTask = $asTaskGeneric.MakeGenericMethod($ResultType); \
          $netTask = $asTask.Invoke($null, @($WinRtTask)); \
          $netTask.Wait(-1) | Out-Null; \
          $netTask.Result \
        }; \
        [Windows.Storage.StorageFile, Windows.Storage, ContentType=WindowsRuntime] | Out-Null; \
        [Windows.System.UserProfile.LockScreen, Windows.System.UserProfile, ContentType=WindowsRuntime] | Out-Null; \
        $file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($imgPath)) ([Windows.Storage.StorageFile]); \
        $op = [Windows.System.UserProfile.LockScreen]::SetImageFileAsync($file); \
        $asAction = ([System.WindowsRuntimeSystemExtensions].GetMethods() | \
          Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and \
          $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncAction' })[0]; \
        $t = $asAction.Invoke($null, @($op)); \
        $t.Wait(-1) | Out-Null";

    let _ = Command::new(system_powershell_path())
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .env("OXIDEWALL_LOCKSCREEN_PATH", ps_path)
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}
