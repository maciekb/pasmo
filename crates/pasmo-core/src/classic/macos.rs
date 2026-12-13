//! Paired-device RFCOMM on macOS.
//!
//! IOBluetooth delivers its asynchronous callbacks on the initiating thread's
//! run loop. Each connection therefore owns a thread and a nonblocking socket
//! pair; the Tokio side never calls into IOBluetooth. This backend requires
//! macOS Bluetooth permission and an already-paired device. SDP uses the
//! standard Serial Port Profile UUID, not a guessed RFCOMM channel.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{ClassType, DefinedClass, define_class, msg_send};
use objc2_foundation::{NSDate, NSObject, NSRunLoop, NSString};
use tokio::net::UnixStream;
use tokio::sync::oneshot;

use crate::{Endpoint, Error, Route};
use objc2::AnyThread;

#[link(name = "IOBluetooth", kind = "framework")]
unsafe extern "C" {}

// Cancellation must not depend on POLLHUP: Darwin can keep reporting a
// readable socket after the client exits with unconsumed data.
struct Client {
    socket: UnixStream,
    _cancel: CancelOnDrop,
}

use std::{
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

impl AsyncRead for Client {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_read(cx, buf)
    }
}

impl AsyncWrite for Client {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.socket).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const TICK: f64 = 0.02;
const MAX_INCOMING: usize = 1024 * 1024;
const SPP_UUID: u16 = 0x1101;

// IOReturn values are iokit_common_err values from IOReturn.h.
fn native_error(status: i32) -> Error {
    match status as u32 {
        0xe000_02c1 | 0xe000_02e2 => Error::Denied,
        0xe000_02d6 | 0xe000_02ed => Error::Timeout,
        0xe000_02c0 | 0xe000_02cd | 0xe000_02eb => Error::Disconnected,
        _ => Error::Unavailable,
    }
}

fn io_error(error: io::Error) -> Error {
    match error.kind() {
        io::ErrorKind::PermissionDenied => Error::Denied,
        io::ErrorKind::TimedOut => Error::Timeout,
        _ => Error::Unavailable,
    }
}

// The SDP API does not expose a cancellation method or document retaining its
// target. A class object is immortal, so a callback arriving after cancellation
// can never address a freed delegate. A timed-out query remains registered until
// its callback; a second query for the same address is refused in the meantime,
// preventing an old callback from completing a newer request.
static SDP_QUERIES: LazyLock<Mutex<HashMap<String, mpsc::Sender<i32>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn queries() -> &'static Mutex<HashMap<String, mpsc::Sender<i32>>> {
    &SDP_QUERIES
}

#[derive(Default)]
struct ChannelState {
    opened: Option<i32>,
    closed: bool,
    incoming: VecDeque<u8>,
}

struct DelegateIvars {
    state: Arc<Mutex<ChannelState>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; the ivars are owned,
    // synchronized Rust values and this subclass has no custom Drop.
    #[unsafe(super(NSObject))]
    #[name = "PasmoRfcommDelegate"]
    #[ivars = DelegateIvars]
    struct Delegate;

    impl Delegate {
        #[unsafe(method(sdpQueryComplete:status:))]
        fn sdp_complete(device: *mut AnyObject, status: i32) {
            // SAFETY: IOBluetooth supplies a live device for this callback.
            let address = unsafe { device_string(device, "addressString") };
            if let Some(address) = address
                && let Ok(mut pending) = queries().lock()
                && let Some(sender) = pending.remove(&address)
            {
                let _ = sender.send(status);
            }
        }

        #[unsafe(method(rfcommChannelOpenComplete:status:))]
        fn opened(&self, _channel: *mut AnyObject, status: i32) {
            if let Ok(mut state) = self.ivars().state.lock() {
                state.opened = Some(status);
            }
        }

        #[unsafe(method(rfcommChannelClosed:))]
        fn closed(&self, _channel: *mut AnyObject) {
            if let Ok(mut state) = self.ivars().state.lock() {
                state.closed = true;
            }
        }

        #[unsafe(method(rfcommChannelData:data:length:))]
        fn data(&self, _channel: *mut AnyObject, data: *const u8, len: usize) {
            if let Ok(mut state) = self.ivars().state.lock() {
                if len > MAX_INCOMING.saturating_sub(state.incoming.len()) || (data.is_null() && len != 0) {
                    state.closed = true;
                } else if len != 0 {
                    // SAFETY: IOBluetooth guarantees the callback buffer is valid
                    // for len bytes until this method returns; we copy it here.
                    state.incoming.extend(unsafe { std::slice::from_raw_parts(data, len) });
                }
            }
        }

    }
);

impl Delegate {
    fn new(state: Arc<Mutex<ChannelState>>) -> Retained<Self> {
        let object = Self::alloc().set_ivars(DelegateIvars { state });
        // SAFETY: NSObject's init is the designated initializer for this subclass.
        unsafe { msg_send![super(object), init] }
    }
}

