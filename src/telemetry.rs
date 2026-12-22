use std::collections::VecDeque;
use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::Instant;

use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, GENERIC_READ, HMODULE};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter3, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC, HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapFrameDecode,
    IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeMedianCut,
    WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::Storage::FileSystem::{SearchPathW, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::System::Com::{CoCreateInstance, IStream, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhOpenQueryW, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_MORE_DATA,
};
use windows::Win32::UI::Shell::{
    SHGetFileInfoW, ShellExecuteW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, DrawIconEx, DI_NORMAL, SW_SHOWNORMAL};

pub const SPARKLINE_POINTS: usize = 28;
const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_TYPE_TUNNEL: u32 = 131;
const IF_OPER_STATUS_UP: i32 = 1;
const MAX_PHOTO_BYTES: u64 = 25 * 1024 * 1024;

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

pub fn format_rate_compact(bps: f64) -> String {
    let bps = bps.max(0.0);
    if bps >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1}G/s", bps / (1024.0 * 1024.0 * 1024.0))
    } else if bps >= 1024.0 * 1024.0 {
        format!("{:.1}M/s", bps / (1024.0 * 1024.0))
    } else if bps >= 1024.0 {
        format!("{:.0}K/s", bps / 1024.0)
    } else {
        format!("{bps:.0}B/s")
    }
}

#[derive(Clone, Debug, Default)]
pub struct NetworkSnapshot {
    pub down_bps: f64,
    pub up_bps: f64,
    pub down_hist: VecDeque<f64>,
    pub up_hist: VecDeque<f64>,
    pub adapter_name: String,
}

pub struct NetworkSampler {
    prev_in: u64,
    prev_out: u64,
    prev_time: Option<Instant>,
    pub snapshot: NetworkSnapshot,
}

impl Default for NetworkSampler {
    fn default() -> Self {
        let mut down_hist = VecDeque::with_capacity(SPARKLINE_POINTS);
        let mut up_hist = VecDeque::with_capacity(SPARKLINE_POINTS);
        for _ in 0..SPARKLINE_POINTS {
            down_hist.push_back(0.0);
            up_hist.push_back(0.0);
        }
        Self {
            prev_in: 0,
            prev_out: 0,
            prev_time: None,
            snapshot: NetworkSnapshot {
                down_hist,
                up_hist,
                ..Default::default()
            },
        }
    }
}

impl NetworkSampler {
    pub fn sample(&mut self) {
        let (rx, tx, name) = unsafe { read_if_totals() };
        let now = Instant::now();
        if let Some(prev_t) = self.prev_time {
            let dt = now.duration_since(prev_t).as_secs_f64();
            if dt >= 0.2 {
                let d_in = rx.saturating_sub(self.prev_in);
                let d_out = tx.saturating_sub(self.prev_out);
                let down = d_in as f64 / dt;
                let up = d_out as f64 / dt;
                // Guard against counter resets or bogus interface reconnect spikes (> 100 Gbps).
                if down < 12.5e9 && up < 12.5e9 {
                    self.snapshot.down_bps = down;
                    self.snapshot.up_bps = up;
                    if self.snapshot.down_hist.len() >= SPARKLINE_POINTS {
                        self.snapshot.down_hist.pop_front();
                    }
                    if self.snapshot.up_hist.len() >= SPARKLINE_POINTS {
                        self.snapshot.up_hist.pop_front();
                    }
                    self.snapshot.down_hist.push_back(down);
                    self.snapshot.up_hist.push_back(up);
                }
            }
        }
        self.prev_in = rx;
        self.prev_out = tx;
        self.prev_time = Some(now);
        if !name.is_empty() {
            self.snapshot.adapter_name = name;
        }
    }
}

