use std::{
    io,
    mem::size_of,
    pin::Pin,
    ptr,
    sync::{Arc, Condvar, Mutex},
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::oneshot,
};
use windows_sys::{
    Win32::{
        Devices::Bluetooth::{
            AF_BTH, BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS,
            BLUETOOTH_FIND_RADIO_PARAMS, BTHPROTO_RFCOMM, BluetoothFindDeviceClose,
            BluetoothFindFirstDevice, BluetoothFindFirstRadio, BluetoothFindNextDevice,
            BluetoothFindNextRadio, BluetoothFindRadioClose, HBLUETOOTH_DEVICE_FIND,
            HBLUETOOTH_RADIO_FIND, SOCKADDR_BTH,
        },
        Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, ERROR_NO_MORE_ITEMS, ERROR_NOT_FOUND, GetLastError,
            HANDLE,
        },
        Networking::WinSock::{
            FD_SET, FIONBIO, INVALID_SOCKET, SD_SEND, SO_ERROR, SOCK_STREAM, SOCKADDR, SOCKET,
            SOCKET_ERROR, SOL_SOCKET, TIMEVAL, WSACleanup, WSADATA, WSAEACCES, WSAEAFNOSUPPORT,
            WSAEINPROGRESS, WSAENETDOWN, WSAEPROTONOSUPPORT, WSAETIMEDOUT, WSAEWOULDBLOCK,
            WSAGetLastError, WSAStartup, closesocket, connect, getsockopt, ioctlsocket, recv,
            select, send, shutdown, socket,
        },
    },
    core::GUID,
};

use crate::{Endpoint, Error, Route};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const SPP: GUID = GUID::from_u128(0x00001101_0000_1000_8000_00805f9b34fb);

struct RadioFind(HBLUETOOTH_RADIO_FIND);
impl Drop for RadioFind {
    fn drop(&mut self) {
        unsafe {
            BluetoothFindRadioClose(self.0);
        }
    }
}
struct Radio(HANDLE);
impl Drop for Radio {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
struct DeviceFind(HBLUETOOTH_DEVICE_FIND);
impl Drop for DeviceFind {
    fn drop(&mut self) {
        unsafe {
            BluetoothFindDeviceClose(self.0);
        }
    }
}

fn discovery_error(code: u32) -> Error {
    match code {
        ERROR_ACCESS_DENIED => Error::Denied,
        _ => Error::Unavailable,
    }
}

fn socket_error(code: i32) -> Error {
    match code {
        WSAEACCES => Error::Denied,
        WSAETIMEDOUT => Error::Timeout,
        WSAEAFNOSUPPORT | WSAEPROTONOSUPPORT | WSAENETDOWN => Error::NoAdapter,
        _ => Error::Disconnected,
    }
}

fn is_end(code: u32) -> bool {
    code == ERROR_NO_MORE_ITEMS || code == ERROR_NOT_FOUND
}

fn device_name(info: &BLUETOOTH_DEVICE_INFO) -> String {
    let end = info
        .szName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.szName.len());
    String::from_utf16_lossy(&info.szName[..end])
}

fn scan_blocking() -> Result<Vec<Endpoint>, Error> {
    let params = BLUETOOTH_FIND_RADIO_PARAMS {
        dwSize: size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32,
    };
    let mut handle = ptr::null_mut();
    let search = unsafe { BluetoothFindFirstRadio(&params, &mut handle) };
    if search.is_null() {
        let error = unsafe { GetLastError() };
        return Err(if is_end(error) {
            Error::NoAdapter
        } else {
            discovery_error(error)
        });
    }
    let search = RadioFind(search);
    let mut endpoints = Vec::new();
    loop {
        let radio = Radio(handle);
        let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
            dwSize: size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
            fReturnAuthenticated: 1,
            hRadio: radio.0,
            ..Default::default()
        };
        let mut info = BLUETOOTH_DEVICE_INFO {
            dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
            ..Default::default()
        };
        let devices = unsafe { BluetoothFindFirstDevice(&params, &mut info) };
        if devices.is_null() {
            let error = unsafe { GetLastError() };
            if !is_end(error) {
                return Err(discovery_error(error));
            }
        } else {
            let devices = DeviceFind(devices);
            loop {
                if info.fAuthenticated != 0 {
                    let name = device_name(&info);
                    if let Some(model) = super::model_for_name(&name) {
                        let address =
                            unsafe { info.Address.Anonymous.ullLong } & 0x0000_ffff_ffff_ffff;
                        let id = format!("{address:012X}");
                        if !endpoints
                            .iter()
                            .any(|endpoint: &Endpoint| endpoint.id == id)
                        {
                            endpoints.push(Endpoint {
                                id,
                                name,
                                model,
                                route: Route::Classic,
                            });
                        }
                    }
                }
                info = BLUETOOTH_DEVICE_INFO {
                    dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
                    ..Default::default()
                };
                if unsafe { BluetoothFindNextDevice(devices.0, &mut info) } == 0 {
                    let error = unsafe { GetLastError() };
                    if !is_end(error) {
                        return Err(discovery_error(error));
                    }
                    break;
                }
            }
        }
        drop(radio);
        handle = ptr::null_mut();
        if unsafe { BluetoothFindNextRadio(search.0, &mut handle) } == 0 {
            let error = unsafe { GetLastError() };
            if !is_end(error) {
                return Err(discovery_error(error));
            }
            break;
        }
    }
    Ok(endpoints)
}

