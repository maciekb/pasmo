use std::{
    fs::{self, File, TryLockError},
    path::PathBuf,
    sync::Arc,
};

use async_channel::{Receiver, Sender};
use directories::ProjectDirs;
use gpui_kit::*;
use notify::Watcher;
use serde::{Deserialize, Serialize};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{Menu as TrayMenu, MenuEvent, MenuItem as TrayItem},
};

use crate::{Desktop, Language, Message, Page, Route, library::FileCommand};

actions!(
    pasmo,
    [
        OpenPasmo,
        OpenSettings,
        AboutPasmo,
        CheckUpdates,
        ClosePasmo,
        QuitPasmo,
        ImportProfile,
        ExportText,
        ExportXml
    ]
);

#[derive(Clone, Copy)]
pub(super) enum Event {
    Open,
    Settings,
    About,
    CheckUpdates,
    File(FileCommand),
    Scan,
    Close,
    Quit,
}

fn config_dir() -> anyhow::Result<PathBuf> {
    let dir = ProjectDirs::from("com", "maciekb", "pasmo")
        .ok_or_else(|| anyhow::anyhow!("Missing configuration directory"))?;
    Ok(dir.config_dir().to_owned())
}

/// The lock is kernel-owned. A second launch only wakes the window, never
/// forwards arguments or creates another device session.
pub(super) struct Instance {
    _lock: File,
    _watch: notify::RecommendedWatcher,
    pub events: Receiver<Event>,
    pub sender: Sender<Event>,
}

