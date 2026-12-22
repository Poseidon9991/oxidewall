#![allow(non_snake_case, non_camel_case_types, dead_code)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;

use windows::core::{w, BSTR, GUID, HRESULT, IInspectable, IUnknown, Interface, PCWSTR, PWSTR};
use windows::UI::Core::{CoreDispatcher, CoreDispatcherPriority, DispatchedHandler};
use windows::Win32::Foundation::{
    BOOL, CLASS_E_CLASSNOTAVAILABLE, E_FAIL, E_NOINTERFACE, E_POINTER, HANDLE, HMODULE, HWND,
    LPARAM, S_FALSE, S_OK, WAIT_OBJECT_0,
};
use windows::Win32::System::Com::IClassFactory;
use windows::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS,
};
use windows::Win32::System::Threading::{OpenEventW, WaitForSingleObject, SYNCHRONIZATION_ACCESS_RIGHTS};

// Unique CLSID for OxideWall XAML TAP.
pub const OXIDEWALL_TAP_CLSID: GUID = GUID::from_u128(0x6e4b_9d21_4c7a_4b8e_9f2a_3d1c_8e5b_7041);

// Standard COM / XAML Diagnostics IIDs (from Windows SDK xamlOM.h 10.0.19041.0).
const IID_IUNKNOWN: GUID = GUID::from_u128(0x0000_0000_0000_0000_C000_0000_0000_0046);
const IID_ICLASS_FACTORY: GUID = GUID::from_u128(0x0000_0001_0000_0000_C000_0000_0000_0046);
const IID_IOBJECT_WITH_SITE: GUID = GUID::from_u128(0xFC48_01A3_2BA9_11CF_A229_00AA_003D_7352);
const IID_IVISUAL_TREE_SERVICE_CALLBACK: GUID =
    GUID::from_u128(0xAA7A_8931_80E4_4FEC_8F3B_553F_87B4_966E);
const IID_IVISUAL_TREE_SERVICE_CALLBACK2: GUID =
    GUID::from_u128(0xBAD9_EB88_AE77_4397_B948_5FA2_DB0A_19EA);
const IID_IVISUAL_TREE_SERVICE: GUID = GUID::from_u128(0xA593_B11A_D17F_48BB_8F66_8391_0731_C8A5);
const IID_IVISUAL_TREE_SERVICE2: GUID = GUID::from_u128(0x130F_5136_EC43_4F61_89C7_9801_A36D_2E95);
const IID_IXAML_DIAGNOSTICS: GUID = GUID::from_u128(0x18C9_E2B6_3F43_4116_9F2B_FF93_5D77_70D2);

const SHM_MAGIC: u32 = 0x4F58_5442;
const SHM_VERSION: u32 = 1;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct TaskbarShmState {
    magic: u32,
    version: u32,
    seq: u32,
    enabled: u32,
    shutdown: u32,
    dynamic_maximized: u32,
    desktop_style: u32, // 0=Default, 1=Clear, 2=Blur, 3=Acrylic, 4=Tinted
    desktop_abgr: u32,
    maximized_style: u32,
    maximized_abgr: u32,
    any_maximized: u32,
    monitor_count: u32,
    monitor_rects: [[i32; 4]; 8],
    monitor_max: [u32; 8],
}

type InstanceHandle = u64;

#[repr(C)]
#[derive(Clone, Copy)]
struct SourceInfo {
    file_name: *mut u16,
    line_number: u32,
    column_number: u32,
    char_position: u32,
    hash: *mut u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ParentChildRelation {
    parent: InstanceHandle,
    child: InstanceHandle,
    child_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VisualElement {
    handle: InstanceHandle,
    src_info: SourceInfo,
    type_name: *mut u16,
    name: *mut u16,
    num_children: u32,
}

// Raw COM vtable bindings matching xamlOM.h exactly.
#[repr(C)]
struct IXamlDiagnosticsVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_dispatcher: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    get_ui_layer: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    get_application: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    get_iinspectable_from_handle:
        unsafe extern "system" fn(*mut c_void, InstanceHandle, *mut *mut c_void) -> HRESULT,
    get_handle_from_iinspectable:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut InstanceHandle) -> HRESULT,
    hit_test: unsafe extern "system" fn(
        *mut c_void,
        windows::Win32::Foundation::RECT,
        *mut u32,
        *mut *mut InstanceHandle,
    ) -> HRESULT,
    register_instance:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut InstanceHandle) -> HRESULT,
    get_initialization_data: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> HRESULT,
}

