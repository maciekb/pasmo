use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{Band, Endpoint, Error, Field, Link, Model, Route, Shape, Value};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows as platform;

pub(super) trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const COMMAND_TIMEOUT: Duration = Duration::from_millis(1800);

pub(super) fn model_for_name(name: &str) -> Option<Model> {
    let name = name.to_ascii_uppercase();
    let compact: String = name.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    for (token, model) in [
        ("BTR17", Model::Btr17),
        ("BTR15", Model::Btr15),
        ("BTR13", Model::Btr13),
        ("BTR7", Model::Btr7),
    ] {
        if let Some((_, rest)) = compact.split_once(token)
            && !rest.starts_with(|c: char| c.is_ascii_digit())
        {
            return Some(model);
        }
    }
    None
}

pub(crate) async fn scan() -> Result<Vec<Endpoint>, Error> {
    tokio::time::timeout(OPEN_TIMEOUT, platform::scan())
        .await
        .map_err(|_| Error::Timeout)?
}

pub(crate) async fn open(endpoint: &Endpoint) -> Result<Box<dyn Link>, Error> {
    if endpoint.route != Route::Classic
        || !matches!(
            endpoint.model,
            Model::Btr17 | Model::Btr15 | Model::Btr13 | Model::Btr7
        )
    {
        return Err(Error::Unsupported);
    }
    let io = tokio::time::timeout(OPEN_TIMEOUT, platform::open(endpoint))
        .await
        .map_err(|_| Error::Timeout)??;
    Ok(Box::new(ClassicLink {
        io,
        model: endpoint.model,
        poisoned: false,
        bank_preset: None,
    }))
}

struct ClassicLink {
    io: Box<dyn Io>,
    model: Model,
    poisoned: bool,
    // Only an explicit session preset read may retarget the bank.
    bank_preset: Option<i32>,
}

struct CheckedBand(Value);

impl ClassicLink {
    async fn checked_band(&mut self, index: u8) -> Result<CheckedBand, Error> {
        let slot = self.legacy_slot().await?;
        let value = self.legacy(Field::Band(index), None, Some(slot)).await?;
        if self.legacy_slot().await? != slot {
            return Err(Error::Stale);
        }
        Ok(CheckedBand(value))
    }

    async fn exchange<F>(&mut self, request: &[u8], check: F) -> Result<Value, Error>
    where
        F: Fn(&[u8]) -> Result<Option<Value>, Error>,
    {
        if self.poisoned {
            return Err(Error::Disconnected);
        }
        let result = tokio::time::timeout(COMMAND_TIMEOUT, async {
            self.io.write_all(request).await.map_err(io_error)?;
            self.io.flush().await.map_err(io_error)?;
            loop {
                let mut start = [0];
                self.io.read_exact(&mut start).await.map_err(io_error)?;
                if start[0] != 0xff {
                    continue;
                }
                let mut header = [0; 3];
                self.io.read_exact(&mut header).await.map_err(io_error)?;
                if !matches!(header[0], 1 | 3) || header[1] != 0 {
                    return Err(Error::InvalidReply);
                }
                let mut frame = vec![0; 8 + usize::from(header[2])];
                frame[..4].copy_from_slice(&[0xff, header[0], header[1], header[2]]);
                self.io
                    .read_exact(&mut frame[4..])
                    .await
                    .map_err(io_error)?;
                if let Some(value) = check(&frame)? {
                    return Ok(value);
                }
            }
        })
        .await
        .unwrap_or(Err(Error::Timeout));
        if matches!(
            result,
            Err(Error::Timeout | Error::Disconnected | Error::InvalidReply)
        ) {
            self.poisoned = true;
        }
        result
    }

    async fn gaia(&mut self, field: Field, write: Option<Value>) -> Result<Value, Error> {
        if field == Field::Firmware {
            return Err(Error::Unsupported);
        }
        let body = crate::gaia::request(field, write)?;
        let request = wrap_v3(&body)?;
        let value = self
            .exchange(&request, |frame| {
                if frame[1] != 3 {
                    return Ok(None);
                }
                if frame[3] < 2 {
                    return Err(Error::InvalidReply);
                }
                crate::gaia::response(field, write, &frame[4..])
            })
            .await?;
        if let Value::Band(band) = value
            && !self.model.supports_shape(band.shape)
        {
            return Err(Error::InvalidReply);
        }
        Ok(value)
    }

