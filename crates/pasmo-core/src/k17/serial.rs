use super::tables::{FREQUENCIES, Q_VALUES};
use crate::{Band, Endpoint, Error, Field, Link, Model, Route, SaveFailure, Shape, Value};
use std::{
    io::{Read, Write},
    sync::mpsc,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

const HEARTBEAT: Duration = Duration::from_secs(3);
#[derive(Debug)]
pub(crate) struct SaveAck(());

#[cfg(test)]
impl SaveAck {
    pub(crate) fn fixture() -> Self {
        Self(())
    }
}

type SaveResult = Result<SaveAck, SaveFailure>;
type Reply = oneshot::Sender<Result<Value, Error>>;
enum Command {
    Read(Field, Reply),
    Write(Field, Value, Option<i32>, Reply),
    Save(i32, oneshot::Sender<SaveResult>),
    Close(Option<oneshot::Sender<()>>),
}
struct Serial {
    tx: mpsc::Sender<Command>,
}

pub(super) async fn scan() -> Result<Vec<Endpoint>, Error> {
    tokio::task::spawn_blocking(|| {
        let ports = serialport::available_ports().map_err(|_| Error::NoAdapter)?;
        Ok(ports
            .into_iter()
            .filter(|p| matches!(p.port_type, serialport::SerialPortType::UsbPort(_)))
            .map(|p| Endpoint {
                name: format!("K17 · {}", p.port_name),
                id: p.port_name,
                model: Model::K17,
                route: Route::Serial,
            })
            .collect())
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

pub(super) async fn open(endpoint: &Endpoint) -> Result<Box<dyn Link>, Error> {
    let path = endpoint.id.clone();
    let (tx, rx) = mpsc::channel();
    let (started, ready) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let result = serialport::new(path, 57_600)
            .timeout(Duration::from_millis(100))
            .open()
            .map_err(|e| match e.kind {
                serialport::ErrorKind::NoDevice => Error::Disconnected,
                serialport::ErrorKind::Io(std::io::ErrorKind::PermissionDenied) => Error::Denied,
                _ => Error::Unavailable,
            });
        let mut serial = match result {
            Ok(port) => Worker {
                port,
                buffer: Vec::new(),
                bank: None,
                failed: false,
            },
            Err(e) => {
                let _ = started.send(Err(e));
                return;
            }
        };
        let setup = serial
            .ack(&packet(0xa7, 0, 0x30, &[0x11, 0]))
            .and_then(|_| serial.ack(&packet(0xa7, 0, 0x30, &[0x66, 0])));
        if setup.is_err() {
            let _ = started.send(setup);
            return;
        }
        if started.send(Ok(())).is_err() {
            return;
        }
        serial.run(rx);
    });
    ready.await.map_err(|_| Error::Unavailable)??;
    Ok(Box::new(Serial { tx }))
}
#[async_trait::async_trait]
impl Link for Serial {
    async fn read_exchange(&mut self, field: Field) -> crate::Exchange<Value> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(Command::Read(field, tx))
            .map_err(|_| Error::Disconnected)?;
        Ok(rx.await.map_err(|_| Error::Disconnected)??)
    }
    async fn write(
        &mut self,
        field: Field,
        value: Value,
        preset: Option<i32>,
    ) -> crate::Exchange<()> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(Command::Write(field, value, preset, tx))
            .map_err(|_| Error::Disconnected)?;
        rx.await.map_err(|_| Error::Disconnected)??;
        Ok(())
    }
    async fn save(&mut self, preset: i32) -> SaveResult {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(Command::Save(preset, tx))
            .map_err(|_| SaveFailure::NotSent(crate::Failure::retired(Error::Disconnected)))?;
        // Once queued, losing the worker cannot rule out transmission.
        rx.await.unwrap_or(Err(SaveFailure::Unconfirmed))
    }
    async fn close(&mut self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Command::Close(Some(tx))).is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(3), rx).await;
        }
    }
}
fn packet(cmd: u8, module: u8, address: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0xfc, 0xfa];
    out.extend_from_slice(&((payload.len() + 4) as u16).to_le_bytes());
    out.extend_from_slice(&[cmd, module, address]);
    out.extend_from_slice(payload);
    let checksum = out[4..].iter().fold(0xfcu8, |sum, b| sum.wrapping_add(*b)) ^ 0xfa;
    out.push(checksum);
    out
}
fn le(raw: &[u8]) -> u16 {
    u16::from_le_bytes([raw[0], raw[1]])
}
fn nearest(table: &[f64], value: f64) -> usize {
    table
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (*a - value).abs().total_cmp(&(*b - value).abs()))
        .map(|(i, _)| i)
        .unwrap_or(0)
}
fn decode_band(raw: &[u8]) -> Result<Band, Error> {
    if raw.len() != 10 {
        return Err(Error::InvalidReply);
    }
    let shape = u8::try_from(le(raw))
        .ok()
        .and_then(Shape::from_code)
        .ok_or(Error::InvalidReply)?;
    if !Model::K17.supports_shape(shape) {
        return Err(Error::InvalidReply);
    }
    let hz = *FREQUENCIES
        .get(usize::from(le(&raw[2..])))
        .ok_or(Error::InvalidReply)?;
    let gain = le(&raw[4..]);
    if gain > 180 {
        return Err(Error::InvalidReply);
    }
    let q_index = if shape == Shape::Peak {
        le(&raw[6..])
    } else {
        le(&raw[8..])
    };
    let q = *Q_VALUES
        .get(usize::from(q_index))
        .ok_or(Error::InvalidReply)?;
    Ok(Band {
        hz: hz.round() as u32,
        gain: gain as i16 * 2 - 240,
        q: (q * 100.0).round() as u16,
        shape,
    })
}
pub(super) fn normalize(band: Band) -> Result<Band, Error> {
    decode_band(&encode_band(band)?)
}

