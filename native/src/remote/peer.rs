//! Tells whether a loopback connection comes from the Tailscale daemon.
//! Any local process can reach 127.0.0.1 and forge the headers `tailscale
//! serve` adds, so the server only talks to connections that the Tailscale
//! service's own `tailscaled.exe` opened.
//!
//! tailscaled denies other users even PROCESS_QUERY_LIMITED_INFORMATION, so
//! everything here is read without opening the process.

use std::{
    env,
    ffi::OsString,
    mem::size_of,
    net::{SocketAddr, SocketAddrV4},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr,
};

use axum::{extract::connect_info::Connected, serve::IncomingStream};
use tokio::net::TcpListener;
use windows_sys::{
    Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS},
    Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE, NO_ERROR, UNICODE_STRING},
        NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCP_STATE_ESTAB, MIB_TCPROW_OWNER_PID,
            TCP_TABLE_OWNER_PID_CONNECTIONS,
        },
        Storage::FileSystem::{GetLogicalDrives, QueryDosDeviceW},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            RemoteDesktop::{
                WTS_CURRENT_SERVER_HANDLE, WTS_PROCESS_INFOW, WTSEnumerateProcessesW, WTSFreeMemory,
            },
            Services::{
                CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx,
                SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS,
                SERVICE_STATUS_PROCESS,
            },
        },
    },
};

use super::tailscale;

const AF_INET: u32 = 2;
const SYSTEM_PROCESS_ID_INFORMATION: SYSTEM_INFORMATION_CLASS = 88;
const SERVICE: &str = "Tailscale";
const DAEMON: &str = "tailscaled.exe";

/// Whether the connection came from the Tailscale daemon, decided once when
/// it was accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Peer {
    pub trusted: bool,
}

impl Connected<IncomingStream<'_, TcpListener>> for Peer {
    fn connect_info(stream: IncomingStream<'_, TcpListener>) -> Self {
        let trusted = match (*stream.remote_addr(), stream.io().local_addr()) {
            (SocketAddr::V4(client), Ok(SocketAddr::V4(server))) => {
                owner(client, server).is_some_and(is_daemon)
            }
            _ => false,
        };
        Self { trusted }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn from_wide(text: &[u16]) -> OsString {
    let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    OsString::from_wide(&text[..end])
}

/// The process that owns the client end of a loopback connection to `server`.
pub fn owner(client: SocketAddrV4, server: SocketAddrV4) -> Option<u32> {
    let mut size = 0u32;
    let mut table: Vec<u64> = Vec::new();
    for _ in 0..4 {
        let result = unsafe {
            GetExtendedTcpTable(
                table.as_mut_ptr().cast(),
                &mut size,
                0,
                AF_INET,
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        if result == NO_ERROR {
            break;
        }
        // The table can grow between the size query and the read.
        table = vec![0; (size as usize).div_ceil(8) + 64];
        size = (table.len() * 8) as u32;
    }
    if table.is_empty() {
        return None;
    }
    let base = table.as_ptr().cast::<u8>();
    let count = unsafe { base.cast::<u32>().read() } as usize;
    let rows = unsafe { base.add(size_of::<u32>()).cast::<MIB_TCPROW_OWNER_PID>() };
    if size_of::<u32>() + count * size_of::<MIB_TCPROW_OWNER_PID>() > table.len() * 8 {
        return None;
    }
    // Addresses and ports are in network byte order.
    let address = |ip: &std::net::Ipv4Addr| u32::from_ne_bytes(ip.octets());
    let port = |port: u16| u32::from(port.to_be());
    (0..count)
        .map(|index| unsafe { rows.add(index).read_unaligned() })
        .find(|row| {
            row.dwState == MIB_TCP_STATE_ESTAB as u32
                && row.dwLocalAddr == address(client.ip())
                && row.dwLocalPort & 0xffff == port(client.port())
                && row.dwRemoteAddr == address(server.ip())
                && row.dwRemotePort & 0xffff == port(server.port())
        })
        .map(|row| row.dwOwningPid)
}

/// The full path of a process's image, in DOS form.
pub fn image(pid: u32) -> Option<PathBuf> {
    #[repr(C)]
    struct ProcessIdInformation {
        process_id: usize,
        image_name: UNICODE_STRING,
    }
    let mut buffer = vec![0u16; 32_767];
    let mut info = ProcessIdInformation {
        process_id: pid as usize,
        image_name: UNICODE_STRING {
            Length: 0,
            MaximumLength: (buffer.len() * 2) as u16,
            Buffer: buffer.as_mut_ptr(),
        },
    };
    let status = unsafe {
        NtQuerySystemInformation(
            SYSTEM_PROCESS_ID_INFORMATION,
            (&raw mut info).cast(),
            size_of::<ProcessIdInformation>() as u32,
            ptr::null_mut(),
        )
    };
    if status != 0 {
        return None;
    }
    let length = usize::from(info.image_name.Length) / 2;
    dos_path(&String::from_utf16(&buffer[..length]).ok()?)
}

/// Turns `\Device\HarddiskVolume4\dir\file` into `C:\dir\file`.
fn dos_path(nt: &str) -> Option<PathBuf> {
    let drives = unsafe { GetLogicalDrives() };
    for letter in 0..26u8 {
        if drives & (1 << letter) == 0 {
            continue;
        }
        let drive = format!("{}:", char::from(b'A' + letter));
        let mut target = vec![0u16; 1024];
        let written = unsafe {
            QueryDosDeviceW(
                wide(&drive).as_ptr(),
                target.as_mut_ptr(),
                target.len() as u32,
            )
        };
        if written == 0 {
            continue;
        }
        let device = from_wide(&target).to_string_lossy().into_owned();
        if let Some(rest) = nt.strip_prefix(&device)
            && rest.starts_with('\\')
        {
            return Some(PathBuf::from(format!("{drive}{rest}")));
        }
    }
    None
}

/// The Windows session a process runs in.
pub fn session(pid: u32) -> Option<u32> {
    let mut processes: *mut WTS_PROCESS_INFOW = ptr::null_mut();
    let mut count = 0u32;
    let listed = unsafe {
        WTSEnumerateProcessesW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut processes, &mut count)
    };
    if listed == 0 {
        return None;
    }
    let found = unsafe { std::slice::from_raw_parts(processes, count as usize) }
        .iter()
        .find(|process| process.ProcessId == pid)
        .map(|process| process.SessionId);
    unsafe { WTSFreeMemory(processes.cast()) };
    found
}

/// The process that created `pid`.
pub fn parent(pid: u32) -> Option<u32> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = None;
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32ProcessID == pid {
            found = Some(entry.th32ParentProcessID);
            break;
        }
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    found
}

/// The process of the running Tailscale service.
fn service_pid() -> Option<u32> {
    let manager = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) };
    if manager.is_null() {
        return None;
    }
    let service = unsafe { OpenServiceW(manager, wide(SERVICE).as_ptr(), SERVICE_QUERY_STATUS) };
    let mut pid = None;
    if !service.is_null() {
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut needed = 0;
        let queried = unsafe {
            QueryServiceStatusEx(
                service,
                SC_STATUS_PROCESS_INFO,
                (&raw mut status).cast(),
                size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut needed,
            )
        };
        if queried != 0 && status.dwProcessId != 0 {
            pid = Some(status.dwProcessId);
        }
        unsafe { CloseServiceHandle(service) };
    }
    unsafe { CloseServiceHandle(manager) };
    pid
}