    async fn gaia_scalar(&mut self, selector: [u8; 3]) -> Result<i32, Error> {
        let mut body = vec![0, 0x1d, 0xcc];
        body.extend_from_slice(&selector);
        let request = wrap_v3(&body)?;
        let value = self
            .exchange(&request, |frame| {
                if frame[1] != 3 || frame.len() < 10 || frame[4..7] != [0, 0x1d, 0xcd] {
                    return Ok(None);
                }
                if frame[7] & 0x7f != selector[0] || frame[8..10] != selector[1..] {
                    return Ok(None);
                }
                if frame[7] & 0x80 != 0 {
                    return Err(Error::Rejected);
                }
                if frame.len() != 11 {
                    return Err(Error::InvalidReply);
                }
                Ok(Some(Value::Number(i32::from(frame[10]))))
            })
            .await?;
        match value {
            Value::Number(n) => Ok(n),
            _ => Err(Error::InvalidReply),
        }
    }

    async fn legacy(
        &mut self,
        field: Field,
        write: Option<Value>,
        slot: Option<u8>,
    ) -> Result<Value, Error> {
        let (command, payload) = legacy_request(field, write, slot)?;
        let length = u8::try_from(payload.len() + 1).map_err(|_| Error::InvalidValue)?;
        let mut request = vec![0xff, 1, 0, length, 0x00, 0x0a, 0x04];
        request.extend_from_slice(&command.to_be_bytes());
        request.extend_from_slice(&payload);
        let value = self
            .exchange(&request, |frame| {
                legacy_response(field, write, slot, command, frame)
            })
            .await?;
        if let Value::Band(band) = value
            && !self.model.supports_shape(band.shape)
        {
            return Err(Error::InvalidReply);
        }
        Ok(value)
    }

    async fn legacy_slot(&mut self) -> Result<u8, Error> {
        let Value::Number(preset) = self.legacy(Field::Preset, None, None).await? else {
            return Err(Error::InvalidReply);
        };
        if self.bank_preset.is_some_and(|expected| expected != preset) {
            return Err(Error::Stale);
        }
        custom_slot(self.model, preset).ok_or(Error::Unsupported)
    }
}

fn io_error(error: std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => Error::Denied,
        std::io::ErrorKind::TimedOut => Error::Timeout,
        _ => Error::Disconnected,
    }
}

fn wrap_v3(body: &[u8]) -> Result<Vec<u8>, Error> {
    if body.len() < 6 || body[..3] != [0, 0x1d, 0xcc] {
        return Err(Error::InvalidValue);
    }
    let length = u8::try_from(body.len() - 4).map_err(|_| Error::InvalidValue)?;
    let mut frame = Vec::with_capacity(body.len() + 4);
    frame.extend_from_slice(&[0xff, 3, 0, length]);
    frame.extend_from_slice(body);
    Ok(frame)
}

fn custom_slot(model: Model, preset: i32) -> Option<u8> {
    match (model, preset) {
        (Model::Btr13, 7..=9) => Some((preset - 7) as u8),
        (Model::Btr15 | Model::Btr7, 4) => Some(0),
        (Model::Btr15 | Model::Btr7, 8..=9) => Some((preset - 7) as u8),
        _ => None,
    }
}

fn legacy_request(
    field: Field,
    write: Option<Value>,
    slot: Option<u8>,
) -> Result<(u16, Vec<u8>), Error> {
    let (read_cmd, write_cmd) = match field {
        Field::Eq => (0x0301, 0x1301),
        Field::Preset => (0x0304, 0x1304),
        Field::Band(_) => (0x0302, 0x1302),
        Field::Preamp => (0x0308, 0x1308),
        Field::Volume => (0x0209, 0x1209),
        Field::Balance => (0x0206, 0x1206),
        Field::Battery => (0x0003, 0),
        Field::Codec => (0x0802, 0),
        _ => return Err(Error::Unsupported),
    };
    let mut payload = Vec::new();
    if matches!(field, Field::Band(_) | Field::Preamp) {
        payload.push(slot.ok_or(Error::Unsupported)?);
    }
    if let Field::Band(index) = field {
        if index >= 10 {
            return Err(Error::InvalidValue);
        }
        payload.push(index);
    }
    if let Some(value) = write {
        if write_cmd == 0 {
            return Err(Error::Unsupported);
        }
        match (field, value) {
            (Field::Eq, Value::Flag(b)) => payload.push(u8::from(b)),
            (Field::Preset, Value::Number(n)) if (0..=9).contains(&n) => payload.push(n as u8),
            (Field::Volume, Value::Number(n)) if (0..=60).contains(&n) => payload.push(n as u8),
            (Field::Balance, Value::Number(n)) if (-12..=12).contains(&n) => {
                payload.extend_from_slice(&[u8::from(n >= 0), n.unsigned_abs() as u8])
            }
            (Field::Preamp, Value::Number(n)) if (-120..=120).contains(&n) => {
                payload.extend_from_slice(&(n as i16).to_be_bytes())
            }
            (Field::Band(_), Value::Band(b))
                if (20..=20_000).contains(&b.hz)
                    && (-120..=120).contains(&b.gain)
                    && (25..=800).contains(&b.q) =>
            {
                payload.extend_from_slice(&b.gain.to_be_bytes());
                payload.extend_from_slice(&(b.hz as u16).to_be_bytes());
                payload.extend_from_slice(&b.q.to_be_bytes());
                payload.push(b.shape.code());
            }
            _ => return Err(Error::InvalidValue),
        }
    }
    Ok((if write.is_some() { write_cmd } else { read_cmd }, payload))
}

