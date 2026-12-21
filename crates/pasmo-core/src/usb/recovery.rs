//! USB session contract: a late version must never widen the next bank's gain range.
use super::*;
use crate::session::{Command as Action, Session, tests::ble_with_write_count};
use std::sync::Mutex;

tokio::task_local! { pub(super) static BUS: Bus; }

#[derive(Default, Debug)]
struct Trace {
    commands: Vec<Vec<u8>>,
    closed: usize,
    writes: usize,
    fault: Option<(u8, Fault)>,
    queued: Option<(usize, usize)>,
}

#[derive(Debug, Clone, Copy)]
enum Fault {
    Silent,
    Malformed,
    Truncated,
    Lost,
    Delay(u64),
}

#[derive(Clone, Default)]
pub(super) struct Bus {
    trace: Arc<Mutex<Trace>>,
    bcd: u16,
    real_clock: bool,
    reject_open: bool,
    wrong_endpoint: Option<(Model, u8, u8)>,
    lose_readback: bool,
    fail_second_bank: bool,
    change_bank: bool,
    minor: u8,
}

pub(super) struct Port {
    bus: Bus,
    index: usize,
    pending: Vec<u8>,
    clock: Instant,
    delay: u64,
    gain: [u8; 2],
    preamp: [u8; 2],
    late: bool,
    preset: u8,
    changed: Option<Instant>,
}

impl Drop for Port {
    fn drop(&mut self) {
        self.bus
            .trace
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed += 1;
    }
}

impl Bus {
    fn fault(&self, cmd: u8, fault: Fault) {
        self.trace.lock().unwrap().fault = Some((cmd, fault));
    }
    pub(super) fn open(&self, endpoint: &Endpoint) -> Result<Device<Port>, Error> {
        let mut trace = self.trace.lock().unwrap();
        let index = trace.commands.len();
        assert_eq!(trace.closed, index);
        assert_eq!(endpoint.id, "01");
        if index > 0 && self.reject_open {
            return Err(Error::Denied);
        }
        if index == 1 && self.fail_second_bank {
            trace.fault = Some((0x17, Fault::Silent));
        }
        let (model, path, report) =
            self.wrong_endpoint
                .filter(|_| index > 0)
                .unwrap_or((endpoint.model, 1, 7));
        let path = CString::new([path]).unwrap();
        let (input_size, output_size) = checked_reports(endpoint, Some(model), &path, || {
            Ok(report_sizes(&[
                0xa1, 1, 0x85, report, 0x75, 8, 0x95, 64, 0x81, 2, 0x91, 2, 0xc0,
            ]))
        })?;
        trace.commands.push(Vec::new());
        let preset = if endpoint.model == Model::Btr17 {
            160
        } else {
            7
        };
        let release = if index == 0 { 0x0131 } else { self.bcd };
        Ok(Device {
            handle: Port {
                bus: self.clone(),
                index,
                pending: Vec::new(),
                clock: Instant::now(),
                delay: 0,
                gain: [0; 2],
                preamp: [0; 2],
                late: index > 0,
                preset: if index > 0 && self.change_bank {
                    161
                } else {
                    preset
                },
                changed: None,
            },
            model: endpoint.model,
            firmware: descriptor_version(endpoint.model, 0x2972, 0x0088, release),
            source: VersionSource::Hid,
            input_size,
            output_size,
            sequence: 0,
            fenced: false,
        })
    }
}

