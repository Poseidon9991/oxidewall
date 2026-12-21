use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Once};

use windows::core::{implement, Interface, BSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11Multithread, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIDevice, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFAttributes, IMFDXGIDeviceManager, IMFMediaEngine,
    IMFMediaEngineClassFactory, IMFMediaEngineEx, IMFMediaEngineNotify, IMFMediaEngineNotify_Impl,
    MFCreateAttributes, MFCreateDXGIDeviceManager, MFStartup, MFVideoNormalizedRect,
    MFSTARTUP_NOSOCKET, MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_DISABLE_LOCAL_PLUGINS,
    MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_EVENT_CANPLAY, MF_MEDIA_ENGINE_EVENT_ERROR,
    MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA,
    MF_MEDIA_ENGINE_FORCEMUTE, MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

static MF_INIT: Once = Once::new();

fn ensure_mf_started() {
    MF_INIT.call_once(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
    });
}

struct NotifyState {
    ready: AtomicBool,
    failed: AtomicBool,
    error_code: AtomicU32,
}

#[implement(IMFMediaEngineNotify)]
struct EngineNotify {
    state: Arc<NotifyState>,
    on_event: Arc<dyn Fn(u32) + Send + Sync>,
}

impl IMFMediaEngineNotify_Impl for EngineNotify_Impl {
    fn EventNotify(&self, event: u32, param1: usize, _param2: u32) -> windows::core::Result<()> {
        if event == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32
            || event == MF_MEDIA_ENGINE_EVENT_CANPLAY.0 as u32
            || event == MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY.0 as u32
        {
            self.state.ready.store(true, Ordering::SeqCst);
        } else if event == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 {
            self.state.error_code.store(param1 as u32, Ordering::SeqCst);
            self.state.failed.store(true, Ordering::SeqCst);
        }
        (self.on_event)(event);
        Ok(())
    }
}

pub struct MfPlayer {
    hwnd: HWND,
    _d3d_device: ID3D11Device,
    _dxgi_manager: IMFDXGIDeviceManager,
    dcomp_device: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    dcomp_visual: IDCompositionVisual,
    engine: IMFMediaEngine,
    engine_ex: IMFMediaEngineEx,
    notify_state: Arc<NotifyState>,
    swapchain_bound: bool,
    desired_paused: bool,
    force_muted: bool,
}

pub fn compute_cover_src_rect(
    video_w: u32,
    video_h: u32,
    dst_w: i32,
    dst_h: i32,
) -> MFVideoNormalizedRect {
    if video_w == 0 || video_h == 0 || dst_w <= 0 || dst_h <= 0 {
        return MFVideoNormalizedRect {
            left: 0.0,
            top: 0.0,
            right: 1.0,
            bottom: 1.0,
        };
    }

    let vid_aspect = video_w as f32 / video_h as f32;
    let dst_aspect = dst_w as f32 / dst_h as f32;

    if vid_aspect > dst_aspect {
        let keep = dst_aspect / vid_aspect;
        let pad = (1.0 - keep) * 0.5;
        MFVideoNormalizedRect {
            left: pad,
            top: 0.0,
            right: 1.0 - pad,
            bottom: 1.0,
        }
    } else {
        let keep = vid_aspect / dst_aspect;
        let pad = (1.0 - keep) * 0.5;
        MFVideoNormalizedRect {
            left: 0.0,
            top: pad,
            right: 1.0,
            bottom: 1.0 - pad,
        }
    }
}

unsafe fn pick_preferred_igpu() -> Option<IDXGIAdapter> {
    let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
    let mut best: Option<(usize, IDXGIAdapter)> = None;
    let mut idx = 0u32;
    while let Ok(adapter) = factory.EnumAdapters1(idx) {
        idx += 1;
        let Ok(desc) = adapter.GetDesc1() else {
            continue;
        };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let vram = desc.DedicatedVideoMemory;
        let take = match best {
            None => true,
            Some((best_vram, _)) => vram < best_vram,
        };
        if take {
            if let Ok(base) = adapter.cast::<IDXGIAdapter>() {
                best = Some((vram, base));
            }
        }
    }
    best.map(|(_, a)| a)
}