unsafe fn read_if_totals() -> (u64, u64, String) {
    let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    if GetIfTable2(&mut table_ptr).is_err() || table_ptr.is_null() {
        return (0, 0, String::new());
    }
    let table = &*table_ptr;
    let count = table.NumEntries as usize;
    let rows = std::slice::from_raw_parts(table.Table.as_ptr(), count);
    let mut total_in = 0u64;
    let mut total_out = 0u64;
    let mut best_name = String::new();
    let mut best_bytes = 0u64;

    // Pass 1: physical hardware interfaces only (bit 0 = HardwareInterface, bit 1 = FilterInterface).
    // Skipping FilterInterface avoids double/triple-counting WFP/QoS light-weight filter layers.
    for pass in 0..2 {
        for row in rows {
            if row.Type == IF_TYPE_SOFTWARE_LOOPBACK || row.Type == IF_TYPE_TUNNEL {
                continue;
            }
            if row.OperStatus.0 != IF_OPER_STATUS_UP {
                continue;
            }
            let flags = row.InterfaceAndOperStatusFlags._bitfield;
            let is_hardware = (flags & 0x01) != 0;
            let is_filter = (flags & 0x02) != 0;
            if is_filter {
                continue;
            }
            if pass == 0 && !is_hardware {
                continue;
            }
            let sum = row.InOctets.saturating_add(row.OutOctets);
            if sum == 0 {
                continue;
            }
            let len = row.Alias.iter().position(|&c| c == 0).unwrap_or(row.Alias.len());
            let alias = String::from_utf16_lossy(&row.Alias[..len]);
            if alias.contains("-WFP") || alias.contains("-QoS") || alias.contains("LightWeight Filter") {
                continue;
            }
            total_in = total_in.saturating_add(row.InOctets);
            total_out = total_out.saturating_add(row.OutOctets);
            if sum > best_bytes {
                best_bytes = sum;
                best_name = alias;
            }
        }
        if best_bytes > 0 {
            break;
        }
    }
    FreeMibTable(table_ptr as *const c_void);
    (total_in, total_out, best_name)
}

#[derive(Clone, Debug, Default)]
pub struct GpuSnapshot {
    pub name: String,
    pub load_pct: u32,
    pub vram_used_gb: f32,
    pub vram_total_gb: f32,
    pub vram_pct: u32,
    pub temp_c: Option<u32>,
}

#[repr(C)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

type FnNvmlInit = unsafe extern "C" fn() -> i32;
type FnNvmlShutdown = unsafe extern "C" fn() -> i32;
type FnNvmlGetHandle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type FnNvmlGetUtil = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32;
type FnNvmlGetMem = unsafe extern "C" fn(*mut c_void, *mut NvmlMemory) -> i32;
type FnNvmlGetTemp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;
type FnNvmlGetName = unsafe extern "C" fn(*mut c_void, *mut u8, u32) -> i32;

struct NvmlClient {
    lib: HMODULE,
    dev: *mut c_void,
    fn_util: Option<FnNvmlGetUtil>,
    fn_mem: Option<FnNvmlGetMem>,
    fn_temp: Option<FnNvmlGetTemp>,
    fn_shutdown: Option<FnNvmlShutdown>,
    name: String,
}

