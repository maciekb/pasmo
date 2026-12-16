#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod about;
mod device;
mod editor;
mod library;
mod message;
mod platform;

use std::sync::Arc;

use editor::{Edit, Editor, Limits};
use gpui_kit::component::{
    button::*,
    input::{InputEvent, InputState},
    *,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use library::{Library, Replace};
use message::{Message, Operation};
use pasmo_core::{
    Endpoint, Error, Field, Model, Profile, Route, Value,
    profiles::ControlDocument,
    session::{Command, Session, State},
};
use tokio::runtime::Handle;

#[derive(Clone, Copy, PartialEq)]
struct Language(bool);

impl Language {
    fn system() -> Self {
        Self(sys_locale::get_locale().is_some_and(|tag| tag.starts_with("pl")))
    }

    fn tr(self, english: &'static str, polish: &'static str) -> &'static str {
        if self.0 { polish } else { english }
    }

    fn filter(self, shape: pasmo_core::Shape) -> &'static str {
        match shape {
            pasmo_core::Shape::Peak => self.tr("Peak", "Filtr dzwonowy"),
            pasmo_core::Shape::LowShelf => self.tr("Low shelf", "Półkowy dolny"),
            pasmo_core::Shape::HighShelf => self.tr("High shelf", "Półkowy górny"),
            pasmo_core::Shape::BandPass => self.tr("Band pass", "Środkowoprzepustowy"),
            pasmo_core::Shape::LowPass => self.tr("Low pass", "Dolnoprzepustowy"),
            pasmo_core::Shape::HighPass => self.tr("High pass", "Górnoprzepustowy"),
            pasmo_core::Shape::AllPass => self.tr("All pass", "Wszystkoprzepustowy"),
        }
    }

    fn decimal(self, text: String) -> String {
        if self.0 && text.contains('.') {
            text.replace('.', ",")
        } else {
            text
        }
    }

    fn address_example(self) -> &'static str {
        self.tr("e.g. 192.168.1.10", "np. 192.168.1.10")
    }
}

fn numeric() -> Div {
    static DIGITS: std::sync::LazyLock<FontFeatures> =
        std::sync::LazyLock::new(|| FontFeatures(vec![("tnum".into(), 1)].into()));
    div().font_features(DIGITS.clone())
}

fn status_text(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Label)
        .aria_value(text.clone())
        .child(text)
}

fn choice(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    language: Language,
) -> Button {
    let label = label.into();
    Button::new(id)
        .ghost()
        .selected(selected)
        .when(selected, |button| {
            button
                .underline()
                .font_weight(FontWeight::SEMIBOLD)
                .accessibility_label(format!("{label} · {}", language.tr("selected", "wybrano")))
        })
        .label(label)
}

// GPUI Kit paints the focus ring and handles Tab. A scrollable Div, unlike
// a List, does not reveal the focused control or its surrounding labels.
#[derive(IntoElement)]
struct FocusRow {
    id: ElementId,
    row: Div,
}

fn focus_row(id: impl Into<ElementId>, row: Div) -> FocusRow {
    FocusRow { id: id.into(), row }
}

impl RenderOnce for FocusRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id, cx, |_, cx| {
            (cx.focus_handle(), std::cell::Cell::new(None))
        });
        let (group, previous) = state.read(cx);
        let row = self.row.track_focus(group);
        if !group.contains_focused(window, cx) {
            previous.set(None);
            return row;
        }
        row.on_children_prepainted(move |children, window, cx| {
            let Some(bounds) = children.into_iter().reduce(|a, b| a.union(&b)) else {
                return;
            };
            // Track the clipped viewport, not the row position: scrolling by
            // hand must not pull the focused control back into view.
            let current = (
                window.focused(cx),
                bounds.size.height,
                window.content_mask().bounds,
            );
            let previous = &state.read(cx).1;
            let last = previous.take();
            let resized = last.as_ref().is_some_and(|(_, _, mask)| *mask != current.2);
            if resized || (last.as_ref() != Some(&current) && window.last_input_was_keyboard()) {
                window.request_autoscroll(bounds.dilate(px(4.)));
            }
            previous.set(Some(current));
        })
    }
}

