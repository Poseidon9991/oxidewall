use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use serde::{Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE,
    HANDLE, HLOCAL,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub const PIPE_NAME: &str = r"\\.\pipe\oxidewall_ipc";
const MAX_LINE_BYTES: usize = 64 * 1024;
const PIPE_BUF_SIZE: u32 = 64 * 1024;
const PIPE_MAX_INSTANCES: u32 = 32;
const MAX_ACTIVE_CLIENTS: usize = 32;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "cmd")]
pub enum IpcCommand {
    SetWallpaper { monitor_index: usize, path: String },
    SetPaused { paused: bool },
    SetMute { muted: bool },
    SetVolume { volume: u8 },
    ReloadConfig,
    ReloadWidgets,
    ReloadTaskbar,
    SetWidgetEditMode { enabled: bool },
    GetStatus,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MonitorStatus {
    pub index: usize,
    pub name: String,
    pub width: i32,
    pub height: i32,
    pub is_primary: bool,
    pub video_path: Option<String>,
    pub paused: bool,
    pub occluded: bool,
    #[serde(default)]
    pub engine: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status")]
pub enum IpcResponse {
    Ok,
    Status {
        monitors: Vec<MonitorStatus>,
        manual_paused: bool,
        muted: bool,
        volume: u8,
        #[serde(alias = "mpv_loaded")]
        engine_ready: bool,
        last_error: Option<String>,
    },
    Error {
        message: String,
    },
}

pub struct IpcRequest {
    pub command: IpcCommand,
    pub reply: Sender<IpcResponse>,
}

pub struct PipeServerHandle {
    pipe_name: String,
    shutdown: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl PipeServerHandle {
    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let wide = to_wide(&self.pipe_name);
        // Retry dummy connect briefly so we never deadlock if a real client grabbed the last instance.
        for _ in 0..20 {
            if self.join.as_ref().map_or(true, |j| j.is_finished()) {
                break;
            }
            unsafe {
                let _ = WaitNamedPipeW(PCWSTR(wide.as_ptr()), 50);
                if let Ok(h) = CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    HANDLE::default(),
                ) {
                    let _ = CloseHandle(h);
                }
            }
            thread::sleep(std::time::Duration::from_millis(25));
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for PipeServerHandle {
    fn drop(&mut self) {
        if self.join.is_some() {
            self.stop();
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

struct OwnedSecurityDescriptor {
    sd: PSECURITY_DESCRIPTOR,
}

impl Drop for OwnedSecurityDescriptor {
    fn drop(&mut self) {
        if !self.sd.0.is_null() {
            unsafe {
                let _ = LocalFree(HLOCAL(self.sd.0));
            }
        }
    }
}

fn current_user_sid_string() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return None;
        }

        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return None;
        }

        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut _),
            needed,
            &mut needed,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }

        let token_user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid_str = windows::core::PWSTR::null();
        if ConvertSidToStringSidW(token_user.User.Sid, &mut sid_str).is_err() || sid_str.is_null() {
            return None;
        }

        let s = sid_str.to_string().ok();
        let _ = LocalFree(HLOCAL(sid_str.0 as *mut _));
        s
    }
}

fn build_pipe_security_descriptor() -> Option<OwnedSecurityDescriptor> {
    let sid = current_user_sid_string()?;
    // Grant full access ONLY to current user SID and Local SYSTEM.
    let sddl = format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)");
    let wide = to_wide(&sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(wide.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .is_ok()
    };
    if ok {
        Some(OwnedSecurityDescriptor { sd })
    } else {
        None
    }
}

fn read_line_from_handle(handle: HANDLE) -> Result<String, String> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        let mut read = 0u32;
        let ok = unsafe { ReadFile(handle, Some(&mut byte), Some(&mut read), None) };
        if ok.is_err() || read == 0 {
            break;
        }
        if byte[0] == b'\n' {
            break;
        }
        if byte[0] != b'\r' {
            if buf.len() >= MAX_LINE_BYTES {
                return Err("IPC message exceeded maximum length".to_string());
            }
            buf.push(byte[0]);
        }
    }
    String::from_utf8(buf).map_err(|e| format!("invalid UTF-8 in IPC message: {e}"))
}

