use std::{
    ffi::CString,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use hidapi::{BusType, HidApi, HidDevice, MAX_REPORT_DESCRIPTOR_SIZE};
use tokio::sync::oneshot;

use crate::{
    Band, Disposition, Endpoint, Error, Exchange, Failure, Field, Link, Model, Route, Shape, Value,
};

const REPORT_ID: u8 = 7;
const MAX_REPORT: usize = 4096;
const REPLY_TIMEOUT: Duration = Duration::from_millis(1800);
const OPERATION_TIMEOUT: Duration = Duration::from_secs(5);

fn model_for(info: &hidapi::DeviceInfo) -> Option<Model> {
    if info.vendor_id() != 0x2972 || !matches!(info.bus_type(), BusType::Usb | BusType::Unknown) {
        return None;
    }
    match info.product_string()?.trim() {
        "FIIO BTR17" => Some(Model::Btr17),
        "FIIO BTR15" => Some(Model::Btr15),
        "FIIO BTR13" => Some(Model::Btr13),
        _ => None,
    }
}

fn encode_path(path: &[u8]) -> String {
    use std::fmt::Write;
    let mut encoded = String::with_capacity(path.len() * 2);
    for byte in path {
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn decode_path(path: &str) -> Option<CString> {
    if !path.len().is_multiple_of(2) || !path.is_ascii() {
        return None;
    }
    let bytes = path
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let digit = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                _ => None,
            };
            Some((digit(pair[0])? << 4) | digit(pair[1])?)
        })
        .collect::<Option<Vec<_>>>()?;
    CString::new(bytes).ok()
}

// A report belongs to one top-level collection. Globals persist across
// collections, and PUSH/POP must restore all report-layout globals.
#[derive(Clone, Copy, Default)]
struct Globals {
    id: u32,
    size: u32,
    count: u32,
}

fn report_sizes(descriptor: &[u8]) -> Option<(usize, usize)> {
    let mut globals = Globals::default();
    let mut stack = Vec::new();
    let mut depth = 0usize;
    let (mut input, mut output) = (0u64, 0u64);
    let mut found = None;
    let mut i = 0;
    while i < descriptor.len() {
        let key = descriptor[i];
        i += 1;
        if key == 0xfe {
            let length = *descriptor.get(i)? as usize;
            i = i.checked_add(2 + length)?;
            if i > descriptor.len() {
                return None;
            }
            continue;
        }
        let length = match key & 3 {
            3 => 4,
            n => n as usize,
        };
        let data = descriptor.get(i..i + length)?;
        i += length;
        let mut value = 0u32;
        for (shift, byte) in data.iter().enumerate() {
            value |= u32::from(*byte) << (8 * shift);
        }
        match key & 0xfc {
            0x74 => globals.size = value,
            0x84 => globals.id = value,
            0x94 => globals.count = value,
            0xa4 => stack.push(globals),
            0xb4 => globals = stack.pop()?,
            0xa0 => {
                if depth == 0 {
                    input = 0;
                    output = 0;
                }
                depth = depth.checked_add(1)?;
            }
            0xc0 => {
                depth = depth.checked_sub(1)?;
                if depth == 0 && (input != 0 || output != 0) {
                    // Ambiguous split or duplicate collections are not safe to open.
                    if found.is_some() || input == 0 || output == 0 {
                        return None;
                    }
                    let input_bytes = usize::try_from(input.div_ceil(8)).ok()?;
                    let output_bytes = usize::try_from(output.div_ceil(8)).ok()?;
                    if input_bytes > MAX_REPORT - 1 || output_bytes > MAX_REPORT - 1 {
                        return None;
                    }
                    found = Some((input_bytes, output_bytes));
                }
            }
            0x80 | 0x90 if depth != 0 && globals.id == u32::from(REPORT_ID) => {
                let bits = u64::from(globals.size).checked_mul(u64::from(globals.count))?;
                let target = if key & 0xfc == 0x80 {
                    &mut input
                } else {
                    &mut output
                };
                *target = target.checked_add(bits)?;
            }
            _ => {}
        }
    }
    if depth != 0 || !stack.is_empty() {
        return None;
    }
    found.filter(|(input, output)| *input >= 16 && *output >= 16)
}

