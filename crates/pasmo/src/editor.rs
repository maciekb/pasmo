use std::{cell::Cell, rc::Rc};

use gpui_kit::*;
use gpui_kit::{
    component::{
        button::*,
        input::{Input, InputEvent, InputState},
        *,
    },
    prelude::FluentBuilder,
};
use pasmo_core::{Band, Profile, Shape, peq};

use crate::{Language, choice, curve_color, focus_row, numeric, status_text};

#[derive(Clone, Copy)]
pub struct Limits {
    pub editable: bool,
    pub preamp: bool,
    pub min_gain: i16,
    pub step: i16,
    pub min_q: u16,
    pub max_q: u16,
    pub q_step: u16,
    pub new_filters: bool,
    pub exact_decimal: bool,
}

pub enum Edit {
    Band(u8, Band),
    Preamp(i16),
}

pub(crate) struct Editor {
    confirmed: Profile,
    draft: Profile,
    limits: Limits,
    language: Language,
    busy: bool,
    hardware: bool,
    selected: usize,
    inputs: [Entity<InputState>; 4],
    band_text: Vec<[String; 3]>,
    _subscriptions: Vec<Subscription>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    dragging: Option<(usize, Point<Pixels>)>,
}

impl EventEmitter<Edit> for Editor {}

fn scaled(text: &str, scale: f64) -> Option<i32> {
    let text = text.trim();
    let value = if text.contains(',') {
        text.replace(',', ".").parse::<f64>()
    } else {
        text.parse::<f64>()
    }
    .ok()?
        * scale;
    if !value.is_finite()
        || (value - value.round()).abs() > 0.00001
        || value.abs() > i32::MAX as f64
    {
        return None;
    }
    Some(value.round() as i32)
}

fn gain_valid(value: i32, min: i16, step: i16) -> bool {
    value >= min as i32 && value <= 120 && value % i32::from(step.max(1)) == 0
}

fn band_values(band: Band, language: Language) -> [String; 3] {
    [
        band.hz.to_string(),
        language.decimal(format!("{:.1}", band.gain as f32 / 10.)),
        language.decimal(format!("{:.2}", band.q as f32 / 100.)),
    ]
}

fn invalid_band(values: &[String; 3], limits: Limits) -> bool {
    values
        .iter()
        .enumerate()
        .any(|(i, value)| valid_text(value, i, limits).is_none())
}

fn band_summary(l: Language, band: &Band) -> String {
    format!(
        "{} Hz · {} dB · Q {} · {}",
        band.hz,
        l.decimal(format!("{:+.1}", band.gain as f32 / 10.)),
        l.decimal(format!("{:.2}", band.q as f32 / 100.)),
        l.filter(band.shape),
    )
}

fn valid_text(text: &str, index: usize, limits: Limits) -> Option<i32> {
    let places = match index {
        0 => 0,
        2 => 2,
        _ => 1,
    };
    let v = if limits.exact_decimal {
        let normalized = text.replace(',', ".");
        i32::try_from(pasmo_core::profiles::exact_decimal(&normalized, places)?).ok()?
    } else {
        scaled(text, [1., 10., 100.][places])?
    };
    match index {
        0 if (20..=20_000).contains(&v) => Some(v),
        1 if gain_valid(v, limits.min_gain, limits.step) => Some(v),
        2 if (limits.min_q as i32..=limits.max_q as i32).contains(&v)
            && (v - limits.min_q as i32) % i32::from(limits.q_step.max(1)) == 0 =>
        {
            Some(v)
        }
        3 if gain_valid(v, -120, limits.step) => Some(v),
        _ => None,
    }
}

fn plot_point(bounds: Bounds<Pixels>, hz: u32, gain: f32, min: f32) -> Point<Pixels> {
    let x = peq::position(hz.clamp(20, 20_000));
    let y = ((12. - gain) / (12. - min)).clamp(0., 1.);
    point(
        bounds.origin.x + bounds.size.width * x,
        bounds.origin.y + bounds.size.height * y,
    )
}

