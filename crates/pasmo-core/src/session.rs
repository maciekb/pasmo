//! A session owns all I/O. No view can send a raw frame or replay an interrupted write.
use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::{
    Band, Disposition, Endpoint, Error, Exchange, Failure, Field, Link, Model, Profile, Route,
    Shape, Value,
};

static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub endpoint: Endpoint,
    pub revision: u64,
    values: HashMap<Field, Value>,
}

impl Snapshot {
    pub fn value(&self, field: Field) -> Option<Value> {
        self.values.get(&field).copied()
    }

    pub fn number(&self, field: Field) -> Option<i32> {
        match self.value(field) {
            Some(Value::Number(n)) => Some(n),
            _ => None,
        }
    }

    pub fn profile(&self) -> Option<Profile> {
        let count = if self.endpoint.model == Model::K17 {
            31
        } else {
            10
        };
        let preamp = if self.has_preamp() {
            self.number(Field::Preamp)? as i16
        } else {
            0
        };
        let bands = (0..count)
            .map(|i| match self.value(Field::Band(i)) {
                Some(Value::Band(b)) => Some(b),
                _ => None,
            })
            .collect::<Option<_>>()?;
        Some(Profile { preamp, bands })
    }

    pub fn has_preamp(&self) -> bool {
        !matches!(self.endpoint.model, Model::Eh11 | Model::K17)
    }

    pub fn presets(&self) -> &'static [i32] {
        match (self.endpoint.model, self.endpoint.route) {
            (Model::Eh11, _) => &[],
            (Model::Btr17, _) => &[
                0, 1, 2, 3, 4, 5, 6, 160, 161, 162, 163, 164, 165, 166, 167, 168, 169, 240,
            ],
            (Model::K17, Route::Serial) => {
                &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17]
            }
            (Model::K17, _) => &[
                0, 1, 2, 3, 4, 5, 6, 160, 161, 162, 163, 164, 165, 166, 167, 168, 169, 255,
            ],
            (Model::Btr15, Route::Usb) => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 240],
            (Model::Btr13, Route::Usb) => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11],
            _ => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9],
        }
    }

    pub fn custom_slot(&self, id: i32) -> Option<i32> {
        match (self.endpoint.model, self.endpoint.route, id) {
            (Model::Btr17, _, 160..=169) | (Model::K17, Route::Lan, 160..=169) => Some(id - 159),
            (Model::K17, Route::Serial, 7..=16) => Some(id - 6),
            (Model::Btr15 | Model::Btr7, Route::Classic, 4) => Some(1),
            (Model::Btr15 | Model::Btr7, Route::Classic, 8..=9) => Some(id - 6),
            (Model::Btr13, _, 7..=9) | (Model::Btr15, Route::Usb, 7..=9) => Some(id - 6),
            _ => None,
        }
    }

    pub fn editable(&self) -> bool {
        self.endpoint.model == Model::Eh11
            || self
                .number(Field::Preset)
                .and_then(|id| self.custom_slot(id))
                .is_some()
    }

    pub fn legacy_curve_requires_custom(&self) -> bool {
        self.endpoint.route == Route::Classic && self.endpoint.model != Model::Btr17
    }

    pub fn supports_shape(&self, shape: Shape) -> bool {
        self.endpoint.model.supports_shape(shape)
    }

    pub fn min_gain(&self) -> i16 {
        match (
            self.endpoint.model,
            self.endpoint.route,
            self.value(Field::Firmware),
        ) {
            (Model::K17, Route::Serial, _) => -240,
            (Model::Btr17, Route::Usb, Some(Value::Firmware(a, b))) if (a, b) >= (1, 34) => -240,
            (Model::Btr17, Route::Ble, Some(Value::Firmware(a, b))) if (a, b) >= (1, 27) => -240,
            _ => -120,
        }
    }

    fn normalize(&self, field: Field, value: Value) -> Result<Value, Error> {
        if self.value(field).is_none() {
            return Err(Error::Unavailable);
        }
        if matches!(field, Field::Band(_) | Field::Preamp) && !self.editable() {
            return Err(Error::Denied);
        }
        match (field, value) {
            (Field::Preset, Value::Number(id)) if self.presets().contains(&id) => (),
            (Field::Eq, Value::Flag(_)) if self.endpoint.model != Model::Eh11 => (),
            (Field::Band(_), Value::Band(b)) if self.endpoint.model == Model::K17 => {
                return crate::k17::normalize(self.endpoint.route, b).map(Value::Band);
            }
            (Field::Band(_), Value::Band(Band { hz, gain, q, shape }))
                if (20..=20000).contains(&hz)
                    && (self.min_gain()..=120).contains(&gain)
                    && (25..=800).contains(&q)
                    && self.supports_shape(shape) => {}
            (Field::Preamp, Value::Number(-120..=120))
            | (Field::Balance, Value::Number(-12..=12))
            | (Field::Volume, Value::Number(0..=120))
            | (Field::Gain, Value::Number(0..=1))
            | (Field::Filter, Value::Number(0..=7))
            | (Field::Input, Value::Number(1..=8)) => (),
            _ => return Err(Error::InvalidValue),
        }
        Ok(value)
    }
}

