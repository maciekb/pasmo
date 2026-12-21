use std::{
    collections::HashMap,
    pin::Pin,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use btleplug::{
    api::{
        Central, CentralState, CharPropFlags, Characteristic, Manager as _, Peripheral as _,
        ScanFilter, ValueNotification, WriteType,
    },
    platform::{Adapter, Manager, Peripheral},
};
use futures_util::{FutureExt, Stream, StreamExt};
use tokio::time::{Instant, timeout, timeout_at};
use uuid::Uuid;

use crate::{Endpoint, Error, Field, Link, Model, Route, Value, gaia};

const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const IO_TIMEOUT: Duration = Duration::from_millis(1800);
const SCAN_TIME: Duration = Duration::from_secs(4);
const BTR_SERVICE: Uuid = Uuid::from_u128(0x00001100_d102_11e1_9b23_00025b00a5a5);
const BTR_WRITE: Uuid = Uuid::from_u128(0x00001101_d102_11e1_9b23_00025b00a5a5);
const BTR_NOTIFY: Uuid = Uuid::from_u128(0x00001102_d102_11e1_9b23_00025b00a5a5);
const EH_SERVICE: Uuid = Uuid::from_u128(0x00001100_04a5_1000_1000_40ed981a04a5);
const EH_WRITE: Uuid = Uuid::from_u128(0x00001101_04a5_1000_1000_40ed981a04a5);
const EH_NOTIFY: Uuid = Uuid::from_u128(0x00001102_04a5_1000_1000_40ed981a04a5);

type Registry = HashMap<String, (Adapter, Peripheral, Model)>;
static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(HashMap::new()));
fn registry() -> &'static Mutex<Registry> {
    &REGISTRY
}

fn map_error(error: btleplug::Error) -> Error {
    match error {
        btleplug::Error::PermissionDenied => Error::Denied,
        btleplug::Error::NoAdapterAvailable => Error::NoAdapter,
        btleplug::Error::DeviceNotFound | btleplug::Error::NotConnected => Error::Disconnected,
        btleplug::Error::TimedOut(_) => Error::Timeout,
        btleplug::Error::NotSupported(_) | btleplug::Error::NoSuchCharacteristic => {
            Error::Unsupported
        }
        _ => Error::Unavailable,
    }
}

fn transmit_error(error: btleplug::Error) -> Error {
    // CoreBluetooth can report a lost peripheral as a generic runtime error.
    // A failed send leaves the channel poisoned, even for a fresh read.
    match map_error(error) {
        Error::Unavailable | Error::NoAdapter => Error::Disconnected,
        other => other,
    }
}

struct ScanGuard(Vec<Adapter>);
impl Drop for ScanGuard {
    fn drop(&mut self) {
        for adapter in self.0.drain(..) {
            tokio::spawn(async move {
                let _ = adapter.stop_scan().await;
            });
        }
    }
}

fn model_for_name(name: &str) -> Option<Model> {
    let name = name.to_ascii_uppercase();
    let name = name.trim();
    let name = name.strip_prefix("FIIO ").unwrap_or(name).trim();
    if name == "BTR17" || name.starts_with("BTR17 ") {
        Some(Model::Btr17)
    } else if name == "EH11" || name.starts_with("EH11 ") {
        Some(Model::Eh11)
    } else {
        None
    }
}

pub(crate) async fn scan() -> Result<Vec<Endpoint>, Error> {
    timeout(OPEN_TIMEOUT, async {
        let manager = Manager::new().await.map_err(map_error)?;
        let adapters = manager.adapters().await.map_err(map_error)?;
        if adapters.is_empty() {
            return Err(Error::NoAdapter);
        }
        let mut guard = ScanGuard(Vec::new());
        for adapter in adapters {
            if adapter.adapter_state().await.map_err(map_error)? == CentralState::PoweredOff {
                continue;
            }
            // Register before awaiting so cancellation also stops a scan that has started.
            guard.0.push(adapter.clone());
            adapter
                .start_scan(ScanFilter::default())
                .await
                .map_err(map_error)?;
        }
        if guard.0.is_empty() {
            return Err(Error::Unavailable);
        }
        tokio::time::sleep(SCAN_TIME).await;
        let mut found = Vec::new();
        let mut devices = HashMap::new();
        for (index, adapter) in guard.0.iter().enumerate() {
            for peripheral in adapter.peripherals().await.map_err(map_error)? {
                let Some(properties) = peripheral.properties().await.map_err(map_error)? else {
                    continue;
                };
                let Some(name) = properties.local_name else {
                    continue;
                };
                let Some(model) = model_for_name(&name) else {
                    continue;
                };
                let id = format!("{index}:{}", peripheral.id());
                found.push(Endpoint {
                    id: id.clone(),
                    name,
                    model,
                    route: Route::Ble,
                });
                devices.insert(id, (adapter.clone(), peripheral, model));
            }
        }
        *registry().lock().map_err(|_| Error::Unavailable)? = devices;
        Ok(found)
    })
    .await
    .map_err(|_| Error::Timeout)?
}