impl NvmlClient {
    fn try_open() -> Option<Self> {
        unsafe {
            let dll = to_wide("nvml.dll");
            let lib = LoadLibraryW(PCWSTR(dll.as_ptr())).ok()?;
            let init: FnNvmlInit =
                std::mem::transmute(GetProcAddress(lib, windows::core::s!("nvmlInit_v2"))?);
            let get_handle: FnNvmlGetHandle = std::mem::transmute(GetProcAddress(
                lib,
                windows::core::s!("nvmlDeviceGetHandleByIndex_v2"),
            )?);
            let fn_shutdown: Option<FnNvmlShutdown> =
                GetProcAddress(lib, windows::core::s!("nvmlShutdown")).map(|p| std::mem::transmute(p));
            if init() != 0 {
                let _ = FreeLibrary(lib);
                return None;
            }
            let mut dev: *mut c_void = std::ptr::null_mut();
            if get_handle(0, &mut dev) != 0 || dev.is_null() {
                if let Some(sh) = fn_shutdown {
                    let _ = sh();
                }
                let _ = FreeLibrary(lib);
                return None;
            }
            let fn_util = GetProcAddress(lib, windows::core::s!("nvmlDeviceGetUtilizationRates"))
                .map(|p| std::mem::transmute(p));
            let fn_mem = GetProcAddress(lib, windows::core::s!("nvmlDeviceGetMemoryInfo"))
                .map(|p| std::mem::transmute(p));
            let fn_temp = GetProcAddress(lib, windows::core::s!("nvmlDeviceGetTemperature"))
                .map(|p| std::mem::transmute(p));
            let mut name = String::new();
            if let Some(p) = GetProcAddress(lib, windows::core::s!("nvmlDeviceGetName")) {
                let fn_name: FnNvmlGetName = std::mem::transmute(p);
                let mut buf = [0u8; 96];
                if fn_name(dev, buf.as_mut_ptr(), buf.len() as u32) == 0 {
                    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                    name = String::from_utf8_lossy(&buf[..len]).to_string();
                }
            }
            Some(Self {
                lib,
                dev,
                fn_util,
                fn_mem,
                fn_temp,
                fn_shutdown,
                name,
            })
        }
    }

    fn query(&self, out: &mut GpuSnapshot) -> bool {
        unsafe {
            let mut ok = false;
            if let Some(f) = self.fn_util {
                let mut u = NvmlUtilization { gpu: 0, memory: 0 };
                if f(self.dev, &mut u) == 0 {
                    out.load_pct = u.gpu.min(100);
                    ok = true;
                }
            }
            if let Some(f) = self.fn_mem {
                let mut m = NvmlMemory {
                    total: 0,
                    free: 0,
                    used: 0,
                };
                if f(self.dev, &mut m) == 0 && m.total > 0 {
                    out.vram_used_gb = (m.used as f64 / (1024.0 * 1024.0 * 1024.0)) as f32;
                    out.vram_total_gb = (m.total as f64 / (1024.0 * 1024.0 * 1024.0)) as f32;
                    out.vram_pct = ((m.used as f64 * 100.0) / m.total as f64).round().clamp(0.0, 100.0) as u32;
                    ok = true;
                }
            }
            if let Some(f) = self.fn_temp {
                let mut t = 0u32;
                if f(self.dev, 0, &mut t) == 0 && t > 0 && t < 150 {
                    out.temp_c = Some(t);
                }
            }
            if !self.name.is_empty() && out.name.is_empty() {
                out.name = self.name.clone();
            }
            ok
        }
    }
}

impl Drop for NvmlClient {
    fn drop(&mut self) {
        unsafe {
            if let Some(sh) = self.fn_shutdown {
                let _ = sh();
            }
            let _ = FreeLibrary(self.lib);
        }
    }
}

struct PdhGpu {
    query: isize,
    counter: isize,
}

impl PdhGpu {
    fn try_open() -> Option<Self> {
        unsafe {
            let mut query = 0isize;
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                return None;
            }
            let mut counter = 0isize;
            let path = to_wide(r"\GPU Engine(*engtype_3D)\Utilization Percentage");
            if PdhAddEnglishCounterW(query, PCWSTR(path.as_ptr()), 0, &mut counter) != 0 {
                let _ = PdhCloseQuery(query);
                return None;
            }
            let _ = PdhCollectQueryData(query);
            Some(Self { query, counter })
        }
    }

    fn sample_load(&self) -> Option<u32> {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let mut buf_size = 0u32;
            let mut item_count = 0u32;
            let status = PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                None,
            );
            if status != PDH_MORE_DATA || buf_size == 0 {
                return None;
            }
            let mut raw = vec![0u8; buf_size as usize];
            let items_ptr = raw.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                Some(items_ptr),
            ) != 0
            {
                return None;
            }
            let items = std::slice::from_raw_parts(items_ptr, item_count as usize);
            let mut total = 0.0f64;
            for it in items {
                if it.FmtValue.CStatus == 0 {
                    let v = it.FmtValue.Anonymous.doubleValue;
                    if v.is_finite() && v > 0.0 {
                        total += v;
                    }
                }
            }
            Some(total.round().clamp(0.0, 100.0) as u32)
        }
    }
}