impl Reports for Port {
    fn now(&self) -> Instant {
        if self.bus.real_clock {
            Instant::now()
        } else {
            self.clock
        }
    }
    fn send(&mut self, output: &[u8]) -> Result<usize, Error> {
        let mut t = self.bus.trace.lock().unwrap();
        let cmd = output[5];
        let commands = &mut t.commands[self.index];
        assert_eq!(output[0], 7);
        assert_eq!(
            u16::from_be_bytes([output[3], output[4]]) as usize,
            commands.len()
        );
        commands.push(cmd);
        if output[1] == 0xaa {
            t.writes += 1;
            if self.bus.lose_readback {
                t.fault = Some((cmd, Fault::Lost));
            }
            if cmd == 0x17 {
                self.preamp.copy_from_slice(&output[7..9]);
            }
            if cmd == 0x15 {
                self.gain.copy_from_slice(&output[8..10]);
            }
            return Ok(output.len());
        }
        assert_eq!(&output[1..3], &[0xbb, 0x0b]);
        if self.preset == 161 {
            let changed = self.changed.get_or_insert_with(Instant::now);
            if changed.elapsed() >= Duration::from_millis(500) {
                self.gain = (-1i16).to_be_bytes();
            }
        }
        let mut payload = match cmd {
            0x16 => vec![self.preset],
            0x1a => vec![1],
            0x17 => self.preamp.to_vec(),
            0x15 => vec![output[7], self.gain[0], self.gain[1], 0, 32, 0, 71, 0],
            0x0b => vec![1, self.bus.minor],
            _ => panic!("unexpected command"),
        };
        if let Some((target, fault)) = t.fault
            && target == cmd
        {
            t.fault = None;
            match fault {
                Fault::Silent => return Ok(output.len()),
                Fault::Lost => return Err(Error::Disconnected),
                Fault::Malformed => payload.clear(),
                Fault::Truncated => {
                    self.pending = vec![7, 0xbb, 0x0b, 0, 0, cmd, payload.len() as u8];
                    return Ok(output.len());
                }
                Fault::Delay(ms) => self.delay = ms,
            }
        }
        self.pending = vec![7, 0xbb, 0x0b, 0, 0, cmd, payload.len() as u8];
        self.pending.extend(payload);
        self.pending.extend([0, 0xee]);
        Ok(output.len())
    }
    fn receive(&mut self, input: &mut [u8], millis: i32) -> Result<usize, Error> {
        if millis == 0 {
            let mut t = self.bus.trace.lock().unwrap();
            let sent = t.commands[self.index].len();
            if let Some((after, remaining)) = &mut t.queued
                && sent == *after
                && *remaining > 0
            {
                *remaining -= 1;
                input[..10].copy_from_slice(&[7, 0xbb, 0x0b, 0, 0, 0x16, 1, 160, 0, 0xee]);
                return Ok(10);
            }
            return Ok(0);
        }
        if std::mem::take(&mut self.late) {
            input[..11].copy_from_slice(&[7, 0xbb, 0x0b, 0, 0, 0x0b, 2, 1, 34, 0, 0xee]);
            return Ok(11);
        }
        if self.pending.is_empty() {
            let wait = Duration::from_millis(millis as u64);
            if self.bus.real_clock {
                let (_tx, rx) = mpsc::channel::<()>();
                assert_eq!(rx.recv_timeout(wait), Err(mpsc::RecvTimeoutError::Timeout));
            } else {
                self.clock += wait;
            }
        }
        self.clock += Duration::from_millis(std::mem::take(&mut self.delay));
        let n = self.pending.len();
        input[..n].copy_from_slice(&self.pending);
        self.pending.clear();
        Ok(n)
    }
}

pub(super) fn endpoint(model: Model) -> Endpoint {
    Endpoint {
        id: "01".into(),
        name: format!("{model:?}"),
        model,
        route: Route::Usb,
    }
}

fn edit(session: &Session, gain: i16) -> Action {
    let data = session.state().active.unwrap();
    let mut band = data.profile().unwrap().bands[0];
    band.gain = gain;
    Action::Set {
        revision: data.revision,
        field: Field::Band(0),
        value: Value::Band(band),
    }
}