// SAFETY: object must be a live IOBluetoothDevice and selector one of its
// NSString-valued properties. The returned string is copied before pool drain.
unsafe fn device_string(object: *mut AnyObject, selector: &str) -> Option<String> {
    if object.is_null() {
        return None;
    }
    let value: *mut NSString = match selector {
        "name" => unsafe { msg_send![object, name] },
        "addressString" => unsafe { msg_send![object, addressString] },
        _ => return None,
    };
    unsafe { value.as_ref() }
        .map(ToString::to_string)
        .filter(|s| !s.is_empty())
}

// SAFETY: called within an autorelease pool on the thread using the returned
// object. pairedDevices owns its elements for the lifetime of the pool.
unsafe fn paired_devices() -> Result<Vec<(*mut AnyObject, Endpoint)>, Error> {
    let host = AnyClass::get(c"IOBluetoothHostController").ok_or(Error::NoAdapter)?;
    let controller: *mut AnyObject = unsafe { msg_send![host, defaultController] };
    if controller.is_null() {
        return Err(Error::NoAdapter);
    }
    let class = AnyClass::get(c"IOBluetoothDevice").ok_or(Error::NoAdapter)?;
    let devices: *mut AnyObject = unsafe { msg_send![class, pairedDevices] };
    if devices.is_null() {
        return Ok(Vec::new());
    }
    let count: usize = unsafe { msg_send![devices, count] };
    let mut result = Vec::new();
    for index in 0..count {
        let device: *mut AnyObject = unsafe { msg_send![devices, objectAtIndex: index] };
        let Some(name) = (unsafe { device_string(device, "name") }) else {
            continue;
        };
        let Some(model) = super::model_for_name(&name) else {
            continue;
        };
        let Some(id) = (unsafe { device_string(device, "addressString") }) else {
            continue;
        };
        result.push((
            device,
            Endpoint {
                id,
                name,
                model,
                route: Route::Classic,
            },
        ));
    }
    Ok(result)
}

