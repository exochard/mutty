//! Pure-Rust client for the ADB server protocol (`127.0.0.1:5037` or
//! `ANDROID_ADB_SERVER_PORT`). No shell calls to the `adb` binary, bounded
//! reads throughout, and strict serial validation.

use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};

const DEFAULT_PORT: u16 = 5037;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const IO_TIMEOUT: Duration = Duration::from_secs(6);
/// Hard cap on any text/command response read from a phone (4 MiB).
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
/// ADB sync DATA chunk limit (64 KiB).
const SYNC_CHUNK: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceState {
    Device,
    Unauthorized,
    Offline,
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub state: DeviceState,
}

/// Resolve the ADB server address from `ANDROID_ADB_SERVER_PORT` or default 5037.
/// Returns `None` when `ANDROID_ADB_SERVER_PORT=0` (explicitly disabled), or on
/// Android when the variable is unset (the phone itself is not watching another
/// phone over local ADB).
pub fn server_addr() -> Option<SocketAddr> {
    let port = match std::env::var("ANDROID_ADB_SERVER_PORT") {
        Ok(v) => match v.trim().parse::<u16>() {
            Ok(0) => return None,
            Ok(p) => p,
            Err(_) => DEFAULT_PORT,
        },
        Err(_) => {
            #[cfg(target_os = "android")]
            {
                return None;
            }
            #[cfg(not(target_os = "android"))]
            {
                DEFAULT_PORT
            }
        }
    };
    Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
}

/// Validate a device serial before interpolating it into `host:transport:<serial>`.
pub fn validate_serial(serial: &str) -> Result<()> {
    ensure!(!serial.is_empty() && serial.len() <= 128, "invalid ADB serial length");
    ensure!(
        serial
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')),
        "invalid characters in ADB serial"
    );
    Ok(())
}

/// Connect to the ADB server with bounded timeouts.
pub fn connect(addr: SocketAddr) -> Result<TcpStream> {
    let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
        .with_context(|| format!("ADB server not reachable at {addr}"))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    Ok(stream)
}

/// Send one length-prefixed ADB service request (`%04X` + payload) and verify `OKAY`.
pub fn request(stream: &mut TcpStream, service: &str) -> Result<()> {
    ensure!(service.len() <= 0xFFFF, "ADB service request too long");
    let header = format!("{:04X}", service.len());
    stream.write_all(header.as_bytes())?;
    stream.write_all(service.as_bytes())?;
    stream.flush()?;
    expect_okay(stream)
}

fn expect_okay(stream: &mut TcpStream) -> Result<()> {
    let mut status = [0u8; 4];
    stream.read_exact(&mut status).context("ADB closed before status")?;
    match &status {
        b"OKAY" => Ok(()),
        b"FAIL" => {
            let msg = read_hex_payload(stream, 4096).unwrap_or_default();
            bail!("ADB FAIL: {}", String::from_utf8_lossy(&msg));
        }
        other => bail!("unexpected ADB status: {:?}", String::from_utf8_lossy(other)),
    }
}

fn read_hex_payload(stream: &mut TcpStream, limit: usize) -> Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len_str = std::str::from_utf8(&len_buf).context("non-UTF8 ADB length")?;
    let len = usize::from_str_radix(len_str, 16).context("invalid ADB hex length")?;
    ensure!(len <= limit, "ADB payload exceeds limit ({len} > {limit})");
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

/// Parse the text body of a `host:devices` or `host:track-devices` frame.
pub fn parse_devices(body: &str) -> Vec<AdbDevice> {
    body.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let (serial, state) = line.split_once('\t').or_else(|| line.split_once(' '))?;
            let serial = serial.trim();
            if validate_serial(serial).is_err() {
                return None;
            }
            let state = match state.trim() {
                "device" => DeviceState::Device,
                "unauthorized" => DeviceState::Unauthorized,
                "offline" => DeviceState::Offline,
                other => DeviceState::Other(other.to_string()),
            };
            Some(AdbDevice {
                serial: serial.to_string(),
                state,
            })
        })
        .collect()
}

/// Stream device-list updates via `host:track-devices` until `stop` or disconnect.
pub fn track_devices(addr: SocketAddr, stop: &AtomicBool, mut on_devices: impl FnMut(Vec<AdbDevice>)) -> Result<()> {
    let mut stream = connect(addr)?;
    request(&mut stream, "host:track-devices")?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    while !stop.load(Ordering::Relaxed) {
        let mut len_buf = [0u8; 4];
        match stream.read_exact(&mut len_buf) {
            Ok(()) => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e.into()),
        }
        let len_str = std::str::from_utf8(&len_buf).context("non-UTF8 track-devices length")?;
        let len = usize::from_str_radix(len_str, 16).context("invalid track-devices hex length")?;
        ensure!(len <= 64 * 1024, "track-devices frame too large");
        let mut payload = vec![0u8; len];
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        stream.read_exact(&mut payload)?;
        stream.set_read_timeout(Some(Duration::from_millis(500)))?;
        let text = String::from_utf8_lossy(&payload);
        on_devices(parse_devices(&text));
    }
    Ok(())
}

