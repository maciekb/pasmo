//! Device operations independent of the desktop event loop.
use serde::{Deserialize, Serialize};

mod ble;
mod classic;
mod gaia;
mod k17;
pub mod peq;
pub mod profiles;
pub mod session;
mod usb;

/// Enumerate one transport only. In particular, USB never requests Bluetooth access.
pub async fn scan(route: Route) -> Result<Vec<Endpoint>, Error> {
    match route {
        Route::Usb => usb::scan().await,
        Route::Ble => ble::scan().await,
        Route::Classic => classic::scan().await,
        Route::Serial => k17::scan().await,
        Route::Lan => Err(Error::Unsupported),
    }
}

impl Endpoint {
    async fn open(&self) -> Result<Box<dyn Link>, Error> {
        match self.route {
            Route::Usb => usb::open(self, usb::VersionSource::Hid).await,
            Route::Ble => ble::open(self).await,
            Route::Classic => classic::open(self).await,
            Route::Serial | Route::Lan => k17::open(self).await,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Model {
    Btr17,
    Btr15,
    Btr13,
    Btr7,
    Eh11,
    K17,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Route {
    Usb,
    Ble,
    Classic,
    Serial,
    Lan,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Endpoint {
    /// A transport locator, not necessarily a permanent device identity.
    pub id: String,
    pub name: String,
    pub model: Model,
    pub route: Route,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Field {
    Preset,
    Eq,
    Firmware,
    Preamp,
    Band(u8),
    Volume,
    Gain,
    Balance,
    Filter,
    Battery,
    Codec,
    Input,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Shape {
    Peak,
    LowShelf,
    HighShelf,
    BandPass,
    LowPass,
    HighPass,
    AllPass,
}

impl Shape {
    pub const fn code(self) -> u8 {
        match self {
            Self::Peak => 0,
            Self::LowShelf => 1,
            Self::HighShelf => 2,
            Self::BandPass => 3,
            Self::LowPass => 4,
            Self::HighPass => 5,
            Self::AllPass => 6,
        }
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::Peak,
            1 => Self::LowShelf,
            2 => Self::HighShelf,
            3 => Self::BandPass,
            4 => Self::LowPass,
            5 => Self::HighPass,
            6 => Self::AllPass,
            _ => return None,
        })
    }

    pub const fn uses_gain(self) -> bool {
        matches!(self, Self::Peak | Self::LowShelf | Self::HighShelf)
    }
}

impl Model {
    pub fn supports_shape(self, shape: Shape) -> bool {
        match self {
            Self::Btr13 => true,
            _ => matches!(shape, Shape::Peak | Shape::LowShelf | Shape::HighShelf),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Value {
    Number(i32),
    Flag(bool),
    Band(Band),
    Firmware(u8, u8),
    FirmwareVersion(u8, u8, Option<u8>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Band {
    pub hz: u32,
    /// Tenths of a decibel.
    pub gain: i16,
    /// Hundredths of Q.
    pub q: u16,
    pub shape: Shape,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// Tenths of a decibel.
    pub preamp: i16,
    pub bands: Vec<Band>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("Unsupported operation")]
    Unsupported,
    #[error("Device disconnected")]
    Disconnected,
    #[error("Device did not respond in time")]
    Timeout,
    #[error(
        "BTR17 is not returning EQ data. If the device shows EQ OFF, select Bypass or a preset on the device and reconnect."
    )]
    EqUnavailable,
    #[error("Invalid device response")]
    InvalidReply,
    #[error("Access denied")]
    Denied,
    #[error("Bluetooth adapter unavailable")]
    NoAdapter,
    #[error("Device rejected the request")]
    Rejected,
    #[error("An operation is already in progress")]
    Busy,
    #[error("Cancelled")]
    Cancelled,
    #[error("The device or preset has changed")]
    Stale,
    #[error("Value outside the supported range")]
    InvalidValue,
    #[error("Write outcome unknown. Refresh before editing.")]
    UnknownOutcome,
    #[error("The setting changed on the device. Refresh before editing.")]
    Conflict,
    #[error("Device unavailable")]
    Unavailable,
}

// Success leaves the link usable. The diagnostic alone cannot distinguish
// a retired handle from a changed preset, or a reply from a worker timeout.
type Exchange<T> = Result<T, Failure>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Disposition {
    Keep,
    Retire,
    FirmwareDeadline(usb::FirmwareDeadline),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Failure {
    error: Error,
    link: Disposition,
}

impl Failure {
    const STALE: Self = Self {
        error: Error::Stale,
        link: Disposition::Keep,
    };

    fn from_link(error: Error, unusable: bool) -> Self {
        if unusable {
            Self::retired(error)
        } else {
            error.into()
        }
    }

    fn retired(error: Error) -> Self {
        Self {
            error,
            link: Disposition::Retire,
        }
    }
}

// Session validation and transports without a more specific disposition.
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        match error {
            Error::Timeout
            | Error::EqUnavailable
            | Error::InvalidReply
            | Error::Disconnected
            | Error::UnknownOutcome => Self::retired(error),
            _ => Self {
                error,
                link: Disposition::Keep,
            },
        }
    }
}

enum SaveFailure {
    NotSent(Failure),
    Unconfirmed,
}

/// One ordered conversation with a device. A successful send is not a readback.
#[async_trait::async_trait]
trait Link: Send {
    async fn read_exchange(&mut self, field: Field) -> Exchange<Value>;
    #[cfg(test)]
    async fn read(&mut self, field: Field) -> Result<Value, Error> {
        self.read_exchange(field)
            .await
            .map_err(|failure| failure.error)
    }
    /// Adapters that address a slot or reread it internally must use the
    /// checked target, never a new slot discovered during the transaction.
    async fn write(&mut self, field: Field, value: Value, preset: Option<i32>) -> Exchange<()>;
    /// Once transmission is possible, losing the worker is an unconfirmed save.
    async fn save(&mut self, _preset: i32) -> Result<k17::SaveAck, SaveFailure> {
        Err(SaveFailure::NotSent(Error::Unsupported.into()))
    }
    async fn retire_firmware_timeout(&mut self, _: usb::FirmwareDeadline) -> bool {
        false
    }
    async fn close(&mut self) {}
}
