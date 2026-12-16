use super::*;
use gpui_kit::component::input::Input;
use pasmo_core::session::Snapshot;

pub(super) fn route(route: Route) -> &'static str {
    match route {
        Route::Usb => "USB HID",
        Route::Ble => "Bluetooth LE",
        Route::Classic => "Bluetooth Classic",
        Route::Serial => "K17 · USB Serial",
        Route::Lan => "K17 · LAN",
    }
}

impl Language {
    pub(super) fn error(self, e: Error) -> String {
        if !self.0 {
            return e.to_string();
        }
        match e {
            Error::Disconnected=>"Utracono połączenie z urządzeniem.",
            Error::Timeout=>"Przekroczono czas oczekiwania na odpowiedź.",
            Error::EqUnavailable=>"BTR17 nie zwraca danych EQ. Jeśli widzisz EQ OFF, wybierz na urządzeniu Bypass lub aktywny preset i połącz ponownie.",
            Error::InvalidReply=>"Nieprawidłowa odpowiedź urządzenia.",
            Error::NoAdapter=>"Brak aktywnego adaptera Bluetooth.",
            Error::Denied=>"Brak dostępu. Sprawdź uprawnienia systemowe i wybrany preset.",
            Error::Unsupported=>"Nieobsługiwana operacja.", Error::Rejected=>"Urządzenie odrzuciło polecenie.",
            Error::Busy=>"Trwa inna operacja.",Error::Cancelled=>"Anulowano.",
            Error::Stale=>"Urządzenie lub preset uległy zmianie. Odśwież odczyt.",
            Error::InvalidValue=>"Wartość poza zakresem.",Error::Unavailable=>"Urządzenie niedostępne.",
            Error::Conflict=>"Ustawienia zmieniły się na urządzeniu lub łącza wskazują różne presety. Odśwież odczyt.",
            Error::UnknownOutcome=>"Nie znamy wyniku zapisu. Połącz ponownie i sprawdź ustawienia.",
        }.to_owned()
    }

    pub(super) fn preset(self, s: &Snapshot) -> String {
        let Some(id) = s.number(Field::Preset) else {
            return "PEQ".into();
        };
        if let Some(slot) = s.custom_slot(id) {
            return format!("{} {slot}", self.tr("User", "Własny"));
        }
        if matches!(id, 240 | 255)
            || (s.endpoint.model == Model::K17 && id == 17)
            || (s.endpoint.model != Model::K17 && id == 11)
        {
            return self.tr("Bypass", "Bypass (obejście EQ)").into();
        }
        format!("Preset {id}")
    }
}