pub(super) async fn scan() -> Result<Vec<Endpoint>, Error> {
    tokio::task::spawn_blocking(|| {
        autoreleasepool(|_| {
            // SAFETY: the pool covers all borrowed native objects.
            unsafe {
                paired_devices()
                    .map(|devices| devices.into_iter().map(|(_, endpoint)| endpoint).collect())
            }
        })
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

struct CancelOnDrop(Arc<AtomicBool>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub(super) async fn open(endpoint: &Endpoint) -> Result<Box<dyn super::Io>, Error> {
    let (client, worker) = StdUnixStream::pair().map_err(io_error)?;
    client.set_nonblocking(true).map_err(io_error)?;
    worker.set_nonblocking(true).map_err(io_error)?;
    let client = UnixStream::from_std(client).map_err(io_error)?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let guard = CancelOnDrop(cancelled.clone());
    let endpoint = endpoint.clone();
    std::thread::Builder::new()
        .name("pasmo-rfcomm".into())
        .spawn(move || {
            autoreleasepool(|_| run_connection(endpoint, worker, cancelled, ready_tx));
        })
        .map_err(io_error)?;
    match tokio::time::timeout(OPEN_TIMEOUT, ready_rx).await {
        Ok(Ok(Ok(()))) => Ok(Box::new(Client {
            socket: client,
            _cancel: guard,
        })),
        Ok(Ok(Err(error))) => Err(error),
        Ok(Err(_)) => Err(Error::Unavailable),
        Err(_) => Err(Error::Timeout),
    }
}

fn tick() {
    autoreleasepool(|_| {
        NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(TICK));
    });
}

fn run_connection(
    endpoint: Endpoint,
    socket: StdUnixStream,
    cancelled: Arc<AtomicBool>,
    ready: oneshot::Sender<Result<(), Error>>,
) {
    let mut ready = Some(ready);
    let result = connection_inner(endpoint, socket, &cancelled, &mut ready);
    if let Some(ready) = ready {
        let _ = ready.send(result);
    }
}

fn connection_inner(
    endpoint: Endpoint,
    mut socket: StdUnixStream,
    cancelled: &AtomicBool,
    ready: &mut Option<oneshot::Sender<Result<(), Error>>>,
) -> Result<(), Error> {
    // SAFETY: all native objects remain on this run-loop thread inside the
    // surrounding autorelease pool. Out pointers follow IOBluetooth ownership.
    unsafe {
        let devices = paired_devices()?;
        let device = devices
            .into_iter()
            .find(|(_, candidate)| {
                candidate.id == endpoint.id
                    && candidate.model == endpoint.model
                    && endpoint.route == Route::Classic
            })
            .map(|(device, _)| device)
            .ok_or(Error::Disconnected)?;
        let deadline = Instant::now() + OPEN_TIMEOUT;
        let (sender, receiver) = mpsc::channel();
        {
            let mut pending = queries().lock().map_err(|_| Error::Unavailable)?;
            if pending.contains_key(&endpoint.id) {
                return Err(Error::Busy);
            }
            pending.insert(endpoint.id.clone(), sender);
        }
        let status: i32 = msg_send![device, performSDPQuery: Delegate::class()];
        if status != 0 {
            if let Ok(mut pending) = queries().lock() {
                pending.remove(&endpoint.id);
            }
            return Err(native_error(status));
        }
        loop {
            match receiver.try_recv() {
                Ok(0) => break,
                Ok(status) => return Err(native_error(status)),
                Err(mpsc::TryRecvError::Disconnected) => return Err(Error::Unavailable),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if cancelled.load(Ordering::Acquire) || Instant::now() >= deadline {
                // There is no SDP cancellation API. Do not close the shared
                // baseband connection: it may be carrying another app's audio.
                // Give a late callback a bounded opportunity to clear the
                // quarantine while continuing to service this thread's run loop.
                let grace = Instant::now() + Duration::from_secs(5);
                while Instant::now() < grace {
                    if receiver.try_recv().is_ok() {
                        break;
                    }
                    tick();
                }
                return Err(Error::Timeout);
            }
            tick();
        }
        let uuid_class = AnyClass::get(c"IOBluetoothSDPUUID").ok_or(Error::Unavailable)?;
        let uuid: *mut AnyObject = msg_send![uuid_class, uuid16: SPP_UUID];
        let record: *mut AnyObject = msg_send![device, getServiceRecordForUUID: uuid];
        if record.is_null() {
            return Err(Error::Unavailable);
        }
        let mut channel_id: u8 = 0;
        let status: i32 = msg_send![record, getRFCOMMChannelID: &mut channel_id];
        if status != 0 {
            return Err(native_error(status));
        }
        if channel_id == 0 {
            return Err(Error::Unavailable);
        }
        let state = Arc::new(Mutex::new(ChannelState::default()));
        let delegate = Delegate::new(state.clone());
        let mut channel: *mut AnyObject = ptr::null_mut();
        let status: i32 = msg_send![device, openRFCOMMChannelAsync: &mut channel, withChannelID: channel_id, delegate: &*delegate];
        if status != 0 {
            return Err(native_error(status));
        }
        // The API returns a +1 channel on success.
        let channel = Retained::from_raw(channel).ok_or(Error::Unavailable)?;
        let result = (|| {
            loop {
                let opened = state.lock().map_err(|_| Error::Unavailable)?.opened;
                if let Some(status) = opened {
                    if status != 0 {
                        return Err(native_error(status));
                    }
                    break;
                }
                if cancelled.load(Ordering::Acquire) || Instant::now() >= deadline {
                    return Err(Error::Timeout);
                }
                tick();
            }
            let mtu: u16 = msg_send![&*channel, getMTU];
            if mtu == 0 {
                return Err(Error::Unavailable);
            }
            if ready
                .take()
                .is_none_or(|sender| sender.send(Ok(())).is_err())
            {
                return Ok(());
            }
            let mut buffer = vec![0u8; usize::from(mtu)];
            let mut pending = 0usize;
            loop {
                {
                    let mut shared = state.lock().map_err(|_| Error::Disconnected)?;
                    if shared.closed {
                        return Err(Error::Disconnected);
                    }
                    let (first, second) = shared.incoming.as_slices();
                    let bytes = if first.is_empty() { second } else { first };
                    if !bytes.is_empty() {
                        match socket.write(bytes) {
                            Ok(0) => return Ok(()),
                            Ok(n) => {
                                shared.incoming.drain(..n);
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                            Err(_) => return Ok(()),
                        }
                    }
                }
                if cancelled.load(Ordering::Acquire) {
                    return Ok(());
                }
                if pending == 0 {
                    match socket.read(&mut buffer) {
                        Ok(0) => return Ok(()),
                        Ok(n) => pending = n,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                        Err(_) => return Ok(()),
                    }
                }
                let paused: Bool = msg_send![&*channel, isTransmissionPaused];
                if pending != 0 && !paused.as_bool() {
                    // This legacy nonblocking call guarantees that an error
                    // sends none of the buffer and never retains its pointer.
                    // Avoid writeSync, which can block the run-loop forever.
                    let status: i32 = msg_send![&*channel, write: buffer.as_mut_ptr(), length: pending as u16, sleep: Bool::NO];
                    if status != 0 {
                        return Err(native_error(status));
                    }
                    pending = 0;
                }
                tick();
            }
        })();
        // The channel's delegate is unretained on current macOS.
        let _: i32 = msg_send![&*channel, setDelegate: ptr::null_mut::<AnyObject>()];
        let _: i32 = msg_send![&*channel, closeChannel];
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_native_statuses() {
        assert_eq!(native_error(0xe000_02c1u32 as i32), Error::Denied);
        assert_eq!(native_error(0xe000_02d6u32 as i32), Error::Timeout);
        assert_eq!(native_error(0xe000_02c0u32 as i32), Error::Disconnected);
        assert_eq!(native_error(-1), Error::Unavailable);
    }

    #[tokio::test]
    async fn closed_socket_is_detected_with_unread_data() {
        let (_reader, writer) = UnixStream::pair().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let mut client = Client {
            socket: writer,
            _cancel: CancelOnDrop(stopped.clone()),
        };
        tokio::io::AsyncWriteExt::write_all(&mut client, b"pending")
            .await
            .unwrap();
        assert!(!stopped.load(Ordering::Acquire));
        drop(client);
        assert!(stopped.load(Ordering::Acquire));
    }
}
