use std::{net::Ipv4Addr, time::Duration};

use crate::{Band, Endpoint, Error, Field, Link, Model, Shape, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const DEADLINE: Duration = Duration::from_secs(5);
const BANK_LEN: usize = 31 * 14;

pub(super) async fn open(endpoint: &Endpoint) -> Result<Box<dyn Link>, Error> {
    let ip: Ipv4Addr = endpoint.id.parse().map_err(|_| Error::InvalidValue)?;
    if ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
        return Err(Error::InvalidValue);
    }
    let stream = timeout(DEADLINE, TcpStream::connect((ip, 12100)))
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(io_error)?;
    Ok(Box::new(Lan {
        stream,
        bank: None,
        failed: false,
    }))
}

fn io_error(error: std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => Error::Denied,
        std::io::ErrorKind::TimedOut => Error::Timeout,
        _ => Error::Disconnected,
    }
}

struct Lan {
    stream: TcpStream,
    bank: Option<Vec<u8>>,
    failed: bool,
}

fn hex(bytes: &[u8]) -> Result<u16, Error> {
    let text = std::str::from_utf8(bytes).map_err(|_| Error::InvalidReply)?;
    u16::from_str_radix(text, 16).map_err(|_| Error::InvalidReply)
}
fn preset_valid(p: u16) -> bool {
    p <= 6 || (0xa0..=0xa9).contains(&p) || p == 0xff
}
fn shape(code: u16) -> Result<Shape, Error> {
    let shape = u8::try_from(code)
        .ok()
        .and_then(Shape::from_code)
        .ok_or(Error::InvalidReply)?;
    if !Model::K17.supports_shape(shape) {
        return Err(Error::InvalidReply);
    }
    Ok(shape)
}
fn decode_band(raw: &[u8]) -> Result<Band, Error> {
    if raw.len() != 14 {
        return Err(Error::InvalidReply);
    }
    let gain = i32::from(hex(&raw[..4])?) - 120;
    let freq = hex(&raw[4..8])?;
    let q = hex(&raw[8..12])?;
    if gain < i16::MIN as i32 / 2
        || gain > i16::MAX as i32 / 2
        || !(1..=361).contains(&freq)
        || !(8..=6561).contains(&q)
    {
        return Err(Error::InvalidReply);
    }
    Ok(Band {
        gain: (gain * 2) as i16,
        hz: (20.0 * 10_f64.powf((f64::from(freq) - 1.0) / 120.0)).round() as u32,
        q: (q - 8) * 10,
        shape: shape(hex(&raw[12..14])?)?,
    })
}
pub(super) fn normalize(band: Band) -> Result<Band, Error> {
    decode_band(encode_band(band)?.as_bytes())
}