/// Where a genuine tailscaled.exe may live.
fn daemon_folders() -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = env::var_os("ProgramFiles")
        .map(|folder| PathBuf::from(folder).join("Tailscale"))
        .into_iter()
        .collect();
    if let Some(folder) = tailscale::cli().and_then(|cli| cli.parent().map(Path::to_path_buf)) {
        folders.push(folder);
    }
    folders
}

fn same_path(a: &Path, b: &Path) -> bool {
    let fold = |path: &Path| -> Vec<u16> {
        let text = path.as_os_str().to_string_lossy().to_lowercase();
        OsString::from(text.trim_end_matches('\\'))
            .encode_wide()
            .collect()
    };
    fold(a) == fold(b)
}

/// Whether `image` is tailscaled.exe directly inside one of `folders`.
fn is_daemon_image(image: &Path, folders: &[PathBuf]) -> bool {
    image
        .file_name()
        .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(DAEMON))
        && image
            .parent()
            .is_some_and(|folder| folders.iter().any(|allowed| same_path(folder, allowed)))
}

/// The Tailscale service process, or a child it started, running
/// tailscaled.exe from Tailscale's folder in session 0. A user can start
/// their own tailscaled.exe, but not as a child of the service.
pub fn is_daemon(pid: u32) -> bool {
    let Some(service) = service_pid() else {
        return false;
    };
    (pid == service || parent(pid) == Some(service))
        && session(pid) == Some(0)
        && image(pid).is_some_and(|image| is_daemon_image(&image, &daemon_folders()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn finds_the_owner_of_a_loopback_connection() {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let SocketAddr::V4(server) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        let _client = std::net::TcpStream::connect(server).unwrap();
        let (_accepted, SocketAddr::V4(peer)) = listener.accept().unwrap() else {
            unreachable!()
        };
        let me = std::process::id();
        assert_eq!(owner(peer, server), Some(me));
        let elsewhere = SocketAddrV4::new(Ipv4Addr::LOCALHOST, server.port().wrapping_add(1));
        assert_eq!(owner(peer, elsewhere), None);
        let exe = std::env::current_exe().unwrap();
        assert!(same_path(&image(me).unwrap(), &exe), "{:?}", image(me));
        assert!(session(me).is_some());
        assert!(parent(me).is_some());
        assert!(!is_daemon(me));
    }

    /// Run by hand on a PC with Tailscale: its service process passes.
    #[test]
    #[ignore = "needs the Tailscale service"]
    fn the_tailscale_service_is_the_daemon() {
        let service = service_pid().expect("Tailscale service");
        eprintln!(
            "service {service}: {:?} session {:?}",
            image(service),
            session(service)
        );
        assert!(is_daemon(service));
    }

    #[test]
    fn only_tailscaled_in_tailscales_folder_counts() {
        let folders = [PathBuf::from(r"C:\Program Files\Tailscale")];
        let ok = |path: &str| is_daemon_image(Path::new(path), &folders);
        assert!(ok(r"C:\Program Files\Tailscale\tailscaled.exe"));
        assert!(ok(r"c:\program files\tailscale\TAILSCALED.EXE"));
        assert!(!ok(r"C:\Program Files\Tailscale\tailscale.exe"));
        assert!(!ok(r"C:\Users\me\Tailscale\tailscaled.exe"));
        assert!(!ok(r"C:\Program Files\Tailscale\sub\tailscaled.exe"));
        assert!(!ok(r"C:\Program Files\Tailscale Evil\tailscaled.exe"));
    }
}