async fn limits(session: &mut Session, min: i16) {
    let data = session.state().active.unwrap();
    assert!(data.editable());
    assert_eq!(data.profile().unwrap().bands.len(), 10);
    assert_eq!(data.min_gain(), min);
    assert_eq!(
        session.execute(edit(session, min - 1)).await,
        Err(Error::InvalidValue)
    );
    for value in [-121, 121] {
        assert_eq!(
            session
                .execute(Action::Set {
                    revision: data.revision,
                    field: Field::Preamp,
                    value: Value::Number(value)
                })
                .await,
            Err(Error::InvalidValue)
        );
    }
    session.execute(edit(session, min)).await.unwrap();
    assert_eq!(
        session.state().active.unwrap().profile().unwrap().bands[0].gain,
        min
    );
    eprintln!(
        "{:?} {:?}: 10 bands, read back {min}, rejected {} and preamp ±121",
        data.endpoint.model,
        data.value(Field::Firmware),
        min - 1
    );
}

async fn fallback(bcd: u16) {
    let bus = Bus {
        bcd,
        real_clock: true,
        minor: 34,
        ..Bus::default()
    };
    bus.fault(0x0b, Fault::Silent);
    BUS.scope(bus.clone(), async {
        let mut session = Session::default();
        let start = Instant::now();
        session
            .execute(Action::Connect(endpoint(Model::Btr17)))
            .await
            .unwrap();
        assert!(start.elapsed() >= Duration::from_millis(1800));
        eprintln!(
            "connect {:?} {:?}",
            start.elapsed(),
            bus.trace.lock().unwrap()
        );
        session.execute(Action::Refresh).await.unwrap();
        let data = session.state().active.unwrap();
        assert_eq!(
            data.value(Field::Firmware),
            if bcd == 0 {
                None
            } else {
                Some(Value::Firmware(1, 31))
            }
        );
        {
            let t = bus.trace.lock().unwrap();
            let bank = [
                0x16, 0x1a, 0x17, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x16,
            ];
            assert_eq!(t.commands, [vec![0x16, 0x1a, 0x0b], bank.repeat(2)]);
            assert_eq!((t.closed, t.writes), (1, 0));
            eprintln!("refresh {t:?}");
        }
        limits(&mut session, -120).await;
        for value in [-120, 120] {
            session
                .execute(Action::Set {
                    revision: session.state().active.unwrap().revision,
                    field: Field::Preamp,
                    value: Value::Number(value),
                })
                .await
                .unwrap();
            assert_eq!(
                session.state().active.unwrap().number(Field::Preamp),
                Some(value)
            );
        }
        eprintln!("preamp read back both ±120 limits");
    })
    .await;
}

#[tokio::test]
async fn no_descriptor() {
    fallback(0).await;
}

#[tokio::test]
async fn late_version() {
    fallback(0x0131).await;
}

#[tokio::test]
async fn gain_and_legacy_edits() {
    for (model, minor, min) in [
        (Model::Btr13, 34, -120),
        (Model::Btr15, 34, -120),
        (Model::Btr17, 33, -120),
        (Model::Btr17, 34, -240),
    ] {
        let bus = Bus {
            minor,
            ..Bus::default()
        };
        BUS.scope(bus.clone(), async {
            let mut s = Session::default();
            s.execute(Action::Connect(endpoint(model))).await.unwrap();
            limits(&mut s, min).await;
            let t = bus.trace.lock().unwrap();
            assert_eq!(t.commands.len(), 1);
            assert_eq!(
                t.commands[0].iter().filter(|&&c| c == 11).count(),
                usize::from(model == Model::Btr17)
            );
            assert_eq!(t.writes, 1);
            eprintln!("{model:?} {t:?}");
        })
        .await;
    }
}