struct DisconnectGuard(Option<Peripheral>);
impl Drop for DisconnectGuard {
    fn drop(&mut self) {
        if let Some(peripheral) = self.0.take() {
            tokio::spawn(async move {
                let _ = peripheral.disconnect().await;
            });
        }
    }
}

type Notifications = Pin<Box<dyn Stream<Item = ValueNotification> + Send>>;
struct BleLink {
    peripheral: Peripheral,
    _adapter: Adapter,
    tx: Characteristic,
    rx: Uuid,
    write_type: WriteType,
    notifications: Notifications,
    model: Model,
    poisoned: bool,
    closed: bool,
    eh_buffer: Vec<u8>,
    eh_firmware: Option<Value>,
    firmware: Option<(u8, u8)>,
}
impl Drop for BleLink {
    fn drop(&mut self) {
        if !self.closed
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let peripheral = self.peripheral.clone();
            handle.spawn(async move {
                let _ = peripheral.disconnect().await;
            });
        }
    }
}

pub(crate) async fn open(endpoint: &Endpoint) -> Result<Box<dyn Link>, Error> {
    if endpoint.route != Route::Ble {
        return Err(Error::Unsupported);
    }
    let (adapter, peripheral, model) = registry()
        .lock()
        .map_err(|_| Error::Unavailable)?
        .get(&endpoint.id)
        .cloned()
        .ok_or(Error::Disconnected)?;
    if model != endpoint.model {
        return Err(Error::InvalidValue);
    }
    timeout(OPEN_TIMEOUT, async move {
        let mut guard = DisconnectGuard(Some(peripheral.clone()));
        peripheral.connect().await.map_err(map_error)?;
        peripheral.discover_services().await.map_err(map_error)?;
        let (service_id, tx_id, rx_id) = match model {
            Model::Btr17 => (BTR_SERVICE, BTR_WRITE, BTR_NOTIFY),
            Model::Eh11 => (EH_SERVICE, EH_WRITE, EH_NOTIFY),
            _ => return Err(Error::Unsupported),
        };
        let service = peripheral
            .services()
            .into_iter()
            .find(|s| s.uuid == service_id)
            .ok_or(Error::Unsupported)?;
        let tx = service
            .characteristics
            .iter()
            .find(|c| c.uuid == tx_id)
            .cloned()
            .ok_or(Error::Unsupported)?;
        let rx = service
            .characteristics
            .iter()
            .find(|c| c.uuid == rx_id)
            .cloned()
            .ok_or(Error::Unsupported)?;
        if !rx
            .properties
            .intersects(CharPropFlags::NOTIFY | CharPropFlags::INDICATE)
        {
            return Err(Error::Unsupported);
        }
        let write_type = if model == Model::Eh11
            && tx
                .properties
                .contains(CharPropFlags::WRITE_WITHOUT_RESPONSE)
        {
            WriteType::WithoutResponse
        } else if tx.properties.contains(CharPropFlags::WRITE) {
            WriteType::WithResponse
        } else if tx
            .properties
            .contains(CharPropFlags::WRITE_WITHOUT_RESPONSE)
        {
            WriteType::WithoutResponse
        } else {
            return Err(Error::Unsupported);
        };
        let notifications = peripheral.notifications().await.map_err(map_error)?;
        peripheral.subscribe(&rx).await.map_err(map_error)?;
        let mut link = BleLink {
            peripheral,
            _adapter: adapter,
            tx,
            rx: rx_id,
            write_type,
            notifications,
            model,
            poisoned: false,
            closed: false,
            eh_buffer: Vec::new(),
            eh_firmware: None,
            firmware: None,
        };
        guard.0 = None;
        if model == Model::Eh11 {
            let version = link.eh_exchange(0x0002, &[]).await?;
            link.eh_firmware = Some(eh_version(&version)?);
            let name = link.eh_exchange(0x0801, &[]).await?;
            if name != b"\xff\x09FIIO EH11\xff" {
                return Err(Error::InvalidReply);
            }
            link.read_exchange(Field::Eq)
                .await
                .map_err(|failure| failure.error)?;
        }
        Ok(Box::new(link) as Box<dyn Link>)
    })
    .await
    .map_err(|_| Error::Timeout)?
}