#[repr(C)]
struct IVisualTreeService2Vtbl {
    // IUnknown
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    // IVisualTreeService
    advise_visual_tree_change: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    unadvise_visual_tree_change: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    get_enums: unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut c_void) -> HRESULT,
    create_instance: unsafe extern "system" fn(
        *mut c_void,
        *const u16, // BSTR typeName
        *const u16, // BSTR value
        *mut InstanceHandle,
    ) -> HRESULT,
    get_property_values_chain: unsafe extern "system" fn(
        *mut c_void,
        InstanceHandle,
        *mut u32,
        *mut *mut c_void,
        *mut u32,
        *mut *mut c_void,
    ) -> HRESULT,
    set_property: unsafe extern "system" fn(*mut c_void, InstanceHandle, InstanceHandle, u32) -> HRESULT,
    clear_property: unsafe extern "system" fn(*mut c_void, InstanceHandle, u32) -> HRESULT,
    get_collection_count: unsafe extern "system" fn(*mut c_void, InstanceHandle, *mut u32) -> HRESULT,
    get_collection_elements: unsafe extern "system" fn(
        *mut c_void,
        InstanceHandle,
        u32,
        *mut u32,
        *mut *mut c_void,
    ) -> HRESULT,
    add_child: unsafe extern "system" fn(*mut c_void, InstanceHandle, InstanceHandle, u32) -> HRESULT,
    remove_child: unsafe extern "system" fn(*mut c_void, InstanceHandle, u32) -> HRESULT,
    clear_children: unsafe extern "system" fn(*mut c_void, InstanceHandle) -> HRESULT,
    // IVisualTreeService2
    get_property_index:
        unsafe extern "system" fn(*mut c_void, InstanceHandle, PCWSTR, *mut u32) -> HRESULT,
    get_property:
        unsafe extern "system" fn(*mut c_void, InstanceHandle, u32, *mut InstanceHandle) -> HRESULT,
    replace_resource:
        unsafe extern "system" fn(*mut c_void, InstanceHandle, InstanceHandle, InstanceHandle) -> HRESULT,
    render_target_bitmap:
        unsafe extern "system" fn(*mut c_void, InstanceHandle, u32, u32, u32, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct ComInterfacePtr<V> {
    vtbl: *const V,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    Fill,
    Stroke,
    Background,
}

struct TargetElement {
    handle: InstanceHandle,
    kind: TargetKind,
    prop_idx: u32,
    orig_brush: Option<InstanceHandle>,
    has_override: bool,
}

struct TapState {
    vts: usize,         // *mut ComInterfacePtr<IVisualTreeService2Vtbl>
    diag: usize,        // *mut ComInterfacePtr<IXamlDiagnosticsVtbl>
    site_cb: usize,     // *mut TapObject for Unadvise
    dispatcher: Option<CoreDispatcher>,
    parents: HashMap<InstanceHandle, InstanceHandle>,
    info: HashMap<InstanceHandle, (String, String)>,
    targets: HashMap<InstanceHandle, TargetElement>,
    last_applied: Option<(u32, u32, u32)>, // (enabled, style, abgr)
    advised: bool,
    worker_started: bool,
    shutting_down: bool,
}

unsafe impl Send for TapState {}
unsafe impl Sync for TapState {}

static STATE: OnceLock<Mutex<TapState>> = OnceLock::new();
static DLL_LOCK_COUNT: AtomicU32 = AtomicU32::new(0);
static LAST_SHM_SEQ: AtomicU32 = AtomicU32::new(u32::MAX);
static WORKER_STOP: AtomicBool = AtomicBool::new(false);
static SHM_LOG_ENABLED: AtomicBool = AtomicBool::new(false);
static NODE_LOG_COUNT: AtomicU32 = AtomicU32::new(0);
static CB_LOGGED: AtomicBool = AtomicBool::new(false);
static _DUMMY: AtomicIsize = AtomicIsize::new(0);

fn state() -> &'static Mutex<TapState> {
    STATE.get_or_init(|| {
        Mutex::new(TapState {
            vts: 0,
            diag: 0,
            site_cb: 0,
            dispatcher: None,
            parents: HashMap::new(),
            info: HashMap::new(),
            targets: HashMap::new(),
            last_applied: None,
            advised: false,
            worker_started: false,
            shutting_down: false,
        })
    })
}

fn log_line(msg: &str) {
    if !SHM_LOG_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    use std::io::Write;
    if let Ok(temp) = std::env::var("TEMP") {
        let path = format!("{temp}\\oxidewall_tap.log");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(f, "{msg}");
        }
    }
}

unsafe fn bstr_to_string(b: *mut u16) -> String {
    if b.is_null() {
        return String::new();
    }
    // BSTR stores byte length immediately before pointer.
    let byte_len = *(b.sub(2) as *const u32) as usize;
    let u16_len = byte_len / 2;
    if u16_len == 0 || u16_len > 2048 {
        return String::new();
    }
    let slice = std::slice::from_raw_parts(b, u16_len);
    String::from_utf16_lossy(slice)
}

fn read_shm_state() -> Option<TaskbarShmState> {
    unsafe {
        let handle = OpenFileMappingW(FILE_MAP_READ.0, false, w!("Local\\OxideWallTaskbarState"))
            .ok()?;
        let view: MEMORY_MAPPED_VIEW_ADDRESS =
            MapViewOfFile(handle, FILE_MAP_READ, 0, 0, std::mem::size_of::<TaskbarShmState>());
        if view.Value.is_null() {
            let _ = windows::Win32::Foundation::CloseHandle(handle);
            return None;
        }
        let s = ptr::read_volatile(view.Value as *const TaskbarShmState);
        let _ = UnmapViewOfFile(view);
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        if s.magic == SHM_MAGIC && s.version == SHM_VERSION {
            Some(s)
        } else {
            None
        }
    }
}

