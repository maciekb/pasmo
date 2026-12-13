use crate::{Band, Error, Field, Shape, Value};

fn command(field: Field, write: bool) -> Result<[u8; 3], Error> {
    let (a, b) = match field {
        Field::Eq => (0x03, 0x01),
        Field::Preset => (0x03, 0x04),
        Field::Band(i) if i < 10 => (0x03, 0x0d),
        Field::Band(_) => return Err(Error::InvalidValue),
        Field::Preamp => (0x03, 0x0e),
        Field::Volume => (0x02, 0x01),
        Field::Gain => (0x03, 0x10),
        Field::Balance => (0x02, 0x06),
        Field::Filter => (0x04, 0x01),
        Field::Battery if !write => (0x00, 0x03),
        Field::Codec if !write => (0x08, 0x02),
        Field::Firmware if !write => (0x00, 0x02),
        _ => return Err(Error::Unsupported),
    };
    Ok([a + if write { 0x10 } else { 0 }, b, 0x01])
}

pub(crate) fn encode_band(band: Band) -> Result<[u8; 7], Error> {
    if !(20..=20_000).contains(&band.hz)
        || !(-240..=120).contains(&band.gain)
        || !(25..=800).contains(&band.q)
    {
        return Err(Error::InvalidValue);
    }
    let gain = band.gain.to_be_bytes();
    let hz = (band.hz as u16).to_be_bytes();
    let q = band.q.to_be_bytes();
    let shape = match band.shape {
        Shape::Peak => 0,
        Shape::LowShelf => 1,
        Shape::HighShelf => 2,
    };
    Ok([gain[0], gain[1], hz[0], hz[1], q[0], q[1], shape])
}

pub(crate) fn decode_band(data: &[u8]) -> Result<Band, Error> {
    let [a, b, c, d, e, f, shape] = data else {
        return Err(Error::InvalidReply);
    };
    Ok(Band {
        gain: i16::from_be_bytes([*a, *b]),
        hz: u16::from_be_bytes([*c, *d]) as u32,
        q: u16::from_be_bytes([*e, *f]),
        shape: match shape {
            0 => Shape::Peak,
            1 => Shape::LowShelf,
            2 => Shape::HighShelf,
            _ => return Err(Error::InvalidReply),
        },
    })
}

pub(crate) fn request(field: Field, write: Option<Value>) -> Result<Vec<u8>, Error> {
    let cmd = command(field, write.is_some())?;
    let mut packet = vec![0x00, 0x1d, 0xcc, cmd[0], cmd[1], cmd[2]];
    if let Field::Band(index) = field {
        packet.extend_from_slice(&[index, index]);
    }
    if let Some(value) = write {
        match (field, value) {
            (Field::Band(_), Value::Band(band)) => packet.extend_from_slice(&encode_band(band)?),
            (Field::Preamp, Value::Number(v)) if (-120..=120).contains(&v) => {
                packet.extend_from_slice(&(v as i16).to_be_bytes())
            }
            (Field::Eq, Value::Flag(v)) => packet.push(u8::from(v)),
            (Field::Preset, Value::Number(v))
                if (0..=6).contains(&v) || (0xa0..=0xa9).contains(&v) || v == 0xf0 =>
            {
                packet.push(v as u8)
            }
            (Field::Volume, Value::Number(v)) if (0..=120).contains(&v) => packet.push(v as u8),
            (Field::Gain, Value::Number(v)) if (0..=1).contains(&v) => packet.push(v as u8),
            (Field::Filter, Value::Number(v)) if (0..=7).contains(&v) => packet.push(v as u8),
            (Field::Balance, Value::Number(v)) if (-12..=12).contains(&v) => {
                packet.extend_from_slice(&[u8::from(v >= 0), v.unsigned_abs() as u8])
            }
            _ => return Err(Error::InvalidValue),
        }
    }
    Ok(packet)
}