fn write_line_to_handle(handle: HANDLE, line: &str) -> Result<(), String> {
    let mut data = Vec::with_capacity(line.len() + 1);
    data.extend_from_slice(line.as_bytes());
    data.push(b'\n');

    let mut offset = 0usize;
    while offset < data.len() {
        let mut written = 0u32;
        unsafe {
            WriteFile(handle, Some(&data[offset..]), Some(&mut written), None)
                .map_err(|e| format!("WriteFile failed: {e}"))?;
        }
        if written == 0 {
            return Err("WriteFile wrote 0 bytes".to_string());
        }
        offset += written as usize;
    }

    let _ = unsafe { FlushFileBuffers(handle) };
    Ok(())
}

pub fn start_pipe_server(
    queue: Arc<Mutex<Vec<IpcRequest>>>,
    wake: impl Fn() + Send + Sync + 'static,
) -> PipeServerHandle {
    start_pipe_server_on(PIPE_NAME, queue, wake)
}

/// Serves one connected client on its own thread so the accept loop can immediately
/// publish a fresh pipe instance. Without this, clients arriving while a request is
/// being processed would see "file not found" because no pipe instance existed.
fn serve_client(
    pipe_raw: isize,
    queue: Arc<Mutex<Vec<IpcRequest>>>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let pipe = HANDLE(pipe_raw as *mut _);
    let response = match read_line_from_handle(pipe) {
        Ok(line) if !line.trim().is_empty() => match serde_json::from_str::<IpcCommand>(&line) {
            Ok(command) => {
                let (tx, rx): (Sender<IpcResponse>, Receiver<IpcResponse>) = mpsc::channel();
                if let Ok(mut q) = queue.lock() {
                    q.push(IpcRequest { command, reply: tx });
                }
                wake();
                rx.recv_timeout(std::time::Duration::from_secs(8))
                    .unwrap_or_else(|_| IpcResponse::Error {
                        message: "daemon did not respond in time".to_string(),
                    })
            }
            Err(e) => IpcResponse::Error {
                message: format!("invalid command JSON: {e}"),
            },
        },
        Ok(_) => IpcResponse::Error {
            message: "empty IPC command".to_string(),
        },
        Err(e) => IpcResponse::Error { message: e },
    };

    if let Ok(json) = serde_json::to_string(&response) {
        let _ = write_line_to_handle(pipe, &json);
    }

    unsafe {
        let _ = DisconnectNamedPipe(pipe);
        let _ = CloseHandle(pipe);
    }
}