fn style_and_abgr(shm: &TaskbarShmState) -> (u32, u32) {
    let use_max = shm.dynamic_maximized != 0 && shm.any_maximized != 0;
    if use_max {
        (shm.maximized_style, shm.maximized_abgr)
    } else {
        (shm.desktop_style, shm.desktop_abgr)
    }
}

fn abgr_to_xaml_argb(abgr: u32, force_alpha: Option<u8>) -> String {
    let r = (abgr & 0xFF) as u8;
    let g = ((abgr >> 8) & 0xFF) as u8;
    let b = ((abgr >> 16) & 0xFF) as u8;
    let a = force_alpha.unwrap_or(((abgr >> 24) & 0xFF) as u8);
    format!("#{a:02X}{r:02X}{g:02X}{b:02X}")
}

fn target_argb_for(style: u32, abgr: u32, kind: TargetKind) -> Option<String> {
    if style == 0 {
        return None; // Default: restore original
    }
    if kind == TargetKind::Stroke {
        // Hide the 1px top hairline for Clear/Blur/Acrylic/Tinted so taskbar looks clean.
        return Some("#00000000".to_string());
    }
    match style {
        // Clear, Blur, Acrylic: make XAML fill transparent so DWM backdrop shines through at exact opacity.
        1 | 2 | 3 => Some("#00000000".to_string()),
        // Tinted: solid semi-transparent tint brush directly on XAML layer.
        4 => Some(abgr_to_xaml_argb(abgr, None)),
        _ => None,
    }
}

unsafe fn vts_create_brush(vts: usize, argb: &str) -> Option<InstanceHandle> {
    if vts == 0 {
        return None;
    }
    let ptr_vts = vts as *mut ComInterfacePtr<IVisualTreeService2Vtbl>;
    let t_bstr = BSTR::from("Windows.UI.Xaml.Media.SolidColorBrush");
    let v_bstr = BSTR::from(argb);
    let mut handle: InstanceHandle = 0;
    let hr = ((*(*ptr_vts).vtbl).create_instance)(
        ptr_vts as *mut c_void,
        t_bstr.as_ptr(),
        v_bstr.as_ptr(),
        &mut handle,
    );
    if hr.is_ok() && handle != 0 {
        Some(handle)
    } else {
        log_line(&format!("CreateInstance({argb}) failed: 0x{:08X}", hr.0 as u32));
        None
    }
}

#[repr(C)]
struct PropertyChainValue {
    index: u32,
    type_name: *mut u16,
    declaring_type: *mut u16,
    value_type: *mut u16,
    item_type: *mut u16,
    value: *mut u16,
    overridden: i32,
    metadata_bits: i64,
    property_name: *mut u16,
    property_chain_index: u32,
}

unsafe fn vts_get_prop_idx_by_chain(vts: usize, obj: InstanceHandle, target_prop: &str) -> Option<(u32, bool)> {
    if vts == 0 {
        return None;
    }
    let ptr_vts = vts as *mut ComInterfacePtr<IVisualTreeService2Vtbl>;
    let mut src_count = 0u32;
    let mut srcs: *mut c_void = ptr::null_mut();
    let mut prop_count = 0u32;
    let mut props: *mut c_void = ptr::null_mut();
    let hr = ((*(*ptr_vts).vtbl).get_property_values_chain)(
        ptr_vts as *mut c_void,
        obj,
        &mut src_count,
        &mut srcs,
        &mut prop_count,
        &mut props,
    );
    log_line(&format!("  GetPropertyValuesChain(h={obj}) hr=0x{:08X} srcs={src_count} props={prop_count}", hr.0 as u32));
    if hr.is_err() || props.is_null() {
        return None;
    }
    let mut found: Option<(u32, bool)> = None;
    let slice = std::slice::from_raw_parts(props as *const PropertyChainValue, prop_count as usize);
    for pv in slice {
        let pn = bstr_to_string(pv.property_name);
        if pn == target_prop {
            let is_handle = (pv.metadata_bits & 0x1) != 0;
            found = Some((pv.index, is_handle));
            log_line(&format!("    FOUND {target_prop}: idx={} overridden={} bits=0x{:X} type={}", pv.index, pv.overridden, pv.metadata_bits, bstr_to_string(pv.value_type)));
            if pv.overridden == 0 {
                break;
            }
        }
    }
    windows::Win32::System::Com::CoTaskMemFree(Some(srcs as *const c_void));
    windows::Win32::System::Com::CoTaskMemFree(Some(props as *const c_void));
    found
}

unsafe fn vts_get_prop_idx(vts: usize, obj: InstanceHandle, prop_name: PCWSTR) -> Option<u32> {
    if vts == 0 {
        return None;
    }
    let ptr_vts = vts as *mut ComInterfacePtr<IVisualTreeService2Vtbl>;
    let mut idx = 0u32;
    let hr = ((*(*ptr_vts).vtbl).get_property_index)(ptr_vts as *mut c_void, obj, prop_name, &mut idx);
    log_line(&format!("  GetPropertyIndex hr=0x{:08X} idx={idx}", hr.0 as u32));
    if hr.is_ok() {
        Some(idx)
    } else {
        None
    }
}