/// Open a transport connection bound to `serial`.
pub fn transport(addr: SocketAddr, serial: &str) -> Result<TcpStream> {
    validate_serial(serial)?;
    let mut stream = connect(addr)?;
    request(&mut stream, &format!("host:transport:{serial}"))?;
    Ok(stream)
}

/// Run a non-interactive command on `serial` via `exec:` and collect bounded stdout.
pub fn exec(addr: SocketAddr, serial: &str, cmd: &str) -> Result<Vec<u8>> {
    let mut stream = transport(addr, serial)?;
    request(&mut stream, &format!("exec:{cmd}"))?;
    let mut out = Vec::new();
    stream.take(MAX_RESPONSE as u64 + 1).read_to_end(&mut out)?;
    ensure!(out.len() <= MAX_RESPONSE, "ADB response too large");
    Ok(out)
}

/// RECV takes the path verbatim, including spaces, quotes and commas.
pub(super) fn receive(
    addr: SocketAddr,
    serial: &str,
    path: &str,
    mut data: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut stream = transport(addr, serial)?;
    request(&mut stream, "sync:")?;
    stream.write_all(b"RECV")?;
    stream.write_all(&u32::try_from(path.len())?.to_le_bytes())?;
    stream.write_all(path.as_bytes())?;
    let mut bytes = vec![0; SYNC_CHUNK];
    loop {
        let mut header = [0; 8];
        stream.read_exact(&mut header).context("Phone transfer interrupted")?;
        let len = u32::from_le_bytes(header[4..].try_into()?) as usize;
        match &header[..4] {
            b"DONE" => return Ok(()),
            b"FAIL" => bail!("Phone denied file access"),
            b"DATA" if (1..=SYNC_CHUNK).contains(&len) => {
                stream.read_exact(&mut bytes[..len])?;
                data(&bytes[..len])?;
            }
            _ => bail!("Invalid phone transfer"),
        }
    }
}

/// Start a long-running command on `serial` via `exec:` and return the live stream.
pub fn spawn_exec(addr: SocketAddr, serial: &str, cmd: &str) -> Result<TcpStream> {
    let mut stream = transport(addr, serial)?;
    request(&mut stream, &format!("exec:{cmd}"))?;
    stream.set_read_timeout(None)?;
    Ok(stream)
}

/// Connect to a `localabstract:<name>` Unix socket on `serial`.
pub fn open_abstract(addr: SocketAddr, serial: &str, name: &str) -> Result<TcpStream> {
    ensure!(
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
        "invalid localabstract socket name"
    );
    let mut stream = transport(addr, serial)?;
    request(&mut stream, &format!("localabstract:{name}"))?;
    Ok(stream)
}

/// Push raw bytes to `remote_path` on `serial` using ADB's `sync:` `SEND` protocol.
pub fn push_bytes(addr: SocketAddr, serial: &str, bytes: &[u8], remote_path: &str, mode: u32) -> Result<()> {
    ensure!(
        remote_path.starts_with('/') && !remote_path.contains(',') && !remote_path.contains('\0'),
        "invalid remote path"
    );
    let mut stream = transport(addr, serial)?;
    request(&mut stream, "sync:")?;

    let spec = format!("{remote_path},{mode}");
    stream.write_all(b"SEND")?;
    stream.write_all(&(spec.len() as u32).to_le_bytes())?;
    stream.write_all(spec.as_bytes())?;

    for chunk in bytes.chunks(SYNC_CHUNK) {
        stream.write_all(b"DATA")?;
        stream.write_all(&(chunk.len() as u32).to_le_bytes())?;
        stream.write_all(chunk)?;
    }

    let mtime = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0);
    stream.write_all(b"DONE")?;
    stream.write_all(&mtime.to_le_bytes())?;
    stream.flush()?;

    let mut resp = [0u8; 8];
    stream
        .read_exact(&mut resp)
        .context("ADB sync closed before DONE reply")?;
    match &resp[..4] {
        b"OKAY" => Ok(()),
        b"FAIL" => {
            let len = u32::from_le_bytes(resp[4..8].try_into().unwrap()) as usize;
            let mut msg = vec![0u8; len.min(1024)];
            let _ = stream.read_exact(&mut msg);
            bail!("ADB sync FAIL: {}", String::from_utf8_lossy(&msg));
        }
        other => bail!("unexpected ADB sync status: {:?}", String::from_utf8_lossy(other)),
    }
}

