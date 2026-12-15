use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use directories::ProjectDirs;
use gpui_kit::component::{
    button::*,
    input::{Input, InputEvent, InputState},
    *,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pasmo_core::{
    Profile,
    profiles::{self, ControlDocument, Entry, Source},
};
use serde::{Deserialize, Serialize};

use crate::{Language, Message, choice, focus_row, numeric, status_text};

const MAX_FILE: u64 = profiles::MAX_FILE as u64;
const MAX_LIBRARY: u64 = 8 * 1024 * 1024;
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct SavedProfile {
    name: String,
    profile: Profile,
}

fn needs_load_confirmation(
    has_draft: bool,
    current: &Profile,
    preview: &Profile,
    saved: &[SavedProfile],
) -> bool {
    has_draft
        || (current != preview
            && !saved.iter().any(|item| item.profile == *current)
            && *current != Profile::flat())
}

fn library_path() -> anyhow::Result<PathBuf> {
    Ok(ProjectDirs::from("com", "maciekb", "pasmo")
        .ok_or_else(|| anyhow::anyhow!("Configuration directory unavailable"))?
        .config_dir()
        .join("library.json"))
}

fn read_through_limit(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read_bounded(path: &Path, limit: u64) -> anyhow::Result<Vec<u8>> {
    let bytes = read_through_limit(path, limit)?;
    anyhow::ensure!(bytes.len() as u64 <= limit, "File is too large");
    Ok(bytes)
}

fn load_library() -> anyhow::Result<Vec<SavedProfile>> {
    let path = library_path()?;
    match read_bounded(&path, MAX_LIBRARY) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(Vec::new())
        }
        Err(error) => Err(error),
    }
}