fn descriptor_sizes(device: &HidDevice) -> Result<Option<(usize, usize)>, Error> {
    let mut descriptor = [0; MAX_REPORT_DESCRIPTOR_SIZE];
    let size = device
        .get_report_descriptor(&mut descriptor)
        .map_err(|_| Error::Unavailable)?;
    Ok(report_sizes(&descriptor[..size]))
}

fn access_error(error: hidapi::HidError) -> Error {
    let text = error.to_string().to_ascii_lowercase();
    if text.contains("permission")
        || text.contains("access denied")
        || text.contains("not permitted")
    {
        Error::Denied
    } else {
        Error::Disconnected
    }
}

async fn within_operation<F: Future>(operation: F) -> Result<F::Output, Error> {
    let deadline = tokio::time::Instant::now() + OPERATION_TIMEOUT;
    // Tokio polls the operation first when both it and the timer are ready.
    match tokio::time::timeout_at(deadline, operation).await {
        Ok(result) if tokio::time::Instant::now() < deadline => Ok(result),
        _ => Err(Error::Timeout),
    }
}

async fn with_hid_manager<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    #[cfg(target_os = "macos")]
    let result = {
        // hidapi schedules its process-wide IOHIDManager on the first caller's run loop.
        // A Tokio blocking worker can retire between discovery and the next hotplug.
        type Job = Box<dyn FnOnce() + Send>;
        static JOBS: std::sync::LazyLock<Option<mpsc::SyncSender<Job>>> =
            std::sync::LazyLock::new(|| {
                let (sender, receiver) = mpsc::sync_channel::<Job>(1);
                std::thread::Builder::new()
                    .name("pasmo-hid-manager".into())
                    .spawn(move || {
                        for job in receiver {
                            job();
                        }
                    })
                    .ok()?;
                Some(sender)
            });

        let (tx, rx) = oneshot::channel();
        JOBS.as_ref()
            .ok_or(Error::Unavailable)?
            .try_send(Box::new(move || {
                if !tx.is_closed() {
                    let _ = tx.send(work());
                }
            }))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => Error::Busy,
                mpsc::TrySendError::Disconnected(_) => Error::Unavailable,
            })?;
        rx
    };
    #[cfg(not(target_os = "macos"))]
    let result = tokio::task::spawn_blocking(work);

    within_operation(result)
        .await?
        .map_err(|_| Error::Unavailable)?
}

fn scan_blocking() -> Result<Vec<Endpoint>, Error> {
    let api = HidApi::new().map_err(|_| Error::Unavailable)?;
    let mut result = Vec::new();
    let mut issue = None;
    for info in api.device_list() {
        let Some(model) = model_for(info) else {
            continue;
        };
        let id = encode_path(info.path().to_bytes());
        if id.is_empty() || result.iter().any(|e: &Endpoint| e.id == id) {
            continue;
        }
        let device = match api.open_path(info.path()) {
            Ok(device) => device,
            Err(error) => {
                issue = Some(access_error(error));
                continue;
            }
        };
        match descriptor_sizes(&device) {
            Ok(Some(_)) => result.push(Endpoint {
                id,
                name: info.product_string().unwrap_or("FiiO").to_owned(),
                model,
                route: Route::Usb,
            }),
            Ok(None) => {}
            Err(error) => issue = Some(error),
        }
    }
    if result.is_empty()
        && let Some(error) = issue
    {
        return Err(error);
    }
    Ok(result)
}

pub(crate) async fn scan() -> Result<Vec<Endpoint>, Error> {
    with_hid_manager(scan_blocking).await
}

fn bcd_version(bcd: u16) -> Option<Value> {
    if bcd == 0 {
        return None;
    }
    let digits = [
        (bcd >> 12) as u8,
        ((bcd >> 8) & 15) as u8,
        ((bcd >> 4) & 15) as u8,
        (bcd & 15) as u8,
    ];
    if digits.iter().any(|&digit| digit > 9) {
        return None;
    }
    Some(Value::Firmware(
        digits[0] * 10 + digits[1],
        digits[2] * 10 + digits[3],
    ))
}

#[derive(Clone, Copy)]
pub(super) enum VersionSource {
    Hid,
    Descriptor,
}

trait Reports: Send + 'static {
    fn receive(&mut self, input: &mut [u8], millis: i32) -> Result<usize, Error>;
    fn send(&mut self, output: &[u8]) -> Result<usize, Error>;
    fn now(&self) -> Instant {
        Instant::now()
    }
}