impl Drop for PdhGpu {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}

pub struct GpuSampler {
    nvml: Option<NvmlClient>,
    pdh: Option<PdhGpu>,
    dxgi_name: String,
    dxgi_adapter: Option<IDXGIAdapter3>,
    pub snapshot: GpuSnapshot,
}

impl Default for GpuSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuSampler {
    pub fn new() -> Self {
        let nvml = NvmlClient::try_open();
        let (dxgi_adapter, dxgi_name) = pick_primary_dxgi_adapter();
        let pdh = if nvml.is_none() { PdhGpu::try_open() } else { None };
        let initial_name = nvml
            .as_ref()
            .map(|n| n.name.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dxgi_name.clone());
        let mut s = Self {
            nvml,
            pdh,
            dxgi_name,
            dxgi_adapter,
            snapshot: GpuSnapshot {
                name: shorten_gpu_name(&initial_name),
                ..Default::default()
            },
        };
        s.sample();
        s
    }

    pub fn sample(&mut self) {
        let mut snap = GpuSnapshot {
            name: self.snapshot.name.clone(),
            ..Default::default()
        };
        let nvml_ok = self.nvml.as_ref().map_or(false, |n| n.query(&mut snap));
        if !nvml_ok {
            if let Some(ref adapter) = self.dxgi_adapter {
                unsafe {
                    if let Ok(desc) = adapter.GetDesc() {
                        let total = desc.DedicatedVideoMemory;
                        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                        if total > 0
                            && adapter
                                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
                                .is_ok()
                        {
                            snap.vram_used_gb =
                                (info.CurrentUsage as f64 / (1024.0 * 1024.0 * 1024.0)) as f32;
                            snap.vram_total_gb =
                                (total as f64 / (1024.0 * 1024.0 * 1024.0)) as f32;
                            snap.vram_pct = ((info.CurrentUsage as f64 * 100.0) / total as f64)
                                .round()
                                .clamp(0.0, 100.0) as u32;
                        }
                    }
                }
            }
            if let Some(ref pdh) = self.pdh {
                if let Some(load) = pdh.sample_load() {
                    snap.load_pct = load;
                }
            }
            if snap.name.is_empty() {
                snap.name = shorten_gpu_name(&self.dxgi_name);
            }
        } else {
            snap.name = shorten_gpu_name(&snap.name);
        }
        self.snapshot = snap;
    }
}

fn shorten_gpu_name(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .replace("NVIDIA GeForce ", "")
        .replace("AMD Radeon ", "")
        .replace("Intel(R) ", "")
        .replace("(TM)", "");
    let s = trimmed.trim();
    if s.is_empty() {
        "GPU".to_string()
    } else {
        s.chars().take(24).collect()
    }
}

fn pick_primary_dxgi_adapter() -> (Option<IDXGIAdapter3>, String) {
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return (None, String::new());
        };
        let mut best: Option<(usize, IDXGIAdapter3, String)> = None;
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            idx += 1;
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                continue;
            }
            let Ok(a3) = adapter.cast::<IDXGIAdapter3>() else {
                continue;
            };
            let len = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..len]);
            let vram = desc.DedicatedVideoMemory;
            if best.as_ref().map_or(true, |(b_vram, _, _)| vram > *b_vram) {
                best = Some((vram, a3, name));
            }
        }
        match best {
            Some((_, a, n)) => (Some(a), n),
            None => (None, String::new()),
        }
    }
}

#[derive(Clone)]
pub struct DecodedPhoto {
    pub w: i32,
    pub h: i32,
    // Premultiplied BGRA (4 bytes/pixel) matching RgbaCanvas directly
    pub data: Vec<u8>,
}