#[tokio::test]
async fn only_initial_version_deadline_reopens() {
    for cmd in [0x16, 0x1a, 0x0b, 0x17, 0x15] {
        for fault in [
            Fault::Silent,
            Fault::Malformed,
            Fault::Truncated,
            Fault::Lost,
            Fault::Delay(1799),
            Fault::Delay(1800),
            Fault::Delay(1801),
        ] {
            let bus = Bus {
                minor: 34,
                ..Bus::default()
            };
            bus.fault(cmd, fault);
            BUS.scope(bus.clone(), async {
                let mut s = Session::default();
                let result = s.execute(Action::Connect(endpoint(Model::Btr17))).await;
                let expected = match fault {
                    Fault::Lost => Err(Error::Disconnected),
                    Fault::Malformed | Fault::Truncated => Err(Error::InvalidReply),
                    Fault::Delay(1799) => Ok(()),
                    _ => Err(Error::Timeout),
                };
                let recover = cmd == 11 && expected == Err(Error::Timeout);
                assert_eq!(result, if recover { Ok(()) } else { expected });
                let t = bus.trace.lock().unwrap();
                assert_eq!(t.commands.len(), 1 + usize::from(recover));
                assert_eq!(t.writes, 0);
                if expected.is_err() {
                    assert_eq!(t.commands[0].last(), Some(&cmd));
                }
                if let Some(data) = s.state().active {
                    assert_eq!(data.min_gain(), if recover { -120 } else { -240 });
                } else {
                    assert!(result.is_err());
                }
                eprintln!("{cmd:02x} {fault:?}: {result:?} {t:?}");
            })
            .await;
        }
    }
    let bus = Bus {
        fail_second_bank: true,
        ..Bus::default()
    };
    bus.fault(11, Fault::Silent);
    BUS.scope(bus.clone(), async {
        let mut s = Session::default();
        assert_eq!(
            s.execute(Action::Connect(endpoint(Model::Btr17))).await,
            Err(Error::Timeout)
        );
        assert!(s.state().active.is_none());
        assert_eq!(
            bus.trace.lock().unwrap().commands,
            [vec![22, 26, 11], vec![22, 26, 23]]
        );
    })
    .await;
    let bus = Bus {
        reject_open: true,
        ..Bus::default()
    };
    bus.fault(11, Fault::Silent);
    BUS.scope(bus, async {
        let mut s = Session::default();
        assert_eq!(
            s.execute(Action::Connect(endpoint(Model::Btr17))).await,
            Err(Error::Denied)
        );
        assert!(s.state().active.is_none());
    })
    .await;
}

#[tokio::test]
async fn linked_loss_locks_ble() {
    for (initial_timeout, lose_readback) in [(false, false), (true, false), (true, true)] {
        let bus = Bus {
            minor: 34,
            bcd: 0x0131,
            lose_readback,
            ..Bus::default()
        };
        if initial_timeout {
            bus.fault(11, Fault::Silent);
        }
        BUS.scope(bus.clone(), async {
            let (mut s, ble_writes) = ble_with_write_count(160).await;
            s.execute(Action::Pair(endpoint(Model::Btr17)))
                .await
                .unwrap();
            s.execute(Action::Switch).await.unwrap();
            assert_eq!(
                s.state().active.unwrap().min_gain(),
                if initial_timeout { -120 } else { -240 }
            );
            if lose_readback {
                assert_eq!(s.execute(edit(&s, -1)).await, Err(Error::UnknownOutcome));
            } else if initial_timeout {
                bus.fault(0x15, Fault::Lost);
                assert_eq!(s.execute(edit(&s, -1)).await, Err(Error::Disconnected));
            } else {
                bus.fault(11, Fault::Silent);
                assert_eq!(s.execute(Action::Refresh).await, Err(Error::Timeout));
            }
            let state = s.state();
            assert!(state.blocked);
            let ble = state.active.unwrap();
            assert_eq!(ble.endpoint.route, Route::Ble);
            assert_eq!(ble.min_gain(), -240);
            assert_eq!(s.execute(edit(&s, -1)).await, Err(Error::Conflict));
            s.execute(Action::Refresh).await.unwrap();
            assert!(!s.state().blocked);
            let t = bus.trace.lock().unwrap();
            assert_eq!(t.commands.len(), 1 + usize::from(initial_timeout));
            assert_eq!((t.writes, ble_writes()), (usize::from(lose_readback), 0));
            eprintln!(
                "BLE minimum {}, locked until refresh; {t:?}",
                ble.min_gain()
            );
        })
        .await;
    }
}