fn reveal_focus(scroll: &ScrollHandle, window: &mut Window) {
    let Some(target) = window.take_autoscroll() else {
        return;
    };
    let viewport = scroll.bounds();
    let delta = if target.top() < viewport.top() {
        viewport.top() - target.top()
    } else if target.bottom() > viewport.bottom() {
        viewport.bottom() - target.bottom()
    } else {
        return;
    };
    let mut offset = scroll.offset();
    offset.y += delta;
    scroll.set_offset(offset);
    window.on_next_frame(|window, _| window.refresh());
}

fn sync_theme(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
    Theme::update(cx, |theme| {
        theme.colors.ring = theme.foreground;
        theme.colors.danger = rgb(if theme.is_dark() { 0xf87171 } else { 0xb91c1c }).into();
    });
}

fn curve_color(theme: &Theme) -> Hsla {
    rgb(if theme.is_dark() { 0xec6940 } else { 0xbc431c }).into()
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Connections,
    Device,
    Equalizer,
    Library,
    Settings,
}

struct Desktop {
    runtime: Handle,
    language: Language,
    integration: platform::Integration,
    quitting: bool,
    page: Page,
    session: Option<Session>,
    state: State,
    pending: bool,
    after_probe: Option<Command>,
    scan: Option<tokio::task::AbortHandle>,
    endpoints: Vec<Endpoint>,
    address: Entity<InputState>,
    invalid_address: bool,
    message: Option<Message>,
    offline: Profile,
    offline_control: Option<Arc<ControlDocument>>,
    editor: Entity<Editor>,
    library: Entity<Library>,
}