pub fn decode_photo_wic(path: &Path, max_w: u32, max_h: u32) -> Result<DecodedPhoto, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("cannot read photo: {e}"))?;
    if !meta.is_file() {
        return Err("photo path is not a regular file".to_string());
    }
    if meta.len() > MAX_PHOTO_BYTES {
        return Err("photo exceeds 25 MB limit".to_string());
    }
    let wide = to_wide(&path.to_string_lossy());
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC init failed: {e}"))?;
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .map_err(|e| format!("failed to decode photo: {e}"))?;
        let frame = decoder
            .GetFrame(0)
            .map_err(|e| format!("failed to get image frame: {e}"))?;
        frame_to_pbgra(&factory, &frame, max_w, max_h)
    }
}

/// Decode an encoded image (PNG, JPEG, WebP, BMP) held in memory, such as SMTC cover art.
pub fn decode_image_bytes_wic(bytes: &[u8], max_w: u32, max_h: u32) -> Result<DecodedPhoto, String> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_PHOTO_BYTES {
        return Err("image bytes empty or too large".to_string());
    }
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC init failed: {e}"))?;
        let stream = factory
            .CreateStream()
            .map_err(|e| format!("WIC stream failed: {e}"))?;
        stream
            .InitializeFromMemory(bytes)
            .map_err(|e| format!("WIC stream init failed: {e}"))?;
        let istream: IStream = stream
            .cast()
            .map_err(|e| format!("WIC stream cast failed: {e}"))?;
        let decoder = factory
            .CreateDecoderFromStream(&istream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .map_err(|e| format!("failed to decode image bytes: {e}"))?;
        let frame = decoder
            .GetFrame(0)
            .map_err(|e| format!("failed to get image frame: {e}"))?;
        frame_to_pbgra(&factory, &frame, max_w, max_h)
    }
}

unsafe fn frame_to_pbgra(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    max_w: u32,
    max_h: u32,
) -> Result<DecodedPhoto, String> {
    let mut src_w = 0u32;
    let mut src_h = 0u32;
    frame
        .GetSize(&mut src_w, &mut src_h)
        .map_err(|e| format!("failed to get photo size: {e}"))?;
    if src_w == 0 || src_h == 0 {
        return Err("photo has zero dimensions".to_string());
    }
    let scale = ((max_w as f32 / src_w as f32).min(max_h as f32 / src_h as f32)).min(1.0);
    let dst_w = ((src_w as f32 * scale).round() as u32).max(1);
    let dst_h = ((src_h as f32 * scale).round() as u32).max(1);

    let scaler = factory
        .CreateBitmapScaler()
        .map_err(|e| format!("WIC scaler failed: {e}"))?;
    scaler
        .Initialize(frame, dst_w, dst_h, WICBitmapInterpolationModeFant)
        .map_err(|e| format!("WIC scale init failed: {e}"))?;

    let converter = factory
        .CreateFormatConverter()
        .map_err(|e| format!("WIC converter failed: {e}"))?;
    converter
        .Initialize(
            &scaler,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeMedianCut,
        )
        .map_err(|e| format!("WIC convert failed: {e}"))?;

    let stride = dst_w * 4;
    let mut buf = vec![0u8; (stride * dst_h) as usize];
    converter
        .CopyPixels(std::ptr::null(), stride, &mut buf)
        .map_err(|e| format!("WIC copy failed: {e}"))?;

    Ok(DecodedPhoto {
        w: dst_w as i32,
        h: dst_h as i32,
        data: buf,
    })
}