unsafe fn vts_get_prop(vts: usize, obj: InstanceHandle, idx: u32) -> Option<InstanceHandle> {
    if vts == 0 {
        return None;
    }
    let ptr_vts = vts as *mut ComInterfacePtr<IVisualTreeService2Vtbl>;
    let mut val: InstanceHandle = 0;
    let hr = ((*(*ptr_vts).vtbl).get_property)(ptr_vts as *mut c_void, obj, idx, &mut val);
    if hr.is_ok() && val != 0 {
        Some(val)
    } else {
        None
    }
}

unsafe fn vts_set_prop(vts: usize, obj: InstanceHandle, val: InstanceHandle, idx: u32) -> bool {
    if vts == 0 {
        return false;
    }
    let ptr_vts = vts as *mut ComInterfacePtr<IVisualTreeService2Vtbl>;
    let hr = ((*(*ptr_vts).vtbl).set_property)(ptr_vts as *mut c_void, obj, val, idx);
    if hr.is_err() {
        log_line(&format!("SetProperty({obj}, {idx}) failed: 0x{:08X}", hr.0 as u32));
    }
    hr.is_ok()
}

unsafe fn vts_clear_prop(vts: usize, obj: InstanceHandle, idx: u32) {
    if vts == 0 {
        return;
    }
    let ptr_vts = vts as *mut ComInterfacePtr<IVisualTreeService2Vtbl>;
    let _ = ((*(*ptr_vts).vtbl).clear_property)(ptr_vts as *mut c_void, obj, idx);
}

fn has_main_taskbar_ancestor(
    parents: &HashMap<InstanceHandle, InstanceHandle>,
    info: &HashMap<InstanceHandle, (String, String)>,
    mut handle: InstanceHandle,
) -> bool {
    let mut saw_bg_control = false;
    let mut saw_frame = false;
    for _ in 0..10 {
        if let Some((ty, nm)) = info.get(&handle) {
            if nm == "HoverFlyoutBackgroundControl" || ty.contains("FlyoutFrame") {
                return false;
            }
            if nm == "BackgroundControl" {
                saw_bg_control = true;
            }
            if ty.contains("TaskbarFrame") || nm == "TaskbarFrame" {
                saw_frame = true;
            }
        }
        match parents.get(&handle) {
            Some(&p) if p != 0 && p != handle => handle = p,
            _ => break,
        }
    }
    saw_bg_control && saw_frame
}

fn apply_all_targets_on_ui_thread() {
    if !CB_LOGGED.swap(true, Ordering::Relaxed) {
        log_line("catch_unwind entered");
    }
    let _ = std::panic::catch_unwind(|| {
        let shm = read_shm_state();
        let Ok(mut st) = state().lock() else {
            return;
        };
        let vts = st.vts;
        if vts == 0 {
            return;
        }

        let (enabled, style, abgr, shutdown) = match shm {
            Some(ref s) => {
                let (st_val, c) = style_and_abgr(s);
                (s.enabled != 0, st_val, c, s.shutdown != 0)
            }
            None => (false, 0, 0, false),
        };

        if shutdown {
            st.shutting_down = true;
        }

        let should_restore = !enabled || style == 0 || shutdown;
        if should_restore {
            let mut fallback_fill: Option<InstanceHandle> = None;
            for target in st.targets.values_mut() {
                if target.has_override {
                    unsafe {
                        // Prefer restoring the captured original brush; if Win11 rejects it (0x80070490),
                        // ClearProperty rebinds the theme brush, and for Fill we fall back to stock dark tint.
                        let restored = target
                            .orig_brush
                            .map_or(false, |orig| vts_set_prop(vts, target.handle, orig, target.prop_idx));
                        if !restored {
                            vts_clear_prop(vts, target.handle, target.prop_idx);
                            if target.kind == TargetKind::Fill {
                                if fallback_fill.is_none() {
                                    fallback_fill = vts_create_brush(vts, "#D9202020");
                                }
                                if let Some(fb) = fallback_fill {
                                    let _ = vts_set_prop(vts, target.handle, fb, target.prop_idx);
                                }
                            }
                        }
                    }
                    target.has_override = false;
                }
            }
            st.last_applied = Some((0, 0, 0));
            if shutdown && st.advised && st.site_cb != 0 {
                unsafe {
                    let pv = vts as *mut ComInterfacePtr<IVisualTreeService2Vtbl>;
                    let _ = ((*(*pv).vtbl).unadvise_visual_tree_change)(
                        pv as *mut c_void,
                        st.site_cb as *mut c_void,
                    );
                }
                st.advised = false;
            }
            return;
        }

        let fill_argb = target_argb_for(style, abgr, TargetKind::Fill);
        let stroke_argb = target_argb_for(style, abgr, TargetKind::Stroke);
        let fill_brush = fill_argb.as_deref().and_then(|s| unsafe { vts_create_brush(vts, s) });
        let stroke_brush = stroke_argb
            .as_deref()
            .and_then(|s| unsafe { vts_create_brush(vts, s) });

        log_line(&format!(
            "Applying style={style} abgr=0x{abgr:08X} to {} targets",
            st.targets.len()
        ));

        for target in st.targets.values_mut() {
            let brush_opt = match target.kind {
                TargetKind::Stroke => stroke_brush,
                TargetKind::Fill | TargetKind::Background => fill_brush,
            };
            if let Some(brush) = brush_opt {
                unsafe {
                    if target.orig_brush.is_none() {
                        target.orig_brush = vts_get_prop(vts, target.handle, target.prop_idx);
                    }
                    if vts_set_prop(vts, target.handle, brush, target.prop_idx) {
                        target.has_override = true;
                    }
                }
            }
        }
        st.last_applied = Some((1, style, abgr));
    });
}