pub(super) async fn scan() -> Result<Vec<Endpoint>, Error> {
    tokio::task::spawn_blocking(scan_blocking)
        .await
        .map_err(|_| Error::Unavailable)?
}

fn parse_address(id: &str) -> Option<u64> {
    if id.len() != 12 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(id, 16).ok()
}

// Owns one WSAStartup reference and closes the socket before releasing it.
struct Socket(SOCKET);
impl Drop for Socket {
    fn drop(&mut self) {
        unsafe {
            closesocket(self.0);
            WSACleanup();
        }
    }
}

fn new_socket() -> Result<Socket, Error> {
    let mut data = WSADATA::default();
    let status = unsafe { WSAStartup(0x0202, &mut data) };
    if status != 0 {
        return Err(socket_error(status));
    }
    let raw = unsafe { socket(AF_BTH as i32, SOCK_STREAM, BTHPROTO_RFCOMM as i32) };
    if raw == INVALID_SOCKET {
        let error = unsafe { WSAGetLastError() };
        unsafe {
            WSACleanup();
        }
        return Err(socket_error(error));
    }
    let socket = Socket(raw);
    let mut nonblocking = 1;
    if unsafe { ioctlsocket(raw, FIONBIO, &mut nonblocking) } == SOCKET_ERROR {
        return Err(socket_error(unsafe { WSAGetLastError() }));
    }
    Ok(socket)
}

fn fd_set(socket: SOCKET) -> FD_SET {
    let mut set = FD_SET {
        fd_count: 1,
        ..FD_SET::default()
    };
    set.fd_array[0] = socket;
    set
}

fn timeval(duration: Duration) -> TIMEVAL {
    TIMEVAL {
        tv_sec: duration.as_secs() as i32,
        tv_usec: duration.subsec_micros() as i32,
    }
}

fn connect_socket(
    socket: &Socket,
    address: u64,
    sender: &oneshot::Sender<Result<Stream, Error>>,
) -> Result<(), Error> {
    let addr = SOCKADDR_BTH {
        addressFamily: AF_BTH,
        btAddr: address,
        serviceClassId: SPP,
        port: 0,
    };
    // Port zero asks the Bluetooth provider to resolve the SPP channel using SDP.
    let result = unsafe {
        connect(
            socket.0,
            &addr as *const SOCKADDR_BTH as *const SOCKADDR,
            size_of::<SOCKADDR_BTH>() as i32,
        )
    };
    if result == 0 {
        return Ok(());
    }
    let error = unsafe { WSAGetLastError() };
    if error != WSAEWOULDBLOCK && error != WSAEINPROGRESS {
        return Err(socket_error(error));
    }
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        if sender.is_closed() {
            return Err(Error::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(Error::Timeout);
        }
        let mut writable = fd_set(socket.0);
        let mut except = fd_set(socket.0);
        let timeout = timeval(POLL_INTERVAL.min(deadline - now));
        let ready = unsafe { select(0, ptr::null_mut(), &mut writable, &mut except, &timeout) };
        if ready == SOCKET_ERROR {
            return Err(socket_error(unsafe { WSAGetLastError() }));
        }
        if ready == 0 {
            continue;
        }
        let mut error = 0i32;
        let mut len = size_of::<i32>() as i32;
        if unsafe {
            getsockopt(
                socket.0,
                SOL_SOCKET,
                SO_ERROR,
                &mut error as *mut i32 as *mut u8,
                &mut len,
            )
        } == SOCKET_ERROR
        {
            return Err(socket_error(unsafe { WSAGetLastError() }));
        }
        return if error == 0 {
            Ok(())
        } else {
            Err(socket_error(error))
        };
    }
}

#[derive(Default)]
struct Interest {
    read: Option<Waker>,
    write: Option<Waker>,
    closed: bool,
    error: Option<i32>,
}

struct Shared {
    socket: Socket,
    interest: Mutex<Interest>,
    changed: Condvar,
}

struct Stream {
    shared: Arc<Shared>,
    write_closed: bool,
}

impl Drop for Stream {
    fn drop(&mut self) {
        let mut interest = self.shared.interest.lock().unwrap();
        interest.closed = true;
        self.shared.changed.notify_one();
    }
}