struct Connection {
    link: Box<dyn Link>,
    data: Snapshot,
}

impl Connection {
    async fn connect(endpoint: Endpoint) -> Result<Self, Error> {
        let link = endpoint.open().await?;
        let mut connection = Self {
            link,
            data: Snapshot {
                endpoint,
                revision: 0,
                values: HashMap::new(),
            },
        };
        let mut result = connection.read_bank(None).await;
        let endpoint = &connection.data.endpoint;
        if let Err(Failure {
            link: Disposition::FirmwareDeadline(deadline),
            ..
        }) = result
            && endpoint.route == Route::Usb
            && endpoint.model == Model::Btr17
            && connection.link.retire_firmware_timeout(deadline).await
        {
            // Keep only the slot for the DSP settling check across handles.
            let previous = connection.data.number(Field::Preset);
            connection.data.values.clear();
            connection.link =
                crate::usb::open(endpoint, crate::usb::VersionSource::Descriptor).await?;
            result = connection.read_bank(previous).await;
        }
        if let Err(e) = result {
            connection.link.close().await;
            return Err(e.error);
        }
        connection.bump();
        Ok(connection)
    }

    // On XMOS 1.31 both factory preset 0 and front-panel EQ OFF report 00.
    fn ambiguous_slot(&self) -> bool {
        self.data.endpoint.model == Model::Btr17
            && self.data.endpoint.route == Route::Usb
            && self.data.number(Field::Preset) == Some(0)
    }