impl Reports for HidDevice {
    fn receive(&mut self, input: &mut [u8], millis: i32) -> Result<usize, Error> {
        self.read_timeout(input, millis)
            .map_err(|_| Error::Disconnected)
    }
    fn send(&mut self, output: &[u8]) -> Result<usize, Error> {
        self.write(output).map_err(|_| Error::Disconnected)
    }
}

struct Device<H = HidDevice> {
    handle: H,
    model: Model,
    firmware: Option<Value>,
    source: VersionSource,
    input_size: usize,
    output_size: usize,
    sequence: u16,
    fenced: bool,
}

fn descriptor_version(model: Model, vendor: u16, product: u16, release: u16) -> Option<Value> {
    match (model, vendor, product) {
        (Model::Btr17, 0x2972, 0x0088) => bcd_version(release),
        _ => None,
    }
}

fn checked_reports(
    endpoint: &Endpoint,
    actual_model: Option<Model>,
    actual_path: &std::ffi::CStr,
    sizes: impl FnOnce() -> Result<Option<(usize, usize)>, Error>,
) -> Result<(usize, usize), Error> {
    if actual_model != Some(endpoint.model) || encode_path(actual_path.to_bytes()) != endpoint.id {
        return Err(Error::Disconnected);
    }
    sizes()?.ok_or(Error::Unsupported)
}

fn open_blocking(endpoint: &Endpoint) -> Result<Device, Error> {
    if endpoint.route != Route::Usb {
        return Err(Error::Unsupported);
    }
    let path = decode_path(&endpoint.id).ok_or(Error::InvalidValue)?;
    let api = HidApi::new().map_err(|_| Error::Unavailable)?;
    let info = api
        .device_list()
        .find(|info| info.path() == path.as_c_str())
        .ok_or(Error::Disconnected)?;
    if model_for(info) != Some(endpoint.model) {
        return Err(Error::Disconnected);
    }
    let handle = api.open_path(&path).map_err(access_error)?;
    let current = handle.get_device_info().map_err(access_error)?;
    let (input_size, output_size) =
        checked_reports(endpoint, model_for(&current), current.path(), || {
            descriptor_sizes(&handle)
        })?;
    let firmware = descriptor_version(
        endpoint.model,
        current.vendor_id(),
        current.product_id(),
        current.release_number(),
    );
    Ok(Device {
        handle,
        model: endpoint.model,
        firmware,
        source: VersionSource::Hid,
        input_size,
        output_size,
        sequence: 0,
        fenced: false,
    })
}

fn valid_preset(model: Model, preset: u8) -> bool {
    match model {
        Model::Btr17 => matches!(preset, 0..=6 | 0xa0..=0xa9 | 0xf0),
        Model::Btr13 => matches!(preset, 0..=9 | 0x0b),
        Model::Btr15 => matches!(preset, 0..=9 | 0x0b | 0xf0),
        _ => false,
    }
}

fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x8c
            } else {
                crc >> 1
            };
        }
    }
    crc
}

fn frame(sequence: u16, command: u8, payload: &[u8], write: bool) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 8);
    frame.extend_from_slice(if write { &[0xaa, 0x0a] } else { &[0xbb, 0x0b] });
    frame.extend_from_slice(&sequence.to_be_bytes());
    frame.push(command);
    frame.push(payload.len() as u8);
    frame.extend_from_slice(payload);
    frame.push(crc8(&frame));
    frame.push(0xee);
    frame
}

