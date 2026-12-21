use super::*;
use std::sync::{Arc, Mutex};

#[derive(Default, Clone)]
struct Unit(Arc<Mutex<Device>>);

#[derive(Default)]
struct Device {
    values: HashMap<Field, Value>,
    writes: Vec<(Field, Value)>,
    saves: Vec<i32>,
    save_error: Option<Error>,
    lose_on: Option<Field>,
    reject_on: Option<Field>,
    change_preset_on: Option<Field>,
    preset_during_curve: std::collections::VecDeque<i32>,
    read_error: Option<(Field, Error)>,
    write_error: Option<Error>,
    failed: bool,
    curve_ready: Option<tokio::time::Instant>,
    ignore: bool,
}

#[async_trait::async_trait]
impl Link for Unit {
    async fn read_exchange(&mut self, field: Field) -> crate::Exchange<Value> {
        let mut unit = self.0.lock().unwrap();
        if let Some((target, error)) = unit.read_error
            && target == field
        {
            return Err(Failure::from_link(error, unit.failed));
        }
        if unit
            .curve_ready
            .is_some_and(|t| tokio::time::Instant::now() >= t)
        {
            unit.values.insert(Field::Preamp, Value::Number(-60));
            unit.curve_ready = None;
        }
        if field == Field::Band(5)
            && let Some(slot) = unit.preset_during_curve.pop_front()
        {
            unit.values.insert(Field::Preset, Value::Number(slot));
            unit.values.insert(Field::Preamp, Value::Number(-60));
        }
        if unit.change_preset_on == Some(field) {
            unit.values.insert(Field::Preset, Value::Number(161));
        }
        unit.values
            .get(&field)
            .copied()
            .ok_or_else(|| Error::Unsupported.into())
    }

    async fn write(&mut self, field: Field, value: Value, _: Option<i32>) -> Exchange<()> {
        let mut unit = self.0.lock().unwrap();
        if let Some(error) = unit.write_error {
            return Err(Failure::from_link(error, unit.failed));
        }
        unit.writes.push((field, value));
        if unit.reject_on == Some(field) {
            return Err(Error::Rejected.into());
        }
        if !unit.ignore {
            unit.values.insert(field, value);
        }
        if unit.lose_on == Some(field) {
            return Err(Error::Disconnected.into());
        }
        Ok(())
    }

    async fn save(&mut self, preset: i32) -> Result<crate::k17::SaveAck, crate::SaveFailure> {
        let mut unit = self.0.lock().unwrap();
        if let Some(error) = unit.save_error {
            return Err(match error {
                Error::UnknownOutcome => crate::SaveFailure::Unconfirmed,
                _ => crate::SaveFailure::NotSent(error.into()),
            });
        }
        unit.saves.push(preset);
        Ok(crate::k17::SaveAck::fixture())
    }
}

async fn setup(route: Route, preset: i32) -> (Session, Unit) {
    let unit = Unit::default();
    {
        let mut device = unit.0.lock().unwrap();
        device.values.extend([
            (Field::Preset, Value::Number(preset)),
            (Field::Preamp, Value::Number(0)),
            (Field::Eq, Value::Flag(true)),
            (Field::Firmware, Value::Firmware(1, 31)),
        ]);
        for (i, b) in Profile::flat().bands.into_iter().enumerate() {
            device.values.insert(Field::Band(i as u8), Value::Band(b));
        }
    }
    let endpoint = Endpoint {
        id: "path".into(),
        name: "BTR17".into(),
        model: Model::Btr17,
        route,
    };
    let mut connection = Connection {
        link: Box::new(unit.clone()),
        data: Snapshot {
            endpoint,
            values: HashMap::new(),
            revision: 0,
        },
    };
    connection.refresh().await.unwrap();
    (
        Session {
            active: Some(connection),
            ..Session::default()
        },
        unit,
    )
}