impl MfPlayer {
    pub fn new(
        hwnd: isize,
        muted: bool,
        volume: u8,
        prefer_igpu: bool,
        on_ready_wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        ensure_mf_started();
        let hwnd = HWND(hwnd as *mut _);

        unsafe {
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
            let mut d3d_device: Option<ID3D11Device> = None;
            let created_igpu = if prefer_igpu {
                if let Some(adapter) = pick_preferred_igpu() {
                    D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        None,
                        flags,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut d3d_device),
                        None,
                        None,
                    )
                    .is_ok()
                        && d3d_device.is_some()
                } else {
                    false
                }
            } else {
                false
            };

            if !created_igpu {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    None,
                    flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut d3d_device),
                    None,
                    None,
                )
                .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;
            }
            let d3d_device = d3d_device.ok_or("D3D11CreateDevice returned null")?;

            if let Ok(mt) = d3d_device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let mut reset_token = 0u32;
            let mut dxgi_manager: Option<IMFDXGIDeviceManager> = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_manager)
                .map_err(|e| format!("MFCreateDXGIDeviceManager failed: {e}"))?;
            let dxgi_manager = dxgi_manager.ok_or("MFCreateDXGIDeviceManager returned null")?;
            dxgi_manager
                .ResetDevice(&d3d_device, reset_token)
                .map_err(|e| format!("IMFDXGIDeviceManager::ResetDevice failed: {e}"))?;

            let dxgi_device: IDXGIDevice = d3d_device
                .cast()
                .map_err(|e| format!("cast IDXGIDevice failed: {e}"))?;
            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)
                .map_err(|e| format!("DCompositionCreateDevice failed: {e}"))?;
            let dcomp_target = dcomp_device
                .CreateTargetForHwnd(hwnd, false)
                .map_err(|e| format!("CreateTargetForHwnd failed: {e}"))?;
            let dcomp_visual = dcomp_device
                .CreateVisual()
                .map_err(|e| format!("CreateVisual failed: {e}"))?;
            dcomp_target
                .SetRoot(&dcomp_visual)
                .map_err(|e| format!("IDCompositionTarget::SetRoot failed: {e}"))?;

            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 4)
                .map_err(|e| format!("MFCreateAttributes failed: {e}"))?;
            let attrs = attrs.ok_or("MFCreateAttributes returned null")?;

            let notify_state = Arc::new(NotifyState {
                ready: AtomicBool::new(false),
                failed: AtomicBool::new(false),
                error_code: AtomicU32::new(0),
            });
            let wake = Arc::new(on_ready_wake);
            let notify: IMFMediaEngineNotify = EngineNotify {
                state: Arc::clone(&notify_state),
                on_event: Arc::new(move |ev| {
                    if ev == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32
                        || ev == MF_MEDIA_ENGINE_EVENT_CANPLAY.0 as u32
                        || ev == MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY.0 as u32
                        || ev == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32
                    {
                        wake();
                    }
                }),
            }
            .into();

            attrs
                .SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)
                .map_err(|e| format!("SetUnknown(CALLBACK) failed: {e}"))?;
            attrs
                .SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &dxgi_manager)
                .map_err(|e| format!("SetUnknown(DXGI_MANAGER) failed: {e}"))?;
            attrs
                .SetUINT32(
                    &MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
                    DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32,
                )
                .map_err(|e| format!("SetUINT32(VIDEO_OUTPUT_FORMAT) failed: {e}"))?;

            let mut create_flags = MF_MEDIA_ENGINE_DISABLE_LOCAL_PLUGINS.0 as u32;
            if muted {
                // Skips audio decoder thread & WASAPI pipeline allocation completely while muted.
                create_flags |= MF_MEDIA_ENGINE_FORCEMUTE.0 as u32;
            }

            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("CoCreateInstance(MFMediaEngineClassFactory) failed: {e}"))?;
            let engine = factory
                .CreateInstance(create_flags, &attrs)
                .map_err(|e| format!("IMFMediaEngineClassFactory::CreateInstance failed: {e}"))?;
            let engine_ex: IMFMediaEngineEx = engine
                .cast()
                .map_err(|e| format!("cast IMFMediaEngineEx failed: {e}"))?;

            engine_ex
                .EnableWindowlessSwapchainMode(true)
                .map_err(|e| format!("EnableWindowlessSwapchainMode failed: {e}"))?;
            let _ = engine.SetLoop(true);
            let _ = engine.SetMuted(muted);
            let _ = engine.SetVolume((volume.min(100) as f64) / 100.0);

            Ok(Self {
                hwnd,
                _d3d_device: d3d_device,
                _dxgi_manager: dxgi_manager,
                dcomp_device,
                _dcomp_target: dcomp_target,
                dcomp_visual,
                engine,
                engine_ex,
                notify_state,
                swapchain_bound: false,
                desired_paused: false,
                force_muted: muted,
            })
        }
    }

    pub fn load_file(&mut self, path: &Path) -> Result<(), String> {
        let safe_path = crate::config::validate_local_video_path(path)?;
        self.notify_state.ready.store(false, Ordering::SeqCst);
        self.notify_state.failed.store(false, Ordering::SeqCst);
        self.notify_state.error_code.store(0, Ordering::SeqCst);
        self.swapchain_bound = false;

        let url = BSTR::from(safe_path.to_string_lossy().as_ref());
        unsafe {
            let _ = self.dcomp_visual.SetContent(None);
            let _ = self.dcomp_device.Commit();
            self.engine
                .SetSource(&url)
                .map_err(|e| format!("IMFMediaEngine::SetSource failed: {e}"))?;
            let _ = self.engine.Load();
        }
        Ok(())
    }

    /// Called on the daemon UI thread whenever MF fires a metadata/canplay/error event.
    /// Returns `Err(code)` if Media Foundation failed to decode the file (triggering mpv fallback).
    pub fn pump_events(&mut self) -> Result<bool, u32> {
        if self.notify_state.failed.load(Ordering::SeqCst) {
            return Err(self.notify_state.error_code.load(Ordering::SeqCst));
        }
        if !self.notify_state.ready.load(Ordering::SeqCst) {
            return Ok(false);
        }

        self.update_video_layout();
        if !self.swapchain_bound {
            if let Ok(handle) = unsafe { self.engine_ex.GetVideoSwapchainHandle() } {
                if !handle.is_invalid() {
                    unsafe {
                        if let Ok(surface) = self.dcomp_device.CreateSurfaceFromHandle(handle) {
                            let _ = self.dcomp_visual.SetContent(&surface);
                            let _ = self.dcomp_device.Commit();
                            self.swapchain_bound = true;
                        }
                        let _ = CloseHandle(handle);
                    }
                }
            }
        }

        unsafe {
            if self.desired_paused {
                let _ = self.engine.Pause();
            } else {
                let _ = self.engine.Play();
            }
        }
        Ok(self.swapchain_bound)
    }

    pub fn update_video_layout(&self) {
        unsafe {
            let mut rect = RECT::default();
            if GetClientRect(self.hwnd, &mut rect).is_err() {
                return;
            }
            let mut vw = 0u32;
            let mut vh = 0u32;
            let _ = self.engine.GetNativeVideoSize(Some(&mut vw), Some(&mut vh));
            let src = compute_cover_src_rect(vw, vh, rect.right - rect.left, rect.bottom - rect.top);
            let _ = self.engine_ex.UpdateVideoStream(Some(&src), Some(&rect), None);
            let _ = self.dcomp_device.Commit();
        }
    }

    pub fn is_swapchain_bound(&self) -> bool {
        self.swapchain_bound
    }

    pub fn is_force_muted(&self) -> bool {
        self.force_muted
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.desired_paused = paused;
        unsafe {
            if paused {
                let _ = self.engine.Pause();
            } else if self.notify_state.ready.load(Ordering::SeqCst) {
                let _ = self.engine.Play();
            }
        }
    }

    pub fn set_mute(&self, muted: bool) {
        unsafe {
            let _ = self.engine.SetMuted(muted);
        }
    }

    pub fn set_volume(&self, volume: u8) {
        unsafe {
            let _ = self.engine.SetVolume((volume.min(100) as f64) / 100.0);
        }
    }
}

impl Drop for MfPlayer {
    fn drop(&mut self) {
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_crop_crops_wider_video_horizontally() {
        let r = compute_cover_src_rect(3840, 1600, 1920, 1080);
        assert!(r.left > 0.0 && r.right < 1.0);
        assert_eq!(r.top, 0.0);
        assert_eq!(r.bottom, 1.0);
    }

    #[test]
    fn cover_crop_exact_16_9_is_full_frame() {
        let r = compute_cover_src_rect(3840, 2160, 1920, 1080);
        assert!((r.left - 0.0).abs() < 1e-4);
        assert!((r.top - 0.0).abs() < 1e-4);
        assert!((r.right - 1.0).abs() < 1e-4);
        assert!((r.bottom - 1.0).abs() < 1e-4);
    }
}