// GAIA replies have no transaction ID. Anything already queued before a
// request belongs to an earlier exchange or an unsolicited device update.
fn discard_pending(notifications: &mut Notifications) -> Result<(), Error> {
    while let Some(item) = notifications.next().now_or_never() {
        item.ok_or(Error::Disconnected)?;
    }
    Ok(())
}

impl BleLink {
    async fn transmit(&mut self, data: &[u8]) -> Result<(), Error> {
        if self.poisoned {
            return Err(Error::Disconnected);
        }
        if self.model == Model::Btr17 {
            discard_pending(&mut self.notifications)?;
        }
        // If a future is cancelled after submission, the link cannot safely reuse replies.
        self.poisoned = true;
        timeout(
            IO_TIMEOUT,
            self.peripheral.write(&self.tx, data, self.write_type),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(transmit_error)
    }

    async fn gaia_exchange(&mut self, field: Field, write: Option<Value>) -> Result<Value, Error> {
        let request = gaia::request(field, write)?;
        self.transmit(&request).await?;
        let deadline = Instant::now() + IO_TIMEOUT;
        let mut malformed = false;
        loop {
            let notification = match timeout_at(deadline, self.notifications.next()).await {
                Ok(Some(n)) => n,
                Ok(None) => return Err(Error::Disconnected),
                Err(_) => {
                    return Err(if malformed {
                        Error::InvalidReply
                    } else {
                        Error::Timeout
                    });
                }
            };
            if notification.uuid != self.rx || notification.service_uuid != self.tx.service_uuid {
                continue;
            }
            match gaia::response(field, write, &notification.value) {
                Ok(Some(value)) => {
                    self.poisoned = false;
                    return Ok(value);
                }
                Ok(None) => (),
                Err(Error::InvalidReply) => malformed = true,
                Err(error) => {
                    self.poisoned = false;
                    return Err(error);
                }
            }
        }
    }

    async fn gaia_octet(&mut self, command: [u8; 3]) -> Result<u8, Error> {
        self.transmit(&[0, 0x1d, 0xcc, command[0], command[1], command[2]])
            .await?;
        let deadline = Instant::now() + IO_TIMEOUT;
        let mut malformed = false;
        loop {
            let n = match timeout_at(deadline, self.notifications.next()).await {
                Ok(Some(n)) => n,
                Ok(None) => return Err(Error::Disconnected),
                Err(_) => {
                    return Err(if malformed {
                        Error::InvalidReply
                    } else {
                        Error::Timeout
                    });
                }
            };
            if n.uuid != self.rx
                || n.service_uuid != self.tx.service_uuid
                || n.value.len() < 6
                || n.value[..3] != [0, 0x1d, 0xcd]
            {
                continue;
            }
            if [n.value[3] & 0x7f, n.value[4], n.value[5]] != command {
                continue;
            }
            if n.value[3] & 0x80 != 0 {
                self.poisoned = false;
                return Err(Error::Rejected);
            }
            if let [v] = &n.value[6..] {
                self.poisoned = false;
                return Ok(*v);
            }
            malformed = true;
        }
    }

    async fn eh_exchange(&mut self, command: u16, payload: &[u8]) -> Result<Vec<u8>, Error> {
        let len = 8 + payload.len();
        let mut packet = vec![0xf1, 0x10, (len >> 8) as u8, len as u8];
        packet.extend_from_slice(&command.to_be_bytes());
        packet.push(1);
        packet.extend_from_slice(payload);
        packet.push(0xff);
        self.transmit(&packet).await?;
        let deadline = Instant::now() + IO_TIMEOUT;
        let mut malformed = false;
        loop {
            while self.eh_buffer.len() >= 4 {
                if self.eh_buffer[..2] != [0xf1, 0x10] {
                    self.eh_buffer.remove(0);
                    malformed = true;
                    continue;
                }
                let len = u16::from_be_bytes([self.eh_buffer[2], self.eh_buffer[3]]) as usize;
                if !(8..=512).contains(&len) {
                    self.eh_buffer.remove(0);
                    malformed = true;
                    continue;
                }
                if self.eh_buffer.len() < len {
                    break;
                }
                let frame: Vec<u8> = self.eh_buffer.drain(..len).collect();
                if frame[len - 1] != 0xff || frame[6] != 1 {
                    malformed = true;
                    continue;
                }
                if u16::from_be_bytes([frame[4], frame[5]]) != command {
                    continue;
                }
                self.poisoned = false;
                return Ok(frame[7..len - 1].to_vec());
            }
            let n = match timeout_at(deadline, self.notifications.next()).await {
                Ok(Some(n)) => n,
                Ok(None) => return Err(Error::Disconnected),
                Err(_) => {
                    return Err(if malformed || !self.eh_buffer.is_empty() {
                        Error::InvalidReply
                    } else {
                        Error::Timeout
                    });
                }
            };
            if n.uuid == self.rx && n.service_uuid == self.tx.service_uuid {
                self.eh_buffer.extend_from_slice(&n.value);
            }
        }
    }

    async fn read_eh(&mut self, field: Field) -> Result<Value, Error> {
        match field {
            Field::Eq => match self.eh_exchange(0x0301, &[]).await?.as_slice() {
                [0] => Ok(Value::Flag(false)),
                [1] => Ok(Value::Flag(true)),
                _ => Err(Error::InvalidReply),
            },
            Field::Battery => match self.eh_exchange(0x0003, &[]).await?.as_slice() {
                [v @ 0..=100] => Ok(Value::Number(i32::from(*v))),
                _ => Err(Error::InvalidReply),
            },
            Field::Firmware => self.eh_firmware.ok_or(Error::InvalidReply),
            Field::Band(i) if i < 10 => {
                let data = self.eh_exchange(0x030d, &[0, 9]).await?;
                Ok(Value::Band(eh_band(&data, i)?))
            }
            Field::Band(_) => Err(Error::InvalidValue),
            _ => Err(Error::Unsupported),
        }
    }
}

fn eh_version(version: &[u8]) -> Result<Value, Error> {
    match version {
        [1, 0] => Ok(Value::FirmwareVersion(1, 0, None)),
        [1, 1] => Ok(Value::FirmwareVersion(1, 1, None)),
        [1, 1, 1] => Ok(Value::FirmwareVersion(1, 1, Some(1))),
        [1, 3] => Ok(Value::FirmwareVersion(1, 3, None)),
        _ => Err(Error::InvalidReply),
    }
}

fn eh_band(data: &[u8], index: u8) -> Result<crate::Band, Error> {
    if index >= 10 {
        return Err(Error::InvalidValue);
    }
    if data.len() != 72 || data[..2] != [0, 9] {
        return Err(Error::InvalidReply);
    }
    let start = 2 + usize::from(index) * 7;
    gaia::decode_band(&data[start..start + 7])
}

impl BleLink {
    async fn read_field(&mut self, field: Field) -> Result<Value, Error> {
        if self.model == Model::Eh11 {
            let value = self.read_eh(field).await?;
            if let Value::Band(band) = value
                && !self.model.supports_shape(band.shape)
            {
                return Err(Error::InvalidReply);
            }
            return Ok(value);
        }
        let value = self.gaia_exchange(field, None).await?;
        if let Value::Band(band) = value
            && !self.model.supports_shape(band.shape)
        {
            return Err(Error::InvalidReply);
        }
        if let (Field::Firmware, Value::Firmware(major, minor)) = (field, value) {
            self.firmware = Some((major, minor));
        }
        Ok(value)
    }