fn spawn_watcher_thread() {
    let Ok(mut st) = state().lock() else {
        return;
    };
    if st.worker_started {
        return;
    }
    st.worker_started = true;
    drop(st);

    thread::spawn(|| {
        while !WORKER_STOP.load(Ordering::Relaxed) {
            // Wait for OxideWall's event (or poll gently every 400ms as fallback if event missing).
            let signaled = unsafe {
                match OpenEventW(
                    SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0002), // SYNCHRONIZE | EVENT_MODIFY_STATE
                    false,
                    w!("Local\\OxideWallTaskbarEvent"),
                ) {
                    Ok(ev) => {
                        let rc = WaitForSingleObject(ev, 500);
                        let _ = windows::Win32::Foundation::CloseHandle(ev);
                        rc == WAIT_OBJECT_0
                    }
                    Err(_) => {
                        thread::sleep(std::time::Duration::from_millis(400));
                        false
                    }
                }
            };

            let shm = read_shm_state();
            let Some(s) = shm else {
                continue;
            };
            let prev_seq = LAST_SHM_SEQ.load(Ordering::Relaxed);
            if !signaled && s.seq == prev_seq && s.shutdown == 0 {
                continue;
            }
            LAST_SHM_SEQ.store(s.seq, Ordering::Relaxed);

            let dispatcher = state().lock().ok().and_then(|g| g.dispatcher.clone());
            if let Some(disp) = dispatcher {
                let handler = DispatchedHandler::new(|| {
                    apply_all_targets_on_ui_thread();
                    Ok(())
                });
                let _ = disp.RunAsync(CoreDispatcherPriority::Normal, &handler);
            }

            if s.shutdown != 0 {
                break;
            }
        }
        if let Ok(mut st) = state().lock() {
            st.worker_started = false;
        }
    });
}

// =========================================================================
// Manual COM objects: TapObject (IObjectWithSite + IVisualTreeServiceCallback)
//                     and TapClassFactory (IClassFactory)
// =========================================================================

#[repr(C)]
struct IObjectWithSiteVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    set_site: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    get_site: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IVisualTreeServiceCallbackVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    on_visual_tree_change: unsafe extern "system" fn(
        *mut c_void,
        ParentChildRelation,
        VisualElement,
        i32,
    ) -> HRESULT,
    on_element_state_changed: unsafe extern "system" fn(
        *mut c_void,
        InstanceHandle,
        i32,
        *const u16,
    ) -> HRESULT,
}

#[repr(C)]
struct TapObject {
    vtbl_site: *const IObjectWithSiteVtbl,
    vtbl_cb: *const IVisualTreeServiceCallbackVtbl,
    refs: AtomicU32,
    site: usize,
}

static TAP_SITE_VTBL: IObjectWithSiteVtbl = IObjectWithSiteVtbl {
    query_interface: tap_qi_from_site,
    add_ref: tap_add_ref_from_site,
    release: tap_release_from_site,
    set_site: tap_set_site,
    get_site: tap_get_site,
};

static TAP_CB_VTBL: IVisualTreeServiceCallbackVtbl = IVisualTreeServiceCallbackVtbl {
    query_interface: tap_qi_from_cb,
    add_ref: tap_add_ref_from_cb,
    release: tap_release_from_cb,
    on_visual_tree_change: tap_on_visual_tree_change,
    on_element_state_changed: tap_on_element_state_changed,
};

unsafe fn tap_from_cb(this: *mut c_void) -> *mut TapObject {
    (this as *mut u8).sub(std::mem::size_of::<*const c_void>()) as *mut TapObject
}