fn encode_band(band: Band) -> Result<[u8; 10], Error> {
    if !(20..=20_000).contains(&band.hz)
        || !(-240..=120).contains(&band.gain)
        || band.gain % 2 != 0
        || !(40..=12_800).contains(&band.q)
    {
        return Err(Error::InvalidValue);
    }
    if !Model::K17.supports_shape(band.shape) {
        return Err(Error::InvalidValue);
    }
    let kind = u16::from(band.shape.code());
    let q = nearest(Q_VALUES, f64::from(band.q) / 100.0) as u16;
    let values = [
        kind,
        nearest(FREQUENCIES, f64::from(band.hz)) as u16,
        ((band.gain + 240) / 2) as u16,
        if kind == 0 { q } else { 16 },
        if kind == 0 { 16 } else { q },
    ];
    let mut out = [0; 10];
    for (slot, value) in out.as_chunks_mut::<2>().0.iter_mut().zip(values) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
    Ok(out)
}
trait Port: Read + Write {
    fn clear(&mut self, buffer: serialport::ClearBuffer) -> serialport::Result<()>;
    fn now(&self) -> Instant {
        Instant::now()
    }
}

impl Port for Box<dyn serialport::SerialPort> {
    fn clear(&mut self, buffer: serialport::ClearBuffer) -> serialport::Result<()> {
        self.as_ref().clear(buffer)
    }
}