fn encode_band(b: Band) -> Result<String, Error> {
    if !(20..=20_000).contains(&b.hz)
        || !(-120..=120).contains(&b.gain)
        || b.gain % 2 != 0
        || !(20..=1000).contains(&b.q)
        || !b.q.is_multiple_of(10)
    {
        return Err(Error::InvalidValue);
    }
    let frequency = (1.0 + 120.0 * (f64::from(b.hz) / 20.0).log10())
        .round()
        .clamp(1.0, 360.0) as u16;
    if !Model::K17.supports_shape(b.shape) {
        return Err(Error::InvalidValue);
    }
    let kind = b.shape.code();
    Ok(format!(
        "{:04X}{frequency:04X}{:04X}{kind:02X}",
        120 + b.gain / 2,
        b.q / 10 + 8
    ))
}
impl Lan {
    async fn send(&mut self, data: &[u8]) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Disconnected);
        }
        let result = timeout(DEADLINE, self.stream.write_all(data))
            .await
            .map_err(|_| Error::Timeout)
            .and_then(|r| r.map_err(io_error));
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    async fn request(&mut self, command: &[u8], wanted: &[u8; 4]) -> Result<Vec<u8>, Error> {
        self.send(command).await?;
        let result = timeout(DEADLINE, async {
            loop {
                let mut header = [0; 8];
                self.stream
                    .read_exact(&mut header)
                    .await
                    .map_err(io_error)?;
                if !header[..4].iter().all(u8::is_ascii_hexdigit) {
                    return Err(Error::InvalidReply);
                }
                let len = usize::from(hex(&header[4..])?);
                if !(8..=8192).contains(&len) {
                    return Err(Error::InvalidReply);
                }
                let mut payload = vec![0; len - 8];
                self.stream
                    .read_exact(&mut payload)
                    .await
                    .map_err(io_error)?;
                if header[..4].eq_ignore_ascii_case(wanted) {
                    return Ok(payload);
                }
            }
        })
        .await
        .map_err(|_| Error::Timeout)
        .and_then(|r| r);
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    async fn number(&mut self, command: &[u8], expected: &[u8; 4]) -> Result<u16, Error> {
        let payload = self.request(command, expected).await?;
        if payload.len() != 4 {
            return Err(Error::InvalidReply);
        }
        hex(&payload)
    }
    async fn preset(&mut self) -> Result<u16, Error> {
        self.bank = None;
        let p = self.number(b"0639000c0000", b"a639").await?;
        if !preset_valid(p) {
            return Err(Error::InvalidReply);
        }
        Ok(p)
    }
    async fn read_bank(&mut self) -> Result<Vec<u8>, Error> {
        let data = self.request(b"062800100000001E", b"a628").await?;
        if data.len() != 8 + BANK_LEN
            || !data[..8].eq_ignore_ascii_case(b"0000001E")
            || !data[8..].iter().all(u8::is_ascii_hexdigit)
        {
            return Err(Error::InvalidReply);
        }
        Ok(data[8..].to_vec())
    }
    async fn volume(&mut self) -> Result<(i32, i32), Error> {
        let data = self.request(b"05010008", b"a501").await?;
        let json: serde_json::Value =
            serde_json::from_slice(&data).map_err(|_| Error::InvalidReply)?;
        let current = json
            .get("currentVolume")
            .and_then(|v| v.as_i64())
            .ok_or(Error::InvalidReply)?;
        let max = json
            .get("maxVolume")
            .and_then(|v| v.as_i64())
            .ok_or(Error::InvalidReply)?;
        if !(1..=100).contains(&max) || !(0..=max).contains(&current) {
            return Err(Error::InvalidReply);
        }
        Ok((current as i32, max as i32))
    }

    async fn read_field(&mut self, field: Field) -> Result<Value, Error> {
        match field {
            Field::Preset => Ok(Value::Number(i32::from(self.preset().await?))),
            Field::Volume => Ok(Value::Number(self.volume().await?.0)),
            Field::Input => {
                let n = self.number(b"0607000c0000", b"a607").await?;
                if !(1..=8).contains(&n) {
                    return Err(Error::InvalidReply);
                }
                Ok(Value::Number(i32::from(n)))
            }
            Field::Band(i) if i < 31 => {
                if self.bank.is_none() {
                    if self.preset().await? == 0xff {
                        return Err(Error::Unsupported);
                    }
                    self.bank = Some(self.read_bank().await?);
                }
                let bank = self.bank.as_ref().ok_or(Error::InvalidReply)?;
                Ok(Value::Band(decode_band(
                    &bank[usize::from(i) * 14..usize::from(i) * 14 + 14],
                )?))
            }
            _ => Err(Error::Unsupported),
        }
    }
    async fn write_field(
        &mut self,
        field: Field,
        value: Value,
        preset: Option<i32>,
    ) -> Result<(), Error> {
        match (field, value) {
            (Field::Preset, Value::Number(n))
                if (0..=255).contains(&n) && preset_valid(n as u16) =>
            {
                self.bank = None;
                let cmd = format!("0690000c{n:04X}");
                if self.number(cmd.as_bytes(), b"a639").await? != n as u16 {
                    return Err(Error::Rejected);
                }
                Ok(())
            }
            (Field::Volume, Value::Number(n)) => {
                let (_, max) = self.volume().await?;
                if !(0..=max).contains(&n) {
                    return Err(Error::InvalidValue);
                }
                let cmd = format!("0502000c{n:04X}");
                if self.number(cmd.as_bytes(), b"a502").await? != n as u16 {
                    return Err(Error::Rejected);
                }
                Ok(())
            }
            (Field::Input, Value::Number(n)) if (1..=8).contains(&n) => {
                if self.read_field(Field::Input).await? == Value::Number(n) {
                    return Ok(());
                }
                let cmd = format!("0657000c{n:04X}");
                if self.number(cmd.as_bytes(), b"a607").await? != n as u16 {
                    return Err(Error::Rejected);
                }
                Ok(())
            }
            (Field::Band(i), Value::Band(b)) if i < 31 => {
                let encoded = encode_band(b)?;
                let baseline = self.bank.take().ok_or(Error::Stale)?;
                let p = self.preset().await?;
                if Some(i32::from(p)) != preset {
                    return Err(Error::Stale);
                }
                if !(0xa0..=0xa9).contains(&p) {
                    return Err(Error::Denied);
                }
                let mut bank = self.read_bank().await?;
                if bank != baseline || self.preset().await? != p {
                    return Err(Error::Stale);
                }
                bank[usize::from(i) * 14..usize::from(i) * 14 + 14]
                    .copy_from_slice(encoded.as_bytes());
                let mut cmd = b"067801C20000001E".to_vec();
                cmd.extend_from_slice(&bank);
                self.send(&cmd).await?;
                let readback = self.read_bank().await?;
                if !bank.eq_ignore_ascii_case(&readback) {
                    return Err(Error::Conflict);
                }
                self.bank = Some(readback);
                Ok(())
            }
            (Field::Preset | Field::Volume | Field::Input | Field::Band(_), _) => {
                Err(Error::InvalidValue)
            }
            _ => Err(Error::Unsupported),
        }
    }
}

#[async_trait::async_trait]
impl Link for Lan {
    async fn read_exchange(&mut self, field: Field) -> crate::Exchange<Value> {
        self.read_field(field)
            .await
            .map_err(|error| crate::Failure::from_link(error, self.failed))
    }
    async fn write(
        &mut self,
        field: Field,
        value: Value,
        preset: Option<i32>,
    ) -> crate::Exchange<()> {
        self.write_field(field, value, preset)
            .await
            .map_err(|error| crate::Failure::from_link(error, self.failed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unknown_raw_band_without_changing_it() {
        assert_eq!(decode_band(b"00780001000000"), Err(Error::InvalidReply));
    }
    #[test]
    fn lan_band_limits_and_rounding() {
        let b = Band {
            hz: 1000,
            gain: -42,
            q: 80,
            shape: Shape::Peak,
        };
        assert_eq!(encode_band(b).unwrap(), "006300CD001000");
        assert!(encode_band(Band { gain: -41, ..b }).is_err());
    }
}