unsafe fn tap_qi(obj: *mut TapObject, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if ppv.is_null() || riid.is_null() {
        return E_POINTER;
    }
    *ppv = ptr::null_mut();
    let iid = *riid;
    if iid == IID_IUNKNOWN || iid == IID_IOBJECT_WITH_SITE {
        (*obj).refs.fetch_add(1, Ordering::Relaxed);
        *ppv = obj as *mut c_void;
        return S_OK;
    }
    if iid == IID_IVISUAL_TREE_SERVICE_CALLBACK || iid == IID_IVISUAL_TREE_SERVICE_CALLBACK2 {
        log_line("tap_qi -> IID_IVISUAL_TREE_SERVICE_CALLBACK(2)");
        (*obj).refs.fetch_add(1, Ordering::Relaxed);
        *ppv = ptr::addr_of_mut!((*obj).vtbl_cb) as *mut c_void;
        return S_OK;
    }
    log_line(&format!("tap_qi E_NOINTERFACE {:?}", iid));
    E_NOINTERFACE
}

unsafe fn tap_release(obj: *mut TapObject) -> u32 {
    let prev = (*obj).refs.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        let site = (*obj).site;
        if site != 0 {
            let p = site as *mut ComInterfacePtr<IXamlDiagnosticsVtbl>;
            let _ = ((*(*p).vtbl).release)(p as *mut c_void);
        }
        DLL_LOCK_COUNT.fetch_sub(1, Ordering::Relaxed);
        drop(Box::from_raw(obj));
        return 0;
    }
    prev - 1
}

unsafe extern "system" fn tap_qi_from_site(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    tap_qi(this as *mut TapObject, riid, ppv)
}

unsafe extern "system" fn tap_qi_from_cb(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    tap_qi(tap_from_cb(this), riid, ppv)
}

