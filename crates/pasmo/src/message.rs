use gpui_kit::SharedString;
use pasmo_core::{
    Error, Field, Route,
    profiles::{ControlExportError, ImportError},
};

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
    ImportFormat(ImportError),
    SourceXmlExport(ControlExportError),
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
    Save,
}

impl Operation {
    fn label(self, l: Language) -> &'static str {
        match self {
            Self::Read => l.tr("Read device", "Odczyt urządzenia"),
            Self::Write => l.tr("Write and verify", "Zapis i weryfikacja"),
            Self::Save => l.tr("Save to device", "Zapis w urządzeniu"),
        }
    }
}

impl Message {
    pub(super) fn save_result(result: Result<(), Error>) -> Self {
        match result {
            Ok(()) => Self::Text("Saved to device", "Zapisano w urządzeniu"),
            Err(error) => Self::Failed(Operation::Save, error, Vec::new()),
        }
    }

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
            Self::ImportFormat(error) => match error {
                ImportError::TooLarge => l.tr("Import failed. The file exceeds 1 MiB.", "Import nie powiódł się. Plik przekracza 1 MiB."),
                ImportError::Encoding => l.tr("Import failed. Save the file as UTF-8.", "Import nie powiódł się. Zapisz plik w UTF-8."),
                ImportError::Text(_) => l.tr("Import failed. Check the Equalizer APO preamp and filters.", "Import nie powiódł się. Sprawdź przedwzmacniacz i filtry Equalizer APO."),
                ImportError::Xml(_) => l.tr("Import failed. Check the XML structure, filter types and band indices.", "Import nie powiódł się. Sprawdź strukturę XML, typy filtrów i indeksy pasm."),
                ImportError::XmlNumber => l.tr("FiiO Control XML was not imported: a value is out of range or cannot be represented exactly.", "Nie zaimportowano XML FiiO Control: wartość jest poza zakresem lub nie da się jej zapisać dokładnie."),
                ImportError::UnknownXml => l.tr("This XML layout or version is not supported. Use FiiO Control 0.0.1 XML to import a curve.", "Ten układ lub wersja XML nie są obsługiwane. Aby zaimportować krzywą, użyj XML FiiO Control 0.0.1."),
                ImportError::Dsp => l.tr("FiiO DSP 1.0: the EQ codes have unverified units and the file has no preamp value. No curve was imported.", "FiiO DSP 1.0: jednostki kodów EQ nie są potwierdzone, a plik nie podaje wartości przedwzmacniacza. Nie zaimportowano krzywej."),
            }.into(),
            Self::SourceXmlExport(error) => match error {
                ControlExportError::Layout => l.tr("XML export failed: the applied bands no longer match the source layout.", "Eksport XML nie powiódł się: zastosowane pasma nie odpowiadają układowi źródła."),
                ControlExportError::AmbiguousField => l.tr("XML export failed: changing this value would remove source markup or a reference.", "Eksport XML nie powiódł się: zmiana tej wartości usunęłaby znacznik lub odwołanie ze źródła."),
                ControlExportError::NameTooLong => l.tr("The new XML name exceeds 256 UTF-8 bytes.", "Nowa nazwa XML przekracza 256 bajtów UTF-8."),
                ControlExportError::InvalidName => l.tr("The new name contains a character not allowed in XML.", "Nowa nazwa zawiera znak niedozwolony w XML."),
                ControlExportError::TooLarge => l.tr("The edited XML exceeds 1 MiB.", "Zmieniony plik XML przekracza 1 MiB."),
            }.into(),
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

#[test]
fn k17_save_status_requires_confirmation() {
    for result in [
        Ok(()),
        Err(Error::UnknownOutcome),
        Err(Error::Disconnected),
        Err(Error::Stale),
    ] {
        let message = Message::save_result(result);
        println!(
            "{result:?}: {} | {}",
            message.render(Language(false)),
            message.render(Language(true))
        );
        match result {
            Ok(()) => assert!(matches!(
                message,
                Message::Text("Saved to device", "Zapisano w urządzeniu")
            )),
            Err(expected) => assert!(
                matches!(message, Message::Failed(Operation::Save, error, fields) if error == expected && fields.is_empty())
            ),
        }
    }
}
