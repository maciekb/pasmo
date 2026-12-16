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
    lose_readback: bool,
    fail_second_bank: bool,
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
                preset,
            },
            model: endpoint.model,
            firmware: descriptor_version(endpoint.model, 0x2972, 0x0088, release),
            source: VersionSource::Hid,
            input_size: 64,
            output_size: 64,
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

fn endpoint(model: Model) -> Endpoint {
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
            let (mut s, ble_writes) = ble_with_write_count().await;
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

#[test]
fn terminal_reply_errors_fence_every_follow_up() {
    for fault in [Fault::Silent, Fault::Malformed] {
        let bus = Bus::default();
        let mut device = bus.open(&endpoint(Model::Btr17)).unwrap();
        bus.fault(11, fault);
        assert!(matches!(
            device.transact(Field::Firmware, None),
            Err(Error::Timeout | Error::InvalidReply)
        ));
        for (field, value) in [
            (Field::Firmware, None),
            (Field::Preset, None),
            (Field::Preamp, Some(Value::Number(-1))),
        ] {
            assert_eq!(device.transact(field, value), Err(Error::Stale));
        }
        assert_eq!(bus.trace.lock().unwrap().commands, [vec![11]]);
    }
}