struct Worker<P> {
    port: P,
    buffer: Vec<u8>,
    bank: Option<Vec<u8>>,
    failed: bool,
}
enum Frame {
    Ack,
    Data(Vec<u8>),
}
impl<P: Port> Worker<P> {
    fn run(&mut self, rx: mpsc::Receiver<Command>) {
        loop {
            match rx.recv_timeout(HEARTBEAT) {
                Ok(Command::Read(f, reply)) => {
                    let _ = reply.send(self.read(f));
                }
                Ok(Command::Write(f, v, preset, reply)) => {
                    let _ = reply.send(self.write(f, v, preset).map(|_| v));
                }
                Ok(Command::Save(preset, reply)) => {
                    let _ = reply.send(self.save(preset));
                }
                Ok(Command::Close(done)) => {
                    let _ = self.disconnect();
                    if let Some(done) = done {
                        let _ = done.send(());
                    }
                    break;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let _ = self.disconnect();
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.ack(&packet(0xa7, 0, 0x30, &[0x66, 0])).is_err() {
                        break;
                    }
                }
            }
            if self.failed {
                break;
            }
        }
    }
    fn send(&mut self, frame: &[u8]) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Disconnected);
        }
        self.port.write_all(frame).map_err(|_| {
            self.failed = true;
            Error::Disconnected
        })
    }
    fn frame(&mut self, deadline: Instant) -> Result<Frame, Error> {
        loop {
            // A blocking read started before the deadline can finish after it.
            if self.port.now() >= deadline {
                self.failed = true;
                return Err(Error::Timeout);
            }
            if let Some(first) = self.buffer.first().copied() {
                if first == 0xbb {
                    self.buffer.remove(0);
                    return Ok(Frame::Ack);
                }
                if first != 0xfc {
                    self.buffer.remove(0);
                    continue;
                }
                if self.buffer.len() >= 2 && self.buffer[1] != 0xfa {
                    self.buffer.remove(0);
                    continue;
                }
                if self.buffer.len() >= 4 {
                    let len = usize::from(le(&self.buffer[2..4]));
                    if !(4..=1024).contains(&len) {
                        self.failed = true;
                        return Err(Error::InvalidReply);
                    }
                    if self.buffer.len() >= len + 4 {
                        let data: Vec<u8> = self.buffer.drain(..len + 4).collect();
                        let sum = data[4..data.len() - 1]
                            .iter()
                            .fold(0xfcu8, |a, b| a.wrapping_add(*b))
                            ^ 0xfa;
                        if sum != data[data.len() - 1] {
                            self.failed = true;
                            return Err(Error::InvalidReply);
                        }
                        return Ok(Frame::Data(data));
                    }
                }
            }
            let mut chunk = [0; 512];
            match self.port.read(&mut chunk) {
                Ok(0) => {}
                Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => {
                    self.failed = true;
                    return Err(Error::Disconnected);
                }
            }
        }
    }
    fn ack(&mut self, frame: &[u8]) -> Result<(), Error> {
        self.send(frame)?;
        let deadline = self.port.now() + Duration::from_secs(2);
        loop {
            if matches!(self.frame(deadline)?, Frame::Ack) {
                return Ok(());
            }
        }
    }
    fn request(
        &mut self,
        request: &[u8],
        module: u8,
        address: Option<u8>,
        duration: Duration,
    ) -> Result<Vec<u8>, Error> {
        self.send(request)?;
        let deadline = self.port.now() + duration;
        loop {
            if let Frame::Data(frame) = self.frame(deadline)?
                && frame[5] == module
                && address.is_none_or(|a| frame[6] == a)
            {
                return Ok(frame[7..frame.len() - 1].to_vec());
            }
        }
    }
    fn preset(&mut self) -> Result<u16, Error> {
        self.bank = None;
        let p = self.request(&packet(0xa0, 0, 2, &[]), 0, Some(2), Duration::from_secs(3))?;
        if p.len() != 2 || le(&p) > 0x11 {
            self.failed = true;
            return Err(Error::InvalidReply);
        }
        Ok(le(&p))
    }
    fn bank(&mut self) -> Result<Vec<u8>, Error> {
        let bank = self.request(
            &packet(0xa0, 0, 0x10, &[1, 0]),
            1,
            None,
            Duration::from_secs(10),
        )?;
        if bank.len() != 4 + 31 * 10 {
            return Err(Error::InvalidReply);
        }
        Ok(bank[4..].to_vec())
    }
    fn read(&mut self, field: Field) -> Result<Value, Error> {
        match field {
            Field::Preset => Ok(Value::Number(i32::from(self.preset()?))),
            Field::Band(i) if i < 31 => {
                if self.bank.is_none() {
                    if self.preset()? == 0x11 {
                        return Err(Error::Unsupported);
                    }
                    self.bank = Some(self.bank()?);
                }
                let bank = self.bank.as_ref().ok_or(Error::InvalidReply)?;
                Ok(Value::Band(decode_band(
                    &bank[usize::from(i) * 10..usize::from(i) * 10 + 10],
                )?))
            }
            _ => Err(Error::Unsupported),
        }
    }
    fn write(&mut self, field: Field, value: Value, preset: Option<i32>) -> Result<(), Error> {
        match (field, value) {
            (Field::Preset, Value::Number(p)) if (0..=0x11).contains(&p) => {
                self.bank = None;
                self.ack(&packet(0xa7, 0, 2, &(p as u16).to_le_bytes()))
            }
            (Field::Band(i), Value::Band(b)) if i < 31 => {
                let record = encode_band(b)?;
                let p = self.preset()?;
                if Some(i32::from(p)) != preset {
                    return Err(Error::Stale);
                }
                if !(7..=0x10).contains(&p) {
                    return Err(Error::Denied);
                }
                let mut payload = Vec::with_capacity(12);
                payload.extend_from_slice(&u16::from(i).to_le_bytes());
                payload.extend_from_slice(&record);
                self.ack(&packet(0xa7, 1, 0, &payload))?;
                if self.preset()? != p {
                    return Err(Error::Conflict);
                }
                self.bank = None;
                Ok(())
            }
            (Field::Preset | Field::Band(_), _) => Err(Error::InvalidValue),
            _ => Err(Error::Unsupported),
        }
    }
    fn prepare_save(&mut self, preset: i32) -> crate::Exchange<Vec<u8>> {
        let packet = save_packet(preset)?;
        let live = i32::from(self.preset()?);
        if live != preset {
            return Err(Error::Stale.into());
        }
        // BB has no request ID. Discard both sources of already received
        // bytes, without disturbing output or claiming to catch bytes in flight.
        self.buffer.clear();
        self.port
            .clear(serialport::ClearBuffer::Input)
            .map_err(|_| {
                self.failed = true;
                Error::Disconnected
            })?;
        Ok(packet)
    }
    fn save(&mut self, preset: i32) -> SaveResult {
        let packet = self.prepare_save(preset).map_err(SaveFailure::NotSent)?;
        self.ack(&packet).map_err(|_| SaveFailure::Unconfirmed)?;
        Ok(SaveAck(()))
    }
    fn disconnect(&mut self) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Disconnected);
        }
        self.ack(&disconnect_packet())
    }
}