fn edit(session: &Session) -> Command {
    Command::Set {
        revision: session.state().active.unwrap().revision,
        field: Field::Preamp,
        value: Value::Number(-25),
    }
}

#[test]
fn shape_capability_is_limited_to_btr13() {
    for shape in [
        Shape::Peak,
        Shape::LowShelf,
        Shape::HighShelf,
        Shape::BandPass,
        Shape::LowPass,
        Shape::HighPass,
        Shape::AllPass,
    ] {
        assert!(Model::Btr13.supports_shape(shape));
    }
    for model in [
        Model::Btr15,
        Model::Btr7,
        Model::Btr17,
        Model::Eh11,
        Model::K17,
    ] {
        assert!(model.supports_shape(Shape::LowShelf));
        assert!(!model.supports_shape(Shape::BandPass));
        assert!(!model.supports_shape(Shape::AllPass));
    }
}

#[tokio::test]
async fn save_is_only_available_for_k17_serial() {
    let (mut session, unit) = setup(Route::Usb, 160).await;
    let revision = session.state().active.unwrap().revision;
    assert_eq!(
        session.execute(Command::Save { revision }).await,
        Err(Error::Unsupported)
    );
    assert!(unit.0.lock().unwrap().writes.is_empty());
    assert!(!session.state().blocked);
}

fn k17_session(preset: i32, unit: &Unit) -> Session {
    unit.0
        .lock()
        .unwrap()
        .values
        .insert(Field::Preset, Value::Number(preset));
    Session::k17_fixture(preset, Box::new(unit.clone()), false)
}

impl Session {
    pub(crate) fn k17_fixture(preset: i32, link: Box<dyn Link>, blocked: bool) -> Self {
        Session {
            active: Some(Connection {
                link,
                data: Snapshot {
                    endpoint: Endpoint {
                        id: "serial".into(),
                        name: "K17".into(),
                        model: Model::K17,
                        route: Route::Serial,
                    },
                    revision: 7,
                    values: HashMap::from([(Field::Preset, Value::Number(preset))]),
                },
            }),
            blocked,
            ..Session::default()
        }
    }
}

#[tokio::test]
async fn k17_save_requires_current_revision_editable_slot_and_live_preset() {
    let unit = Unit::default();
    let mut session = k17_session(8, &unit);
    session
        .execute(Command::Save { revision: 7 })
        .await
        .unwrap();
    assert_eq!(unit.0.lock().unwrap().saves, [8]);
    assert!(unit.0.lock().unwrap().writes.is_empty());

    let unit = Unit::default();
    let mut session = k17_session(8, &unit);
    assert_eq!(
        session.execute(Command::Save { revision: 6 }).await,
        Err(Error::Stale)
    );
    assert!(unit.0.lock().unwrap().saves.is_empty());

    let unit = Unit::default();
    let mut session = k17_session(2, &unit);
    assert_eq!(
        session.execute(Command::Save { revision: 7 }).await,
        Err(Error::Denied)
    );
    assert!(unit.0.lock().unwrap().saves.is_empty());

    let unit = Unit::default();
    let mut session = k17_session(8, &unit);
    unit.0
        .lock()
        .unwrap()
        .values
        .insert(Field::Preset, Value::Number(9));
    assert_eq!(
        session.execute(Command::Save { revision: 7 }).await,
        Err(Error::Stale)
    );
    assert!(unit.0.lock().unwrap().saves.is_empty());

    for error in [Error::Timeout, Error::UnknownOutcome] {
        let unit = Unit::default();
        let mut session = k17_session(8, &unit);
        unit.0.lock().unwrap().save_error = Some(error);
        assert_eq!(
            session.execute(Command::Save { revision: 7 }).await,
            Err(error)
        );
        assert!(session.state().blocked);
        assert!(session.state().active.is_none());
    }
}