fn request(
    field: Field,
    value: Option<Value>,
    model: Model,
    firmware: Option<Value>,
) -> Result<(u8, Vec<u8>), Error> {
    match (field, value) {
        (Field::Firmware, None) if model == Model::Btr17 => Ok((0x0b, vec![])),
        (Field::Preset, None) => Ok((0x16, vec![])),
        (Field::Eq, None) => Ok((0x1a, vec![])),
        (Field::Preamp, None) => Ok((0x17, vec![])),
        (Field::Band(index), None) if index < 10 => Ok((0x15, vec![index])),
        (Field::Preset, Some(Value::Number(preset)))
            if u8::try_from(preset)
                .ok()
                .is_some_and(|p| valid_preset(model, p)) =>
        {
            Ok((0x16, vec![preset as u8]))
        }
        (Field::Eq, Some(Value::Flag(enabled))) => Ok((0x1a, vec![u8::from(enabled)])),
        (Field::Preamp, Some(Value::Number(gain))) if (-120..=120).contains(&gain) => {
            Ok((0x17, (gain as i16).to_be_bytes().to_vec()))
        }
        (Field::Band(index), Some(Value::Band(band))) if index < 10 => {
            let low = if model == Model::Btr17
                && matches!(firmware, Some(Value::Firmware(major, minor)) if (major, minor) >= (1, 34))
            {
                -240
            } else {
                -120
            };
            if !(20..=20_000).contains(&band.hz)
                || !(low..=120).contains(&band.gain)
                || !(25..=800).contains(&band.q)
                || !model.supports_shape(band.shape)
            {
                return Err(Error::InvalidValue);
            }
            let mut payload = vec![index];
            payload.extend_from_slice(&band.gain.to_be_bytes());
            payload.extend_from_slice(&(band.hz as u16).to_be_bytes());
            payload.extend_from_slice(&band.q.to_be_bytes());
            payload.push(band.shape.code());
            Ok((0x15, payload))
        }
        (Field::Band(_), _) | (Field::Preset | Field::Eq | Field::Preamp, Some(_)) => {
            Err(Error::InvalidValue)
        }
        _ => Err(Error::Unsupported),
    }
}