fn save_packet(preset: i32) -> Result<Vec<u8>, Error> {
    if !(7..=0x10).contains(&preset) {
        return Err(Error::Denied);
    }
    Ok(packet(0xa7, 0, 1, &(preset as u16).to_le_bytes()))
}

fn disconnect_packet() -> Vec<u8> {
    packet(0xa7, 0, 0x30, &[0xaa, 0])
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn serial_packet_vectors() {
        assert_eq!(
            packet(0xa0, 0, 2, &[]),
            [0xfc, 0xfa, 4, 0, 0xa0, 0, 2, 0x64]
        );
    }
    #[test]
    fn shelf_band_vector() {
        let b = Band {
            hz: 1000,
            gain: -42,
            q: 12800,
            shape: Shape::HighShelf,
        };
        assert_eq!(
            encode_band(b).unwrap(),
            [2, 0, 204, 0, 99, 0, 16, 0, 100, 0]
        );
        assert_eq!(decode_band(&encode_band(b).unwrap()).unwrap(), b);
    }
    #[test]
    fn save_and_disconnect_packets() {
        assert_eq!(
            save_packet(8),
            Ok(vec![0xfc, 0xfa, 6, 0, 0xa7, 0, 1, 8, 0, 0x56])
        );
        assert_eq!(save_packet(2), Err(Error::Denied));
        assert_eq!(save_packet(0x11), Err(Error::Denied));
        assert_eq!(
            disconnect_packet(),
            [0xfc, 0xfa, 6, 0, 0xa7, 0, 0x30, 0xaa, 0, 0x87]
        );
    }

    #[test]
    fn invalid_codes_rejected() {
        assert_eq!(
            decode_band(&[3, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            Err(Error::InvalidReply)
        );
    }
}

#[cfg(test)]
mod save_tests;