// Only a missing firmware reply qualifies for the initial USB recovery.
#[test]
fn terminal_reply_errors_fence_every_follow_up() {
    for fault in [Fault::Silent, Fault::Malformed] {
        let bus = Bus::default();
        let mut device = bus.open(&endpoint(Model::Btr17)).unwrap();
        bus.fault(11, fault);
        let failure = device.transact(Field::Firmware, None).unwrap_err();
        match fault {
            Fault::Silent => {
                assert_eq!(failure.error, Error::Timeout);
                assert!(matches!(failure.link, Disposition::FirmwareDeadline(_)));
            }
            Fault::Malformed => assert_eq!(failure, Failure::retired(Error::InvalidReply)),
            _ => unreachable!(),
        }
        for (field, value) in [
            (Field::Firmware, None),
            (Field::Preset, None),
            (Field::Preamp, Some(Value::Number(-1))),
        ] {
            assert_eq!(
                device.transact(field, value),
                Err(Failure::retired(Error::Stale))
            );
        }
        assert_eq!(bus.trace.lock().unwrap().commands, [vec![11]]);
    }
}

// The device can announce the new slot before the DSP has switched banks.
#[tokio::test]
async fn reopened_bank_settles_before_connect_and_pair() {
    for pair in [false, true] {
        let bus = Bus {
            change_bank: true,
            ..Bus::default()
        };
        bus.fault(11, Fault::Silent);
        BUS.scope(bus, async {
            let usb = endpoint(Model::Btr17);
            let data = if pair {
                let (mut s, _) = ble_with_write_count(161).await;
                s.execute(Action::Pair(usb)).await.unwrap();
                s.state().paired.unwrap()
            } else {
                let mut s = Session::default();
                s.execute(Action::Connect(usb)).await.unwrap();
                s.state().active.unwrap()
            };
            assert_eq!(data.number(Field::Preset), Some(161));
            assert!(
                data.profile()
                    .unwrap()
                    .bands
                    .iter()
                    .all(|band| band.gain == -1)
            );
            eprintln!("pair={pair}: 160 to 161 across open; all ten gains from the settled bank");
        })
        .await;
    }
}

// A failed USB peer must not make the user repeat a confirmed BLE edit.
#[tokio::test]
async fn failed_peer_drops_before_or_after_ble_edits() {
    for replace in [false, true] {
        for (before, overflow) in [(false, false), (true, false), (false, true), (true, true)] {
            let bus = Bus {
                minor: 34,
                ..Bus::default()
            };
            BUS.scope(bus.clone(), async {
                let (mut s, writes) = ble_with_write_count(160).await;
                s.execute(Action::Pair(endpoint(Model::Btr17)))
                    .await
                    .unwrap();
                let sent = bus.trace.lock().unwrap().commands[0].len();
                let checks = if before {
                    0
                } else if replace {
                    11
                } else {
                    1
                };
                if overflow {
                    bus.trace.lock().unwrap().queued = Some((sent + checks, 65));
                } else if before {
                    bus.fault(0x16, Fault::Lost);
                } else {
                    bus.fault(11, Fault::Silent);
                }
                let data = s.state().active.unwrap();
                let action = if replace {
                    let mut profile = data.profile().unwrap();
                    profile.bands[0].gain = -1;
                    Action::Replace {
                        revision: data.revision,
                        profile,
                    }
                } else {
                    edit(&s, -1)
                };
                assert_eq!(s.execute(action).await, Err(Error::Conflict));
                assert!(s.state().blocked);
                assert!(s.state().paired.is_none());
                assert_eq!(s.verified().len(), checks);
                assert_eq!(s.execute(edit(&s, -2)).await, Err(Error::Conflict));
                s.execute(Action::Refresh).await.unwrap();
                assert!(!s.state().blocked);
                assert_eq!(writes(), usize::from(!before));
                let t = bus.trace.lock().unwrap();
                assert_eq!((t.commands.len(), t.writes), (1, 0));
                if overflow {
                    assert_eq!(t.commands[0].len(), sent + checks);
                }
                eprintln!(
                    "replace={replace}, before={before}, overflow={overflow}, BLE writes={}",
                    writes()
                );
            })
            .await;
        }
    }
}