pub fn start_pipe_server_on(
    pipe_name: &str,
    queue: Arc<Mutex<Vec<IpcRequest>>>,
    wake: impl Fn() + Send + Sync + 'static,
) -> PipeServerHandle {
    let name = pipe_name.to_string();
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_bg = Arc::clone(&shutdown);
    let name_bg = name.clone();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);

    let join = thread::spawn(move || {
        let wide_name = to_wide(&name_bg);
        let active_clients = Arc::new(AtomicUsize::new(0));
        let owned_sd = build_pipe_security_descriptor();
        let sa = owned_sd.as_ref().map(|d| SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: d.sd.0,
            bInheritHandle: false.into(),
        });
        while !shutdown_bg.load(Ordering::SeqCst) {
            let pipe = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide_name.as_ptr()),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_MAX_INSTANCES,
                    PIPE_BUF_SIZE,
                    PIPE_BUF_SIZE,
                    0,
                    sa.as_ref().map(|s| s as *const SECURITY_ATTRIBUTES),
                )
            };
            if pipe.is_invalid() {
                thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }

            let connected = unsafe {
                match ConnectNamedPipe(pipe, None) {
                    Ok(()) => true,
                    Err(_) => GetLastError() == ERROR_PIPE_CONNECTED,
                }
            };

            if shutdown_bg.load(Ordering::SeqCst) || !connected {
                unsafe {
                    let _ = DisconnectNamedPipe(pipe);
                    let _ = CloseHandle(pipe);
                }
                if shutdown_bg.load(Ordering::SeqCst) {
                    break;
                }
                continue;
            }

            if active_clients.load(Ordering::SeqCst) >= MAX_ACTIVE_CLIENTS {
                unsafe {
                    let _ = DisconnectNamedPipe(pipe);
                    let _ = CloseHandle(pipe);
                }
                continue;
            }

            struct ActiveGuard(Arc<AtomicUsize>);
            impl Drop for ActiveGuard {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }

            let pipe_raw = pipe.0 as isize;
            let queue_c = Arc::clone(&queue);
            let wake_c = Arc::clone(&wake);
            let active_c = Arc::clone(&active_clients);
            active_c.fetch_add(1, Ordering::SeqCst);
            thread::spawn(move || {
                let _guard = ActiveGuard(active_c);
                serve_client(pipe_raw, queue_c, wake_c);
            });
        }
    });

    PipeServerHandle {
        pipe_name: name,
        shutdown,
        join: Some(join),
    }
}

pub fn send_command(cmd: &IpcCommand) -> Result<IpcResponse, String> {
    send_command_on(PIPE_NAME, cmd)
}