// The worker only waits for readiness; reads and writes themselves are nonblocking
// and happen during poll, so dropping a pending operation cannot perform it later.
fn readiness_worker(shared: Arc<Shared>) {
    loop {
        let (want_read, want_write) = {
            let mut interest = shared.interest.lock().unwrap();
            while !interest.closed && interest.read.is_none() && interest.write.is_none() {
                interest = shared.changed.wait(interest).unwrap();
            }
            if interest.closed {
                return;
            }
            (interest.read.is_some(), interest.write.is_some())
        };
        let mut read_set = fd_set(shared.socket.0);
        let mut write_set = fd_set(shared.socket.0);
        let timeout = timeval(POLL_INTERVAL);
        let ready = unsafe {
            select(
                0,
                if want_read {
                    &mut read_set
                } else {
                    ptr::null_mut()
                },
                if want_write {
                    &mut write_set
                } else {
                    ptr::null_mut()
                },
                ptr::null_mut(),
                &timeout,
            )
        };
        let error = if ready == SOCKET_ERROR {
            Some(unsafe { WSAGetLastError() })
        } else {
            None
        };
        let (read, write) = {
            let mut interest = shared.interest.lock().unwrap();
            if interest.closed {
                return;
            }
            if let Some(error) = error {
                interest.error = Some(error);
            }
            let read = if error.is_some() || (ready > 0 && want_read && read_set.fd_count != 0) {
                interest.read.take()
            } else {
                None
            };
            let write = if error.is_some() || (ready > 0 && want_write && write_set.fd_count != 0) {
                interest.write.take()
            } else {
                None
            };
            (read, write)
        };
        if let Some(waker) = read {
            waker.wake();
        }
        if let Some(waker) = write {
            waker.wake();
        }
        if error.is_some() {
            return;
        }
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let mut interest = self.shared.interest.lock().unwrap();
        if let Some(error) = interest.error {
            return Poll::Ready(Err(io::Error::from_raw_os_error(error)));
        }
        let unfilled = buf.initialize_unfilled();
        let len = unfilled.len().min(i32::MAX as usize) as i32;
        let result = unsafe { recv(self.shared.socket.0, unfilled.as_mut_ptr(), len, 0) };
        if result >= 0 {
            buf.advance(result as usize);
            return Poll::Ready(Ok(()));
        }
        let error = unsafe { WSAGetLastError() };
        if error == WSAEWOULDBLOCK {
            interest.read = Some(cx.waker().clone());
            self.shared.changed.notify_one();
            Poll::Pending
        } else {
            Poll::Ready(Err(io::Error::from_raw_os_error(error)))
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.write_closed {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "socket write side is closed",
            )));
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let mut interest = self.shared.interest.lock().unwrap();
        if let Some(error) = interest.error {
            return Poll::Ready(Err(io::Error::from_raw_os_error(error)));
        }
        let result = unsafe {
            send(
                self.shared.socket.0,
                buf.as_ptr(),
                buf.len().min(i32::MAX as usize) as i32,
                0,
            )
        };
        if result >= 0 {
            return Poll::Ready(Ok(result as usize));
        }
        let error = unsafe { WSAGetLastError() };
        if error == WSAEWOULDBLOCK {
            interest.write = Some(cx.waker().clone());
            self.shared.changed.notify_one();
            Poll::Pending
        } else {
            Poll::Ready(Err(io::Error::from_raw_os_error(error)))
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.write_closed {
            if unsafe { shutdown(self.shared.socket.0, SD_SEND) } == SOCKET_ERROR {
                return Poll::Ready(Err(io::Error::from_raw_os_error(unsafe {
                    WSAGetLastError()
                })));
            }
            self.write_closed = true;
        }
        Poll::Ready(Ok(()))
    }
}

pub(super) async fn open(endpoint: &Endpoint) -> Result<Box<dyn super::Io>, Error> {
    let address = parse_address(&endpoint.id).ok_or(Error::Disconnected)?;
    if endpoint.route != Route::Classic {
        return Err(Error::Disconnected);
    }
    let devices = scan().await?;
    if !devices
        .iter()
        .any(|device| device.id == endpoint.id && device.model == endpoint.model)
    {
        return Err(Error::Disconnected);
    }
    let (sender, receiver) = oneshot::channel();
    std::thread::Builder::new()
        .name("pasmo-rfcomm".into())
        .spawn(move || {
            let socket = match new_socket().and_then(|socket| {
                connect_socket(&socket, address, &sender)?;
                Ok(socket)
            }) {
                Ok(socket) => socket,
                Err(error) => {
                    let _ = sender.send(Err(error));
                    return;
                }
            };
            let shared = Arc::new(Shared {
                socket,
                interest: Mutex::new(Interest::default()),
                changed: Condvar::new(),
            });
            let stream = Stream {
                shared: shared.clone(),
                write_closed: false,
            };
            if sender.send(Ok(stream)).is_ok() {
                readiness_worker(shared);
            }
        })
        .map_err(|_| Error::Unavailable)?;
    let stream = tokio::time::timeout(CONNECT_TIMEOUT + POLL_INTERVAL, receiver)
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::Unavailable)??;
    Ok(Box::new(stream))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_requires_exact_six_octets() {
        assert_eq!(parse_address("012345ABCDEF"), Some(0x012345abcdef));
        assert_eq!(parse_address("012345abcdeF"), Some(0x012345abcdef));
        assert_eq!(parse_address("12345ABCDEF"), None);
        assert_eq!(parse_address("012345ABCDEF00"), None);
        assert_eq!(parse_address("01:23:45:AB:CD:EF"), None);
        assert_eq!(parse_address("012345ABCDEG"), None);
    }
}