fn point_values(
    bounds: Bounds<Pixels>,
    position: Point<Pixels>,
    min: i16,
    step: i16,
) -> (u32, i16) {
    let x = ((position.x - bounds.origin.x) / bounds.size.width).clamp(0., 1.);
    let y = ((position.y - bounds.origin.y) / bounds.size.height).clamp(0., 1.);
    let gain = 120. - y * (120. - min as f32);
    let step = step.max(1) as f32;
    (
        peq::frequency(x),
        ((gain / step).round() * step).clamp(min as f32, 120.) as i16,
    )
}

impl Editor {
    pub(crate) fn new(language: Language, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let inputs = std::array::from_fn(|_| cx.new(|cx| InputState::new(window, cx)));
        let subscriptions = inputs
            .iter()
            .enumerate()
            .map(|(index, input)| {
                cx.subscribe(input, move |this: &mut Self, _, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.update_input(index, cx);
                    }
                })
            })
            .collect();
        Self {
            confirmed: Profile::flat(),
            draft: Profile::flat(),
            limits: Limits {
                editable: false,
                preamp: false,
                min_gain: -120,
                step: 1,
                min_q: 10,
                max_q: 1000,
                q_step: 1,
                new_filters: false,
                exact_decimal: false,
            },
            language,
            busy: false,
            hardware: false,
            selected: 0,
            inputs,
            band_text: Vec::new(),
            _subscriptions: subscriptions,
            bounds: Rc::new(Cell::new(Bounds::default())),
            dragging: None,
        }
    }

    pub(crate) fn load(
        &mut self,
        profile: Profile,
        limits: Limits,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirmed = profile.clone();
        self.draft = profile;
        self.band_text = self
            .draft
            .bands
            .iter()
            .map(|&band| band_values(band, self.language))
            .collect();
        self.limits = limits;
        self.selected = 0;
        self.dragging = None;
        self.sync_inputs(true, window, cx);
        cx.notify();
    }

    // Applying one band must not discard pending edits to the other bands.
    pub(crate) fn confirm(
        &mut self,
        profile: Profile,
        field: pasmo_core::Field,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirmed = profile;
        match field {
            pasmo_core::Field::Band(i) => {
                self.draft.bands[i as usize] = self.confirmed.bands[i as usize];
                self.band_text[i as usize] =
                    band_values(self.draft.bands[i as usize], self.language);
                if self.selected == i as usize {
                    self.sync_inputs(false, window, cx);
                }
            }
            pasmo_core::Field::Preamp => {
                self.draft.preamp = self.confirmed.preamp;
                let value = self
                    .language
                    .decimal(format!("{:.1}", self.draft.preamp as f32 / 10.));
                self.inputs[3].update(cx, |input, cx| input.set_value(value, window, cx));
            }
            _ => {}
        }
        cx.notify();
    }

    pub(crate) fn configure(&mut self, busy: bool, hardware: bool, cx: &mut Context<Self>) {
        if self.busy == busy && self.hardware == hardware {
            return;
        }
        self.busy = busy;
        self.hardware = hardware;
        if busy {
            self.dragging = None;
        }
        cx.notify();
    }

    pub(crate) fn set_language(
        &mut self,
        language: Language,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.language = language;
        // Never reinterpret invalid text as a valid number during a locale change.
        let localize = |text: &mut String, index| {
            let (from, to) = if language.0 { ('.', ",") } else { (',', ".") };
            if text.contains(from) && valid_text(text, index, self.limits).is_some() {
                *text = text.replace(from, to);
            }
        };
        for values in &mut self.band_text {
            for (index, text) in values.iter_mut().enumerate() {
                localize(text, index);
            }
        }
        let mut preamp = self.inputs[3].read(cx).value().to_string();
        localize(&mut preamp, 3);
        if self.inputs[3].read(cx).value().as_ref() != preamp.as_str() {
            self.inputs[3].update(cx, |input, cx| input.set_value(preamp, window, cx));
        }
        self.sync_inputs(false, window, cx);
        cx.notify();
    }

    fn sync_inputs(&mut self, preamp: bool, window: &mut Window, cx: &mut Context<Self>) {
        for (index, input) in self.inputs[..3].iter().enumerate() {
            let value = self
                .band_text
                .get(self.selected)
                .map_or("", |band| band[index].as_str());
            if input.read(cx).value().as_ref() != value {
                input.update(cx, |input, cx| {
                    input.set_value(value.to_owned(), window, cx)
                });
            }
        }
        if preamp {
            let value = self
                .language
                .decimal(format!("{:.1}", self.draft.preamp as f32 / 10.));
            self.inputs[3].update(cx, |input, cx| input.set_value(value, window, cx));
        }
    }

    pub(super) fn has_draft(&self, cx: &App) -> bool {
        self.draft != self.confirmed
            || self
                .band_text
                .iter()
                .any(|values| invalid_band(values, self.limits))
            || (self.limits.preamp && self.valid(3, cx).is_none())
    }

    fn valid(&self, index: usize, cx: &App) -> Option<i32> {
        valid_text(&self.inputs[index].read(cx).value(), index, self.limits)
    }

    fn range_hint(&self, index: usize) -> String {
        let step = self.language.tr("step", "krok");
        let hint = match index {
            0 => return "20–20 000 Hz".into(),
            2 => format!(
                "{:.2}–{:.2} · {step} {:.2}",
                self.limits.min_q as f32 / 100.,
                self.limits.max_q as f32 / 100.,
                self.limits.q_step as f32 / 100.
            ),
            _ => {
                let min = if index == 3 {
                    -120
                } else {
                    self.limits.min_gain
                };
                format!(
                    "{}…+12 dB · {step} {:.1}",
                    min as f32 / 10.,
                    self.limits.step as f32 / 10.
                )
            }
        };
        self.language.decimal(hint)
    }

    fn update_input(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.limits.editable || self.busy {
            return;
        }
        if index < 3
            && let Some(values) = self.band_text.get_mut(self.selected)
        {
            values[index] = self.inputs[index].read(cx).value().to_string();
        }
        if let Some(value) = self.valid(index, cx) {
            if index == 3 {
                self.draft.preamp = value as i16;
            } else if let Some(band) = self.draft.bands.get_mut(self.selected) {
                match index {
                    0 => band.hz = value as u32,
                    1 => band.gain = value as i16,
                    2 => band.q = value as u16,
                    _ => {}
                }
            }
        }
        cx.notify();
    }

    fn move_pointer(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((index, offset)) = self.dragging {
            let (hz, gain) = point_values(
                self.bounds.get(),
                position - offset,
                self.limits.min_gain,
                self.limits.step,
            );
            if let Some(band) = self.draft.bands.get_mut(index) {
                let values = &mut self.band_text[index];
                if valid_text(&values[0], 0, self.limits).is_some() {
                    band.hz = hz;
                    values[0] = hz.to_string();
                    self.inputs[0].update(cx, |input, cx| {
                        input.set_value(values[0].clone(), window, cx)
                    });
                }
                if valid_text(&values[1], 1, self.limits).is_some() {
                    band.gain = gain;
                    values[1] = self.language.decimal(format!("{:.1}", gain as f32 / 10.));
                    self.inputs[1].update(cx, |input, cx| {
                        input.set_value(values[1].clone(), window, cx)
                    });
                }
            }
            cx.notify();
        }
    }
}

