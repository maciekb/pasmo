//! K17 Save to device: an untagged BB queued with the live preset must not
//! confirm a subsequent save. Exercise the session through the serial worker.
use super::*;
use crate::session::{Command as Action, Session};
use serialport::ClearBuffer;
use std::{collections::VecDeque, io};

const QUERY: &[u8] = &[0xfc, 0xfa, 4, 0, 0xa0, 0, 2, 0x64];
const CLOSE: &[u8] = &[0xfc, 0xfa, 6, 0, 0xa7, 0, 0x30, 0xaa, 0, 0x87];

#[derive(Clone, Copy, Debug)]
enum ReplyMode {
    Ack(u64),
    Silent,
    Lost,
    Partial,
    ClearFailure,
    LatePreset,
    BadChecksum,
    BadSlot,
    Changed,
}

#[derive(Debug, PartialEq)]
enum Event {
    Write(Vec<u8>),
    ClearInput,
}

struct Script {
    slot: u8,
    split: usize,
    parser_ack: bool,
    driver_ack: bool,
    reply: ReplyMode,
    now: Instant,
    input: VecDeque<Vec<u8>>,
    events: Vec<Event>,
}

impl Script {
    fn new(reply: ReplyMode) -> Self {
        Self {
            slot: 8,
            split: 0,
            parser_ack: false,
            driver_ack: false,
            reply,
            now: Instant::now(),
            input: VecDeque::new(),
            events: vec![],
        }
    }
}

impl Port for Script {
    fn now(&self) -> Instant {
        self.now
    }
    fn clear(&mut self, buffer: ClearBuffer) -> serialport::Result<()> {
        assert!(matches!(buffer, ClearBuffer::Input));
        self.events.push(Event::ClearInput);
        if matches!(self.reply, ReplyMode::ClearFailure) {
            return Err(serialport::Error::new(
                serialport::ErrorKind::NoDevice,
                "port lost",
            ));
        }
        self.input.clear();
        Ok(())
    }
}