pub(crate) fn response(
    field: Field,
    write: Option<Value>,
    packet: &[u8],
) -> Result<Option<Value>, Error> {
    let expected = command(field, write.is_some())?;
    if packet.len() < 3 || packet[..2] != [0, 0x1d] || packet[2] != 0xcd {
        return Ok(None);
    }
    if packet.len() < 6 {
        return Err(Error::InvalidReply);
    }
    let actual = [packet[3] & 0x7f, packet[4], packet[5]];
    if actual != expected {
        return Ok(None);
    }
    if packet[3] & 0x80 != 0 {
        return Err(Error::Rejected);
    }
    let data = &packet[6..];
    if let Some(value) = write {
        return Ok(Some(value));
    }
    let value = match field {
        Field::Input => return Err(Error::Unsupported),
        Field::Band(index) => {
            if data.len() < 2 {
                return Err(Error::InvalidReply);
            }
            if data[0] != index || data[1] != index {
                return Ok(None);
            }
            Value::Band(decode_band(&data[2..])?)
        }
        Field::Firmware => match data {
            [major, minor] => Value::Firmware(*major, *minor),
            _ => return Err(Error::InvalidReply),
        },
        Field::Preamp => match data {
            [a, b] => Value::Number(i16::from_be_bytes([*a, *b]) as i32),
            _ => return Err(Error::InvalidReply),
        },
        Field::Eq => match data {
            [0] => Value::Flag(false),
            [1] => Value::Flag(true),
            _ => return Err(Error::InvalidReply),
        },
        Field::Balance => match data {
            [direction @ 0..=1, magnitude @ 0..=12] => Value::Number(if *direction == 0 {
                -i32::from(*magnitude)
            } else {
                i32::from(*magnitude)
            }),
            _ => return Err(Error::InvalidReply),
        },
        Field::Battery => match data {
            [v @ 0..=100] => Value::Number(i32::from(*v)),
            _ => return Err(Error::InvalidReply),
        },
        Field::Preset | Field::Volume | Field::Gain | Field::Filter | Field::Codec => match data {
            [v] => Value::Number(i32::from(*v)),
            _ => return Err(Error::InvalidReply),
        },
    };
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_and_band_roundtrip() {
        let band = Band {
            hz: 200,
            gain: -73,
            q: 80,
            shape: Shape::HighShelf,
        };
        assert_eq!(
            request(Field::Band(3), Some(Value::Band(band))).unwrap(),
            [
                0, 0x1d, 0xcc, 0x13, 0x0d, 1, 3, 3, 0xff, 0xb7, 0, 200, 0, 80, 2
            ]
        );
        assert_eq!(
            response(
                Field::Band(3),
                None,
                &[
                    0, 0x1d, 0xcd, 3, 0x0d, 1, 3, 3, 0xff, 0xb7, 0, 200, 0, 80, 2
                ]
            ),
            Ok(Some(Value::Band(band)))
        );
        assert_eq!(
            response(
                Field::Band(2),
                None,
                &[
                    0, 0x1d, 0xcd, 3, 0x0d, 1, 3, 3, 0xff, 0xb7, 0, 200, 0, 80, 2
                ]
            ),
            Ok(None)
        );
    }

    #[test]
    fn events_rejection_and_malformed_are_distinct() {
        assert_eq!(
            response(Field::Preset, None, &[0, 0x1d, 0xce, 3, 4, 1, 2]),
            Ok(None)
        );
        assert_eq!(
            response(Field::Preset, None, &[0, 0x1d, 0xcd, 0x83, 4, 1]),
            Err(Error::Rejected)
        );
        assert_eq!(
            response(Field::Firmware, None, &[0, 0x1d, 0xcd, 0, 2, 1, 1]),
            Err(Error::InvalidReply)
        );
        assert_eq!(
            response(Field::Firmware, None, &[0, 0x1d, 0xcd, 0, 2, 1, 1, 0x1c]),
            Ok(Some(Value::Firmware(1, 28)))
        );
    }

    #[test]
    fn invalid_writes_and_wrong_ack_do_not_succeed() {
        assert_eq!(request(Field::Band(10), None), Err(Error::InvalidValue));
        assert_eq!(
            request(Field::Balance, Some(Value::Number(-13))),
            Err(Error::InvalidValue)
        );
        assert_eq!(
            request(Field::Battery, Some(Value::Number(1))),
            Err(Error::Unsupported)
        );
        let value = Value::Number(-12);
        assert_eq!(
            request(Field::Balance, Some(value)).unwrap(),
            [0, 0x1d, 0xcc, 0x12, 6, 1, 0, 12]
        );
        assert_eq!(
            response(Field::Balance, Some(value), &[0, 0x1d, 0xcd, 0x12, 1, 1]),
            Ok(None)
        );
        assert_eq!(
            response(Field::Balance, Some(value), &[0, 0x1d, 0xcd, 0x12, 6, 1]),
            Ok(Some(value))
        );
        assert_eq!(
            decode_band(&[0, 0, 0, 20, 0, 25, 3]),
            Err(Error::InvalidReply)
        );
    }
}