fn save_library(items: &[SavedProfile]) -> anyhow::Result<()> {
    let path = library_path()?;
    let data = serde_json::to_vec(items)?;
    anyhow::ensure!(data.len() as u64 <= MAX_LIBRARY, "Library is too large");
    let dir = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Configuration directory unavailable"))?;
    fs::create_dir_all(dir)?;
    let (temp, mut file) = loop {
        let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(".library-{}-{id}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => break (temp, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let result = (|| -> anyhow::Result<()> {
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, &path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub(crate) struct Replace {
    pub stamp: u64,
    pub profile: Profile,
    pub control: Option<Arc<ControlDocument>>,
}

#[derive(Clone, Copy)]
pub(super) enum FileCommand {
    Import,
    ExportText,
    ExportXml,
}

struct Preview {
    profile: Profile,
    result: Option<usize>,
    local: Option<usize>,
    file: Option<String>,
    control: Option<Arc<ControlDocument>>,
    reveal: bool,
}

impl Preview {
    fn after_delete(mut self, removed: usize) -> Option<Self> {
        if let Some(index) = self.local {
            if index == removed {
                return None;
            }
            if index > removed {
                self.local = Some(index - 1);
            }
        }
        Some(self)
    }
}

#[derive(Debug, PartialEq)]
enum LocalChange {
    Saved,
    Deleted(usize),
}

enum PendingLocal {
    Delete { index: usize, item: SavedProfile },
    Overwrite { old: SavedProfile, profile: Profile },
}

impl PendingLocal {
    fn apply(
        self,
        items: &mut Vec<SavedProfile>,
        name: &str,
        source: Option<&Profile>,
    ) -> Option<LocalChange> {
        match self {
            Self::Delete { index, item } => {
                if items.get(index) != Some(&item) {
                    return None;
                }
                items.remove(index);
                Some(LocalChange::Deleted(index))
            }
            Self::Overwrite { old, profile } => {
                if name.trim() != old.name || source != Some(&profile) {
                    return None;
                }
                let item = items.iter_mut().find(|item| **item == old)?;
                item.profile = profile;
                Some(LocalChange::Saved)
            }
        }
    }
}

pub(crate) struct Library {
    runtime: tokio::runtime::Handle,
    language: Language,
    target: Option<(u64, Profile)>,
    target_control: Option<Arc<ControlDocument>>,
    xml_name: Option<Entity<InputState>>,
    hardware: bool,
    writable: bool,
    name: Entity<InputState>,
    reveal_name: bool,
    query: Entity<InputState>,
    items: Vec<SavedProfile>,
    preview: Option<Preview>,
    has_offline_draft: bool,
    confirm: bool,
    pending_local: Option<PendingLocal>,
    source: Source,
    page: u32,
    results: Vec<Entry>,
    catalog_message: Option<Message>,
    busy: bool,
    generation: u64,
    message: Option<Message>,
    library_ok: bool,
}

impl EventEmitter<Replace> for Library {}

impl Library {
    pub(crate) fn new(
        runtime: tokio::runtime::Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let loaded = load_library();
        let library_ok = loaded.is_ok();
        let name = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe(&name, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                if matches!(
                    this.message,
                    Some(Message::InvalidName | Message::NameTooLong | Message::ProfileSaved)
                ) {
                    this.message = None;
                }
                this.pending_local = None;
                cx.notify();
            }
        })
        .detach();
        Self {
            runtime,
            language: Language(false),
            target: None,
            target_control: None,
            xml_name: None,
            hardware: false,
            writable: false,
            name,
            reveal_name: false,
            query: cx.new(|cx| InputState::new(window, cx)),
            items: loaded.unwrap_or_default(),
            preview: None,
            has_offline_draft: false,
            confirm: false,
            pending_local: None,
            source: Source::AutoEq,
            page: 1,
            results: Vec::new(),
            catalog_message: None,
            busy: false,
            generation: 0,
            message: None,
            library_ok,
        }
    }

    // Editing and previewing are separate pages. Never reuse consent after
    // leaving Profiles, even when only the editor's raw text changed.
    pub(super) fn enter(&mut self, has_offline_draft: bool, cx: &mut Context<Self>) {
        self.has_offline_draft = has_offline_draft;
        self.confirm = false;
        cx.notify();
    }

    pub(crate) fn configure(
        &mut self,
        language: Language,
        target: Option<(u64, Profile)>,
        control: Option<Arc<ControlDocument>>,
        hardware: bool,
        writable: bool,
        cx: &mut Context<Self>,
    ) {
        let same_control = match (&self.target_control, &control) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        let target_changed = self.target != target || !same_control || self.hardware != hardware;
        // A scan changes writability without reloading the editor or its raw text.
        if target_changed {
            self.has_offline_draft = false;
        }
        if target_changed || self.writable != writable {
            let keep_name = self.preview.is_none() && control.is_some() && same_control;
            let name = if keep_name {
                self.xml_name.take()
            } else {
                None
            };
            self.clear_preview();
            self.xml_name = name;
            self.generation = self.generation.wrapping_add(1);
            self.busy = false;
        } else if self.language == language {
            return;
        }
        self.language = language;
        self.target = target;
        self.target_control = control;
        self.hardware = hardware;
        self.writable = writable;
        cx.notify();
    }

    pub(super) fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        if self.confirm || self.pending_local.is_some() {
            self.confirm = false;
            self.pending_local = None;
        } else if self.preview.is_some() {
            self.clear_preview();
        } else {
            return false;
        }
        cx.notify();
        true
    }

    fn clear_source_feedback(&mut self) {
        if matches!(
            self.message,
            Some(
                Message::ProfileSaved
                    | Message::ProfileExported
                    | Message::ImportFailed(..)
                    | Message::ImportFormat(..)
                    | Message::SourceXmlExport(..)
            )
        ) {
            self.message = None;
        }
    }

    pub(super) fn clear_preview(&mut self) {
        self.xml_name = None;
        self.preview = None;
        self.confirm = false;
        self.pending_local = None;
        self.clear_source_feedback();
    }

    fn show_preview(&mut self, profile: Profile, result: Option<usize>, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        self.busy = false;
        self.xml_name = None;
        self.preview = Some(Preview {
            profile,
            result,
            local: None,
            file: None,
            control: None,
            reveal: true,
        });
        self.catalog_message = None;
        self.confirm = false;
        self.pending_local = None;
        self.clear_source_feedback();
        cx.notify();
    }

    fn clear_results(&mut self) {
        if self.preview.as_ref().is_some_and(|p| p.result.is_some()) {
            self.clear_preview();
        }
        self.confirm = false;
        self.catalog_message = None;
        self.results.clear();
    }

    pub(super) fn export_source_label(&self) -> Option<&'static str> {
        let l = self.language;
        if self.preview.is_some() {
            Some(l.tr("Preview", "Podgląd"))
        } else if self.target.is_none() {
            None
        } else if self.hardware {
            Some(l.tr("Confirmed settings", "Potwierdzone ustawienia"))
        } else {
            Some(l.tr("Applied settings", "Zastosowane ustawienia"))
        }
    }

    pub(super) fn control_source(&self) -> Option<&ControlDocument> {
        match &self.preview {
            Some(preview) => preview.control.as_deref(),
            None => self.target_control.as_deref(),
        }
    }

    fn is_file_message(message: &Message) -> bool {
        matches!(
            message,
            Message::ImportFailed(..)
                | Message::ImportFormat(..)
                | Message::SourceXmlExport(..)
                | Message::ProfileExported
                | Message::ExportTooLarge
                | Message::ExportFailed(_)
                | Message::NameTooLong
                | Message::InvalidName
        )
    }

    pub(super) fn file_status(&self, cx: &App) -> Option<Stateful<Div>> {
        let message = self.message.as_ref().filter(|m| Self::is_file_message(m))?;
        let l = self.language;
        let mut text = message.render(l);
        let failed = !matches!(message, Message::ProfileExported);
        if matches!(
            message,
            Message::ImportFailed(..) | Message::ImportFormat(..)
        ) && let Some(preview) = &self.preview
        {
            let active = preview
                .file
                .as_deref()
                .or_else(|| preview.local.map(|i| self.items[i].name.as_str()))
                .or_else(|| preview.result.map(|i| self.results[i].name.as_str()));
            if let Some(name) = active {
                let label = l.tr("Still previewing", "Nadal aktywny podgląd");
                text = format!("{text} {label}: {name}").into();
            }
        }
        Some(status_text("library-message", text).when(failed, |row| {
            row.w_full().min_w_0().text_color(cx.theme().danger)
        }))
    }

    fn export_profile(&self) -> Option<&Profile> {
        self.preview
            .as_ref()
            .map(|p| &p.profile)
            .or_else(|| self.target.as_ref().map(|(_, p)| p))
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() || name.len() > 256 {
            self.reveal_name = true;
            self.message = Some(Message::InvalidName);
            cx.notify();
            return;
        }
        let Some(profile) = self.export_profile() else {
            return;
        };
        if !self.library_ok {
            return;
        }
        if let Some(old) = self.items.iter().find(|p| p.name == name)
            && old.profile != *profile
        {
            self.pending_local = Some(PendingLocal::Overwrite {
                old: old.clone(),
                profile: profile.clone(),
            });
            self.confirm = false;
            self.message = None;
            cx.notify();
            return;
        }
        let mut items = self.items.clone();
        if !items.iter().any(|p| p.name == name) {
            items.push(SavedProfile {
                name,
                profile: profile.clone(),
            });
        }
        self.pending_local = None;
        self.persist(items, LocalChange::Saved, cx);
    }

    fn persist(&mut self, items: Vec<SavedProfile>, change: LocalChange, cx: &mut Context<Self>) {
        if !matches!(load_library(), Ok(current) if current == self.items) {
            self.message = Some(Message::Text(
                "The local library changed or could not be read. Restart before saving or deleting.",
                "Biblioteka lokalna zmieniła się lub nie można jej odczytać. Uruchom aplikację ponownie przed zapisem lub usunięciem.",
            ));
            self.library_ok = false;
            self.confirm = false;
            cx.notify();
            return;
        }
        self.message = Some(match save_library(&items) {
            Ok(()) => {
                self.items = items;
                if let LocalChange::Deleted(index) = change {
                    self.preview = self.preview.take().and_then(|p| p.after_delete(index));
                    if self.preview.is_none() {
                        self.confirm = false;
                    }
                    Message::Text("Profile deleted.", "Profil usunięto.")
                } else {
                    Message::ProfileSaved
                }
            }
            Err(e) if matches!(change, LocalChange::Deleted(_)) => {
                Message::Detail("Delete failed", "Usuwanie nie powiodło się", e.to_string())
            }
            Err(e) => Message::Detail("Save failed", "Zapis nie powiódł się", e.to_string()),
        });
        cx.notify();
    }

    fn confirm_local(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_local.take() else {
            return;
        };
        let mut items = self.items.clone();
        let Some(change) = pending.apply(
            &mut items,
            &self.name.read(cx).value(),
            self.export_profile(),
        ) else {
            cx.notify();
            return;
        };
        self.persist(items, change, cx);
    }

    fn search(&mut self, page: u32, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value().to_string();
        let source = self.source;
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.clear_results();
        self.busy = true;
        let task = self
            .runtime
            .spawn(async move { profiles::search(source, &query, page).await });
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .map_err(anyhow::Error::from)
                .and_then(|result| result);
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.busy = false;
                match result {
                    Ok(entries) => {
                        if entries.is_empty() {
                            this.catalog_message = Some(if page > 1 {
                                Message::Text("No more results.", "Nie ma więcej wyników.")
                            } else {
                                Message::Text(
                                    "No results. Try a different search.",
                                    "Brak wyników. Zmień wyszukiwaną frazę.",
                                )
                            });
                        }
                        this.results = entries;
                        this.page = page;
                    }
                    Err(e) => {
                        this.catalog_message = Some(Message::Detail(
                            "Search failed",
                            "Wyszukiwanie nie powiodło się",
                            e.to_string(),
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn fetch(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.results.get(index) else {
            return;
        };
        let entry = entry.clone();
        self.catalog_message = None;
        self.clear_preview();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.busy = true;
        let task = self
            .runtime
            .spawn(async move { profiles::preview(&entry).await });
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .map_err(anyhow::Error::from)
                .and_then(|result| result);
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.busy = false;
                match result {
                    Ok(profile) => return this.show_preview(profile, Some(index), cx),
                    Err(e) => {
                        this.catalog_message = Some(Message::Detail(
                            "Preview failed",
                            "Podgląd nie powiódł się",
                            e.to_string(),
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn file(&mut self, command: FileCommand, cx: &mut Context<Self>) {
        match command {
            FileCommand::Import => self.import(cx),
            FileCommand::ExportText => self.export(false, None, cx),
            FileCommand::ExportXml => self.export(true, None, cx),
        }
    }

    fn import(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.busy = false;
        self.confirm = false;
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.first() {
                            match read_through_limit(path, MAX_FILE)
                                .map_err(|_| Message::ImportFailed(
                                    "Import failed. Check that the selected file is readable.",
                                    "Import nie powiódł się. Sprawdź, czy można odczytać wybrany plik.",
                                ))
                                .and_then(|bytes| profiles::import(&bytes).map_err(Message::ImportFormat))
                            {
                                Ok(imported) => {
                                    this.message = None;
                                    this.show_preview(imported.profile, None, cx);
                                    if let Some(preview) = &mut this.preview {
                                        preview.file = path.file_name().map(|name| name.to_string_lossy().into_owned());
                                        preview.control = imported.control.map(Arc::new);
                                    }
                                }
                                Err(message) => this.message = Some(message),
                            }
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(_)) | Err(_) => {
                        this.message = Some(Message::ImportFailed(
                            "Import failed. Reopen the file picker and choose a profile.",
                            "Import nie powiódł się. Otwórz ponownie okno wyboru pliku i wybierz profil.",
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn export(&mut self, xml: bool, rename: Option<&str>, cx: &mut Context<Self>) {
        let Some(profile) = self.export_profile() else {
            return;
        };
        let data = if xml && let Some(control) = self.control_source() {
            match control.export(profile, rename) {
                Ok(data) => data,
                Err(error) => {
                    self.message = Some(Message::SourceXmlExport(error));
                    cx.notify();
                    return;
                }
            }
        } else if xml {
            let name = self.name.read(cx).value();
            if name.len() > 256 {
                self.message = Some(Message::NameTooLong);
                self.reveal_name = true;
                cx.notify();
                return;
            }
            if !profiles::valid_xml_text(&name) {
                self.message = Some(Message::SourceXmlExport(
                    profiles::ControlExportError::InvalidName,
                ));
                cx.notify();
                return;
            }
            profiles::xml(profile, &name).into_bytes()
        } else {
            profiles::text(profile).into_bytes()
        };
        if data.len() as u64 > MAX_FILE {
            self.message = Some(Message::ExportTooLarge);
            cx.notify();
            return;
        }
        let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let receiver = cx.prompt_for_new_path(
            &dir,
            Some(if xml {
                "profile.xml"
            } else {
                "ParametricEQ.txt"
            }),
        );
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |this, cx| {
                let error = match result {
                    Ok(Ok(Some(path))) => fs::write(path, data).err().map(|e| e.to_string()),
                    Ok(Ok(None)) => return,
                    Ok(Err(e)) => Some(e.to_string()),
                    Err(e) => Some(e.to_string()),
                };
                this.message = Some(match error {
                    Some(e) => Message::ExportFailed(e),
                    None => Message::ProfileExported,
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn xml_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let control = self.control_source()?;
        let l = self.language;
        let model = format!("FiiO Control 0.0.1 · {}", control.model());
        let name = format!("{}: {}", l.tr("XML name", "Nazwa XML"), control.name());
        let description = format!("{}: {}", l.tr("Description", "Opis"), control.description());
        let input = self
            .xml_name
            .get_or_insert_with(|| cx.new(|cx| InputState::new(window, cx)));
        let input_label = l.tr("New XML name", "Nowa nazwa XML");
        let row = h_flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(input_label)
            .child(
                Input::new(input)
                    .id("xml-rename-name")
                    .aria_label(input_label)
                    .w(px(224.)),
            )
            .child(
                Button::new("xml-rename-export")
                    .label(l.tr("Export XML with new name…", "Eksportuj XML z nową nazwą…"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(input) = &this.xml_name {
                            let name = input.read(cx).value();
                            this.export(true, Some(&name), cx);
                        }
                    })),
            );
        Some(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .child(
                    status_text("xml-model", model)
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(status_text("xml-source-name", name).truncate())
                .child(status_text("xml-description", description).truncate())
                .child(focus_row("xml-rename-row", row)),
        )
    }
}

impl Render for Library {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let l = self.language;
        let can_export = self.export_profile().is_some();
        let muted = cx.theme().muted_foreground;
        let source_xml = self.control_source().is_some();
        let xml_panel = self.xml_panel(window, cx);
        let section = |id: &'static str, label: &'static str| {
            status_text(id, label)
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
        };
        let mut name_label: SharedString = l.tr("Profile name", "Nazwa profilu").into();
        if let Some(message @ (Message::InvalidName | Message::NameTooLong)) = &self.message {
            name_label = format!("{name_label}: {}", message.render(l)).into();
        }
        let mut view = v_flex().w_full().min_w_0().gap_3().text_sm()
            .child(section("local-heading", l.tr("Local library", "Biblioteka lokalna")))
            .child(focus_row("local-tools", h_flex().flex_wrap().gap_2().items_center()
                .child(l.tr("Name", "Nazwa"))
                .child(Input::new(&self.name).id("library-name").aria_label(name_label).w(px(224.)))
                .child(Button::new("library-save").primary().label(l.tr("Save profile", "Zapisz profil"))
                    .disabled(!can_export || !self.library_ok)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))))))
            .child(status_text("library-save-source", if self.preview.is_some() {
                l.tr("Save and export source: preview. The editor draft is excluded.", "Źródło zapisu i eksportu: podgląd. Szkic edytora jest pomijany.")
            } else if self.target.is_some() && self.hardware {
                l.tr("Save and export source: confirmed settings, not the editor draft.", "Źródło zapisu i eksportu: potwierdzone ustawienia, nie szkic edytora.")
            } else if self.target.is_some() {
                l.tr("Save and export source: applied settings, not the editor draft.", "Źródło zapisu i eksportu: zastosowane ustawienia, nie szkic edytora.")
            } else {
                l.tr("Save and export source: none. Import or preview a profile first.", "Źródło zapisu i eksportu: brak. Najpierw zaimportuj profil lub otwórz podgląd.")
            }).text_color(muted))
            .child(focus_row("exchange-tools", h_flex().flex_wrap().gap_2().items_center()
                .child(Button::new("library-import").label(l.tr("Import…", "Importuj…")).on_click(cx.listener(|this, _, _, cx| this.file(FileCommand::Import, cx))))
                .child(Button::new("library-export-text").label(l.tr("Export text…", "Eksportuj tekst…")).disabled(!can_export).on_click(cx.listener(|this, _, _, cx| this.file(FileCommand::ExportText, cx))))
                .child(Button::new("library-export-xml").label(if source_xml {
                    l.tr("Export source XML…", "Eksportuj źródłowy XML…")
                } else {
                    l.tr("Export new XML…", "Eksportuj nowy XML…")
                }).disabled(!can_export).on_click(cx.listener(|this, _, _, cx| this.file(FileCommand::ExportXml, cx))))))
            .when_some(xml_panel, |view, panel| view.child(panel))
            .when_some(self.message.as_ref().filter(|m| !Self::is_file_message(m)), |view, message| {
                view.child(status_text("library-message", message.render(l))
                    .when(matches!(message, Message::Detail(..)), |row| row.text_color(cx.theme().danger)))
            })
            .when(!self.library_ok, |view| {
                view.child(status_text("library-unavailable", l.tr(
                    "Local saving and deletion are disabled to protect existing profiles.",
                    "Lokalny zapis i usuwanie wyłączono, by chronić istniejące profile.",
                )).text_color(cx.theme().danger))
            })
            .when(!self.library_ok, |view| view.child(status_text("library-recovery", l.tr(
                "Back up library.json before repairing it. You can still export profiles.",
                "Przed naprawą zrób kopię pliku library.json. Nadal możesz eksportować profile.",
            )).text_color(muted)));
        if let Some(pending @ PendingLocal::Overwrite { .. }) = &self.pending_local {
            view = view.child(self.local_confirmation(pending, cx));
        }
        if self.library_ok && self.items.is_empty() {
            view = view.child(
                status_text(
                    "library-empty",
                    l.tr("No saved profiles.", "Brak zapisanych profili."),
                )
                .text_color(muted),
            );
        }
        let selected_local = self.preview.as_ref().and_then(|p| p.local);
        for (index, item) in self.items.iter().enumerate() {
            let expanded = selected_local == Some(index);
            let action = if expanded {
                l.tr("Close preview", "Zamknij podgląd")
            } else {
                l.tr("Preview", "Podgląd")
            };
            let preview = Self::preview_button(
                ("local-preview", index),
                expanded,
                window,
                cx,
                move |this, cx| {
                    if let Some(item) = this.items.get(index) {
                        let profile = item.profile.clone();
                        this.show_preview(profile, None, cx);
                        if let Some(preview) = &mut this.preview {
                            preview.local = Some(index);
                        }
                    }
                },
            );
            let row = focus_row(
                ("local-row", index),
                h_flex()
                    .w_full()
                    .max_w(px(620.))
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(item.name.clone()))
                    .child(
                        preview
                            .label(action)
                            .accessibility_label(format!("{}: {}", action, item.name)),
                    )
                    .child(
                        Button::new(("local-delete", index))
                            .label(l.tr("Delete…", "Usuń…"))
                            .ghost()
                            .text_color(cx.theme().danger)
                            .disabled(!self.library_ok)
                            .accessibility_label(format!(
                                "{}: {}",
                                l.tr("Delete", "Usuń"),
                                item.name
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(item) = this.items.get(index) {
                                    this.pending_local = Some(PendingLocal::Delete {
                                        index,
                                        item: item.clone(),
                                    });
                                    this.confirm = false;
                                    this.message = None;
                                    cx.notify();
                                }
                            })),
                    ),
            );
            if let Some(pending @ PendingLocal::Delete { index: target, .. }) = &self.pending_local
                && *target == index
            {
                view = view.child(row).child(self.local_confirmation(pending, cx));
                if expanded {
                    view = view.child(self.preview_panel(None, cx));
                }
            } else if expanded {
                view = view.child(self.preview_panel(Some(row), cx));
            } else {
                view = view.child(row);
            }
        }
        view = view.child(section("catalog-heading", l.tr("Online catalog", "Katalog online")).border_t_1().border_color(cx.theme().border).pt_3())
            .child(status_text("catalog-privacy", l.tr("AutoEq downloads its index from GitHub and searches locally. Community sends your query to FiiO. Preview may download a profile.", "AutoEq pobiera indeks z GitHuba i szuka lokalnie. Społeczność wysyła zapytanie do FiiO. Podgląd może pobrać profil.")).text_color(muted))
            .child(focus_row("catalog-tools", h_flex().flex_wrap().gap_2().items_center()
                .children([("source-autoeq", Source::AutoEq, "AutoEq"), ("source-community", Source::Community, l.tr("Community", "Społeczność"))].into_iter().map(|(id, source, label)| {
                    let active = self.source == source;
                    choice(id, label, active, l)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.source != source {
                                this.source = source;
                                this.clear_results();
                                this.page = 1;
                                this.generation = this.generation.wrapping_add(1);
                                this.busy = false;
                                cx.notify();
                            }
                        }))
                }))
            ))
            .child(focus_row("catalog-search-tools", h_flex().flex_wrap().gap_2().items_center()
                .child(div().ml_2().child(l.tr("Query", "Fraza")))
                .child(Input::new(&self.query).id("library-query").aria_label(l.tr("Search catalog","Szukaj w katalogu")).w(px(240.)))
                .child(Button::new("library-search").label(l.tr("Search", "Szukaj")).disabled(self.busy).on_click(cx.listener(|this, _, _, cx| this.search(1, cx))))
                .child(Button::new("library-prev").label("←").accessibility_label(l.tr("Previous page", "Poprzednia strona")).disabled(self.busy || self.page <= 1).on_click(cx.listener(|this, _, _, cx| this.search(this.page - 1, cx))))
                .child(status_text("catalog-page", format!("{} {}", l.tr("Page", "Strona"), self.page)))
                .child(Button::new("library-next").label("→").accessibility_label(l.tr("Next page", "Następna strona")).disabled(self.busy || self.results.is_empty()).on_click(cx.listener(|this, _, _, cx| this.search(this.page.saturating_add(1), cx))))));
        if self.busy {
            view = view.child(status_text(
                "catalog-loading",
                l.tr("Loading…", "Ładowanie…"),
            ));
        }
        if let Some(message) = &self.catalog_message {
            view = view.child(
                status_text("catalog-message", message.render(l))
                    .when(matches!(message, Message::Detail(..)), |row| {
                        row.text_color(cx.theme().danger)
                    }),
            );
        }
        let selected = self.preview.as_ref().and_then(|p| p.result);
        for (index, entry) in self.results.iter().enumerate() {
            let title = [
                Some(entry.name.as_str()),
                entry
                    .author
                    .as_deref()
                    .filter(|author| !entry.name.ends_with(author)),
                entry.code.as_deref(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            let expanded = selected == Some(index);
            let action = if expanded {
                l.tr("Close preview", "Zamknij podgląd")
            } else {
                l.tr("Preview", "Podgląd")
            };
            let preview = format!(
                "{} {}: {title}",
                if expanded {
                    action
                } else {
                    l.tr("Preview result", "Podgląd wyniku")
                },
                index + 1
            );
            let row = focus_row(
                ("catalog-row", index),
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(title))
                    .child(
                        Self::preview_button(
                            ("online-preview", index),
                            expanded,
                            window,
                            cx,
                            move |this, cx| {
                                this.fetch(index, cx);
                            },
                        )
                        .label(action)
                        .when(expanded, |button| button.secondary())
                        .accessibility_label(preview)
                        .disabled(self.busy),
                    ),
            );
            view = if expanded {
                view.child(self.preview_panel(Some(row), cx))
            } else {
                view.child(row)
            };
        }
        if selected.is_none() && selected_local.is_none() && self.preview.is_some() {
            view = view.child(self.preview_panel(None, cx));
        }
        if let Some(preview) = &mut self.preview {
            preview.reveal = false;
        }
        if std::mem::take(&mut self.reveal_name) {
            self.name.update(cx, |input, cx| input.focus(window, cx));
            view = view.on_children_prepainted(|children, window, _| {
                if let Some(row) = children.get(1) {
                    window.request_autoscroll(row.dilate(px(4.)));
                }
            });
        }
        view
    }
}

impl Library {
    fn preview_button(
        id: (&'static str, usize),
        expanded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        open: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Button {
        let focus = window
            .use_keyed_state(id, cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        Button::new(id)
            .aria_expanded(expanded)
            .track_focus(&focus)
            .on_click(cx.listener(move |this, _, window, cx| {
                // GPUI Kit leaves mouse focus on the previous control, which may be
                // on a hidden page. Anchor Tab here, not when a download finishes.
                focus.focus(window, cx);
                if expanded {
                    this.clear_preview();
                    cx.notify();
                } else {
                    open(this, cx);
                }
            }))
    }

    fn local_confirmation(&self, pending: &PendingLocal, cx: &mut Context<Self>) -> Div {
        let l = self.language;
        let (question, name, action) = match pending {
            PendingLocal::Delete { item, .. } => (
                l.tr("Delete local profile", "Usunąć profil lokalny"),
                &item.name,
                l.tr("Confirm delete", "Potwierdź usunięcie"),
            ),
            PendingLocal::Overwrite { old, .. } => (
                l.tr("Overwrite local profile", "Zastąpić profil lokalny"),
                &old.name,
                l.tr("Confirm overwrite", "Potwierdź zastąpienie"),
            ),
        };
        let question = format!("{question} {}{name}”?", l.tr("“", "„"));
        v_flex()
            .gap_2()
            .child(status_text("local-confirm-question", question))
            .child(focus_row(
                "local-confirm-actions",
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("local-confirm")
                            .ghost()
                            .text_color(cx.theme().danger)
                            .label(action)
                            .on_click(cx.listener(|this, _, _, cx| this.confirm_local(cx))),
                    )
                    .child(
                        Button::new("local-cancel")
                            .label(l.tr("Cancel", "Anuluj"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pending_local = None;
                                cx.notify();
                            })),
                    ),
            ))
    }

    fn preview_panel(&self, result: Option<crate::FocusRow>, cx: &mut Context<Self>) -> Div {
        let l = self.language;
        let can_replace = self.target.is_some() && self.writable;
        let mut view = v_flex().gap_3().min_w_0().children(result);
        if let Some(Preview {
            profile,
            reveal,
            file,
            ..
        }) = &self.preview
        {
            if *reveal && self.confirm {
                // Keep the new warning and both choices visible at the bottom of a long preview.
                view = view.on_children_prepainted(|children, window, _| {
                    if let Some(bounds) = children
                        .into_iter()
                        .rev()
                        .take(2)
                        .reduce(|a, b| a.union(&b))
                    {
                        window.request_autoscroll(bounds.dilate(px(4.)));
                    }
                });
            } else if *reveal {
                // Keep the result, heading and first differences together when
                // opening near the bottom or collapsing an earlier result.
                let count = if file.is_some() {
                    5 + usize::from(self.has_offline_draft)
                } else {
                    4
                };
                view = view.on_children_prepainted(move |children, window, _| {
                    if let Some(bounds) =
                        children.into_iter().take(count).reduce(|a, b| a.union(&b))
                    {
                        window.request_autoscroll(bounds.dilate(px(4.)));
                    }
                });
            }
            let heading = l.tr("Preview and differences", "Podgląd i różnice");
            view = view.child(
                status_text(
                    "preview-heading",
                    match file {
                        Some(name) => SharedString::from(format!("{heading}: {name}")),
                        None => SharedString::from(heading),
                    },
                )
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .border_t_1()
                .border_color(cx.theme().border)
                .pt_3(),
            );
            if let Some(name) = file {
                let close = l.tr("Close preview", "Zamknij podgląd");
                view = view.child(focus_row(
                    "import-actions",
                    h_flex().child(
                        Button::new("close-import")
                            .label(close)
                            .accessibility_label(format!("{close}: {name}"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_preview();
                                cx.notify();
                            })),
                    ),
                ));
            }
            if let Some((_, current)) = &self.target {
                view = view.child(
                    status_text(
                        "preview-basis",
                        if self.hardware {
                            l.tr(
                                "Confirmed settings → preview",
                                "Potwierdzone ustawienia → podgląd",
                            )
                        } else {
                            l.tr(
                                "Applied settings → preview",
                                "Zastosowane ustawienia → podgląd",
                            )
                        },
                    )
                    .text_color(cx.theme().muted_foreground),
                );
                if self.has_offline_draft {
                    view = view.child(status_text("preview-draft", l.tr(
                        "The editor has unapplied changes. They are not included in this comparison.",
                        "W edytorze są niezastosowane zmiany. Porównanie ich nie obejmuje.",
                    )));
                }
                view = view.child(numeric().child(status_text(
                    "preview-preamp",
                    format!(
                        "{}: {} → {} dB",
                        l.tr("Preamp", "Przedwzmacniacz"),
                        l.decimal(format!("{:.1}", current.preamp as f32 / 10.)),
                        l.decimal(format!("{:.1}", profile.preamp as f32 / 10.))
                    ),
                )));
                for i in 0..current.bands.len().max(profile.bands.len()) {
                    let describe = |band: Option<&pasmo_core::Band>| {
                        band.map(|b| {
                            format!(
                                "{}, {} Hz, {} dB, Q {}",
                                l.filter(b.shape),
                                b.hz,
                                l.decimal(format!("{:.1}", b.gain as f32 / 10.)),
                                l.decimal(format!("{:.2}", b.q as f32 / 100.))
                            )
                        })
                        .unwrap_or_else(|| "—".into())
                    };
                    let old = current.bands.get(i);
                    let new = profile.bands.get(i);
                    if old != new {
                        view = view.child(numeric().child(status_text(
                            ("preview-band", i),
                            format!(
                                "{} {}: {} → {}",
                                l.tr("Band", "Pasmo"),
                                i + 1,
                                describe(old),
                                describe(new)
                            ),
                        )));
                    }
                }
                if current == profile {
                    view = view.child(status_text(
                        "preview-equal",
                        if self.hardware {
                            l.tr(
                                "Matches the confirmed settings.",
                                "Podgląd jest zgodny z potwierdzonymi ustawieniami.",
                            )
                        } else {
                            l.tr(
                                "Matches the applied settings.",
                                "Podgląd jest zgodny z zastosowanymi ustawieniami.",
                            )
                        },
                    ));
                }
            } else {
                view = view.child(status_text(
                    "preview-no-target",
                    l.tr(
                        "No compatible target. You can still save or export this preview.",
                        "Brak zgodnego celu. Nadal możesz zapisać lub wyeksportować podgląd.",
                    ),
                ));
                view = view.child(numeric().child(status_text(
                    "preview-summary",
                    format!(
                        "{}: {} dB; {}: {}",
                        l.tr("Preamp", "Przedwzmacniacz"),
                        l.decimal(format!("{:.1}", profile.preamp as f32 / 10.)),
                        l.tr("bands", "pasma"),
                        profile.bands.len()
                    ),
                )));
                for (i, b) in profile.bands.iter().enumerate() {
                    view = view.child(numeric().child(status_text(
                        ("preview-band", i),
                        format!(
                            "{} {}: {}, {} Hz, {} dB, Q {}",
                            l.tr("Band", "Pasmo"),
                            i + 1,
                            l.filter(b.shape),
                            b.hz,
                            l.decimal(format!("{:.1}", b.gain as f32 / 10.)),
                            l.decimal(format!("{:.2}", b.q as f32 / 100.))
                        ),
                    )));
                }
            }
            if self.target.is_some() && !self.writable {
                view = view.child(status_text(
                    "preview-read-only",
                    l.tr(
                        "The current target is read-only.",
                        "Bieżący cel jest tylko do odczytu.",
                    ),
                ));
            }
            let confirming = self.confirm;
            if confirming {
                view = view.child(status_text("replace-warning", if self.hardware {
                    l.tr("Replacing can change the hardware preset. Confirm only after reviewing the differences above.", "Zastąpienie może zmienić preset urządzenia. Potwierdź dopiero po sprawdzeniu powyższych różnic.")
                } else {
                    l.tr(
                        "Loading this profile will discard unsaved changes in the editor. Continue?",
                        "Wczytanie profilu spowoduje utratę niezapisanych zmian w edytorze. Kontynuować?",
                    )
                }));
            }
            view = view.child(focus_row(
                "replace-action",
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .when(confirming, |row| {
                        row.child(
                            // Keep keyboard focus on the safe action if Enter repeats.
                            Button::new("library-replace")
                                .label(l.tr("Cancel", "Anuluj"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm = false;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new(if confirming {
                            "confirm-replace"
                        } else {
                            "library-replace"
                        })
                        .label(if self.hardware {
                            if self.confirm {
                                l.tr(
                                    "Confirm Replace on hardware",
                                    "Potwierdź zastąpienie na urządzeniu",
                                )
                            } else {
                                l.tr("Replace hardware profile…", "Zastąp profil urządzenia…")
                            }
                        } else if confirming {
                            l.tr("Discard changes and load", "Odrzuć zmiany i wczytaj")
                        } else {
                            l.tr("Load into editor", "Wczytaj do edytora")
                        })
                        .when(confirming && !self.hardware, |button| {
                            button.ghost().text_color(cx.theme().danger)
                        })
                        .disabled(!can_replace)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.writable || this.confirm != confirming {
                                return;
                            }
                            let (Some((stamp, current)), Some(preview)) =
                                (&this.target, &mut this.preview)
                            else {
                                return;
                            };
                            if !confirming
                                && (this.hardware
                                    || needs_load_confirmation(
                                        this.has_offline_draft,
                                        current,
                                        &preview.profile,
                                        if this.library_ok { &this.items } else { &[] },
                                    ))
                            {
                                this.pending_local = None;
                                this.confirm = true;
                                preview.reveal = true;
                                cx.notify();
                                return;
                            }
                            cx.emit(Replace {
                                stamp: *stamp,
                                profile: preview.profile.clone(),
                                control: if this.hardware {
                                    None
                                } else {
                                    preview.control.clone()
                                },
                            });
                            this.confirm = false;
                            cx.notify();
                        })),
                    ),
            ));
        }
        view
    }
}

#[cfg(test)]
mod tests {
    use super::{
        LocalChange, PendingLocal, Preview, Profile, SavedProfile, needs_load_confirmation,
    };

    fn saved(name: &str, preamp: i16) -> SavedProfile {
        SavedProfile {
            name: name.into(),
            profile: Profile {
                preamp,
                bands: vec![],
            },
        }
    }

    #[test]
    fn equal_preview_still_protects_unapplied_edits() {
        let current = Profile::flat();
        assert!(needs_load_confirmation(true, &current, &current, &[]));
        assert!(!needs_load_confirmation(false, &current, &current, &[]));
    }

    #[test]
    fn loading_a_different_curve_protects_unsaved_applied_settings() {
        let item = saved("Custom", -30);
        let preview = Profile::flat();
        let current = &item.profile;
        let saved = std::slice::from_ref(&item);
        assert!(needs_load_confirmation(false, current, &preview, &[]));
        assert!(!needs_load_confirmation(false, current, &preview, saved));
        assert!(needs_load_confirmation(true, current, &preview, saved));
        assert!(!needs_load_confirmation(false, &preview, current, &[]));
    }

    #[test]
    fn deleting_another_row_keeps_the_preview_as_the_export_source() {
        for removed in 0..3 {
            let mut items = [("Flat", 0), ("Boost 1 dB", 10), ("Boost 2 dB", 20)]
                .into_iter()
                .map(|(name, preamp)| SavedProfile {
                    name: name.into(),
                    profile: Profile {
                        preamp,
                        ..Profile::flat()
                    },
                })
                .collect::<Vec<_>>();
            let preview = Preview {
                profile: items[1].profile.clone(),
                local: Some(1),
                result: None,
                file: None,
                control: None,
                reveal: false,
            };
            let pending = PendingLocal::Delete {
                index: removed,
                item: items[removed].clone(),
            };
            let Some(LocalChange::Deleted(index)) = pending.apply(&mut items, "", None) else {
                panic!("expected a confirmed deletion");
            };
            let remaining = preview.after_delete(index);
            if removed == 1 {
                assert!(remaining.is_none());
            } else {
                let preview = remaining.unwrap();
                let row = &items[preview.local.unwrap()];
                assert_eq!(row.name, "Boost 1 dB");
                assert_eq!(preview.profile.preamp, 10);
                assert_eq!(row.profile, preview.profile);
            }
        }
    }

    #[test]
    fn stale_delete_cannot_remove_a_different_profile() {
        let original = saved("A", 0);
        let other = saved("B", 0);
        let mut items = vec![other.clone()];
        let pending = PendingLocal::Delete {
            index: 0,
            item: original,
        };
        assert_eq!(pending.apply(&mut items, "", None), None);
        assert!(items == vec![other]);
    }

    #[test]
    fn overwrite_requires_unchanged_target_name_and_source() {
        let old = saved("A", 0);
        let replacement = saved("new", 10).profile;
        let changed = saved("A", 20);
        for (current, name, source) in [
            (old.clone(), "B", Some(&replacement)),
            (old.clone(), "A", None),
            (changed, "A", Some(&replacement)),
        ] {
            let mut items = vec![current.clone()];
            let pending = PendingLocal::Overwrite {
                old: old.clone(),
                profile: replacement.clone(),
            };
            assert_eq!(pending.apply(&mut items, name, source), None);
            assert!(items == vec![current]);
        }
        let mut items = vec![old.clone()];
        let pending = PendingLocal::Overwrite {
            old,
            profile: replacement.clone(),
        };
        assert_eq!(
            pending.apply(&mut items, "A", Some(&replacement)),
            Some(LocalChange::Saved)
        );
        assert!(items[0].profile == replacement);
    }
}