#[tokio::test]
async fn only_matching_readback_updates_the_view_and_duplicate_click_is_stale() {
    let (mut s, unit) = setup(Route::Usb, 160).await;
    let late = edit(&s);
    s.execute(edit(&s)).await.unwrap();
    assert_eq!(s.state().active.unwrap().profile().unwrap().preamp, -25);
    assert_eq!(s.execute(late).await, Err(Error::Stale));
    assert_eq!(unit.0.lock().unwrap().writes.len(), 1);
    s.execute(Command::Refresh).await.unwrap();
    unit.0.lock().unwrap().ignore = true;
    let revision = s.state().active.unwrap().revision;
    assert_eq!(
        s.execute(Command::Set {
            revision,
            field: Field::Eq,
            value: Value::Flag(false)
        })
        .await,
        Err(Error::Conflict)
    );
    assert_eq!(
        s.state().active.unwrap().value(Field::Eq),
        Some(Value::Flag(true))
    );
    assert!(s.state().blocked);
}

#[tokio::test]
async fn rejects_factory_slots_front_panel_changes_and_changed_values_before_writing() {
    for (slot, field, value, error) in [
        (0, Field::Preamp, 0, Error::Denied),
        (160, Field::Preset, 161, Error::Stale),
        (160, Field::Preamp, -30, Error::Conflict),
    ] {
        let (mut s, unit) = setup(Route::Usb, slot).await;
        unit.0
            .lock()
            .unwrap()
            .values
            .insert(field, Value::Number(value));
        assert_eq!(s.execute(edit(&s)).await, Err(error));
        assert!(unit.0.lock().unwrap().writes.is_empty());
    }
}

#[tokio::test]
async fn interrupted_reads_require_a_fresh_fallback_snapshot_before_editing() {
    for (route, backup, command, field) in [
        (Route::Ble, Route::Usb, Command::Probe, Field::Preset),
        (Route::Ble, Route::Usb, Command::Refresh, Field::Preset),
        (Route::Usb, Route::Ble, Command::Refresh, Field::Band(5)),
    ] {
        let (mut session, active) = setup(route, 160).await;
        let (fallback, peer) = setup(backup, 160).await;
        let last_complete = fallback.state().active.unwrap();
        session.paired = fallback.active;
        let pending = edit(&session);
        {
            let mut device = active.0.lock().unwrap();
            device.values.insert(Field::Preamp, Value::Number(-10));
            device.read_error = Some((field, Error::Disconnected));
        }
        assert_eq!(session.execute(command).await, Err(Error::Disconnected));
        let state = session.state();
        assert_eq!(state.active.unwrap(), last_complete);
        assert!(state.paired.is_none());
        assert!(state.blocked);
        assert!(!session.can_probe());
        assert_eq!(session.execute(pending).await, Err(Error::Conflict));

        peer.0
            .lock()
            .unwrap()
            .values
            .insert(Field::Preamp, Value::Number(-60));
        session.execute(Command::Refresh).await.unwrap();
        let state = session.state();
        assert!(!state.blocked);
        assert_eq!(state.active.unwrap().number(Field::Preamp), Some(-60));
        assert!(active.0.lock().unwrap().writes.is_empty());
        assert!(peer.0.lock().unwrap().writes.is_empty());
    }
}