unsafe extern "system" fn tap_add_ref_from_site(this: *mut c_void) -> u32 {
    (*(this as *mut TapObject)).refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn tap_add_ref_from_cb(this: *mut c_void) -> u32 {
    (*tap_from_cb(this)).refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn tap_release_from_site(this: *mut c_void) -> u32 {
    tap_release(this as *mut TapObject)
}

unsafe extern "system" fn tap_release_from_cb(this: *mut c_void) -> u32 {
    tap_release(tap_from_cb(this))
}

unsafe extern "system" fn tap_set_site(this: *mut c_void, p_site: *mut c_void) -> HRESULT {
    let res = std::panic::catch_unwind(|| {
        let obj = this as *mut TapObject;
        if p_site.is_null() {
            return S_OK;
        }
        let dbg_on = std::env::var("OXIDEWALL_TAP_LOG").is_ok()
            || std::env::var("TEMP")
                .map(|t| std::path::Path::new(&t).join("oxidewall_tap.debug").exists())
                .unwrap_or(false);
        SHM_LOG_ENABLED.store(dbg_on, Ordering::Relaxed);
        log_line("tap_set_site called");

        // Keep reference to site (IXamlDiagnostics).
        let unk = p_site as *mut ComInterfacePtr<IXamlDiagnosticsVtbl>;
        let mut diag_ptr: *mut c_void = ptr::null_mut();
        let hr_diag = ((*(*unk).vtbl).query_interface)(
            p_site,
            &IID_IXAML_DIAGNOSTICS,
            &mut diag_ptr,
        );
        if hr_diag.is_err() || diag_ptr.is_null() {
            log_line(&format!("QI IXamlDiagnostics failed: 0x{:08X}", hr_diag.0 as u32));
            return E_FAIL;
        }
        (*obj).site = diag_ptr as usize;

        // Query IVisualTreeService2 from site.
        let mut vts_ptr: *mut c_void = ptr::null_mut();
        let hr_vts = ((*(*unk).vtbl).query_interface)(
            p_site,
            &IID_IVISUAL_TREE_SERVICE2,
            &mut vts_ptr,
        );
        if hr_vts.is_err() || vts_ptr.is_null() {
            log_line(&format!("QI IVisualTreeService2 failed: 0x{:08X}", hr_vts.0 as u32));
            return E_FAIL;
        }

        // Grab CoreDispatcher from IXamlDiagnostics.
        let diag_c = diag_ptr as *mut ComInterfacePtr<IXamlDiagnosticsVtbl>;
        let mut disp_raw: *mut c_void = ptr::null_mut();
        let hr_d = ((*(*diag_c).vtbl).get_dispatcher)(diag_ptr, &mut disp_raw);
        let dispatcher: Option<CoreDispatcher> = if hr_d.is_ok() && !disp_raw.is_null() {
            let insp = IInspectable::from_raw(disp_raw);
            insp.cast::<CoreDispatcher>().ok()
        } else {
            None
        };
        log_line(&format!("Got CoreDispatcher: {}", dispatcher.is_some()));

        // Keep a strong ref to TapObject while XAML Diagnostics holds our callback pointer.
        (*obj).refs.fetch_add(1, Ordering::Relaxed);
        let cb_ptr = ptr::addr_of_mut!((*obj).vtbl_cb) as *mut c_void;
        if let Ok(mut st) = state().lock() {
            st.diag = diag_ptr as usize;
            st.vts = vts_ptr as usize;
            st.site_cb = cb_ptr as usize;
            st.dispatcher = dispatcher.clone();
            st.shutting_down = false;
        }
        WORKER_STOP.store(false, Ordering::Relaxed);

        // Advise visual tree change on the UI thread via CoreDispatcher (or directly if absent).
        let vts_usize = vts_ptr as usize;
        let cb_usize = cb_ptr as usize;
        if let Some(disp) = dispatcher {
            let h = DispatchedHandler::new(move || {
                if !CB_LOGGED.swap(true, Ordering::Relaxed) {
        log_line("catch_unwind entered");
    }
    let _ = std::panic::catch_unwind(|| {
                    log_line("DispatchedHandler entered");
                    let pv = vts_usize as *mut ComInterfacePtr<IVisualTreeService2Vtbl>;
                    let hr = ((*(*pv).vtbl).advise_visual_tree_change)(
                        pv as *mut c_void,
                        cb_usize as *mut c_void,
                    );
                    log_line(&format!("AdviseVisualTreeChange (dispatched): 0x{:08X}", hr.0 as u32));
                    if hr.is_ok() {
                        if let Ok(mut st) = state().lock() {
                            st.advised = true;
                        }
                    }
                    // XAML root for the taskbar is ready; Clear/Blur/Acrylic/Tint apply automatically.
                });
                Ok(())
            });
            let hr_run = disp.RunAsync(CoreDispatcherPriority::Normal, &h);
            log_line(&format!("RunAsync returned ok={}", hr_run.is_ok()));
        } else {
            let pv = vts_usize as *mut ComInterfacePtr<IVisualTreeService2Vtbl>;
            let hr = ((*(*pv).vtbl).advise_visual_tree_change)(
                pv as *mut c_void,
                cb_usize as *mut c_void,
            );
            log_line(&format!("AdviseVisualTreeChange (direct): 0x{:08X}", hr.0 as u32));
            if hr.is_ok() {
                if let Ok(mut st) = state().lock() {
                    st.advised = true;
                }
            }
        }

        spawn_watcher_thread();
        S_OK
    });
    res.unwrap_or(E_FAIL)
}

unsafe extern "system" fn tap_get_site(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || riid.is_null() {
        return E_POINTER;
    }
    *ppv = ptr::null_mut();
    let site = (*(this as *mut TapObject)).site;
    if site == 0 {
        return E_FAIL;
    }
    let p = site as *mut ComInterfacePtr<IXamlDiagnosticsVtbl>;
    ((*(*p).vtbl).query_interface)(site as *mut c_void, riid, ppv)
}

unsafe extern "system" fn tap_on_element_state_changed(
    _this: *mut c_void,
    _element: InstanceHandle,
    _element_state: i32,
    _context: *const u16,
) -> HRESULT {
    S_OK
}

unsafe extern "system" fn tap_on_visual_tree_change(
    _this: *mut c_void,
    relation: ParentChildRelation,
    element: VisualElement,
    mutation_type: i32, // 0 = Add, 1 = Remove
) -> HRESULT {
    if !CB_LOGGED.swap(true, Ordering::Relaxed) {
        log_line("catch_unwind entered");
    }
    let _ = std::panic::catch_unwind(|| {
        let h = element.handle;
        if mutation_type == 1 {
            if let Ok(mut st) = state().lock() {
                st.parents.remove(&h);
                st.info.remove(&h);
                st.targets.remove(&h);
            }
            return;
        }

        let ty = bstr_to_string(element.type_name);
        let nm = bstr_to_string(element.name);

        let (vts, is_match, kind_opt) = {
            let Ok(mut st) = state().lock() else {
                return;
            };
            st.parents.insert(h, relation.parent);
            st.info.insert(h, (ty.clone(), nm.clone()));

            let is_tb = has_main_taskbar_ancestor(&st.parents, &st.info, h);
            let k = if is_tb && nm == "BackgroundFill" {
                Some(TargetKind::Fill)
            } else if is_tb && nm == "BackgroundStroke" {
                Some(TargetKind::Stroke)
            } else {
                None
            };
            (st.vts, is_tb && k.is_some(), k)
        };

        if ty.contains("TaskbarBackground") || ty.contains("TaskbarFrame") || nm == "BackgroundFill" || nm == "BackgroundStroke" {
            let mut chain = String::new();
            if let Ok(st) = state().lock() {
                let mut cur = h;
                for _ in 0..8 {
                    match st.parents.get(&cur) {
                        Some(&p) if p != 0 && p != cur => {
                            if let Some((pt, pn)) = st.info.get(&p) {
                                chain.push_str(&format!(" <- {pt}({pn})"));
                            }
                            cur = p;
                        }
                        _ => break,
                    }
                }
            }
            log_line(&format!("TB h={h} type={ty} name={nm} matched={is_match}{chain}"));
        }

        if let (true, Some(kind)) = (is_match, kind_opt) {
            let prop_str = match kind {
                TargetKind::Fill | TargetKind::Stroke => "Fill",
                TargetKind::Background => "Background",
            };
            let prop_name = match kind {
                TargetKind::Fill | TargetKind::Stroke => w!("Fill"),
                TargetKind::Background => w!("Background"),
            };
            let idx_opt = vts_get_prop_idx(vts, h, prop_name)
                .or_else(|| vts_get_prop_idx_by_chain(vts, h, prop_str).map(|(i, _)| i));
            log_line(&format!("  GetPropIdx({nm}) -> {idx_opt:?}"));
            let Some(prop_idx) = idx_opt else {
                return;
            };
            let orig_brush = vts_get_prop(vts, h, prop_idx);
            log_line(&format!("  orig_brush={orig_brush:?}"));
            let shm = read_shm_state();

            let mut target = TargetElement {
                handle: h,
                kind,
                prop_idx,
                orig_brush,
                has_override: false,
            };

            if let Some(s) = shm {
                if s.enabled != 0 && s.shutdown == 0 {
                    let (style, abgr) = style_and_abgr(&s);
                    if let Some(argb) = target_argb_for(style, abgr, kind) {
                        if let Some(brush) = vts_create_brush(vts, &argb) {
                            if vts_set_prop(vts, h, brush, prop_idx) {
                                target.has_override = true;
                            }
                        }
                    }
                }
            }

            if let Ok(mut st) = state().lock() {
                st.targets.insert(h, target);
            }
        }
    });
    S_OK
}

// =========================================================================
// Class Factory
// =========================================================================

#[repr(C)]
struct IClassFactoryVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    create_instance:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    lock_server: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
}

#[repr(C)]
struct TapClassFactory {
    vtbl: *const IClassFactoryVtbl,
    refs: AtomicU32,
}

static FACTORY_VTBL: IClassFactoryVtbl = IClassFactoryVtbl {
    query_interface: factory_qi,
    add_ref: factory_add_ref,
    release: factory_release,
    create_instance: factory_create_instance,
    lock_server: factory_lock_server,
};

unsafe extern "system" fn factory_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || riid.is_null() {
        return E_POINTER;
    }
    *ppv = ptr::null_mut();
    let iid = *riid;
    if iid == IID_IUNKNOWN || iid == IID_ICLASS_FACTORY {
        (*(this as *mut TapClassFactory)).refs.fetch_add(1, Ordering::Relaxed);
        *ppv = this;
        return S_OK;
    }
    E_NOINTERFACE
}