pub fn send_command_on(pipe_name: &str, cmd: &IpcCommand) -> Result<IpcResponse, String> {
    let wide_name = to_wide(pipe_name);

    // Retry briefly: the daemon may be starting up or between pipe instances.
    let mut last_err = String::new();
    let mut handle_opt = None;
    for attempt in 0..25 {
        let _ = unsafe { WaitNamedPipeW(PCWSTR(wide_name.as_ptr()), 400) };
        match unsafe {
            CreateFileW(
                PCWSTR(wide_name.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                HANDLE::default(),
            )
        } {
            Ok(h) => {
                handle_opt = Some(h);
                break;
            }
            Err(e) => {
                last_err = format!("failed to connect to {pipe_name}: {e}");
                if attempt < 24 {
                    thread::sleep(std::time::Duration::from_millis(40));
                }
            }
        }
    }
    let handle = handle_opt.ok_or(last_err)?;

    let result = (|| {
        let payload =
            serde_json::to_string(cmd).map_err(|e| format!("failed to serialize command: {e}"))?;
        write_line_to_handle(handle, &payload)?;
        let line = read_line_from_handle(handle)?;
        if line.is_empty() {
            return Err("empty response from daemon".to_string());
        }
        serde_json::from_str::<IpcResponse>(&line)
            .map_err(|e| format!("invalid response JSON: {e}"))
    })();

    unsafe {
        let _ = CloseHandle(handle);
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_and_response_serde_roundtrip() {
        let cmds = vec![
            IpcCommand::SetWallpaper {
                monitor_index: 1,
                path: r"C:\Videos\loop.mp4".to_string(),
            },
            IpcCommand::SetPaused { paused: true },
            IpcCommand::SetMute { muted: false },
            IpcCommand::SetVolume { volume: 75 },
            IpcCommand::ReloadConfig,
            IpcCommand::ReloadWidgets,
            IpcCommand::ReloadTaskbar,
            IpcCommand::SetWidgetEditMode { enabled: true },
            IpcCommand::GetStatus,
            IpcCommand::Shutdown,
        ];

        for cmd in cmds {
            let json = serde_json::to_string(&cmd).expect("serialize cmd");
            let parsed: IpcCommand = serde_json::from_str(&json).expect("deserialize cmd");
            assert_eq!(cmd, parsed);
        }

        let responses = vec![
            IpcResponse::Ok,
            IpcResponse::Error {
                message: "boom".to_string(),
            },
            IpcResponse::Status {
                monitors: vec![MonitorStatus {
                    index: 0,
                    name: r"\\.\DISPLAY1".to_string(),
                    width: 1920,
                    height: 1080,
                    is_primary: true,
                    video_path: Some("a.mp4".to_string()),
                    paused: false,
                    occluded: false,
                    engine: Some("MediaFoundation".to_string()),
                }],
                manual_paused: false,
                muted: true,
                volume: 30,
                engine_ready: false,
                last_error: Some("missing dll".to_string()),
            },
        ];

        for resp in responses {
            let json = serde_json::to_string(&resp).expect("serialize resp");
            let parsed: IpcResponse = serde_json::from_str(&json).expect("deserialize resp");
            assert_eq!(resp, parsed);
        }
    }

    #[test]
    fn named_pipe_loopback() {
        let pipe = format!(r"\\.\pipe\oxidewall_ipc_test_{}", std::process::id());
        let queue: Arc<Mutex<Vec<IpcRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let queue_worker = Arc::clone(&queue);
        let (wake_tx, wake_rx) = mpsc::channel();

        let mut server = start_pipe_server_on(&pipe, queue, move || {
            let _ = wake_tx.send(());
        });

        // Give server thread a moment to create the pipe instance.
        thread::sleep(std::time::Duration::from_millis(50));

        let responder = thread::spawn(move || {
            wake_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("should wake on request");
            let req = queue_worker
                .lock()
                .expect("lock")
                .pop()
                .expect("should have queued request");
            assert_eq!(req.command, IpcCommand::GetStatus);
            req.reply
                .send(IpcResponse::Status {
                    monitors: Vec::new(),
                    manual_paused: true,
                    muted: true,
                    volume: 42,
                    engine_ready: false,
                    last_error: None,
                })
                .expect("send reply");
        });

        let resp = send_command_on(&pipe, &IpcCommand::GetStatus).expect("client send should work");
        assert_eq!(
            resp,
            IpcResponse::Status {
                monitors: Vec::new(),
                manual_paused: true,
                muted: true,
                volume: 42,
                engine_ready: false,
                last_error: None,
            }
        );

        responder.join().expect("responder join");
        server.stop();
    }

    #[test]
    fn concurrent_clients_never_see_missing_pipe() {
        let pipe = format!(r"\\.\pipe\oxidewall_ipc_conc_{}", std::process::id());
        let queue: Arc<Mutex<Vec<IpcRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let queue_worker = Arc::clone(&queue);
        let mut server = start_pipe_server_on(&pipe, queue, || {});
        thread::sleep(std::time::Duration::from_millis(50));

        const CLIENTS: usize = 24;
        let served = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let served_w = Arc::clone(&served);
        let responder = thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while served_w.load(Ordering::SeqCst) < CLIENTS && std::time::Instant::now() < deadline
            {
                let batch: Vec<IpcRequest> = std::mem::take(&mut *queue_worker.lock().unwrap());
                for req in batch {
                    // Simulate a busy daemon so later clients arrive mid-request.
                    thread::sleep(std::time::Duration::from_millis(30));
                    let _ = req.reply.send(IpcResponse::Ok);
                    served_w.fetch_add(1, Ordering::SeqCst);
                }
                thread::sleep(std::time::Duration::from_millis(1));
            }
        });

        let handles: Vec<_> = (0..CLIENTS)
            .map(|_| {
                let p = pipe.clone();
                thread::spawn(move || send_command_on(&p, &IpcCommand::GetStatus))
            })
            .collect();
        for h in handles {
            let res = h.join().expect("client thread");
            assert_eq!(res, Ok(IpcResponse::Ok), "client failed: {res:?}");
        }

        responder.join().expect("responder join");
        server.stop();
    }
}