impl Desktop {
    fn new(
        runtime: Handle,
        instance: platform::Instance,
        prefs: platform::Preferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let address = cx.new(|cx| {
            InputState::new(window, cx).placeholder(Language(prefs.polish).address_example())
        });
        cx.subscribe(&address, |this, _, event, cx| {
            if this.invalid_address && matches!(event, InputEvent::Change) {
                this.invalid_address = false;
                cx.notify();
            }
        })
        .detach();
        let editor = cx.new(|cx| Editor::new(Language(prefs.polish), window, cx));
        let library = cx.new(|cx| Library::new(runtime.clone(), window, cx));
        let desktop = cx.weak_entity();
        cx.intercept_keystrokes(move |event, _, cx| {
            if event.keystroke.key == "escape"
                && event.keystroke.modifiers == Modifiers::default()
                && let Some(desktop) = desktop.upgrade()
                && desktop.read(cx).page == Page::Library
                && desktop
                    .read(cx)
                    .library
                    .clone()
                    .update(cx, |library, cx| library.dismiss(cx))
            {
                cx.stop_propagation();
            }
        })
        .detach();
        let mut menu = None;
        cx.observe(&library, move |this, library, cx| {
            let library = library.read(cx);
            let source = library.export_source_label();
            let control = library.control_source().is_some();
            let state = (this.language, source, control);
            if menu != Some(state) {
                this.integration.translate(source, control, cx);
                menu = Some(state);
            }
            if this.page == Page::Library {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe_in(&editor, window, |this, _, edit, window, cx| {
            this.apply(edit, window, cx)
        })
        .detach();
        cx.subscribe_in(&library, window, |this, _, event: &Replace, window, cx| {
            if this.pending {
                return;
            }
            if let Some(device) = &this.state.active {
                if event.stamp == device.revision && !this.state.blocked {
                    this.execute(
                        Command::Replace {
                            revision: event.stamp,
                            profile: event.profile.clone(),
                        },
                        window,
                        cx,
                    );
                }
            } else if event.stamp == 0 {
                this.offline = event.profile.clone();
                this.offline_control = event.control.clone();
                this.library
                    .update(cx, |library, _| library.clear_preview());
                this.page = Page::Equalizer;
                this.reload(None, window, cx);
            }
        })
        .detach();
        cx.observe_window_appearance(window, |_, window, cx| sync_theme(window, cx))
            .detach();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(8))
                    .await;
                if this
                    .update_in(cx, |this, window, cx| {
                        if this.scan.is_none()
                            && this.session.as_ref().is_some_and(Session::can_probe)
                        {
                            this.execute(Command::Probe, window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let mut this = Self {
            runtime,
            language: Language(prefs.polish),
            integration: platform::Integration::new(instance, prefs, window, cx),
            quitting: false,
            page: Page::Connections,
            session: Some(Session::default()),
            state: State::default(),
            pending: false,
            after_probe: None,
            scan: None,
            endpoints: Vec::new(),
            message: None,
            offline: Profile::flat(),
            offline_control: None,
            editor,
            library,
            address,
            invalid_address: false,
        };
        this.reload(None, window, cx);
        this
    }

    fn busy(&self) -> bool {
        self.session.is_none() || self.scan.is_some()
    }

    fn select_page(&mut self, page: Page, cx: &mut Context<Self>) {
        if self.page == page {
            return;
        }
        if page == Page::Library {
            let draft = self.state.active.is_none() && self.editor.read(cx).has_draft(cx);
            self.library
                .update(cx, |library, cx| library.enter(draft, cx));
        }
        self.page = page;
        cx.notify();
    }

    fn configure(&self, cx: &mut Context<Self>) {
        let hardware = self.state.active.is_some();
        let blocked = self.pending || (hardware && self.state.blocked);
        self.editor
            .update(cx, |editor, cx| editor.configure(blocked, hardware, cx));
        let (target, writable) = match &self.state.active {
            None => (Some((0, self.offline.clone())), true),
            Some(s) if s.endpoint.model == Model::Btr17 => {
                (s.profile().map(|p| (s.revision, p)), s.editable())
            }
            _ => (None, false),
        };
        self.library.update(cx, |library, cx| {
            let control = if hardware {
                None
            } else {
                self.offline_control.clone()
            };
            library.configure(
                self.language,
                target,
                control,
                hardware,
                writable && !blocked,
                cx,
            )
        });
        cx.notify();
    }

    fn reload(&mut self, applied: Option<Field>, window: &mut Window, cx: &mut Context<Self>) {
        let mut limits = Limits {
            editable: true,
            preamp: true,
            min_gain: -120,
            step: 1,
            min_q: 25,
            max_q: 800,
            q_step: 1,
            new_filters: true,
            exact_decimal: self.state.active.is_none() && self.offline_control.is_some(),
        };
        let profile = match &self.state.active {
            None => Some(self.offline.clone()),
            Some(s) => {
                limits.editable = s.editable();
                limits.preamp = s.has_preamp();
                limits.min_gain = s.min_gain();
                limits.new_filters = s.supports_shape(pasmo_core::Shape::BandPass);
                if s.endpoint.route == Route::Serial {
                    limits.step = 2;
                    limits.min_q = 40;
                    limits.max_q = 12800;
                }
                if s.endpoint.route == Route::Lan {
                    limits.step = 2;
                    limits.min_q = 20;
                    limits.max_q = 1000;
                    limits.q_step = 10;
                }
                s.profile()
            }
        };
        if let Some(profile) = profile {
            self.editor.update(cx, |editor, cx| match applied {
                Some(field) => editor.confirm(profile, field, window, cx),
                None => editor.load(profile, limits, window, cx),
            });
        }
        self.configure(cx);
    }

    fn apply(&mut self, edit: &Edit, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let (field, value) = match *edit {
            Edit::Band(i, b) => (Field::Band(i), Value::Band(b)),
            Edit::Preamp(n) => (Field::Preamp, Value::Number(n.into())),
        };
        if let Some(s) = &self.state.active {
            self.execute(
                Command::Set {
                    revision: s.revision,
                    field,
                    value,
                },
                window,
                cx,
            );
        } else {
            match *edit {
                Edit::Band(i, b) => self.offline.bands[i as usize] = b,
                Edit::Preamp(n) => self.offline.preamp = n,
            }
            self.reload(Some(field), window, cx);
        }
    }

    fn execute(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending || self.quitting {
            return;
        }
        let Some(mut session) = self.session.take() else {
            self.after_probe = Some(command);
            self.pending = true;
            self.configure(cx);
            return;
        };
        let probe = matches!(command, Command::Probe);
        let opening = matches!(command, Command::Connect(_));
        let save = matches!(&command, Command::Save { .. });
        let write = matches!(
            &command,
            Command::Set { .. } | Command::Replace { .. } | Command::Save { .. }
        );
        let applied = match command {
            Command::Set { field, .. } if field != Field::Preset => Some(field),
            _ => None,
        };
        let stage = if save {
            Operation::Save
        } else if write {
            Operation::Write
        } else {
            Operation::Read
        };
        if !probe {
            self.pending = true;
            self.message = Some(Message::Pending(stage));
            self.configure(cx);
        }
        let job = self.runtime.spawn(async move {
            let result = session.execute(command).await;
            (session, result)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (session, result) = job
                .await
                .unwrap_or_else(|_| (Session::default(), Err(Error::Disconnected)));
            let _ = this.update_in(cx, |this, window, cx| {
                let state = session.state();
                let changed = state != this.state;
                this.session = Some(session);
                this.pending = false;
                if this.quitting {
                    this.quit(cx);
                    return;
                }
                if let Some(command) = this.after_probe.take()
                    && result.is_ok()
                    && !changed
                {
                    this.execute(command, window, cx);
                    return;
                }
                if probe && !changed && result.is_ok() {
                    // A page opened during the probe rendered with no session.
                    // Re-enable its actions without reloading the editor draft.
                    cx.notify();
                    return;
                }
                this.state = state;
                this.message = match result {
                    Ok(()) if save => {
                        Some(Message::Text("Saved to device", "Zapisano w urządzeniu"))
                    }
                    Ok(()) if write => Some(Message::Text(
                        "Verified by readback",
                        "Potwierdzono ponownym odczytem",
                    )),
                    Ok(()) => None,
                    Err(error) => {
                        let verified = this
                            .session
                            .as_ref()
                            .map_or_else(Vec::new, |s| s.verified().to_vec());
                        Some(Message::Failed(stage, error, verified))
                    }
                };
                if this.state.active.is_none() {
                    this.page = Page::Connections;
                } else if opening && result.is_ok() {
                    this.page = Page::Device;
                }
                if changed {
                    this.reload(applied.filter(|_| result.is_ok()), window, cx);
                } else {
                    this.configure(cx);
                }
            });
        })
        .detach();
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let l = self.language;
        let muted = cx.theme().muted_foreground;
        let mut header = h_flex()
            .gap_2()
            .items_center()
            .pb_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(h_flex().gap_1().items_center().children(
                [12., 22., 30., 18., 10.].into_iter().map(|h| {
                    div()
                        .w(px(4.))
                        .h(px(h))
                        .rounded_full()
                        .bg(curve_color(cx.theme()))
                }),
            ))
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::BOLD)
                    .mr_4()
                    .child("pasmo"),
            );
        for (i, (page, title)) in [
            (Page::Connections, l.tr("Connections", "Połączenia")),
            (Page::Device, l.tr("Device", "Urządzenie")),
            (Page::Equalizer, l.tr("Equalizer", "Korektor")),
            (Page::Library, l.tr("Profiles", "Profile")),
        ]
        .into_iter()
        .enumerate()
        {
            header = header.child(
                choice(("page", i), title, self.page == page, l)
                    .disabled(page == Page::Device && self.state.active.is_none())
                    .on_click(cx.listener(move |this, _, _, cx| this.select_page(page, cx))),
            );
        }
        header = header
            .child(div().flex_1())
            .child(
                choice(
                    "settings",
                    l.tr("Settings", "Ustawienia"),
                    self.page == Page::Settings,
                    l,
                )
                .on_click(cx.listener(|this, _, _, cx| this.select_page(Page::Settings, cx))),
            )
            .child(
                Button::new("language")
                    .ghost()
                    .label(l.tr("Polski", "English"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.language.0 = !this.language.0;
                        this.editor.update(cx, |editor, cx| {
                            editor.set_language(this.language, window, cx)
                        });
                        this.address.update(cx, |input, cx| {
                            input.set_placeholder(this.language.address_example(), window, cx)
                        });
                        this.integration.prefs.polish = this.language.0;
                        this.save_settings(cx);
                        this.configure(cx);
                    })),
            );
        let status = match &self.state.active {
            Some(s) => format!(
                "{}  ·  {}  ·  {}",
                s.endpoint.name,
                device::route(s.endpoint.route),
                l.preset(s)
            ),
            None => l
                .tr(
                    "Offline · Temporary session. Apply edits, then save in Profiles before quitting.",
                    "Offline · Sesja tymczasowa. Zastosuj zmiany i zapisz je w zakładce Profile przed wyjściem.",
                )
                .to_owned(),
        };
        let scroll = window.use_keyed_state(("viewport", self.page as usize), cx, |_, _| {
            ScrollHandle::new()
        });
        let scroll = scroll.read(cx).clone();
        let mut content = v_flex().w_full().min_w_0().gap_4().pb_6();
        if self.state.blocked && self.state.active.is_some() {
            content = content.child(focus_row(
                "recovery",
                h_flex()
                    .gap_3()
                    .child(status_text(
                        "lock-status",
                        l.tr(
                            "Editing locked. Check the connection and refresh.",
                            "Edycja zablokowana. Sprawdź połączenie i odśwież.",
                        ),
                    ))
                    .child(self.action(
                        "resume",
                        l.tr("Refresh", "Odśwież"),
                        || Command::Refresh,
                        cx,
                    )),
            ));
        }
        content = match self.page {
            Page::Connections => content.child(self.connections(cx)),
            Page::Device => content.child(self.controls(cx)),
            Page::Equalizer
                if self
                    .state
                    .active
                    .as_ref()
                    .is_some_and(|s| s.profile().is_none()) =>
            {
                content.child(l.tr(
                    "No complete curve. Select a user preset on the Device tab.",
                    "Brak pełnej krzywej. Wybierz preset użytkownika w zakładce Urządzenie.",
                ))
            }
            Page::Equalizer => content.child(self.editor.clone()),
            Page::Library => content.child(self.library.clone()),
            Page::Settings => content.child(self.settings(cx)),
        };
        v_flex()
            .size_full()
            .p_5()
            .gap_3()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(header)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_x_3()
                    .text_sm()
                    .child(status_text("connection-status", status).text_color(muted))
                    .when(self.page == Page::Library, |row| {
                        row.children(self.library.read(cx).file_status(cx))
                    }),
            )
            .when_some(self.message.as_ref(), |el, message| {
                el.child(status_text("operation-status", message.render(l)).text_sm())
            })
            .child(
                div()
                    .on_children_prepainted({
                        let scroll = scroll.clone();
                        move |_, window, _| reveal_focus(&scroll, window)
                    })
                    .id(("scroll", self.page as usize))
                    .flex_1()
                    .min_h_0()
                    .mx(-px(4.))
                    .min_w_0()
                    .track_scroll(&scroll)
                    .overflow_y_scroll()
                    .child(content.px_1().pt_1()),
            )
    }
}

fn main() -> anyhow::Result<()> {
    let Some(instance) = platform::Instance::acquire()? else {
        return Ok(());
    };
    let prefs = platform::Preferences::load();
    let wake = instance.sender.clone();
    let runtime = tokio::runtime::Runtime::new()?;
    let handle = runtime.handle().clone();
    let application = gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .with_quit_mode(QuitMode::LastWindowClosed);
    application.on_reopen(move |_| {
        let _ = wake.try_send(platform::Event::Open);
    });
    application.run(move |cx| {
        gpui_kit::init(cx);
        platform::actions(instance.sender.clone(), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(
                    px(prefs.width.clamp(810., 3840.)),
                    px(prefs.height.clamp(570., 2160.)),
                ),
                cx,
            ))),
            window_min_size: Some(size(px(810.), px(570.))),
            titlebar: Some(TitlebarOptions {
                title: Some("pasmo".into()),
                ..Default::default()
            }),
            app_id: Some("com.maciekb.pasmo".into()),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            sync_theme(window, cx);
            cx.new(|cx| Desktop::new(handle, instance, prefs, window, cx))
        })
        .detach_and_log_err(cx);
    });
    Ok(())
}