fn stroke(
    window: &mut Window,
    points: impl IntoIterator<Item = Point<Pixels>>,
    color: Hsla,
    width: f32,
    dashed: bool,
) {
    let mut path = PathBuilder::stroke(px(width));
    if dashed {
        path = path.dash_array(&[px(5.), px(4.)]);
    }
    for (i, p) in points.into_iter().enumerate() {
        if i == 0 {
            path.move_to(p);
        } else {
            path.line_to(p);
        }
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let l = self.language;
        let muted = cx.theme().muted_foreground;
        let grid = cx.theme().border;
        let accent = curve_color(cx.theme());
        let background = cx.theme().background;
        let danger = cx.theme().danger;
        // Reserve room for the controls and a line of validation without moving
        // the plotted points while the user is entering a number.
        let chart_height = (window.viewport_size().height - px(496.)).max(px(88.));
        let enabled = self.limits.editable && !self.busy;
        let has_band = self.selected < self.draft.bands.len();
        let min = self.limits.min_gain.min(-120) as f32 / 10.;
        let bounds_ref = self.bounds.clone();
        let show_comparison = self.confirmed != self.draft;
        let confirmed = show_comparison.then(|| self.confirmed.response::<256>());
        let draft = self.draft.response::<256>();
        let bands = self.draft.bands.clone();
        let selected = self.selected;
        let band_dirty = self.draft.bands.get(selected) != self.confirmed.bands.get(selected);
        let comparison_label = if self.hardware {
            l.tr("Confirmed", "Potwierdzone")
        } else {
            l.tr("Applied", "Zastosowane")
        };
        let invalid = std::array::from_fn::<_, 4, _>(|index| self.valid(index, cx).is_none());
        let band_valid = !invalid[..3].contains(&true);
        let preamp_valid = !invalid[3];
        let ticks = [
            (20, "20 Hz"),
            (200, "200 Hz"),
            (2000, "2 kHz"),
            (20000, "20 kHz"),
        ];
        let chart = div()
            .id("peq-chart")
            .w_full()
            .h(chart_height)
            .relative()
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_ref.set(bounds);
                    },
                    move |bounds, _, window, _| {
                        for (hz, _) in ticks {
                            let x = plot_point(bounds, hz, 0., min).x;
                            stroke(
                                window,
                                [
                                    point(x, bounds.origin.y),
                                    point(x, bounds.origin.y + bounds.size.height),
                                ],
                                grid,
                                1.,
                                false,
                            );
                        }
                        for db in [-24., -12., 0., 12.] {
                            if db < min {
                                continue;
                            }
                            let y = plot_point(bounds, 20, db, min).y;
                            stroke(
                                window,
                                [
                                    point(bounds.origin.x, y),
                                    point(bounds.origin.x + bounds.size.width, y),
                                ],
                                grid,
                                if db == 0. { 1.5 } else { 1. },
                                false,
                            );
                        }
                        let points = |values: [f32; 256]| {
                            values.into_iter().enumerate().map(move |(i, db)| {
                                point(
                                    bounds.origin.x + bounds.size.width * (i as f32 / 255.),
                                    plot_point(bounds, 20, db, min).y,
                                )
                            })
                        };
                        if let Some(confirmed) = confirmed {
                            stroke(window, points(confirmed), muted, 1.5, true);
                        }
                        stroke(window, points(draft), accent, 2.5, false);
                        for (i, band) in bands.iter().enumerate() {
                            let p = plot_point(bounds, band.hz, band.gain as f32 / 10., min);
                            let r = if i == selected { 7. } else { 4. };
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(p.x - px(r), p.y - px(r)),
                                    size(px(r * 2.), px(r * 2.)),
                                ),
                                px(r),
                                accent,
                                px(if i == selected { 2. } else { 0. }),
                                background,
                                Default::default(),
                            ));
                        }
                    },
                )
                .size_full(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    let bounds = this.bounds.get();
                    let nearest = this
                        .draft
                        .bands
                        .iter()
                        .enumerate()
                        .map(|(i, band)| {
                            let p = plot_point(bounds, band.hz, band.gain as f32 / 10., min);
                            let dx: f32 = (event.position.x - p.x).into();
                            let dy: f32 = (event.position.y - p.y).into();
                            (i, p, dx * dx + dy * dy)
                        })
                        .min_by(|a, b| a.2.total_cmp(&b.2));
                    if let Some((i, p, _)) = nearest.filter(|item| item.2 <= 22. * 22.) {
                        if this.selected != i {
                            this.selected = i;
                            this.sync_inputs(false, window, cx);
                        }
                        if enabled {
                            this.dragging = Some((i, event.position - p));
                        }
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                this.move_pointer(event.position, window, cx)
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = None),
            );
        let legend = |label: &'static str, color: Hsla, dashed| {
            h_flex()
                .gap_1()
                .items_center()
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let y = bounds.center().y;
                            stroke(
                                window,
                                [point(bounds.left(), y), point(bounds.right(), y)],
                                color,
                                2.,
                                dashed,
                            );
                        },
                    )
                    .w(px(24.))
                    .h(px(12.)),
                )
                .child(label)
        };
        let field = |index: usize, label: &'static str, disabled: bool| {
            let hint = (invalid[index] && !disabled).then(|| self.range_hint(index));
            v_flex()
                .gap_1()
                .w(px([120., 132., 96., 168.][index]))
                .child(div().text_xs().text_color(muted).child(label))
                .child(
                    numeric().font_weight(FontWeight::MEDIUM).w_full().child(
                        Input::new(&self.inputs[index])
                            .id(match index {
                                0 => "peq-hz",
                                1 => "peq-gain",
                                2 => "peq-q",
                                _ => "peq-preamp",
                            })
                            .aria_label(if let Some(hint) = &hint {
                                format!("{label}: {hint}").into()
                            } else {
                                SharedString::from(label)
                            })
                            .disabled(disabled),
                    ),
                )
                .when_some(hint, |this, hint| {
                    this.child(
                        status_text(("peq-hint", index), hint)
                            .text_xs()
                            .text_color(danger),
                    )
                })
        };
        let mut plotted = String::new();
        let mut overview = format!(
            "{}: {} – {}, {min:.0} dB – +12 dB. {}: {}. ",
            l.tr("Frequency response", "Charakterystyka częstotliwościowa"),
            ticks[0].1,
            ticks[3].1,
            l.tr("Solid line", "Linia ciągła"),
            l.tr("Draft", "Szkic"),
        );
        overview.push_str(if show_comparison {
            l.tr("Dashed line: ", "Linia przerywana: ")
        } else {
            l.tr("Same settings as: ", "Ustawienia takie jak: ")
        });
        overview.push_str(comparison_label);
        overview.push_str(l.tr(". Changed bands: ", ". Zmienione pasma: "));
        let start = overview.len();
        let band_row = focus_row(
            "bands",
            h_flex()
                .flex_wrap()
                .gap_1()
                .children(self.draft.bands.iter().enumerate().map(|(i, band)| {
                    let dirty = self.confirmed.bands.get(i) != Some(band);
                    if dirty {
                        use std::fmt::Write;
                        if overview.len() != start {
                            overview.push_str(", ");
                        }
                        write!(overview, "{}", i + 1).unwrap();
                    }
                    let invalid = invalid_band(&self.band_text[i], self.limits);
                    if invalid {
                        if !plotted.is_empty() {
                            plotted.push_str("; ");
                        }
                        plotted.push_str(&format!(
                            "{} {}: {}",
                            l.tr("Band", "Pasmo"),
                            i + 1,
                            band_summary(l, band)
                        ));
                    }
                    let marker = match (dirty, invalid) {
                        (true, true) => " *!",
                        (true, false) => " *",
                        (false, true) => " !",
                        (false, false) => "",
                    };
                    let state = match (dirty, invalid) {
                        (true, true) => {
                            l.tr("changed, invalid draft", "zmienione, niepoprawny szkic")
                        }
                        (true, false) => l.tr("changed", "zmienione"),
                        (false, true) => l.tr("invalid draft", "niepoprawny szkic"),
                        (false, false) => l.tr("unchanged", "bez zmian"),
                    };
                    let selection = if i == selected {
                        l.tr("selected", "wybrane")
                    } else {
                        l.tr("not selected", "niewybrane")
                    };
                    choice(
                        ("peq-band", i),
                        format!("{}{marker}", i + 1),
                        i == selected,
                        l,
                    )
                    .w(px(56.))
                    .accessibility_label(format!(
                        "{} {} · {} · {}",
                        l.tr("Band", "Pasmo"),
                        i + 1,
                        selection,
                        state
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.selected != i {
                            this.selected = i;
                            this.sync_inputs(false, window, cx);
                            cx.notify();
                        }
                    }))
                })),
        );
        if overview.len() == start {
            overview.push_str(l.tr("none", "brak"));
        }
        if self.draft.preamp != self.confirmed.preamp {
            overview.push_str(l.tr(". Preamp changed", ". Zmieniono przedwzmacniacz"));
        }
        if self.limits.preamp && !preamp_valid {
            if !plotted.is_empty() {
                plotted.push_str("; ");
            }
            plotted.push_str(&format!(
                "{}: {} dB",
                l.tr("Preamp", "Przedwzmacniacz"),
                l.decimal(format!("{:+.1}", self.draft.preamp as f32 / 10.))
            ));
        }
        v_flex()
            .w_full()
            .gap_2()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .justify_between()
                    .items_center()
                    .text_sm()
                    .text_color(muted)
                    .child(status_text(
                        "peq-calculation",
                        l.tr(
                            "Calculated preview · not a measurement",
                            "Symulacja charakterystyki · nie pomiar",
                        ),
                    ))
                    .child(
                        h_flex()
                            .gap_3()
                            .child(legend(l.tr("Draft", "Szkic"), accent, false))
                            .child(legend(comparison_label, muted, true)),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_stretch()
                    .pt_1()
                    .pr_2()
                    .child(
                        v_flex()
                            .w(px(44.))
                            .h(chart_height)
                            .justify_between()
                            .text_xs()
                            .text_color(muted)
                            .child("+12 dB")
                            .child("0 dB")
                            .when(min < -12., |axis| axis.child("-12 dB"))
                            .child(format!("{min:.0} dB")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(chart.role(Role::Label).aria_value(overview)),
                    ),
            )
            .child(
                div()
                    .ml(px(52.))
                    .mr_2()
                    .relative()
                    .h(px(20.))
                    .text_xs()
                    .text_color(muted)
                    .children(ticks.map(|(hz, label)| {
                        let tick = div().absolute().child(label);
                        match hz {
                            20 => tick.left_0(),
                            20000 => tick.right_0(),
                            _ => tick
                                .left(relative(peq::position(hz)))
                                .ml(-px(32.))
                                .w(px(64.))
                                .text_center(),
                        }
                    })),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_4()
                    .text_sm()
                    .text_color(muted)
                    .child(status_text(
                        "peq-band-key",
                        l.tr(
                            "* Changed · ! Invalid draft",
                            "* Zmienione · ! Niepoprawny szkic",
                        ),
                    ))
                    .child(if plotted.is_empty() {
                        status_text(
                            "peq-edit-help",
                            l.tr(
                                "Drag a point or select a band and enter values below.",
                                "Przeciągnij punkt lub wybierz pasmo i wpisz wartości poniżej.",
                            ),
                        )
                    } else {
                        status_text(
                            "peq-plotted-values",
                            format!(
                                "{} {plotted}",
                                l.tr(
                                    "Last valid values on graph:",
                                    "Ostatnie poprawne wartości na wykresie:",
                                )
                            ),
                        )
                        .text_color(cx.theme().foreground)
                    }),
            )
            .child(band_row)
            .child(focus_row(
                "band-fields",
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .items_start()
                    .child(field(
                        0,
                        l.tr("Frequency · Hz", "Częstotliwość · Hz"),
                        !enabled || !has_band,
                    ))
                    .child(field(
                        1,
                        l.tr("Gain · dB", "Wzmocnienie · dB"),
                        !enabled || !has_band,
                    ))
                    .child(field(2, "Q", !enabled || !has_band))
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(l.tr("Filter", "Filtr")),
                            )
                            .child(
                                h_flex().flex_wrap().gap_1().children(
                                    (if self.limits.new_filters {
                                        &[
                                            Shape::Peak,
                                            Shape::LowShelf,
                                            Shape::HighShelf,
                                            Shape::BandPass,
                                            Shape::LowPass,
                                            Shape::HighPass,
                                            Shape::AllPass,
                                        ][..]
                                    } else {
                                        &[Shape::Peak, Shape::LowShelf, Shape::HighShelf][..]
                                    })
                                    .iter()
                                    .copied()
                                    .map(|shape| {
                                        let id = match shape {
                                            Shape::Peak => "peak",
                                            Shape::LowShelf => "low",
                                            Shape::HighShelf => "high",
                                            Shape::BandPass => "band-pass",
                                            Shape::LowPass => "low-pass",
                                            Shape::HighPass => "high-pass",
                                            Shape::AllPass => "all-pass",
                                        };
                                        let active = self
                                            .draft
                                            .bands
                                            .get(selected)
                                            .is_some_and(|b| b.shape == shape);
                                        choice(id, l.filter(shape), active, l)
                                            .disabled(!enabled || !has_band)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(band) =
                                                    this.draft.bands.get_mut(this.selected)
                                                    && band.shape != shape
                                                {
                                                    band.shape = shape;
                                                    cx.notify();
                                                }
                                            }))
                                    }),
                                ),
                            ),
                    ),
            ))
            .child(focus_row(
                "band-actions",
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("apply-band")
                            .primary()
                            .label(l.tr("Apply band", "Zastosuj pasmo"))
                            .disabled(!enabled || !has_band || !band_valid || !band_dirty)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(band) = this.draft.bands.get(this.selected) {
                                    cx.emit(Edit::Band(this.selected as u8, *band));
                                }
                            })),
                    )
                    .child(
                        Button::new("cancel-band")
                            .label(l.tr("Cancel band", "Anuluj pasmo"))
                            .disabled(!enabled || !has_band || (!band_dirty && band_valid))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let (Some(draft), Some(confirmed)) = (
                                    this.draft.bands.get_mut(this.selected),
                                    this.confirmed.bands.get(this.selected),
                                ) {
                                    *draft = *confirmed;
                                    this.band_text[this.selected] =
                                        band_values(*draft, this.language);
                                }
                                this.sync_inputs(false, window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        numeric().text_sm().text_color(muted).child(status_text(
                            "band-comparison",
                            self.confirmed
                                .bands
                                .get(selected)
                                .map(|b| format!("{comparison_label}: {}", band_summary(l, b)))
                                .unwrap_or_default(),
                        )),
                    ),
            ))
            .when(self.limits.preamp, |this| {
                this.child(focus_row(
                    "preamp-fields",
                    h_flex()
                        .gap_3()
                        .flex_wrap()
                        .pt_3()
                        .border_t_1()
                        .border_color(grid)
                        .items_start()
                        .child(field(
                            3,
                            l.tr("Preamp · dB", "Przedwzmacniacz · dB"),
                            !enabled,
                        ))
                        .child(
                            h_flex()
                                .flex_wrap()
                                .pt_6()
                                .items_center()
                                .gap_3()
                                .child(
                                    Button::new("apply-preamp")
                                        .label(l.tr("Apply preamp", "Zastosuj przedwzmacniacz"))
                                        .disabled(
                                            !enabled
                                                || !preamp_valid
                                                || self.draft.preamp == self.confirmed.preamp,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            cx.emit(Edit::Preamp(this.draft.preamp))
                                        })),
                                )
                                .child(
                                    Button::new("cancel-preamp")
                                        .label(l.tr("Cancel", "Anuluj"))
                                        .disabled(
                                            !enabled
                                                || (preamp_valid
                                                    && self.draft.preamp == self.confirmed.preamp),
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.draft.preamp = this.confirmed.preamp;
                                            let value = this.language.decimal(format!(
                                                "{:.1}",
                                                this.draft.preamp as f32 / 10.
                                            ));
                                            this.inputs[3].update(cx, |input, cx| {
                                                input.set_value(value, window, cx)
                                            });
                                            cx.notify();
                                        })),
                                )
                                .child(numeric().text_sm().text_color(muted).child(status_text(
                                    "preamp-comparison",
                                    format!(
                                        "{}: {} dB",
                                        comparison_label,
                                        l.decimal(format!(
                                            "{:+.1}",
                                            self.confirmed.preamp as f32 / 10.
                                        ))
                                    ),
                                ))),
                        ),
                ))
            })
    }
}