impl Instance {
    pub fn acquire() -> anyhow::Result<Option<Self>> {
        let dir = config_dir()?;
        fs::create_dir_all(&dir)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("instance.lock"))?;
        let signal = dir.join("open-window");
        match lock.try_lock() {
            Ok(()) => (),
            Err(TryLockError::WouldBlock) => {
                File::options()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(signal)?;
                return Ok(None);
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        let (sender, events) = async_channel::unbounded();
        let wake = sender.clone();
        let mut watch =
            notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                if let Ok(event) = result
                    && event.paths.contains(&signal)
                    && signal.exists()
                {
                    let _ = fs::remove_file(&signal);
                    let _ = wake.try_send(Event::Open);
                }
            })?;
        watch.watch(&dir, notify::RecursiveMode::NonRecursive)?;
        Ok(Some(Self {
            _lock: lock,
            _watch: watch,
            events,
            sender,
        }))
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Preferences {
    pub polish: bool,
    pub width: f32,
    pub height: f32,
    pub keep_open: bool,
}

impl Preferences {
    pub fn load() -> Self {
        config_dir()
            .ok()
            .and_then(|dir| fs::read(dir.join("settings.json")).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_else(|| Self {
                polish: Language::system().0,
                width: 1000.,
                height: 840.,
                keep_open: cfg!(target_os = "macos"),
            })
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let dir = config_dir()?;
        let tmp = dir.join("settings.tmp");
        fs::write(&tmp, serde_json::to_vec(self)?)?;
        fs::rename(tmp, dir.join("settings.json"))?;
        Ok(())
    }
}

pub(super) struct Tray {
    _icon: TrayIcon,
    items: [TrayItem; 3],
}

impl Tray {
    fn new(sender: Sender<Event>, language: Language) -> anyhow::Result<Self> {
        let labels = Self::labels(language);
        let items = std::array::from_fn(|i| TrayItem::new(labels[i], true, None));
        let menu = TrayMenu::with_items(&[&items[0], &items[1], &items[2]])?;
        let ids = items.each_ref().map(|item| item.id().clone());
        MenuEvent::set_event_handler(Some(Arc::new(move |event| {
            if let Some(i) = ids.iter().position(|id| *id == event.id) {
                let _ = sender.try_send([Event::Open, Event::Scan, Event::Quit][i]);
            }
        })));
        let mut rgba = vec![0u8; 32 * 32 * 4];
        for (i, h) in [10, 20, 30, 18, 8].into_iter().enumerate() {
            for x in 2 + i * 6..6 + i * 6 {
                for y in (32 - h) / 2..(32 + h) / 2 {
                    let offset = (32 * y + x) * 4;
                    rgba[offset..offset + 4].copy_from_slice(&[236, 105, 64, 255]);
                }
            }
        }
        let image = Icon::from_rgba(rgba, 32, 32)?;
        let builder = TrayIconBuilder::new()
            .with_tooltip("pasmo")
            .with_menu(Box::new(menu));
        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(image);
        #[cfg(not(target_os = "macos"))]
        let builder = builder.with_icon(image);
        let icon = builder.build()?;
        Ok(Self { _icon: icon, items })
    }
    fn labels(l: Language) -> [&'static str; 3] {
        [
            l.tr("Open pasmo", "Otwórz pasmo"),
            l.tr("Scan USB", "Skanuj USB"),
            l.tr("Quit pasmo", "Zakończ pasmo"),
        ]
    }
    fn translate(&self, language: Language) {
        for (item, label) in self.items.iter().zip(Self::labels(language)) {
            item.set_text(label);
        }
    }
}

#[cfg(target_os = "macos")]
fn login(change: Option<bool>) -> anyhow::Result<bool> {
    use objc2_service_management::{SMAppService, SMAppServiceStatus};
    // SAFETY: macOS 13+ main application service. Calls run on the GPUI thread.
    unsafe {
        let service = SMAppService::mainAppService();
        if let Some(enable) = change {
            let result = if enable {
                service.registerAndReturnError()
            } else {
                service.unregisterAndReturnError()
            };
            result.map_err(|_| anyhow::anyhow!("Login item registration failed"))?;
        }
        let status = service.status();
        if status == SMAppServiceStatus::RequiresApproval {
            anyhow::bail!("Approval required")
        }
        Ok(status == SMAppServiceStatus::Enabled)
    }
}

#[cfg(not(target_os = "macos"))]
fn login(change: Option<bool>) -> anyhow::Result<bool> {
    let path = std::env::current_exe()?;
    let app = auto_launch::AutoLaunchBuilder::new()
        .set_app_name("pasmo")
        .set_app_path(
            path.to_str()
                .ok_or_else(|| anyhow::anyhow!("Invalid executable path"))?,
        )
        .build()?;
    if let Some(enable) = change {
        if enable {
            app.enable()?;
        } else {
            app.disable()?;
        }
    }
    Ok(app.is_enabled()?)
}

pub(super) struct Integration {
    pub prefs: Preferences,
    pub tray: Option<Tray>,
    pub autostart: Option<bool>,
    _instance: Instance,
    bounds_task: Option<Task<()>>,
}

impl Integration {
    pub fn new(
        instance: Instance,
        prefs: Preferences,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Self {
        let tx = instance.sender.clone();
        let tray = Tray::new(tx.clone(), Language(prefs.polish)).ok();
        let rx = instance.events.clone();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                if this
                    .update_in(cx, |this, window, cx| match event {
                        Event::Open
                        | Event::Scan
                        | Event::Settings
                        | Event::File(_)
                        | Event::About
                        | Event::CheckUpdates => {
                            cx.activate(true);
                            window.activate_window();
                            match event {
                                Event::Scan => this.scan(Route::Usb, cx),
                                Event::Settings => this.select_page(Page::Settings, cx),
                                Event::About | Event::CheckUpdates => crate::about::open(
                                    cx.entity(),
                                    this.runtime.clone(),
                                    this.language,
                                    matches!(event, Event::CheckUpdates),
                                    cx,
                                ),
                                Event::File(command) => {
                                    this.select_page(Page::Library, cx);
                                    this.library
                                        .update(cx, |library, cx| library.file(command, cx));
                                }
                                _ => {}
                            }
                        }
                        Event::Close => {
                            if this.integration.tray.is_some() && this.integration.prefs.keep_open {
                                #[cfg(target_os = "macos")]
                                cx.hide();
                                #[cfg(not(target_os = "macos"))]
                                window.minimize_window();
                            } else {
                                this.quit(cx);
                            }
                        }
                        Event::Quit => this.quit(cx),
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        window.on_window_should_close(cx, move |_, _| {
            let _ = tx.try_send(Event::Close);
            false
        });
        cx.observe_window_bounds(window, move |this, window, cx| {
            if matches!(window.window_bounds(), WindowBounds::Windowed(_)) {
                let viewport = window.viewport_size();
                this.integration.prefs.width = viewport.width.into();
                this.integration.prefs.height = viewport.height.into();
                this.integration.bounds_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(400))
                        .await;
                    let _ = this.update(cx, |this, cx| this.save_settings(cx));
                }));
            }
        })
        .detach();
        Self {
            prefs,
            tray,
            autostart: login(None).ok(),
            _instance: instance,
            bounds_task: None,
        }
    }