/// Detect whether any USB device exposing an Android ADB interface (`ff/42/01`)
/// is currently attached under `/sys/bus/usb/devices`.
pub fn usb_adb_present() -> bool {
    usb_adb_in(Path::new("/sys/bus/usb/devices"))
}

fn usb_adb_in(sysfs: &Path) -> bool {
    let Ok(entries) = fs::read_dir(sysfs) else {
        return false;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        let read_hex = |name: &str| {
            fs::read_to_string(dir.join(name))
                .ok()
                .map(|s| s.trim().to_ascii_lowercase())
        };
        if read_hex("bInterfaceClass").as_deref() == Some("ff")
            && read_hex("bInterfaceSubClass").as_deref() == Some("42")
            && read_hex("bInterfaceProtocol").as_deref() == Some("01")
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    fn read_req(stream: &mut TcpStream) -> String {
        let mut len = [0u8; 4];
        stream.read_exact(&mut len).unwrap();
        let n = usize::from_str_radix(std::str::from_utf8(&len).unwrap(), 16).unwrap();
        let mut buf = vec![0u8; n];
        stream.read_exact(&mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn validates_serials_and_parses_device_states() {
        assert!(validate_serial("R5CR1234ABC").is_ok());
        assert!(validate_serial("192.168.1.5:5555").is_ok());
        assert!(validate_serial("").is_err());
        assert!(validate_serial("abc;rm -rf /").is_err());

        let parsed = parse_devices("R5CR1\tdevice\nR5CR2\tunauthorized\nBAD;ID\tdevice\n");
        assert_eq!(
            parsed,
            vec![
                AdbDevice {
                    serial: "R5CR1".into(),
                    state: DeviceState::Device,
                },
                AdbDevice {
                    serial: "R5CR2".into(),
                    state: DeviceState::Unauthorized,
                },
            ]
        );
    }

    #[test]
    fn fake_adb_server_handles_exec_sync_and_localabstract() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            // 1. exec
            let (mut s, _) = listener.accept().unwrap();
            assert_eq!(read_req(&mut s), "host:transport:DEV1");
            s.write_all(b"OKAY").unwrap();
            assert_eq!(read_req(&mut s), "exec:getprop ro.product.model");
            s.write_all(b"OKAYGalaxy S21\n").unwrap();
            drop(s);

            // 2. sync SEND
            let (mut s, _) = listener.accept().unwrap();
            assert_eq!(read_req(&mut s), "host:transport:DEV1");
            s.write_all(b"OKAY").unwrap();
            assert_eq!(read_req(&mut s), "sync:");
            s.write_all(b"OKAY").unwrap();
            let mut hdr = [0u8; 8];
            s.read_exact(&mut hdr).unwrap();
            assert_eq!(&hdr[..4], b"SEND");
            let spec_len = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
            let mut spec = vec![0u8; spec_len];
            s.read_exact(&mut spec).unwrap();
            assert_eq!(String::from_utf8(spec).unwrap(), "/data/local/tmp/test.jar,420");
            let mut received = Vec::new();
            loop {
                let mut cmd = [0u8; 8];
                s.read_exact(&mut cmd).unwrap();
                match &cmd[..4] {
                    b"DATA" => {
                        let n = u32::from_le_bytes(cmd[4..8].try_into().unwrap()) as usize;
                        let mut chunk = vec![0u8; n];
                        s.read_exact(&mut chunk).unwrap();
                        received.extend_from_slice(&chunk);
                    }
                    b"DONE" => break,
                    other => panic!("unexpected sync cmd: {other:?}"),
                }
            }
            assert_eq!(received, b"hello-jar");
            s.write_all(b"OKAY\0\0\0\0").unwrap();
            drop(s);

            // 3. localabstract
            let (mut s, _) = listener.accept().unwrap();
            assert_eq!(read_req(&mut s), "host:transport:DEV1");
            s.write_all(b"OKAY").unwrap();
            assert_eq!(read_req(&mut s), "localabstract:scrcpy_00001234");
            s.write_all(b"OKAY").unwrap();
            s.write_all(&[1, 2, 3, 4]).unwrap();
        });

        let model = exec(addr, "DEV1", "getprop ro.product.model").unwrap();
        assert_eq!(String::from_utf8_lossy(&model).trim(), "Galaxy S21");

        push_bytes(addr, "DEV1", b"hello-jar", "/data/local/tmp/test.jar", 0o644).unwrap();

        let mut sock = open_abstract(addr, "DEV1", "scrcpy_00001234").unwrap();
        let mut bytes = [0u8; 4];
        sock.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, [1, 2, 3, 4]);

        server.join().unwrap();
    }
}