impl Write for Script {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.events.push(Event::Write(bytes.to_vec()));
        if bytes == QUERY {
            let last = self.events.len() == 2;
            let slot = if last && matches!(self.reply, ReplyMode::Changed) {
                9
            } else {
                self.slot
            };
            let checksum =
                [0x5f, 0x5c, 0x5d, 0x52, 0x53, 0x50, 0x51, 0x56, 0x57, 0x54][usize::from(slot - 7)];
            let mut preset = [0xfc, 0xfa, 6, 0, 0xa0, 0, 2, slot, 0, checksum];
            if last {
                match self.reply {
                    ReplyMode::BadChecksum => preset[9] ^= 1,
                    ReplyMode::BadSlot => preset[7..].copy_from_slice(&[18, 0, 0x4a]),
                    _ => {}
                }
            }
            if self.split > 0 {
                self.input.push_back(preset[..self.split].to_vec());
            }
            let mut tail = preset[self.split..].to_vec();
            if last && self.parser_ack {
                tail.push(0xbb);
            }
            self.input.push_back(tail);
            if last && self.driver_ack {
                self.input.push_back(vec![0xbb]);
            }
        } else if bytes == CLOSE {
            self.input.push_back(vec![0xbb]);
        } else if matches!(self.reply, ReplyMode::Partial) {
            if bytes.len() == 10 {
                return Ok(4);
            }
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Read for Script {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if let Some(chunk) = self.input.pop_front() {
            if self.events.len() == 2 && matches!(self.reply, ReplyMode::LatePreset) {
                self.now += Duration::from_secs(3);
            }
            out[..chunk.len()].copy_from_slice(&chunk);
            return Ok(chunk.len());
        }
        match self.reply {
            ReplyMode::Ack(ms) => {
                self.now += Duration::from_millis(ms);
                out[0] = 0xbb;
                Ok(1)
            }
            ReplyMode::Silent => {
                self.now += Duration::from_millis(100);
                Err(io::ErrorKind::TimedOut.into())
            }
            _ => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
}

async fn exercise(
    script: Script,
    revision: u64,
    blocked: bool,
    expected: Result<(), Error>,
    mut events: Vec<Event>,
) {
    let (tx, rx) = mpsc::channel();
    let slot = script.slot;
    let case = (
        script.reply,
        script.split,
        script.parser_ack,
        script.driver_ack,
    );
    let start = script.now;
    let thread = std::thread::spawn(move || {
        let mut worker = Worker {
            port: script,
            buffer: vec![],
            bank: None,
            failed: false,
        };
        worker.run(rx);
        (worker.port.events, worker.port.now - start)
    });
    let mut session = Session::k17_fixture(slot.into(), Box::new(Serial { tx }), blocked);
    let result = session.execute(Action::Save { revision }).await;
    let state = session.state();
    let retired = matches!(
        expected,
        Err(Error::UnknownOutcome | Error::Disconnected | Error::Timeout | Error::InvalidReply)
    );
    let retry = if retired && state.blocked {
        Some(session.execute(Action::Save { revision }).await)
    } else {
        None
    };
    session.execute(Action::Disconnect).await.unwrap();
    let (trace, elapsed) = thread.join().unwrap();
    if case.1 == 0 {
        println!(
            "slot={slot} revision={revision} blocked_in={blocked} (reply, split, parser BB, driver BB)={case:?}: {trace:02x?} -> {result:?}, blocked={}, active={}, second={retry:?}",
            state.blocked,
            state.active.is_some()
        );
    }
    assert_eq!(result, expected, "{case:?}");
    assert_eq!(
        state.blocked,
        blocked || matches!(expected, Err(Error::Stale)) || retired
    );
    assert_eq!(state.active.is_none(), retired);
    if retired {
        assert_eq!(retry, Some(Err(Error::Conflict)));
    } else {
        events.push(Event::Write(CLOSE.to_vec()));
    }
    assert_eq!(trace, events, "{case:?}");
    if expected.is_ok()
        && let ReplyMode::Ack(ms) = case.0
    {
        assert_eq!(elapsed, Duration::from_millis(ms));
    }
    if retired && matches!(case.0, ReplyMode::Silent) {
        assert_eq!(elapsed, Duration::from_secs(2));
    }
}

fn save_trace(slot: u8) -> Vec<Event> {
    let sum = [0x51, 0x56, 0x57, 0x54, 0x55, 0x4a, 0x4b, 0x48, 0x49, 0x4e][usize::from(slot - 7)];
    vec![
        Event::Write(QUERY.to_vec()),
        Event::Write(QUERY.to_vec()),
        Event::ClearInput,
        Event::Write(vec![0xfc, 0xfa, 6, 0, 0xa7, 0, 1, slot, 0, sum]),
    ]
}

#[tokio::test]
async fn k17_save_ack_boundary() {
    for (parser_ack, driver_ack) in [(true, false), (false, true), (true, true), (false, false)] {
        for split in 0..10 {
            for reply in [
                ReplyMode::Silent,
                ReplyMode::Lost,
                ReplyMode::Partial,
                ReplyMode::Ack(0),
                ReplyMode::Ack(1999),
                ReplyMode::Ack(2000),
                ReplyMode::Ack(2001),
            ] {
                let expected = if matches!(reply, ReplyMode::Ack(0 | 1999)) {
                    Ok(())
                } else {
                    Err(Error::UnknownOutcome)
                };
                let mut trace = save_trace(8);
                if matches!(reply, ReplyMode::Partial) {
                    trace.push(Event::Write(vec![0xa7, 0, 1, 8, 0, 0x56]));
                }
                exercise(
                    Script {
                        parser_ack,
                        driver_ack,
                        split,
                        ..Script::new(reply)
                    },
                    7,
                    false,
                    expected,
                    trace,
                )
                .await;
            }
        }
    }
}

#[tokio::test]
async fn k17_save_guards() {
    let mut failed = vec![Event::Write(QUERY.to_vec()), Event::Write(QUERY.to_vec())];
    failed.push(Event::ClearInput);
    exercise(
        Script::new(ReplyMode::ClearFailure),
        7,
        false,
        Err(Error::Disconnected),
        failed,
    )
    .await;
    for slot in 0..=17 {
        for revision in [6, 7] {
            for blocked in [false, true] {
                let expected = match (blocked, revision, slot) {
                    (true, _, _) => Err(Error::Conflict),
                    (_, 6, _) => Err(Error::Stale),
                    (_, _, 7..=16) => Ok(()),
                    _ => Err(Error::Denied),
                };
                let trace = if expected.is_ok() {
                    save_trace(slot)
                } else {
                    vec![]
                };
                exercise(
                    Script {
                        slot,
                        ..Script::new(ReplyMode::Ack(10))
                    },
                    revision,
                    blocked,
                    expected,
                    trace,
                )
                .await;
            }
        }
    }
    exercise(
        Script::new(ReplyMode::Changed),
        7,
        false,
        Err(Error::Stale),
        vec![Event::Write(QUERY.to_vec()), Event::Write(QUERY.to_vec())],
    )
    .await;
}

// A failed final preset query is not an unconfirmed save: nothing was sent.
#[tokio::test]
async fn k17_save_preflight() {
    for (mode, expected) in [
        (ReplyMode::LatePreset, Error::Timeout),
        (ReplyMode::BadChecksum, Error::InvalidReply),
        (ReplyMode::BadSlot, Error::InvalidReply),
    ] {
        exercise(
            Script::new(mode),
            7,
            false,
            Err(expected),
            vec![Event::Write(QUERY.to_vec()), Event::Write(QUERY.to_vec())],
        )
        .await;
    }
}