    pub fn translate(&self, source: Option<&str>, control: bool, cx: &App) {
        let l = Language(self.prefs.polish);
        if let Some(tray) = &self.tray {
            tray.translate(l);
        }
        let export = |format: &str| {
            let verb = l.tr("Export", "Eksportuj");
            match source {
                Some(source) => format!("{verb} {format} — {source}…"),
                None => format!("{verb} {format}…"),
            }
        };
        cx.set_menus([
            Menu::new("pasmo").items([
                MenuItem::action(l.tr("About pasmo", "O programie pasmo"), AboutPasmo),
                MenuItem::action(
                    l.tr("Check for Updates…", "Sprawdź aktualizacje…"),
                    CheckUpdates,
                ),
                MenuItem::separator(),
                MenuItem::action(l.tr("Open pasmo", "Otwórz pasmo"), OpenPasmo),
                MenuItem::action(l.tr("Settings…", "Ustawienia…"), OpenSettings),
                MenuItem::action(l.tr("Close window", "Zamknij okno"), ClosePasmo),
                MenuItem::separator(),
                MenuItem::action(l.tr("Quit pasmo", "Zakończ pasmo"), QuitPasmo),
            ]),
            Menu::new(l.tr("File", "Plik")).items([
                MenuItem::action(l.tr("Import…", "Importuj…"), ImportProfile),
                MenuItem::separator(),
                MenuItem::action(export(l.tr("text", "tekst")), ExportText)
                    .disabled(source.is_none()),
                MenuItem::action(
                    export(if control {
                        l.tr("source XML", "źródłowy XML")
                    } else {
                        l.tr("new XML", "nowy XML")
                    }),
                    ExportXml,
                )
                .disabled(source.is_none()),
            ]),
        ]);
    }
}

pub(super) fn actions(sender: Sender<Event>, cx: &mut App) {
    fn bind<A: Action>(cx: &mut App, sender: &Sender<Event>, event: Event) {
        let sender = sender.clone();
        cx.on_action(move |_: &A, _| {
            let _ = sender.try_send(event);
        });
    }
    bind::<OpenPasmo>(cx, &sender, Event::Open);
    bind::<AboutPasmo>(cx, &sender, Event::About);
    bind::<CheckUpdates>(cx, &sender, Event::CheckUpdates);
    bind::<OpenSettings>(cx, &sender, Event::Settings);
    bind::<ClosePasmo>(cx, &sender, Event::Close);
    bind::<QuitPasmo>(cx, &sender, Event::Quit);
    bind::<ImportProfile>(cx, &sender, Event::File(FileCommand::Import));
    bind::<ExportText>(cx, &sender, Event::File(FileCommand::ExportText));
    bind::<ExportXml>(cx, &sender, Event::File(FileCommand::ExportXml));
    cx.bind_keys([
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-,"
            } else {
                "ctrl-,"
            },
            OpenSettings,
            None,
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-q"
            } else {
                "ctrl-q"
            },
            QuitPasmo,
            None,
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-w"
            } else {
                "ctrl-w"
            },
            ClosePasmo,
            None,
        ),
    ]);
}