    async fn write_field(&mut self, field: Field, value: Value) -> Result<(), Error> {
        if self.model == Model::Eh11 {
            let (Field::Band(index), Value::Band(band)) = (field, value) else {
                return Err(Error::Unsupported);
            };
            if index >= 10 || band.gain < -120 || !self.model.supports_shape(band.shape) {
                return Err(Error::InvalidValue);
            }
            let mut payload = vec![index, index];
            payload.extend_from_slice(&gaia::encode_band(band)?);
            let ack = self.eh_exchange(0x130d, &payload).await?;
            if !ack.is_empty() {
                return Err(Error::InvalidReply);
            }
            return Ok(());
        }
        // Validate before any other requests, and never broaden a Classic or unknown firmware limit.
        gaia::request(field, Some(value))?;
        if let (Field::Band(_), Value::Band(band)) = (field, value)
            && !self.model.supports_shape(band.shape)
        {
            return Err(Error::InvalidValue);
        }
        if let (Field::Band(_), Value::Band(band)) = (field, value)
            && band.gain < -120
            && !self.firmware.is_some_and(|v| v >= (1, 27))
        {
            return Err(Error::InvalidValue);
        }
        if let (Field::Volume, Value::Number(volume)) = (field, value) {
            let scale = self.gaia_octet([2, 0x0b, 1]).await?;
            let limit = self.gaia_octet([2, 4, 1]).await?;
            let maximum = match scale {
                0 => 60,
                1 => 120,
                _ => return Err(Error::InvalidReply),
            };
            if !(20..=maximum).contains(&limit) {
                return Err(Error::InvalidReply);
            }
            if volume > i32::from(limit) {
                return Err(Error::InvalidValue);
            }
        }
        self.gaia_exchange(field, Some(value)).await.map(|_| ())
    }
}

#[async_trait::async_trait]
impl Link for BleLink {
    async fn read_exchange(&mut self, field: Field) -> crate::Exchange<Value> {
        self.read_field(field)
            .await
            .map_err(|error| crate::Failure::from_link(error, self.poisoned))
    }
    async fn write(&mut self, field: Field, value: Value, _: Option<i32>) -> crate::Exchange<()> {
        self.write_field(field, value)
            .await
            .map_err(|error| crate::Failure::from_link(error, self.poisoned))
    }
    async fn close(&mut self) {
        self.poisoned = true;
        let _ = timeout(IO_TIMEOUT, self.peripheral.disconnect()).await;
        self.closed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peripheral_loss_during_transmission_retires_the_link() {
        let failure = || btleplug::Error::RuntimeError("Peripheral unavailable".into());
        assert_eq!(map_error(failure()), Error::Unavailable);
        assert_eq!(transmit_error(failure()), Error::Disconnected);
        assert_eq!(
            transmit_error(btleplug::Error::PermissionDenied),
            Error::Denied
        );
    }

    #[tokio::test]
    async fn queued_preset_notifications_cannot_answer_a_new_request() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut notifications: Notifications =
            Box::pin(futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx)));
        let preset = |slot| ValueNotification {
            uuid: BTR_NOTIFY,
            service_uuid: BTR_SERVICE,
            value: vec![0, 0x1d, 0xcd, 3, 4, 1, slot],
        };
        tx.send(preset(3)).unwrap();
        tx.send(preset(6)).unwrap();
        discard_pending(&mut notifications).unwrap();
        tx.send(preset(160)).unwrap();
        drop(tx);
        let reply = notifications.next().await.unwrap();
        assert_eq!(
            gaia::response(Field::Preset, None, &reply.value),
            Ok(Some(Value::Number(160)))
        );
        assert_eq!(
            discard_pending(&mut notifications),
            Err(Error::Disconnected)
        );
    }

    #[test]
    fn eh11_handshake_accepts_only_known_versions() {
        for (bytes, value) in [
            (&[1, 0][..], Value::FirmwareVersion(1, 0, None)),
            (&[1, 1][..], Value::FirmwareVersion(1, 1, None)),
            (&[1, 1, 1][..], Value::FirmwareVersion(1, 1, Some(1))),
            (&[1, 3][..], Value::FirmwareVersion(1, 3, None)),
        ] {
            assert_eq!(eh_version(bytes), Ok(value));
        }
        for bytes in [&[][..], &[1][..], &[1, 2][..], &[1, 4][..], &[2, 0][..]] {
            assert_eq!(eh_version(bytes), Err(Error::InvalidReply));
        }
    }

    #[test]
    fn name_matching_does_not_confuse_models() {
        assert_eq!(model_for_name("FiiO BTR17"), Some(Model::Btr17));
        assert_eq!(model_for_name("FIIO EH11"), Some(Model::Eh11));
        assert_eq!(model_for_name("FIIO BTR170"), None);
        assert_eq!(model_for_name("BTR15"), None);
    }

    #[test]
    fn eh11_bank_requires_complete_matching_bounds() {
        let mut data = vec![0; 72];
        data[1] = 9;
        data[2 + 9 * 7..].copy_from_slice(&[0xff, 0xb7, 0, 200, 0, 80, 2]);
        let band = eh_band(&data, 9).unwrap();
        assert_eq!(
            (band.hz, band.gain, band.q, band.shape),
            (200, -73, 80, crate::Shape::HighShelf)
        );
        assert_eq!(eh_band(&data[..71], 9), Err(Error::InvalidReply));
        data[1] = 8;
        assert_eq!(eh_band(&data, 9), Err(Error::InvalidReply));
        assert_eq!(eh_band(&data, 10), Err(Error::InvalidValue));
    }
}
