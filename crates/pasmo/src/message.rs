use gpui_kit::SharedString;
use pasmo_core::{Error, Field, Route};

use crate::{Language, device::route};

/// Keep the result of an operation when switching languages, including any
/// fields confirmed before a failed profile replacement.
pub(super) enum Message {
    Text(&'static str, &'static str),
    Detail(&'static str, &'static str, String),
    InvalidName,
    NameTooLong,
    ExportTooLarge,
    ExportFailed(String),
    ProfileSaved,
    ProfileExported,
    ImportFailed(&'static str, &'static str),
    Scanning(Route),
    EmptyScan(Route),
    ScanError(Route, Error),
    Pending(Operation),
    Failed(Operation, Error, Vec<Field>),
}

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Read,
    Write,
}

impl Operation {
    fn label(self, l: Language) -> &'static str {
        match self {
            Self::Read => l.tr("Read device", "Odczyt urządzenia"),
            Self::Write => l.tr("Write and verify", "Zapis i weryfikacja"),
        }
    }
}

impl Message {
    pub(super) fn render(&self, l: Language) -> SharedString {
        match self {
            Self::Text(en, pl) => l.tr(en, pl).into(),
            Self::Detail(en, pl, detail) => format!("{}: {detail}", l.tr(en, pl)).into(),
            Self::InvalidName => l
                .tr(
                    "Enter a profile name (up to 256 bytes).",
                    "Wpisz nazwę profilu (do 256 bajtów).",
                )
                .into(),
            Self::NameTooLong => l
                .tr(
                    "Name is too long (maximum 256 bytes).",
                    "Nazwa jest za długa (maksymalnie 256 bajtów).",
                )
                .into(),
            Self::ExportTooLarge => l
                .tr(
                    "Profile is too large to export.",
                    "Profil jest za duży do eksportu.",
                )
                .into(),
            Self::ExportFailed(detail) => {
                let label = l.tr("Export failed", "Eksport nie powiódł się");
                format!("{label}: {detail}").into()
            }
            Self::ProfileSaved => l
                .tr("Profile saved locally.", "Profil zapisano lokalnie.")
                .into(),
            Self::ProfileExported => l.tr("Profile exported.", "Profil wyeksportowano.").into(),
            Self::ImportFailed(en, pl) => l.tr(en, pl).into(),
            Self::Scanning(r) => {
                format!("{} · {}…", route(*r), l.tr("Scanning", "Skanowanie")).into()
            }
            Self::EmptyScan(r) => format!(
                "{} · {}",
                route(*r),
                l.tr(
                    "No supported devices found.",
                    "Nie znaleziono obsługiwanych urządzeń."
                )
            )
            .into(),
            Self::ScanError(r, error) => format!("{} · {}", route(*r), l.error(*error)).into(),
            Self::Pending(op) => format!("{}…", op.label(l)).into(),
            Self::Failed(op, error, fields) => {
                let mut text = format!("{}: {}", op.label(l), l.error(*error));
                if !fields.is_empty() {
                    text.push_str(" · ");
                    text.push_str(l.tr("Verified: ", "Potwierdzono: "));
                    for (index, field) in fields.iter().enumerate() {
                        if index != 0 {
                            text.push_str(", ");
                        }
                        match field {
                            Field::Band(i) => {
                                use std::fmt::Write;
                                write!(text, "{} {}", l.tr("band", "pasmo"), i + 1).unwrap();
                            }
                            Field::Preamp => text.push_str(l.tr("preamp", "przedwzmacniacz")),
                            Field::Preset => text.push_str("preset"),
                            Field::Eq => text.push_str("EQ"),
                            Field::Volume => text.push_str(l.tr("volume", "głośność")),
                            Field::Gain => text.push_str(l.tr("gain", "wzmocnienie")),
                            Field::Balance => text.push_str(l.tr("balance", "balans")),
                            Field::Filter => text.push_str(l.tr("filter", "filtr")),
                            Field::Input => text.push_str(l.tr("input", "wejście")),
                            Field::Firmware | Field::Battery | Field::Codec => {
                                unreachable!("read-only field")
                            }
                        }
                    }
                }
                text.into()
            }
        }
    }
}