#[tokio::test]
async fn reopening_checks_the_selected_collection_before_any_command() {
    for (model, path, report, error) in [
        (Model::Btr15, 1, 7, Error::Disconnected),
        (Model::Btr17, 2, 7, Error::Disconnected),
        (Model::Btr17, 1, 6, Error::Unsupported),
    ] {
        let bus = Bus {
            wrong_endpoint: Some((model, path, report)),
            ..Bus::default()
        };
        bus.fault(11, Fault::Silent);
        BUS.scope(bus.clone(), async {
            let mut s = Session::default();
            assert_eq!(
                s.execute(Action::Connect(endpoint(Model::Btr17))).await,
                Err(error)
            );
            assert!(s.state().active.is_none());
            assert_eq!(bus.trace.lock().unwrap().commands, [vec![22, 26, 11]]);
            eprintln!("reopen {model:?}, path={path}, report={report}: {error:?}");
        })
        .await;
    }
}

// A saturated input queue is not evidence that the preset moved.
// A full USB input queue fails before transmission, even on a write.
#[tokio::test]
async fn drain_limit_retires_reads_but_never_reports_an_unsent_write_as_unknown() {
    let bus = Bus {
        minor: 34,
        ..Bus::default()
    };
    BUS.scope(bus.clone(), async {
        let mut s = Session::default();
        s.execute(Action::Connect(endpoint(Model::Btr17)))
            .await
            .unwrap();
        let sent = bus.trace.lock().unwrap().commands[0].len();
        bus.trace.lock().unwrap().queued = Some((sent, 64));
        s.execute(Action::Probe).await.unwrap();
        bus.trace.lock().unwrap().queued = Some((sent + 1, 65));
        assert_eq!(s.execute(Action::Refresh).await, Err(Error::InvalidReply));
        assert!(s.state().active.is_none());
        assert_eq!(bus.trace.lock().unwrap().commands[0].len(), sent + 1);
    })
    .await;
    let bus = Bus::default();
    BUS.scope(bus.clone(), async {
        let (mut session, ble_writes) = ble_with_write_count(160).await;
        session
            .execute(Action::Pair(endpoint(Model::Btr17)))
            .await
            .unwrap();
        session.execute(Action::Switch).await.unwrap();
        let sent = bus.trace.lock().unwrap().commands[0].len();
        let preflight = [0x16, 0x15, 0x16];
        bus.trace.lock().unwrap().queued = Some((sent + preflight.len(), 65));
        assert_eq!(session.execute(edit(&session, -1)).await, Err(Error::Stale));
        let state = session.state();
        assert!(state.blocked);
        assert!(state.paired.is_none());
        assert_eq!(state.active.unwrap().endpoint.route, Route::Ble);
        assert!(session.verified().is_empty());
        assert_eq!(
            session.execute(edit(&session, -1)).await,
            Err(Error::Conflict)
        );
        session.execute(Action::Refresh).await.unwrap();
        assert!(!session.state().blocked);
        let trace = bus.trace.lock().unwrap();
        assert_eq!(&trace.commands[0][sent..], &preflight);
        assert_eq!((trace.writes, ble_writes()), (0, 0));
        eprintln!("USB preflight={preflight:02x?}: Stale, BLE locked, no writes");
    })
    .await;
    eprintln!("64 reports: probe sent; 65: no read or write sent, active USB removed");
}