// A local refusal does not invalidate a link, but the same diagnostic
// after transport loss must leave the fallback locked until refresh.
#[tokio::test]
async fn refused_edit_uses_link_disposition() {
    for error in [Error::Denied, Error::Unsupported] {
        for write in [false, true] {
            for failed in [false, true] {
                let (mut session, ble) = setup(Route::Ble, 160).await;
                let (fallback, usb) = setup(Route::Usb, 160).await;
                session.paired = fallback.active;
                {
                    let mut device = ble.0.lock().unwrap();
                    device.failed = failed;
                    if write {
                        device.write_error = Some(error);
                    } else {
                        device.read_error = Some((Field::Preamp, error));
                    }
                }
                assert_eq!(session.execute(edit(&session)).await, Err(error));
                let state = session.state();
                assert_eq!(state.blocked, failed);
                assert_eq!(state.paired.is_none(), failed);
                let route = state.active.unwrap().endpoint.route;
                assert_eq!(route, if failed { Route::Usb } else { Route::Ble });
                assert!(session.verified().is_empty());
                if failed {
                    assert_eq!(session.execute(edit(&session)).await, Err(Error::Conflict));
                    session.execute(Command::Refresh).await.unwrap();
                    assert!(!session.state().blocked);
                }
                assert!(ble.0.lock().unwrap().writes.is_empty());
                assert!(usb.0.lock().unwrap().writes.is_empty());
                eprintln!(
                    "{error:?} write={write} failed={failed}: active={route:?}, blocked={}, no replay",
                    state.blocked
                );
            }
        }
    }
}

// A lost BLE peer must not take a second refresh or a replay of a verified USB edit.
#[tokio::test]
async fn usb_edit_drops_retired_ble_peer() {
    for (field, verified) in [
        (Field::Preset, &[][..]),
        (Field::Firmware, &[Field::Preamp][..]),
    ] {
        let (mut session, usb) = setup(Route::Usb, 160).await;
        let (paired, ble) = setup(Route::Ble, 160).await;
        session.paired = paired.active;
        ble.0.lock().unwrap().read_error = Some((field, Error::Disconnected));
        assert_eq!(session.execute(edit(&session)).await, Err(Error::Conflict));
        let state = session.state();
        assert!(state.blocked);
        assert!(state.paired.is_none());
        assert_eq!(state.active.unwrap().endpoint.route, Route::Usb);
        assert_eq!(session.verified(), verified);
        assert_eq!(session.execute(edit(&session)).await, Err(Error::Conflict));
        session.execute(Command::Refresh).await.unwrap();
        assert!(!session.state().blocked);
        assert_eq!(usb.0.lock().unwrap().writes.len(), verified.len());
        assert!(ble.0.lock().unwrap().writes.is_empty());
        eprintln!("lost BLE on {field:?}: verified={verified:?}, one USB refresh unlocked editing");
    }
}

#[tokio::test]
async fn lost_confirmation_does_not_repeat_on_a_linked_route() {
    let (mut s, usb) = setup(Route::Usb, 160).await;
    let (ble, other) = setup(Route::Ble, 160).await;
    s.paired = ble.active;
    usb.0.lock().unwrap().lose_on = Some(Field::Preamp);
    assert_eq!(s.execute(edit(&s)).await, Err(Error::UnknownOutcome));
    assert_eq!(s.state().active.unwrap().endpoint.route, Route::Ble);
    assert!(!s.can_probe());
    assert_eq!(s.execute(Command::Probe).await, Err(Error::Conflict));
    assert_eq!(s.execute(edit(&s)).await, Err(Error::Conflict));
    assert!(other.0.lock().unwrap().writes.is_empty());
    assert_eq!(usb.0.lock().unwrap().writes.len(), 1);
}

#[tokio::test]
async fn paired_routes_must_agree_and_never_share_firmware_limits() {
    let (mut s, usb) = setup(Route::Usb, 160).await;
    let (ble, _) = setup(Route::Ble, 161).await;
    s.paired = ble.active;
    assert_eq!(s.state().active.unwrap().min_gain(), -120);
    assert_eq!(s.state().paired.unwrap().min_gain(), -240);
    assert_eq!(s.execute(edit(&s)).await, Err(Error::Conflict));
    assert!(usb.0.lock().unwrap().writes.is_empty());
    for (minor, expected) in [(33, -120), (34, -240)] {
        usb.0
            .lock()
            .unwrap()
            .values
            .insert(Field::Firmware, Value::Firmware(1, minor));
        assert_eq!(s.execute(Command::Refresh).await, Err(Error::Conflict));
        assert!(!s.can_probe());
        assert_eq!(s.state().active.unwrap().min_gain(), expected);
    }
}