impl Desktop {
    pub(super) fn scan(&mut self, transport: Route, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        self.page = Page::Connections;
        self.endpoints.clear();
        self.message = Some(Message::Scanning(transport));
        let job = self.runtime.spawn(pasmo_core::scan(transport));
        self.scan = Some(job.abort_handle());
        self.pending = true;
        self.configure(cx);
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.scan = None;
                this.pending = false;
                this.message = match result {
                    Ok(Ok(devices)) if devices.is_empty() => Some(Message::EmptyScan(transport)),
                    Ok(Ok(devices)) => {
                        this.endpoints = devices;
                        None
                    }
                    Ok(Err(e)) => Some(Message::ScanError(transport, e)),
                    Err(e) => Some(Message::ScanError(
                        transport,
                        if e.is_cancelled() {
                            Error::Cancelled
                        } else {
                            Error::Unavailable
                        },
                    )),
                };
                this.configure(cx);
            });
        })
        .detach();
    }

    pub(super) fn action(
        &self,
        id: &'static str,
        label: &'static str,
        command: impl Fn() -> Command + 'static,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(label)
            .disabled(self.busy())
            .on_click(cx.listener(move |this, _, window, cx| this.execute(command(), window, cx)))
    }

    pub(super) fn connections(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let l = self.language;
        let muted = cx.theme().muted_foreground;
        let mut view = v_flex()
            .w_full().max_w(px(840.)).gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(l.tr("Find a device", "Znajdź urządzenie")),
                    )
                    .child(status_text("scan-help", l.tr(
                        "Choose a connection to scan. Bluetooth starts only on request.",
                        "Wybierz połączenie, aby wyszukać urządzenia. Bluetooth uruchamia się tylko na żądanie.",
                    )).text_sm().text_color(muted)),
            );
        for (index, (transport, hint)) in [
            (Route::Usb, l.tr(
                "BTR13 / 15 / 17 · Use a data cable. Close other FiiO control apps.",
                "BTR13 / 15 / 17 · Użyj kabla do transmisji danych. Zamknij inne aplikacje sterujące FiiO.",
            )),
            (Route::Ble, l.tr(
                "BTR17 / EH11 · Enable Bluetooth, wake the device and allow Bluetooth access.",
                "BTR17 / EH11 · Włącz Bluetooth, wybudź urządzenie i zezwól na dostęp do Bluetooth.",
            )),
            (Route::Classic, l.tr(
                "BTR7 / 13 / 15 / 17 · Pair in system settings first.",
                "BTR7 / 13 / 15 / 17 · Najpierw sparuj urządzenie w ustawieniach systemowych.",
            )),
            (Route::Serial, l.tr(
                "K17 · Use the RS232 USB port, not the USB audio input.",
                "K17 · Użyj portu USB RS232, a nie wejścia USB audio.",
            )),
        ].into_iter().enumerate() {
            let name = route(transport);
            view = view.child(focus_row(("scan", index), h_flex().gap_4().items_center()
                .child(Button::new(name)
                    .w(px(160.))
                    .label(name)
                    .accessibility_label(format!("{}: {name}", l.tr("Scan", "Skanuj")))
                    .disabled(self.busy())
                    .on_click(cx.listener(move |this, _, _, cx| this.scan(transport, cx))))
                .child(status_text(("route-hint", index), hint).flex_1().min_w_0().text_sm().text_color(muted))
            ));
        }
        if self.scan.is_some() {
            view = view.child(focus_row(
                "scan-progress",
                div().child(
                    Button::new("cancel-scan")
                        .label(l.tr("Cancel scan", "Anuluj skanowanie"))
                        .on_click(cx.listener(|this, _, _, _| {
                            if let Some(scan) = &this.scan {
                                scan.abort()
                            }
                        })),
                ),
            ));
        }
        for (index, endpoint) in self.endpoints.iter().enumerate() {
            let target = endpoint.clone();
            let result = SharedString::from(format!(
                "{} · {} · #{}",
                endpoint.name,
                route(endpoint.route),
                index + 1
            ));
            let connect = l.tr("Connect", "Połącz");
            let connect_label = format!("{connect}: {result}");
            let mut row = h_flex()
                .gap_3()
                .items_center()
                .child(div().flex_1().min_w_0().child(result.clone()))
                .child(
                    Button::new(("connect", index))
                        .label(connect)
                        .accessibility_label(connect_label)
                        .disabled(self.busy())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.execute(Command::Connect(target.clone()), window, cx)
                        })),
                );
            if self.state.paired.is_none()
                && endpoint.model == Model::Btr17
                && self.state.active.as_ref().is_some_and(|s| {
                    s.endpoint.model == Model::Btr17
                        && matches!(
                            (s.endpoint.route, endpoint.route),
                            (Route::Usb, Route::Ble) | (Route::Ble, Route::Usb)
                        )
                })
            {
                let peer = endpoint.clone();
                let pair = l.tr(
                    "Same unit · link for this session",
                    "Ten sam egzemplarz · powiąż na czas sesji",
                );
                row = row.child(
                    Button::new(("pair", index))
                        .label(pair)
                        .accessibility_label(format!("{pair}: {result}"))
                        .disabled(self.busy())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.execute(Command::Pair(peer.clone()), window, cx)
                        })),
                );
            }
            view = view.child(focus_row(("result", index), row));
        }
        let label = l.tr("K17 IPv4 address", "Adres IPv4 K17");
        let error = l.tr("Enter a valid IPv4 address.", "Wpisz poprawny adres IPv4.");
        view.child(focus_row(
            "lan-address",
            h_flex()
                .flex_wrap()
                .border_t_1()
                .border_color(cx.theme().border)
                .pt_4()
                .gap_3()
                .items_center()
                .child(div().w(px(160.)).child("K17 · LAN (IPv4)"))
                .child(
                    Input::new(&self.address)
                        .w(px(200.))
                        .aria_label(if self.invalid_address {
                            SharedString::from(format!("{label}: {error}"))
                        } else {
                            SharedString::from(label)
                        }),
                )
                .child(
                    Button::new("lan")
                        .label(l.tr("Connect via LAN", "Połącz przez LAN"))
                        .disabled(self.busy())
                        .on_click(cx.listener(|this, _, window, cx| {
                            let id = this.address.read(cx).value().trim().to_owned();
                            if id.parse::<std::net::Ipv4Addr>().is_err() {
                                this.address.update(cx, |input, cx| input.focus(window, cx));
                                this.invalid_address = true;
                                cx.notify();
                                return;
                            }
                            this.execute(
                                Command::Connect(Endpoint {
                                    id,
                                    name: "FiiO K17".into(),
                                    route: Route::Lan,
                                    model: Model::K17,
                                }),
                                window,
                                cx,
                            );
                        })),
                )
                .when(self.invalid_address, |row| {
                    row.child(
                        status_text("lan-error", error)
                            .text_sm()
                            .text_color(cx.theme().danger),
                    )
                }),
        ))
        .child(
            status_text(
                "lan-help",
                l.tr(
                    "Enter the player's IPv4 address on your local network.",
                    "Wpisz adres IPv4 odtwarzacza w sieci lokalnej.",
                ),
            )
            .text_sm()
            .text_color(muted),
        )
    }

    pub(super) fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut view = v_flex().gap_3();
        let Some(s) = &self.state.active else {
            return view;
        };
        let l = self.language;
        let revision = s.revision;
        let disabled = self.busy() || self.state.blocked;
        let mut actions = h_flex()
            .gap_2()
            .flex_wrap()
            .child(self.action(
                "refresh",
                l.tr("Refresh", "Odśwież"),
                || Command::Refresh,
                cx,
            ))
            .child(self.action(
                "disconnect",
                l.tr("Disconnect", "Rozłącz"),
                || Command::Disconnect,
                cx,
            ));
        if let Some(peer) = &self.state.paired {
            actions = actions
                .child(route(peer.endpoint.route))
                .child(self.action(
                    "switch",
                    l.tr("Switch connection", "Przełącz łącze"),
                    || Command::Switch,
                    cx,
                ))
                .child(self.action(
                    "unlink",
                    l.tr("Unlink", "Usuń powiązanie"),
                    || Command::Unpair,
                    cx,
                ));
        }
        if s.endpoint.model == Model::K17 && s.endpoint.route == Route::Serial {
            actions = actions.child(
                self.action(
                    "save",
                    l.tr("Save to device", "Zapisz w urządzeniu"),
                    move || Command::Save { revision },
                    cx,
                )
                .disabled(disabled || !s.editable()),
            );
        }
        view = view.child(focus_row("device-actions", actions));
        let mut info = h_flex().flex_wrap().gap_5();
        for (field, label) in [
            (
                Field::Firmware,
                if s.endpoint.route == Route::Usb {
                    "XMOS"
                } else {
                    "Bluetooth FW"
                },
            ),
            (Field::Battery, l.tr("Battery", "Bateria")),
            (Field::Codec, l.tr("Codec ID", "Kod kodeka")),
        ] {
            let value = match s.value(field) {
                Some(Value::Firmware(a, b)) => format!("{a}.{b:02}"),
                Some(Value::FirmwareVersion(a, b, Some(patch))) => {
                    format!("{a}.{b}.{patch}")
                }
                Some(Value::FirmwareVersion(a, b, None)) => format!("{a}.{b}"),
                Some(Value::Number(n)) if field == Field::Battery => format!("{n}%"),
                Some(Value::Number(n)) => n.to_string(),
                _ => continue,
            };
            info = info.child(numeric().child(format!("{label}  {value}")));
        }
        view = view.child(info);
        let usb_btr17 = s.endpoint.model == Model::Btr17 && s.endpoint.route == Route::Usb;
        if usb_btr17 {
            view = view.child(div().text_sm().text_color(cx.theme().muted_foreground).child(l.tr(
                "The USB switch is separate from the preset. Bypass allows reading the curve. If EQ OFF stops USB reads, choose a preset on the BTR17 and reconnect.",
                "Przełącznik USB i preset to osobne ustawienia. Bypass pozwala odczytać krzywą. Jeśli EQ OFF zablokuje odczyt, wybierz preset na BTR17 i połącz ponownie.",
            )));
        }
        if let Some(Value::Flag(eq)) = s.value(Field::Eq) {
            view = view.child(focus_row(
                "device-eq",
                h_flex().child(
                    Button::new("eq")
                        .label(match (usb_btr17, eq) {
                            (true, true) => {
                                l.tr("USB EQ switch: on", "Przełącznik EQ przez USB: wł.")
                            }
                            (true, false) => {
                                l.tr("USB EQ switch: off", "Przełącznik EQ przez USB: wył.")
                            }
                            (false, true) => l.tr("EQ on", "EQ włączony"),
                            (false, false) => l.tr("EQ off", "EQ wyłączony"),
                        })
                        .selected(eq)
                        .toggled(eq)
                        .disabled(disabled || s.endpoint.model == Model::Eh11)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.execute(
                                Command::Set {
                                    revision,
                                    field: Field::Eq,
                                    value: Value::Flag(!eq),
                                },
                                window,
                                cx,
                            )
                        })),
                ),
            ));
        }
        if let Some(id) = s.number(Field::Preset) {
            let mut choices = h_flex().flex_wrap().gap_2();
            for &n in s.presets() {
                let label = if let Some(slot) = s.custom_slot(n) {
                    format!("{} {slot}", l.tr("User", "Własny"))
                } else if n >= 11 {
                    l.tr("Bypass", "Obejście").into()
                } else {
                    format!("{n}")
                };
                choices = choices.child(
                    choice(("preset", n as usize), label.clone(), n == id, l)
                        .accessibility_label(if n == id {
                            format!("{}: {label}", l.tr("Current preset", "Bieżący preset"))
                        } else {
                            format!("Preset: {label}")
                        })
                        .disabled(disabled || n == id)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.execute(
                                Command::Set {
                                    revision,
                                    field: Field::Preset,
                                    value: Value::Number(n),
                                },
                                window,
                                cx,
                            )
                        })),
                );
            }
            view = view
                .child(l.tr("Select preset", "Wybierz preset"))
                .child(focus_row("presets", choices));
        }
        if !s.editable() {
            view = view.child(l.tr(
                "Read only · select a user preset to edit PEQ.",
                "Tylko odczyt · do edycji PEQ wybierz preset użytkownika.",
            ));
        }
        for (i, (field, title, min, max)) in [
            (Field::Volume, l.tr("Volume", "Głośność"), 0, 120),
            (Field::Balance, l.tr("Balance", "Balans"), -12, 12),
            (Field::Gain, l.tr("Gain", "Wzmocnienie"), 0, 1),
            (Field::Filter, l.tr("Filter", "Filtr"), 0, 7),
            (Field::Input, l.tr("Input", "Wejście"), 1, 8),
        ]
        .into_iter()
        .enumerate()
        {
            let Some(current) = s.number(field) else {
                continue;
            };
            let mut row = h_flex()
                .gap_3()
                .items_center()
                .child(div().w(px(150.)).child(title));
            for (step, label) in [(-1, "−"), (1, "+")] {
                let next = current + step;
                let action = match (field, step) {
                    (Field::Filter, -1) => l.tr("Previous", "Poprzedni"),
                    (Field::Filter, _) => l.tr("Next", "Następny"),
                    (Field::Input, -1) => l.tr("Previous", "Poprzednie"),
                    (Field::Input, _) => l.tr("Next", "Następne"),
                    (_, -1) => l.tr("Decrease", "Zmniejsz"),
                    _ => l.tr("Increase", "Zwiększ"),
                };
                if step == 1 {
                    row = row.child(
                        numeric()
                            .w(px(48.))
                            .text_center()
                            .child(current.to_string()),
                    );
                }
                row = row.child(
                    Button::new((label, i))
                        .label(label)
                        .accessibility_label(format!("{title}: {current}. {action}"))
                        .disabled(disabled || !(min..=max).contains(&next))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.execute(
                                Command::Set {
                                    revision,
                                    field,
                                    value: Value::Number(next),
                                },
                                window,
                                cx,
                            )
                        })),
                );
            }
            view = view.child(focus_row(("adjust", i), row));
        }
        view
    }
}