fn legacy_response(
    field: Field,
    write: Option<Value>,
    slot: Option<u8>,
    command: u16,
    frame: &[u8],
) -> Result<Option<Value>, Error> {
    if frame.len() < 10 || frame[1] != 1 || frame[4..7] != [0x00, 0x0a, 0x84] {
        return Ok(None);
    }
    let received = u16::from_be_bytes([frame[7], frame[9]]);
    // A band reply has no address. A second one before the preset barrier
    // makes the provisional reply ambiguous, even if both values are equal.
    if command == 0x0304 && received == 0x0302 {
        return Err(Error::InvalidReply);
    }
    if received != command {
        return Ok(None);
    }
    if frame[8] != 0 {
        return Err(Error::Rejected);
    }
    let data = &frame[10..];
    if let Some(value) = write {
        return Ok(Some(value));
    }
    let value = match (field, data) {
        (Field::Eq, [b @ 0..=1]) => Value::Flag(*b == 1),
        (Field::Preset | Field::Volume | Field::Battery | Field::Codec, [b]) => {
            Value::Number(i32::from(*b))
        }
        (Field::Balance, [side @ 0..=1, magnitude]) => Value::Number(if *side == 0 {
            -i32::from(*magnitude)
        } else {
            i32::from(*magnitude)
        }),
        (Field::Preamp, [s, hi, lo]) if Some(*s) == slot => {
            Value::Number(i32::from(i16::from_be_bytes([*hi, *lo])))
        }
        (Field::Band(_), data) => Value::Band(legacy_band(data)?),
        _ => return Err(Error::InvalidReply),
    };
    Ok(Some(value))
}

fn legacy_band(data: &[u8]) -> Result<Band, Error> {
    let shape = match data.len() {
        6 => Shape::Peak,
        7 => Shape::from_code(data[6]).ok_or(Error::InvalidReply)?,
        _ => return Err(Error::InvalidReply),
    };
    Ok(Band {
        gain: i16::from_be_bytes([data[0], data[1]]),
        hz: u32::from(u16::from_be_bytes([data[2], data[3]])),
        q: u16::from_be_bytes([data[4], data[5]]),
        shape,
    })
}

#[async_trait::async_trait]
impl Link for ClassicLink {
    async fn read_exchange(&mut self, field: Field) -> crate::Exchange<Value> {
        if self.model == Model::Btr17 {
            return Ok(self.gaia(field, None).await?);
        }
        if let Field::Band(index) = field {
            return self
                .checked_band(index)
                .await
                .map(|band| band.0)
                .map_err(|error| {
                    if self.poisoned {
                        crate::Failure::retired(error)
                    } else {
                        error.into()
                    }
                });
        }
        let slot = if field == Field::Preamp {
            Some(self.legacy_slot().await?)
        } else {
            None
        };
        let value = self.legacy(field, None, slot).await?;
        if let (Field::Preset, Value::Number(preset)) = (field, value) {
            self.bank_preset = Some(preset);
        }
        Ok(value)
    }