// Ignore unrelated reports, but retain malformed matching replies as errors.
fn reply(field: Field, model: Model, report: &[u8]) -> Result<Option<Value>, Error> {
    let expected = match field {
        Field::Preset => 0x16,
        Field::Eq => 0x1a,
        Field::Preamp => 0x17,
        Field::Band(_) => 0x15,
        Field::Firmware => 0x0b,
        _ => return Err(Error::Unsupported),
    };
    let report = if report.first() == Some(&REPORT_ID) {
        &report[1..]
    } else {
        report
    };
    if report.len() < 5 || report[0..2] != [0xbb, 0x0b] || report[4] != expected {
        return Ok(None);
    }
    let len = *report.get(5).ok_or(Error::InvalidReply)? as usize;
    let payload = report.get(6..6 + len).ok_or(Error::InvalidReply)?;
    if report.get(7 + len) != Some(&0xee) {
        return Err(Error::InvalidReply);
    }
    let value = match field {
        Field::Preset if payload.len() == 1 && valid_preset(model, payload[0]) => {
            Value::Number(i32::from(payload[0]))
        }
        Field::Eq if payload == [0] || payload == [1] => Value::Flag(payload[0] == 1),
        Field::Preamp if payload.len() == 2 => {
            Value::Number(i32::from(i16::from_be_bytes([payload[0], payload[1]])))
        }
        Field::Firmware if model == Model::Btr17 && payload.len() == 2 => {
            Value::Firmware(payload[0], payload[1])
        }
        Field::Band(index) if payload.len() == 8 => {
            if payload[0] != index {
                return Ok(None);
            }
            let shape = Shape::from_code(payload[7]).ok_or(Error::InvalidReply)?;
            if !model.supports_shape(shape) {
                return Err(Error::InvalidReply);
            }
            Value::Band(Band {
                gain: i16::from_be_bytes([payload[1], payload[2]]),
                hz: u32::from(u16::from_be_bytes([payload[3], payload[4]])),
                q: u16::from_be_bytes([payload[5], payload[6]]),
                shape,
            })
        }
        _ => return Err(Error::InvalidReply),
    };
    Ok(Some(value))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FirmwareDeadline(());

struct CheckedReply(Value);

impl<H: Reports> Device<H> {
    fn transact(&mut self, field: Field, value: Option<Value>) -> Exchange<Option<Value>> {
        if self.fenced {
            return Err(Failure::retired(Error::Stale));
        }
        let result = self.transact_inner(field, value);
        self.fenced = result.is_err_and(|failure| failure.link != Disposition::Keep);
        result
    }

    fn transact_inner(&mut self, field: Field, value: Option<Value>) -> Exchange<Option<Value>> {
        let request = request(field, value, self.model, self.firmware)?;
        if field == Field::Firmware && matches!(self.source, VersionSource::Descriptor) {
            return self
                .firmware
                .map(Some)
                .ok_or_else(|| Error::Unsupported.into());
        }
        let result = self
            .exchange_request(field, value, request)?
            .map(|reply| reply.0);
        if field == Field::Firmware {
            self.firmware = result;
        }
        Ok(result)
    }

    fn exchange_request(
        &mut self,
        field: Field,
        value: Option<Value>,
        (command, payload): (u8, Vec<u8>),
    ) -> Exchange<Option<CheckedReply>> {
        // Clear queued unsolicited or old reports before issuing a new request.
        let mut input = vec![0; self.input_size + 1];
        for count in 0..=64 {
            let size = self.handle.receive(&mut input, 0)?;
            if size == 0 {
                break;
            }
            if count == 64 {
                // Stale on a read means preset motion. Only a write needs the
                // distinction that nothing was sent before retiring this link.
                return Err(Failure::retired(if value.is_some() {
                    Error::Stale
                } else {
                    Error::InvalidReply
                }));
            }
        }
        let packet = frame(
            take_sequence(&mut self.sequence),
            command,
            &payload,
            value.is_some(),
        );
        if packet.len() > self.output_size {
            return Err(Error::Unsupported.into());
        }
        let mut output = vec![0; self.output_size + 1];
        output[0] = REPORT_ID;
        output[1..1 + packet.len()].copy_from_slice(&packet);
        let written = self.handle.send(&output)?;
        if written != output.len() {
            return Err(Failure::retired(Error::Disconnected));
        }
        if value.is_some() {
            return Ok(None);
        }
        let deadline = self.handle.now() + REPLY_TIMEOUT;
        let mut malformed = false;
        loop {
            let remaining = deadline.saturating_duration_since(self.handle.now());
            if remaining.is_zero() {
                if malformed {
                    return Err(Failure::retired(Error::InvalidReply));
                }
                if self.model == Model::Btr17 && field == Field::Firmware {
                    return Err(Failure {
                        error: Error::Timeout,
                        link: Disposition::FirmwareDeadline(FirmwareDeadline(())),
                    });
                }
                return Err(Failure::retired(Error::Timeout));
            }
            let millis = remaining.as_millis().max(1).min(i32::MAX as u128) as i32;
            let size = self.handle.receive(&mut input, millis)?;
            if size == 0 || self.handle.now() >= deadline {
                continue;
            }
            match reply(field, self.model, &input[..size]) {
                Ok(Some(value)) => return Ok(Some(CheckedReply(value))),
                Ok(None) => {}
                Err(Error::InvalidReply) => malformed = true,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

fn take_sequence(sequence: &mut u16) -> u16 {
    let current = *sequence;
    *sequence = sequence.wrapping_add(1);
    current
}

enum Command {
    Transaction(
        Field,
        Option<Value>,
        oneshot::Sender<Exchange<Option<Value>>>,
    ),
}

struct UsbLink {
    worker: Option<std::thread::JoinHandle<()>>,
    sender: Option<mpsc::Sender<Command>>,
    cancelled: Arc<AtomicBool>,
}

struct CancelGuard(Arc<AtomicBool>, bool);
impl Drop for CancelGuard {
    fn drop(&mut self) {
        if self.1 {
            self.0.store(true, Ordering::Release);
        }
    }
}

impl UsbLink {
    async fn transaction(&mut self, field: Field, value: Option<Value>) -> Exchange<Option<Value>> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(Failure::retired(Error::Stale));
        }
        let (tx, rx) = oneshot::channel();
        self.sender
            .as_ref()
            .ok_or(Error::Disconnected)?
            .send(Command::Transaction(field, value, tx))
            .map_err(|_| Error::Disconnected)?;
        let mut guard = CancelGuard(self.cancelled.clone(), true);
        match within_operation(rx).await? {
            Ok(result) => {
                guard.1 = false;
                result
            }
            Err(_) => Err(Failure::retired(Error::Disconnected)),
        }
    }
}

#[async_trait::async_trait]
impl Link for UsbLink {
    async fn read_exchange(&mut self, field: Field) -> Exchange<Value> {
        self.transaction(field, None)
            .await?
            .ok_or_else(|| Error::InvalidReply.into())
    }
    async fn write(&mut self, field: Field, value: Value, _: Option<i32>) -> Result<(), Error> {
        self.transaction(field, Some(value))
            .await
            .map(|_| ())
            .map_err(|failure| failure.error)
    }
    async fn retire_firmware_timeout(&mut self, _: FirmwareDeadline) -> bool {
        // A cancelled operation or a worker timeout is not a HID reply timeout.
        if self.cancelled.load(Ordering::Acquire) {
            return false;
        }
        self.close().await;
        let Some(worker) = self.worker.take() else {
            return false;
        };
        matches!(
            within_operation(tokio::task::spawn_blocking(move || worker.join())).await,
            Ok(Ok(Ok(())))
        )
    }
    async fn close(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.sender.take();
    }
}

pub(crate) async fn open(
    endpoint: &Endpoint,
    source: VersionSource,
) -> Result<Box<dyn Link>, Error> {
    #[cfg(test)]
    if let Ok(device) = recovery::BUS.try_with(|bus| bus.open(endpoint)) {
        return worker(device?, source);
    }
    let endpoint = endpoint.clone();
    let device = with_hid_manager(move || open_blocking(&endpoint)).await?;
    worker(device, source)
}

fn worker(mut device: Device<impl Reports>, source: VersionSource) -> Result<Box<dyn Link>, Error> {
    let (sender, receiver) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = cancelled.clone();
    device.source = source;
    let worker = std::thread::Builder::new()
        .name("pasmo-usb".into())
        .spawn(move || {
            while let Ok(Command::Transaction(field, value, response)) = receiver.recv() {
                if worker_cancelled.load(Ordering::Acquire) {
                    break;
                }
                let result = device.transact(field, value);
                if response.send(result).is_err() {
                    break;
                }
                if device.fenced {
                    break;
                }
            }
        })
        .map_err(|_| Error::Unavailable)?;
    Ok(Box::new(UsbLink {
        worker: Some(worker),
        sender: Some(sender),
        cancelled,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_link() -> (UsbLink, mpsc::Receiver<Command>) {
        let (sender, receiver) = mpsc::channel();
        let link = UsbLink {
            worker: None,
            sender: Some(sender),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        (link, receiver)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn hid_run_loop_survives_the_discovering_runtime() {
        let owner = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap()
                .block_on(with_hid_manager(|| Ok(std::thread::current().id())))
                .unwrap()
        };
        let initial = owner();
        assert_eq!(owner(), initial);
    }

    #[tokio::test(start_paused = true)]
    async fn losing_the_worker_during_a_band_read_reports_disconnection() {
        let (mut link, receiver) = test_link();
        let mut read = link.read(Field::Band(5));
        assert!(futures_util::poll!(&mut read).is_pending());
        let request = receiver.try_recv().unwrap();
        drop(receiver);
        drop(request);
        assert_eq!(read.await, Err(Error::Disconnected));
    }

    #[tokio::test(start_paused = true)]
    async fn late_hid_readback_cannot_authorize_another_write() {
        let (mut link, receiver) = test_link();
        assert_eq!(link.read(Field::Preset).await, Err(Error::Timeout));
        let Command::Transaction(Field::Preset, None, response) = receiver.try_recv().unwrap()
        else {
            panic!("expected a preset read");
        };
        assert!(response.send(Ok(Some(Value::Number(160)))).is_err());
        assert_eq!(
            link.write(Field::Preamp, Value::Number(-10), Some(160))
                .await,
            Err(Error::Stale)
        );
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    // The USB recovery contract excludes cancellation and the outer worker timeout.
    #[tokio::test(start_paused = true)]
    async fn worker_deadline_and_cancellation_never_allow_reopening() {
        for cancel in [false, true] {
            let (mut link, receiver) = test_link();
            let start = tokio::time::Instant::now();
            let mut read = link.read_exchange(Field::Firmware);
            assert!(futures_util::poll!(&mut read).is_pending());
            let Command::Transaction(Field::Firmware, None, response) =
                receiver.try_recv().unwrap()
            else {
                panic!("expected a firmware read")
            };
            if cancel {
                drop(read);
            } else {
                assert_eq!(read.await, Err(Failure::retired(Error::Timeout)));
            }
            assert!(response.send(Err(Error::Timeout.into())).is_err());
            assert!(!link.retire_firmware_timeout(FirmwareDeadline(())).await);
            assert_eq!(
                link.read_exchange(Field::Preset).await,
                Err(Failure::retired(Error::Stale))
            );
            assert!(matches!(
                receiver.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            let mut session = crate::session::Session::with_test_link(
                recovery::endpoint(Model::Btr17),
                Box::new(link),
            );
            assert_eq!(
                session.execute(crate::session::Command::Refresh).await,
                Err(Error::Stale)
            );
            assert!(session.state().active.is_none());
            assert!(session.state().blocked);
            assert_eq!(
                start.elapsed(),
                if cancel {
                    Duration::ZERO
                } else {
                    Duration::from_secs(5)
                }
            );
            assert!(matches!(
                receiver.try_recv(),
                Err(mpsc::TryRecvError::Disconnected)
            ));
            eprintln!(
                "worker wait {:?}, cancelled={cancel}, no reopening or subsequent command",
                start.elapsed()
            );
        }
    }

    // Tokio polls a ready result before its timer, even after the deadline.
    #[tokio::test(start_paused = true)]
    async fn ready_timeout_after_worker_deadline_cannot_reopen() {
        for millis in [4999, 5000, 5001] {
            let (mut link, receiver) = test_link();
            let (exit, wait) = mpsc::channel();
            link.worker = Some(std::thread::spawn(move || {
                let _ = wait.recv();
            }));
            let mut read = link.read_exchange(Field::Firmware);
            assert!(futures_util::poll!(&mut read).is_pending());
            let Command::Transaction(_, _, response) = receiver.try_recv().unwrap();
            response
                .send(Err(Failure {
                    error: Error::Timeout,
                    link: Disposition::FirmwareDeadline(FirmwareDeadline(())),
                }))
                .unwrap();
            tokio::time::advance(Duration::from_millis(millis)).await;
            let failure = read.await.unwrap_err();
            assert_eq!(failure.error, Error::Timeout);
            tokio::time::resume();
            let reopen = match failure.link {
                Disposition::FirmwareDeadline(deadline) => {
                    let mut joined = link.retire_firmware_timeout(deadline);
                    assert!(futures_util::poll!(&mut joined).is_pending());
                    exit.send(()).unwrap();
                    joined.await
                }
                Disposition::Retire => {
                    exit.send(()).unwrap();
                    link.worker.take().unwrap().join().unwrap();
                    false
                }
                Disposition::Keep => panic!("expired handle remained usable"),
            };
            assert_eq!(reopen, millis < 5000);
            eprintln!("ready worker at {millis} ms: reopen={reopen}");
            tokio::time::pause();
        }
    }

    #[test]
    fn descriptor_requires_matching_bidirectional_collection() {
        let good = [
            0x05, 0xff, 0x09, 1, 0xa1, 1, 0x85, 7, 0x75, 8, 0x95, 64, 0x81, 2, 0x91, 2, 0xc0,
        ];
        assert_eq!(report_sizes(&good), Some((64, 64)));
        let split = [
            0xa1, 1, 0x85, 7, 0x75, 8, 0x95, 64, 0x81, 2, 0xc0, 0xa1, 1, 0x91, 2, 0xc0,
        ];
        assert_eq!(report_sizes(&split), None);
        assert_eq!(report_sizes(&good[..good.len() - 1]), None);
        assert_eq!(report_sizes(&[0xfe, 4, 1, 2]), None);
    }

    #[test]
    fn replies_accept_zero_sequence_crc_but_check_command_length_and_index() {
        assert_eq!(
            reply(
                Field::Preset,
                Model::Btr17,
                &[7, 0xbb, 0x0b, 0, 0, 0x16, 1, 2, 0, 0xee]
            ),
            Ok(Some(Value::Number(2)))
        );
        assert_eq!(
            reply(
                Field::Eq,
                Model::Btr17,
                &[0xbb, 0x0b, 0, 0, 0x16, 1, 2, 0, 0xee]
            ),
            Ok(None)
        );
        assert_eq!(
            reply(
                Field::Preset,
                Model::Btr17,
                &[0xbb, 0x0b, 0, 0, 0x16, 2, 2, 0, 0xee]
            ),
            Err(Error::InvalidReply)
        );
        assert_eq!(
            reply(
                Field::Band(1),
                Model::Btr17,
                &[0xbb, 0x0b, 0, 0, 0x15, 8, 0, 0, 0, 0, 32, 0, 71, 0, 0, 0xee]
            ),
            Ok(None)
        );
    }

    #[test]
    fn bcd_and_model_specific_presets_are_checked() {
        assert_eq!(bcd_version(0x0131), Some(Value::Firmware(1, 31)));
        assert_eq!(bcd_version(0x01a1), None);
        assert_eq!(bcd_version(0), None);
        assert!(valid_preset(Model::Btr17, 0xa9));
        assert!(!valid_preset(Model::Btr13, 0xf0));
        assert!(valid_preset(Model::Btr15, 0xf0));
    }

    #[test]
    fn firmware_widens_only_btr17_band_gain() {
        let band = Band {
            hz: 1000,
            gain: -240,
            q: 100,
            shape: Shape::Peak,
        };
        assert!(
            request(
                Field::Band(0),
                Some(Value::Band(band)),
                Model::Btr17,
                Some(Value::Firmware(1, 34))
            )
            .is_ok()
        );
        assert_eq!(
            request(
                Field::Band(0),
                Some(Value::Band(band)),
                Model::Btr17,
                Some(Value::Firmware(1, 33))
            ),
            Err(Error::InvalidValue)
        );
        assert_eq!(
            request(
                Field::Band(0),
                Some(Value::Band(band)),
                Model::Btr15,
                Some(Value::Firmware(9, 99))
            ),
            Err(Error::InvalidValue)
        );
        assert_eq!(
            request(
                Field::Band(10),
                Some(Value::Band(band)),
                Model::Btr17,
                Some(Value::Firmware(1, 34))
            ),
            Err(Error::InvalidValue)
        );
    }

    #[test]
    fn firmware_command_and_descriptor_fallback() {
        assert_eq!(
            request(
                Field::Firmware,
                None,
                Model::Btr17,
                Some(Value::Firmware(1, 31))
            ),
            Ok((0x0b, vec![]))
        );
        assert_eq!(
            request(Field::Firmware, None, Model::Btr15, None),
            Err(Error::Unsupported)
        );
        assert_eq!(
            reply(
                Field::Firmware,
                Model::Btr17,
                &[7, 0xbb, 0x0b, 0, 0, 0x0b, 2, 1, 34, 0, 0xee]
            ),
            Ok(Some(Value::Firmware(1, 34)))
        );
        // A descriptor is only a source for a newly opened handle.
        assert_eq!(
            descriptor_version(Model::Btr17, 0x2972, 0x0088, 0x0131),
            Some(Value::Firmware(1, 31))
        );
        for (model, vid, pid) in [
            (Model::Btr17, 0x2972, 0x0087),
            (Model::Btr17, 0x2971, 0x0088),
            (Model::Btr15, 0x2972, 0x0088),
        ] {
            assert_eq!(descriptor_version(model, vid, pid, 0x0134), None);
        }
    }

    #[test]
    fn hid_sequence_starts_at_zero() {
        let mut sequence = 0;
        assert_eq!(take_sequence(&mut sequence), 0);
        assert_eq!(take_sequence(&mut sequence), 1);
        assert_eq!(take_sequence(&mut sequence), 2);
        sequence = u16::MAX;
        assert_eq!(take_sequence(&mut sequence), u16::MAX);
        assert_eq!(take_sequence(&mut sequence), 0);
    }

    #[test]
    fn shape_capability_is_model_specific() {
        assert!(Model::Btr13.supports_shape(Shape::AllPass));
        assert!(!Model::Btr17.supports_shape(Shape::BandPass));
        assert_eq!(
            request(
                Field::Band(0),
                Some(Value::Band(Band {
                    hz: 1000,
                    gain: 0,
                    q: 100,
                    shape: Shape::LowPass,
                })),
                Model::Btr15,
                Some(Value::Firmware(1, 34))
            ),
            Err(Error::InvalidValue)
        );
        assert!(
            request(
                Field::Band(0),
                Some(Value::Band(Band {
                    hz: 1000,
                    gain: 0,
                    q: 100,
                    shape: Shape::LowPass,
                })),
                Model::Btr13,
                None
            )
            .is_ok()
        );
    }

    #[test]
    fn path_encoding_is_lossless_and_rejects_nul() {
        let raw = [0xff, b'/', b'x'];
        assert_eq!(decode_path(&encode_path(&raw)).unwrap().to_bytes(), raw);
        assert!(decode_path("00").is_none());
        assert!(decode_path("ff0").is_none());
    }
}

#[cfg(test)]
mod recovery;