#[tokio::test]
async fn validates_whole_import_first_and_reports_only_verified_steps_on_disconnect() {
    let (mut s, usb) = setup(Route::Usb, 160).await;
    let revision = s.state().active.unwrap().revision;
    let mut profile = Profile::flat();
    profile.preamp = -30;
    profile.bands[9].gain = -121;
    assert_eq!(
        s.execute(Command::Replace {
            revision,
            profile: profile.clone()
        })
        .await,
        Err(Error::InvalidValue)
    );
    assert!(usb.0.lock().unwrap().writes.is_empty());
    profile.bands[9].gain = 0;
    profile.bands[0].gain = 10;
    usb.0.lock().unwrap().lose_on = Some(Field::Band(0));
    assert_eq!(
        s.execute(Command::Replace { revision, profile }).await,
        Err(Error::UnknownOutcome)
    );
    assert_eq!(s.verified(), [Field::Preamp]);
    assert_eq!(usb.0.lock().unwrap().writes.len(), 2);
}

#[tokio::test]
async fn slot_changed_during_preflight_cannot_receive_an_edit() {
    let (mut s, usb) = setup(Route::Usb, 160).await;
    usb.0.lock().unwrap().change_preset_on = Some(Field::Preamp);
    assert_eq!(s.execute(edit(&s)).await, Err(Error::Stale));
    assert!(usb.0.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn partially_rejected_profile_requires_refresh() {
    let (mut s, usb) = setup(Route::Usb, 160).await;
    usb.0.lock().unwrap().reject_on = Some(Field::Band(0));
    let mut profile = Profile::flat();
    profile.preamp = -50;
    profile.bands[0].gain = 10;
    let revision = s.state().active.unwrap().revision;
    assert_eq!(
        s.execute(Command::Replace { revision, profile }).await,
        Err(Error::Rejected)
    );
    assert_eq!(s.verified(), [Field::Preamp]);
    assert_eq!(s.execute(edit(&s)).await, Err(Error::Conflict));
    s.execute(Command::Refresh).await.unwrap();
    assert_eq!(s.state().active.unwrap().number(Field::Preamp), Some(-50));
    assert!(!s.state().blocked);
}

#[tokio::test]
async fn panel_eq_off_after_factory_zero_blocks_probe_and_preset_write() {
    for probe in [true, false] {
        let (mut session, usb) = setup(Route::Usb, 0).await;
        let revision = session.state().active.unwrap().revision;
        usb.0.lock().unwrap().read_error = Some((Field::Eq, Error::Timeout));
        let command = if probe {
            Command::Probe
        } else {
            Command::Set {
                revision,
                field: Field::Preset,
                value: Value::Number(2),
            }
        };
        assert_eq!(session.execute(command).await, Err(Error::EqUnavailable));
        assert!(session.state().active.is_none());
        assert!(usb.0.lock().unwrap().writes.is_empty());
    }
}

#[tokio::test]
async fn eq_off_does_not_activate_slot_zero_and_bypass_stays_readable() {
    let (mut s, usb) = setup(Route::Usb, 0).await;
    assert!(s.state().active.unwrap().profile().is_some());
    usb.0.lock().unwrap().read_error = Some((Field::Eq, Error::Timeout));
    assert_eq!(s.execute(Command::Refresh).await, Err(Error::EqUnavailable));
    assert!(s.state().active.is_none());
    assert!(usb.0.lock().unwrap().writes.is_empty());
    let (mut s, usb) = setup(Route::Usb, 240).await;
    usb.0
        .lock()
        .unwrap()
        .values
        .insert(Field::Eq, Value::Flag(false));
    s.execute(Command::Refresh).await.unwrap();
    let bypass = s.state().active.unwrap();
    assert_eq!(bypass.profile(), Some(Profile::flat()));
    assert!(!bypass.editable());
    assert_eq!(s.execute(edit(&s)).await, Err(Error::Denied));
    usb.0.lock().unwrap().read_error = Some((Field::Eq, Error::Timeout));
    assert_eq!(s.execute(Command::Refresh).await, Err(Error::Timeout));
}

#[tokio::test(start_paused = true)]
async fn changing_preset_waits_for_the_dsp_before_publishing_the_curve() {
    let (mut s, usb) = setup(Route::Usb, 240).await;
    let revision = s.state().active.unwrap().revision;
    usb.0.lock().unwrap().curve_ready =
        Some(tokio::time::Instant::now() + std::time::Duration::from_millis(250));
    s.execute(Command::Set {
        revision,
        field: Field::Preset,
        value: Value::Number(2),
    })
    .await
    .unwrap();
    let snapshot = s.state().active.unwrap();
    assert_eq!(snapshot.number(Field::Preset), Some(2));
    assert_eq!(snapshot.profile().unwrap().preamp, -60);
    assert_eq!(
        usb.0.lock().unwrap().writes,
        [(Field::Preset, Value::Number(2))]
    );
}

#[tokio::test(start_paused = true)]
async fn front_panel_motion_during_a_linked_read_publishes_only_the_settled_curve() {
    for route in [Route::Ble, Route::Usb] {
        let (mut session, active) = setup(route, 2).await;
        let other = if route == Route::Usb {
            Route::Ble
        } else {
            Route::Usb
        };
        let (peer, linked) = setup(other, 2).await;
        session.paired = peer.active;
        let old_edit = edit(&session);
        {
            let mut device = active.0.lock().unwrap();
            device.values.insert(Field::Preset, Value::Number(3));
            device.preset_during_curve.extend([6, 160]);
        }
        linked.0.lock().unwrap().values.extend([
            (Field::Preset, Value::Number(160)),
            (Field::Preamp, Value::Number(-60)),
        ]);
        let before = session.state();
        assert_eq!(session.execute(Command::Probe).await, Err(Error::Stale));
        assert_eq!(session.state().active, before.active);
        assert!(session.state().blocked);
        assert!(session.can_probe());
        assert_eq!(session.execute(edit(&session)).await, Err(Error::Conflict));
        session.execute(Command::Probe).await.unwrap();
        let after = session.state();
        assert!(!after.blocked);
        for snapshot in [after.active.unwrap(), after.paired.unwrap()] {
            assert_eq!(snapshot.number(Field::Preset), Some(160));
            assert_eq!(snapshot.profile().unwrap().preamp, -60);
        }
        assert_eq!(session.execute(old_edit).await, Err(Error::Stale));
        assert!(!session.can_probe());
        assert!(active.0.lock().unwrap().writes.is_empty());
        assert!(linked.0.lock().unwrap().writes.is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn peer_motion_during_refresh_does_not_unlink_or_require_a_manual_switch() {
    let (mut session, usb) = setup(Route::Usb, 2).await;
    let (peer, ble) = setup(Route::Ble, 2).await;
    session.paired = peer.active;
    usb.0.lock().unwrap().values.extend([
        (Field::Preset, Value::Number(160)),
        (Field::Preamp, Value::Number(-60)),
    ]);
    ble.0.lock().unwrap().preset_during_curve.push_back(160);
    session.execute(Command::Refresh).await.unwrap();
    let state = session.state();
    assert!(!state.blocked);
    assert_eq!(state.paired.unwrap().number(Field::Preset), Some(160));
    assert_eq!(state.active.unwrap().number(Field::Preset), Some(160));
}

pub(crate) async fn ble_with_write_count(preset: i32) -> (Session, impl Fn() -> usize) {
    let (session, unit) = setup(Route::Ble, preset).await;
    (session, move || unit.0.lock().unwrap().writes.len())
}