unsafe extern "system" fn factory_add_ref(this: *mut c_void) -> u32 {
    (*(this as *mut TapClassFactory)).refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn factory_release(this: *mut c_void) -> u32 {
    let f = this as *mut TapClassFactory;
    let prev = (*f).refs.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        DLL_LOCK_COUNT.fetch_sub(1, Ordering::Relaxed);
        drop(Box::from_raw(f));
        return 0;
    }
    prev - 1
}

unsafe extern "system" fn factory_create_instance(
    _this: *mut c_void,
    p_unk_outer: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || riid.is_null() {
        return E_POINTER;
    }
    *ppv = ptr::null_mut();
    if !p_unk_outer.is_null() {
        return HRESULT(0x8004_0110u32 as i32); // CLASS_E_NOAGGREGATION
    }
    DLL_LOCK_COUNT.fetch_add(1, Ordering::Relaxed);
    let obj = Box::into_raw(Box::new(TapObject {
        vtbl_site: &TAP_SITE_VTBL,
        vtbl_cb: &TAP_CB_VTBL,
        refs: AtomicU32::new(1),
        site: 0,
    }));
    let hr = tap_qi(obj, riid, ppv);
    tap_release(obj);
    hr
}

unsafe extern "system" fn factory_lock_server(_this: *mut c_void, f_lock: BOOL) -> HRESULT {
    if f_lock.as_bool() {
        DLL_LOCK_COUNT.fetch_add(1, Ordering::Relaxed);
    } else {
        DLL_LOCK_COUNT.fetch_sub(1, Ordering::Relaxed);
    }
    S_OK
}

// =========================================================================
// DLL Exports
// =========================================================================

#[no_mangle]
pub unsafe extern "system" fn DllMain(hinst: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == 1 {
        // DLL_PROCESS_ATTACH
        let _ = DisableThreadLibraryCalls(hinst);
    } else if reason == 0 {
        WORKER_STOP.store(true, Ordering::Relaxed);
    }
    BOOL(1)
}

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || rclsid.is_null() || riid.is_null() {
        return E_POINTER;
    }
    *ppv = ptr::null_mut();
    if *rclsid != OXIDEWALL_TAP_CLSID {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let _ = std::mem::size_of::<IClassFactory>();
    let _ = std::mem::size_of::<IUnknown>();
    let _ = std::mem::size_of::<BSTR>();
    let _ = std::mem::size_of::<HANDLE>();
    let _ = std::mem::size_of::<HWND>();
    let _ = std::mem::size_of::<LPARAM>();
    let _ = std::mem::size_of::<PWSTR>();

    DLL_LOCK_COUNT.fetch_add(1, Ordering::Relaxed);
    let factory = Box::into_raw(Box::new(TapClassFactory {
        vtbl: &FACTORY_VTBL,
        refs: AtomicU32::new(1),
    }));
    let hr = factory_qi(factory as *mut c_void, riid, ppv);
    factory_release(factory as *mut c_void);
    hr
}

#[no_mangle]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    if DLL_LOCK_COUNT.load(Ordering::Relaxed) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}