    async fn write(
        &mut self,
        field: Field,
        value: Value,
        preset: Option<i32>,
    ) -> Result<(), Error> {
        if let (Field::Band(_), Value::Band(band)) = (field, value)
            && !self.model.supports_shape(band.shape)
        {
            return Err(Error::InvalidValue);
        }
        if self.model == Model::Btr17 {
            if let (Field::Band(_), Value::Band(b)) = (field, value)
                && b.gain < -120
            {
                return Err(Error::InvalidValue);
            }
            if let (Field::Volume, Value::Number(n)) = (field, value) {
                let scale = self.gaia_scalar([0x02, 0x0b, 0x01]).await?;
                let limit = self.gaia_scalar([0x02, 0x04, 0x01]).await?;
                let maximum = match scale {
                    0 => 60,
                    1 => 120,
                    _ => return Err(Error::InvalidReply),
                };
                if !(20..=maximum).contains(&limit) {
                    return Err(Error::InvalidReply);
                }
                if !(0..=limit).contains(&n) {
                    return Err(Error::InvalidValue);
                }
            }
            self.gaia(field, Some(value)).await?;
        } else {
            let slot = if matches!(field, Field::Band(_) | Field::Preamp) {
                Some(
                    preset
                        .and_then(|id| custom_slot(self.model, id))
                        .ok_or(Error::Stale)?,
                )
            } else {
                None
            };
            self.legacy(field, Some(value), slot).await?;
        }
        Ok(())
    }