    async fn fetch(&mut self, field: Field) -> Exchange<()> {
        match self.link.read_exchange(field).await {
            Ok(value) => {
                self.data.values.insert(field, value);
            }
            Err(
                e @ Failure {
                    error: Error::Unsupported | Error::Rejected,
                    ..
                },
            ) if self.data.legacy_curve_requires_custom() && matches!(field, Field::Band(_)) => {
                return Err(e);
            }
            Err(Failure {
                error: Error::Unsupported | Error::Rejected,
                link: Disposition::Keep,
            }) => {
                self.data.values.remove(&field);
            }
            Err(Failure {
                error: Error::Timeout,
                ..
            }) if self.ambiguous_slot()
                && matches!(field, Field::Eq | Field::Preamp | Field::Band(_)) =>
            {
                return Err(Error::EqUnavailable.into());
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }

    async fn refresh(&mut self) -> Exchange<()> {
        let previous = self.data.number(Field::Preset);
        // A bank can change halfway through the read. Keep the last complete
        // snapshot (including its revision) until the new bank is verified.
        let values = std::mem::take(&mut self.data.values);
        if let Err(error) = self.read_bank(previous).await {
            self.data.values = values;
            return Err(error);
        }
        self.bump();
        Ok(())
    }

    async fn read_bank(&mut self, previous: Option<i32>) -> Exchange<()> {
        let model = self.data.endpoint.model;
        let route = self.data.endpoint.route;
        let mut curve = true;
        if model != Model::Eh11 {
            let Value::Number(preset) = self.link.read_exchange(Field::Preset).await? else {
                return Err(Error::InvalidReply.into());
            };
            if !self.data.presets().contains(&preset) {
                return Err(Error::InvalidReply.into());
            }
            // The BTR17 publishes the new slot ID before the DSP has loaded
            // its curve. Keep controls locked while the two banks switch.
            if model == Model::Btr17 && route == Route::Usb && previous.is_some_and(|p| p != preset)
            {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            self.data
                .values
                .insert(Field::Preset, Value::Number(preset));
            curve = !matches!(
                (model, route, preset),
                (Model::K17, _, 17 | 255)
                    | (Model::Btr13 | Model::Btr15, _, 11 | 240)
                    | (Model::Btr17, Route::Classic | Route::Ble, 240)
            ) && (!self.data.legacy_curve_requires_custom() || self.data.editable());
        }
        if model != Model::K17 {
            self.fetch(Field::Eq).await?;
        }
        if route == Route::Ble || (route == Route::Usb && model == Model::Btr17) {
            self.fetch(Field::Firmware).await?;
        }
        if curve {
            if self.data.has_preamp() {
                self.fetch(Field::Preamp).await?;
            }
            for i in 0..if model == Model::K17 { 31 } else { 10 } {
                self.fetch(Field::Band(i)).await?;
                if self.data.value(Field::Band(i)).is_none() {
                    break;
                }
            }
        }
        if matches!(route, Route::Ble | Route::Classic) {
            self.fetch(Field::Battery).await?;
            if model != Model::Eh11 {
                for field in [Field::Codec, Field::Volume, Field::Balance] {
                    self.fetch(field).await?;
                }
                if model == Model::Btr17 {
                    self.fetch(Field::Gain).await?;
                    self.fetch(Field::Filter).await?;
                }
            }
        } else if route == Route::Lan {
            self.fetch(Field::Volume).await?;
            self.fetch(Field::Input).await?;
        }
        if curve || model == Model::Btr17 {
            self.check_preset().await?;
        }
        Ok(())
    }

    fn bump(&mut self) {
        self.data.revision = NEXT_REVISION.fetch_add(1, Ordering::Relaxed);
    }

    async fn check_preset(&mut self) -> Exchange<()> {
        if let Some(expected) = self.data.value(Field::Preset)
            && self.link.read_exchange(Field::Preset).await? != expected
        {
            return Err(Failure::STALE);
        }
        if self.ambiguous_slot() {
            // Validate reachability without replacing the edit's baseline.
            match self.link.read_exchange(Field::Eq).await {
                Ok(Value::Flag(_)) => (),
                Ok(_) => return Err(Error::InvalidReply.into()),
                Err(Failure {
                    error: Error::Timeout | Error::Rejected | Error::Unsupported,
                    ..
                }) => {
                    return Err(Error::EqUnavailable.into());
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    async fn change(&mut self, field: Field, requested: Value) -> Exchange<()> {
        let expected = self.data.normalize(field, requested)?;
        let previous = self.data.value(field).ok_or(Error::Unavailable)?;
        self.check_preset().await?;
        if field != Field::Preset && self.link.read_exchange(field).await? != previous {
            return Err(Error::Conflict.into());
        }
        if matches!(field, Field::Band(_) | Field::Preamp) && self.data.endpoint.model != Model::K17
        {
            self.check_preset().await?;
        }
        if previous == expected {
            return Ok(());
        }
        match self
            .link
            .write(field, requested, self.data.number(Field::Preset))
            .await
        {
            Ok(()) => (),
            Err(
                e @ (Error::Rejected
                | Error::InvalidValue
                | Error::Denied
                | Error::Unsupported
                | Error::Stale),
            ) => return Err(e.into()),
            Err(_) => return Err(Error::UnknownOutcome.into()),
        }
        let actual = self
            .link
            .read_exchange(field)
            .await
            .map_err(|_| Error::UnknownOutcome)?;
        if actual != expected {
            return Err(Error::Conflict.into());
        }
        if field == Field::Preset {
            self.refresh().await.map_err(|_| Error::UnknownOutcome)?;
            if self.data.value(field) != Some(expected) {
                return Err(Error::Conflict.into());
            }
        } else {
            self.check_preset()
                .await
                .map_err(|_| Error::UnknownOutcome)?;
            self.data.values.insert(field, actual);
            self.bump();
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum Command {
    Connect(Endpoint),
    Disconnect,
    Refresh,
    Probe,
    /// User explicitly confirmed these two open routes belong to the same unit.
    Pair(Endpoint),
    Unpair,
    Switch,
    Set {
        revision: u64,
        field: Field,
        value: Value,
    },
    Replace {
        revision: u64,
        profile: Profile,
    },
    Save {
        revision: u64,
    },
}

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub active: Option<Snapshot>,
    pub paired: Option<Snapshot>,
    pub blocked: bool,
}

#[derive(Default)]
pub struct Session {
    active: Option<Connection>,
    paired: Option<Connection>,
    blocked: bool,
    settling: bool,
    verified: Vec<Field>,
}

impl Session {
    #[cfg(test)]
    pub(crate) fn with_test_link(endpoint: Endpoint, link: Box<dyn Link>) -> Self {
        Self {
            active: Some(Connection {
                link,
                data: Snapshot {
                    endpoint,
                    revision: 0,
                    values: HashMap::new(),
                },
            }),
            ..Self::default()
        }
    }

    pub fn state(&self) -> State {
        State {
            active: self.active.as_ref().map(|c| c.data.clone()),
            paired: self.paired.as_ref().map(|c| c.data.clone()),
            blocked: self.blocked || self.settling || self.mismatch(),
        }
    }

    /// Only a moving preset may recover automatically, never a failed write.
    pub fn can_probe(&self) -> bool {
        self.active.is_some() && !self.blocked && (self.settling || !self.mismatch())
    }

    fn mismatch(&self) -> bool {
        matches!((&self.active, &self.paired), (Some(a), Some(b)) if a.data.value(Field::Preset) != b.data.value(Field::Preset))
    }

    pub fn verified(&self) -> &[Field] {
        &self.verified
    }

    async fn unlink(&mut self) {
        if let Some(mut other) = self.paired.take() {
            other.link.close().await;
        }
    }

    async fn disconnect(&mut self) {
        self.unlink().await;
        if let Some(mut active) = self.active.take() {
            active.link.close().await;
        }
        self.blocked = false;
        self.settling = false;
    }

    pub async fn execute(&mut self, command: Command) -> Result<(), Error> {
        self.verified.clear();
        let command = match command {
            Command::Connect(endpoint) => {
                self.disconnect().await;
                self.active = Some(Connection::connect(endpoint).await?);
                return Ok(());
            }
            Command::Disconnect => {
                self.disconnect().await;
                return Ok(());
            }
            Command::Unpair => {
                self.unlink().await;
                return Ok(());
            }
            Command::Pair(endpoint) => {
                let a = self.active.as_ref().ok_or(Error::Disconnected)?;
                if self.paired.is_some()
                    || a.data.endpoint.model != Model::Btr17
                    || endpoint.model != Model::Btr17
                    || !matches!(
                        (a.data.endpoint.route, endpoint.route),
                        (Route::Usb, Route::Ble) | (Route::Ble, Route::Usb)
                    )
                {
                    return Err(Error::Unsupported);
                }
                self.paired = Some(Connection::connect(endpoint).await?);
                Command::Refresh
            }
            Command::Switch => {
                if self.paired.is_none() {
                    return Err(Error::Unavailable);
                }
                std::mem::swap(&mut self.active, &mut self.paired);
                Command::Refresh
            }
            other => other,
        };
        let writing = matches!(
            command,
            Command::Set { .. } | Command::Replace { .. } | Command::Save { .. }
        );
        if writing && (self.blocked || self.settling || self.mismatch()) {
            return Err(Error::Conflict);
        }
        let result = match command {
            Command::Probe if !self.can_probe() => return Err(Error::Conflict),
            Command::Probe | Command::Refresh => {
                let probe = matches!(command, Command::Probe) && !self.settling;
                let mut result = self.read_routes(probe).await;
                if result == Err(Failure::STALE)
                    && self
                        .active
                        .as_ref()
                        .is_some_and(|c| c.data.endpoint.model == Model::Btr17)
                {
                    // The front panel moved during a read. Give it one settling
                    // interval, then defer further motion to the next idle probe.
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    result = self.read_routes(false).await;
                    if result == Err(Failure::STALE) && !self.blocked {
                        self.settling = true;
                        return result.map_err(|failure| failure.error);
                    }
                }
                self.settling = false;
                result
            }
            _ => self.run(command).await,
        };
        if let Err(Failure { error, link }) = result {
            if link != Disposition::Keep {
                if let Some(mut active) = self.active.take() {
                    active.link.close().await;
                }
                // A linked fallback can be read, but never receives a replay.
                self.active = self.paired.take();
            }
            if !self.verified.is_empty()
                || !writing
                || !matches!(
                    error,
                    Error::InvalidValue | Error::Unsupported | Error::Denied | Error::Rejected
                )
            {
                self.blocked = true;
            }
        }
        result.map_err(|failure| failure.error)
    }

    async fn read_routes(&mut self, probe: bool) -> Exchange<()> {
        let active = self.active.as_mut().ok_or(Error::Disconnected)?;
        if probe {
            if active.data.endpoint.model == Model::Eh11 {
                return active.fetch(Field::Battery).await;
            }
            let changed = match active.check_preset().await {
                Ok(()) => false,
                Err(Failure::STALE) => true,
                Err(error) => return Err(error),
            };
            if !changed {
                let Some(peer) = &mut self.paired else {
                    return Ok(());
                };
                match peer.check_preset().await {
                    Ok(()) => return Ok(()),
                    Err(Failure::STALE) => (),
                    Err(_) => {
                        self.unlink().await;
                        return Err(Error::Conflict.into());
                    }
                }
            }
        }

        active.refresh().await?;
        if let Some(peer) = &mut self.paired {
            match peer.refresh().await {
                Ok(()) => (),
                Err(Failure::STALE) => return Err(Failure::STALE),
                Err(_) => {
                    self.unlink().await;
                    return Err(Error::Conflict.into());
                }
            }
            // The first bank may have changed while reading the second.
            active.check_preset().await?;
            if self.mismatch() {
                return Err(Error::Conflict.into());
            }
        }
        self.blocked = false;
        Ok(())
    }

    async fn peer_conflict(&mut self, failure: Failure) -> Failure {
        // A changed preset is recoverable on the same link, a fenced USB handle is not.
        if failure.link != Disposition::Keep
            && self
                .paired
                .as_ref()
                .is_some_and(|p| p.data.endpoint.route == Route::Usb)
        {
            self.unlink().await;
        }
        Error::Conflict.into()
    }

    async fn run(&mut self, command: Command) -> Exchange<()> {
        let active = self.active.as_mut().ok_or(Error::Disconnected)?;
        let (revision, changes) = match command {
            Command::Save { revision } => {
                if revision != active.data.revision {
                    return Err(Failure::STALE);
                }
                if active.data.endpoint.model != Model::K17
                    || active.data.endpoint.route != Route::Serial
                {
                    return Err(Error::Unsupported.into());
                }
                let Some(Value::Number(preset)) = active.data.value(Field::Preset) else {
                    return Err(Error::Unavailable.into());
                };
                if !(7..=0x10).contains(&preset) || !active.data.editable() {
                    return Err(Error::Denied.into());
                }
                active.check_preset().await?;
                // Only the transport knows whether a save byte could have been sent.
                return match active.link.save(preset).await {
                    Ok(_ack) => Ok(()),
                    Err(crate::SaveFailure::NotSent(failure)) => Err(failure),
                    Err(crate::SaveFailure::Unconfirmed) => {
                        Err(Failure::retired(Error::UnknownOutcome))
                    }
                };
            }
            Command::Set {
                revision,
                field,
                value,
            } => (revision, vec![(field, value)]),
            Command::Replace { revision, profile } => {
                if active.data.endpoint.model != Model::Btr17 || profile.bands.len() != 10 {
                    return Err(Error::InvalidValue.into());
                }
                let changes =
                    std::iter::once((Field::Preamp, Value::Number(profile.preamp.into())))
                        .chain(
                            profile
                                .bands
                                .into_iter()
                                .enumerate()
                                .map(|(i, b)| (Field::Band(i as u8), Value::Band(b))),
                        )
                        .collect();
                (revision, changes)
            }
            _ => unreachable!("connection commands are handled before I/O"),
        };
        if revision != active.data.revision {
            return Err(Failure::STALE);
        }
        // Validate the entire profile before the first irreversible change.
        for &(field, value) in &changes {
            active.data.normalize(field, value)?;
        }
        for (field, value) in changes {
            if let Some(peer) = &mut self.paired
                && let Err(error) = peer.check_preset().await
            {
                return Err(self.peer_conflict(error).await);
            }
            active.change(field, value).await?;
            self.verified.push(field);
        }
        if let Some(peer) = &mut self.paired {
            if let Err(error) = peer.refresh().await {
                return Err(self.peer_conflict(error).await);
            }
            if peer.data.value(Field::Preset) != active.data.value(Field::Preset) {
                return Err(Error::Conflict.into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests;