impl Desktop {
    pub(super) fn settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::component::{
            ActiveTheme, Disableable, button::Button, checkbox::Checkbox, h_flex, v_flex,
        };
        use gpui_kit::prelude::FluentBuilder;

        let l = self.language;
        let auto = self.integration.autostart;
        let available = self.integration.tray.is_some();
        let tray_label = l.tr("Close to tray", "Po zamknięciu ukryj w zasobniku");
        let startup_label = l.tr("Start at login", "Uruchamiaj po zalogowaniu");
        v_flex()
            .gap_4()
            .max_w(px(620.))
            .child(crate::status_text("settings-title", l.tr("Settings", "Ustawienia"))
                .text_xl().font_weight(FontWeight::SEMIBOLD))
            .child(crate::focus_row("tray-option", div().child(
                Checkbox::new("tray")
                    .label(tray_label)
                    .accessibility_label(tray_label)
                    .checked(available && self.integration.prefs.keep_open)
                    .disabled(!available)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.integration.prefs.keep_open = *checked;
                        this.save_settings(cx);
                        cx.notify();
                    })),
            )))
            .child(crate::status_text("tray-help", if available {
                l.tr("Enable this to keep the session open when you close the window. Quit pasmo ends the session.",
                     "Włącz tę opcję, aby zachować sesję po zamknięciu okna. Polecenie Zakończ pasmo kończy sesję.")
            } else {
                l.tr("The system tray is unavailable. Closing the window quits pasmo.",
                     "Zasobnik systemowy jest niedostępny. Zamknięcie okna zakończy działanie pasmo.")
            }).text_sm().text_color(cx.theme().muted_foreground))
            .child(crate::focus_row("login-option", div().child(
                Checkbox::new("startup")
                    .label(startup_label)
                    .accessibility_label(startup_label)
                    .checked(auto == Some(true))
                    .disabled(auto.is_none())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_login(cx))),
            )))
            .when(auto.is_none(), |view| view.child(crate::status_text(
                "login-help", l.tr("Check login items in system settings.", "Sprawdź autostart w ustawieniach systemu."),
            ).text_sm()))
            .child(Button::new("about-pasmo")
                .label(l.tr("About pasmo", "O programie pasmo"))
                .on_click(cx.listener(|this, _, _, cx| {
                    crate::about::open(cx.entity(), this.runtime.clone(), this.language, false, cx);
                })))
            .child(crate::focus_row("quit-action", h_flex().border_t_1().border_color(cx.theme().border).pt_4().child(
                Button::new("quit")
                    .label(l.tr("Quit pasmo", "Zakończ pasmo"))
                    .on_click(cx.listener(|this, _, _, cx| this.quit(cx))),
            )))
    }

    pub fn save_settings(&mut self, cx: &mut Context<Self>) {
        if self.integration.prefs.save().is_err() {
            self.message = Some(Message::Text(
                "Could not save preferences.",
                "Nie udało się zapisać ustawień.",
            ));
            cx.notify();
        }
    }

    pub fn quit(&mut self, cx: &mut Context<Self>) {
        self.quitting = true;
        self.after_probe = None;
        if let Some(scan) = self.scan.take() {
            scan.abort();
        }
        if let Some(mut session) = self.session.take() {
            let task = self.runtime.spawn(async move {
                session
                    .execute(pasmo_core::session::Command::Disconnect)
                    .await
            });
            cx.spawn(async move |_, cx| {
                let _ = task.await;
                cx.update(|cx| cx.quit());
            })
            .detach();
        }
    }

    pub fn toggle_login(&mut self, cx: &mut Context<Self>) {
        let Some(current) = self.integration.autostart else {
            return;
        };
        let result = login(Some(!current));
        self.integration.autostart = login(None).ok();
        self.message = if result.is_err() || self.integration.autostart != Some(!current) {
            Some(Message::Text(
                "Check login item permissions in system settings.",
                "Sprawdź uprawnienia autostartu w ustawieniach systemowych.",
            ))
        } else {
            None
        };
        cx.notify();
    }
}