    async fn close(&mut self) {
        let _ = tokio::time::timeout(COMMAND_TIMEOUT, self.io.shutdown()).await;
        self.poisoned = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_mapping_never_treats_factory_as_custom() {
        assert_eq!(custom_slot(Model::Btr13, 7), Some(0));
        assert_eq!(custom_slot(Model::Btr13, 9), Some(2));
        assert_eq!(custom_slot(Model::Btr15, 4), Some(0));
        assert_eq!(custom_slot(Model::Btr7, 8), Some(1));
        assert_eq!(custom_slot(Model::Btr15, 7), None);
    }

    fn legacy_frame(command: u16, status: u8, data: &[u8]) -> Vec<u8> {
        let length = u8::try_from(data.len() + 2).unwrap();
        let mut frame = vec![0xff, 1, 0, length, 0x00, 0x0a, 0x84];
        frame.push((command >> 8) as u8);
        frame.push(status);
        frame.push(command as u8);
        frame.extend_from_slice(data);
        frame
    }

    #[test]
    fn status_is_not_the_preset_and_ack_must_match() {
        let reply = legacy_frame(0x0304, 0, &[9]);
        assert_eq!(
            legacy_response(Field::Preset, None, None, 0x0304, &reply),
            Ok(Some(Value::Number(9)))
        );
        assert_eq!(
            legacy_response(Field::Preset, None, None, 0x0301, &reply),
            Ok(None)
        );
        let denied = legacy_frame(0x0304, 1, &[]);
        assert_eq!(
            legacy_response(Field::Preset, None, None, 0x0304, &denied),
            Err(Error::Rejected)
        );
        let ack = legacy_frame(0x1304, 0, &[]);
        assert_eq!(
            legacy_response(Field::Preset, Some(Value::Number(9)), None, 0x1304, &ack),
            Ok(Some(Value::Number(9)))
        );
        let rejected_ack = legacy_frame(0x1304, 1, &[]);
        assert_eq!(
            legacy_response(
                Field::Preset,
                Some(Value::Number(9)),
                None,
                0x1304,
                &rejected_ack
            ),
            Err(Error::Rejected)
        );
    }

    #[test]
    fn band_address_and_signed_values_are_checked() {
        let band = Band {
            hz: 1000,
            gain: -35,
            q: 71,
            shape: Shape::Peak,
        };
        assert_eq!(
            legacy_request(Field::Band(3), Some(Value::Band(band)), Some(2)),
            Ok((0x1302, vec![2, 3, 0xff, 0xdd, 3, 0xe8, 0, 71, 0]))
        );
        let reply = legacy_frame(0x0302, 0, &[0xff, 0xdd, 3, 0xe8, 0, 71, 0]);
        assert_eq!(
            legacy_response(Field::Band(3), None, Some(2), 0x0302, &reply),
            Ok(Some(Value::Band(band)))
        );
        assert_eq!(
            legacy_response(Field::Band(4), None, Some(2), 0x0302, &reply),
            Ok(Some(Value::Band(band)))
        );
    }

    #[test]
    fn legacy_band_type_byte_roundtrips_and_six_byte_replies_default_to_peak() {
        let band = Band {
            hz: 450,
            gain: 12,
            q: 200,
            shape: Shape::BandPass,
        };
        assert_eq!(
            legacy_request(Field::Band(1), Some(Value::Band(band)), Some(0)),
            Ok((0x1302, vec![0, 1, 0, 12, 1, 0xc2, 0, 200, 3]))
        );
        let reply = legacy_frame(0x0302, 0, &[0, 12, 1, 0xc2, 0, 200, 3]);
        assert_eq!(
            legacy_response(Field::Band(1), None, Some(0), 0x0302, &reply),
            Ok(Some(Value::Band(band)))
        );
        let reply = legacy_frame(0x0302, 0, &[0, 12, 1, 0xc2, 0, 200]);
        assert_eq!(
            legacy_response(Field::Band(1), None, Some(0), 0x0302, &reply),
            Ok(Some(Value::Band(Band {
                shape: Shape::Peak,
                ..band
            })))
        );
        let bad = legacy_frame(0x0302, 0, &[0, 12, 1, 0xc2, 0, 200, 7]);
        assert_eq!(
            legacy_response(Field::Band(1), None, Some(0), 0x0302, &bad),
            Err(Error::InvalidReply)
        );
    }

    #[test]
    fn classic_gaia_length_includes_two_command_octets() {
        assert_eq!(
            wrap_v3(&[0, 0x1d, 0xcc, 3, 4, 1]),
            Ok(vec![0xff, 3, 0, 2, 0, 0x1d, 0xcc, 3, 4, 1])
        );
    }
    #[tokio::test]
    async fn fragmented_replies_skip_unrelated_commands() {
        let (client, mut device) = tokio::io::duplex(128);
        let mut link = ClassicLink {
            io: Box::new(client),
            model: Model::Btr13,
            poisoned: false,
            bank_preset: None,
        };
        let device_task = tokio::spawn(async move {
            let mut request = [0; 9];
            device.read_exact(&mut request).await.unwrap();
            assert_eq!(request, [0xff, 1, 0, 1, 0x00, 0x0a, 0x04, 3, 4]);
            let frames = [legacy_frame(0x0301, 0, &[1]), legacy_frame(0x0304, 0, &[7])].concat();
            for byte in frames {
                device.write_all(&[byte]).await.unwrap();
                tokio::task::yield_now().await;
            }
        });
        assert_eq!(link.read(Field::Preset).await, Ok(Value::Number(7)));
        device_task.await.unwrap();
    }

    #[tokio::test]
    async fn legacy_band_write_sends_type_byte_and_accepts_status_only_ack() {
        let (client, mut device) = tokio::io::duplex(128);
        let mut link = ClassicLink {
            io: Box::new(client),
            model: Model::Btr13,
            poisoned: false,
            bank_preset: None,
        };
        let band = Band {
            hz: 1000,
            gain: 12,
            q: 100,
            shape: Shape::AllPass,
        };
        let device_task = tokio::spawn(async move {
            let mut request = [0; 18];
            device.read_exact(&mut request).await.unwrap();
            assert_eq!(
                request,
                [
                    0xff, 1, 0, 10, 0x00, 0x0a, 0x04, 0x13, 0x02, 0, 3, 0, 12, 3, 0xe8, 0, 100, 6
                ]
            );
            device
                .write_all(&legacy_frame(0x1302, 0, &[]))
                .await
                .unwrap();
        });
        link.write(Field::Band(3), Value::Band(band), Some(7))
            .await
            .unwrap();
        device_task.await.unwrap();
    }

    #[tokio::test]
    async fn legacy_band_read_checks_slot_before_and_after_addressing() {
        let (client, mut device) = tokio::io::duplex(128);
        let mut link = ClassicLink {
            io: Box::new(client),
            model: Model::Btr15,
            poisoned: false,
            bank_preset: None,
        };
        let device_task = tokio::spawn(async move {
            let mut preset = [0; 9];
            device.read_exact(&mut preset).await.unwrap();
            assert_eq!(preset, [0xff, 1, 0, 1, 0x00, 0x0a, 0x04, 3, 4]);
            device
                .write_all(&legacy_frame(0x0304, 0, &[8]))
                .await
                .unwrap();
            let mut band = [0; 11];
            device.read_exact(&mut band).await.unwrap();
            assert_eq!(band, [0xff, 1, 0, 3, 0x00, 0x0a, 0x04, 3, 2, 1, 2]);
            device
                .write_all(&legacy_frame(0x0302, 0, &[0, 10, 3, 0xe8, 0, 100, 0]))
                .await
                .unwrap();
            device.read_exact(&mut preset).await.unwrap();
            assert_eq!(preset, [0xff, 1, 0, 1, 0x00, 0x0a, 0x04, 3, 4]);
            device
                .write_all(&legacy_frame(0x0304, 0, &[8]))
                .await
                .unwrap();
        });
        assert_eq!(
            link.read(Field::Band(2)).await,
            Ok(Value::Band(Band {
                hz: 1000,
                gain: 10,
                q: 100,
                shape: Shape::Peak
            }))
        );
        drop(link);
        device_task.await.unwrap();
    }
}

#[cfg(test)]
mod band_tests;