pub fn launch_shortcut(path: &Path) {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let op = to_wide("open");
    let target = to_wide(trimmed);
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn resolve_icon_target(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() || path.exists() {
        return trimmed.to_string();
    }
    // Resolve bare executable names like "explorer.exe", "taskmgr.exe", "wt.exe" via PATH.
    let wide = to_wide(trimmed);
    let mut buf = vec![0u16; 520];
    let n = unsafe {
        SearchPathW(
            PCWSTR::null(),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            Some(&mut buf),
            None,
        )
    };
    if n > 0 && (n as usize) < buf.len() {
        return String::from_utf16_lossy(&buf[..n as usize]);
    }
    trimmed.to_string()
}

pub fn extract_shell_icon_pbgra(path: &Path, size: i32) -> Option<DecodedPhoto> {
    let target = resolve_icon_target(path);
    if target.is_empty() {
        return None;
    }
    let sz = size.clamp(16, 64);
    let wide = to_wide(&target);
    unsafe {
        let mut sfi = SHFILEINFOW::default();
        let ok = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if ok == 0 || sfi.hIcon.is_invalid() {
            return None;
        }
        let hicon = sfi.hIcon;

        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: sz,
                biHeight: -sz,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = CreateCompatibleDC(HDC::default());
        if dc.is_invalid() {
            let _ = DestroyIcon(hicon);
            return None;
        }
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            let _ = DestroyIcon(hicon);
            return None;
        };
        if dib.is_invalid() || bits.is_null() {
            let _ = DeleteDC(dc);
            let _ = DestroyIcon(hicon);
            return None;
        }
        let byte_len = (sz * sz * 4) as usize;
        std::ptr::write_bytes(bits as *mut u8, 0, byte_len);
        let old = SelectObject(dc, HGDIOBJ(dib.0));
        let drawn = DrawIconEx(dc, 0, 0, hicon, sz, sz, 0, None, DI_NORMAL).is_ok();
        let _ = GdiFlush();

        let mut data = vec![0u8; byte_len];
        if drawn {
            std::ptr::copy_nonoverlapping(bits as *const u8, data.as_mut_ptr(), byte_len);
            let any_alpha = data.chunks_exact(4).any(|p| p[3] > 0);
            if any_alpha {
                // DrawIconEx writes straight BGRA for 32-bit alpha icons; premultiply for RgbaCanvas.
                for px in data.chunks_exact_mut(4) {
                    let a = px[3] as f32 / 255.0;
                    px[0] = ((px[0] as f32) * a).round().min(255.0) as u8;
                    px[1] = ((px[1] as f32) * a).round().min(255.0) as u8;
                    px[2] = ((px[2] as f32) * a).round().min(255.0) as u8;
                }
            } else {
                for px in data.chunks_exact_mut(4) {
                    if px[0] > 0 || px[1] > 0 || px[2] > 0 {
                        px[3] = 255;
                    }
                }
            }
        }

        let _ = SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(dc);
        let _ = DestroyIcon(hicon);

        let non_empty = data.chunks_exact(4).any(|p| p[3] > 16);
        if drawn && non_empty {
            Some(DecodedPhoto { w: sz, h: sz, data })
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_formatting_and_gpu_name_work() {
        assert_eq!(format_rate_compact(512.0), "512B/s");
        assert_eq!(format_rate_compact(2048.0), "2K/s");
        assert_eq!(format_rate_compact(12.3 * 1024.0 * 1024.0), "12.3M/s");
        assert_eq!(shorten_gpu_name("NVIDIA GeForce RTX 4070"), "RTX 4070");
        assert_eq!(shorten_gpu_name(""), "GPU");
    }

    #[test]
    fn network_and_gpu_samplers_dont_panic() {
        let mut net = NetworkSampler::default();
        net.sample();
        assert!(!net.snapshot.adapter_name.is_empty(), "expected active network adapter");
        assert!(
            !net.snapshot.adapter_name.contains("-WFP") && !net.snapshot.adapter_name.contains("-QoS"),
            "adapter name should not be a filter layer: {}",
            net.snapshot.adapter_name
        );
        let gpu = GpuSampler::new();
        assert!(!gpu.snapshot.name.is_empty());
        assert!(gpu.snapshot.load_pct <= 100);
        assert!(gpu.snapshot.vram_pct <= 100);
    }

    #[test]
    fn shell_icon_extraction_succeeds_for_explorer() {
        let icon = extract_shell_icon_pbgra(Path::new("explorer.exe"), 32);
        assert!(icon.is_some(), "expected explorer.exe shell icon");
        let im = icon.unwrap();
        assert_eq!((im.w, im.h), (32, 32));
        assert!(im.data.chunks_exact(4).any(|p| p[3] > 100));
    }
}
