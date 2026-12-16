use super::*;
use crate::session::{Command, Session};
use tokio::io::DuplexStream;

// Return the peer through the join handle so EOF cannot masquerade as client retirement.
async fn finish(device: tokio::task::JoinHandle<DuplexStream>) {
    tokio::time::timeout(Duration::from_secs(3), device)
        .await
        .unwrap()
        .unwrap();
}

const PRESET: &[u8] = &[0xff, 1, 0, 1, 0, 10, 4, 3, 4];
const SLOT: &[u8] = &[0xff, 1, 0, 3, 0, 10, 132, 3, 0, 4, 8];
const FIRST: &[u8] = &[0xff, 1, 0, 9, 0, 10, 132, 3, 0, 2, 0, 0, 3, 232, 0, 100, 0];
const NEXT: &[u8] = &[0xff, 1, 0, 9, 0, 10, 132, 3, 0, 2, 0, 0, 4, 232, 0, 100, 0];

fn pair(model: Model, capacity: usize) -> (ClassicLink, DuplexStream) {
    let (client, peer) = tokio::io::duplex(capacity);
    (
        ClassicLink {
            io: Box::new(client),
            model,
            poisoned: false,
            bank_preset: None,
        },
        peer,
    )
}

async fn expect(peer: &mut DuplexStream, expected: &[u8]) {
    let mut request = vec![0; expected.len()];
    peer.read_exact(&mut request).await.unwrap();
    assert_eq!(request, expected);
}

// V1.2 has no index in replies: count frames, not distinct frequencies.
#[tokio::test(start_paused = true)]
async fn duplicate_after_index_four_is_not_the_next_band() {
    let (mut link, mut peer) = pair(Model::Btr13, 128);
    let device = tokio::spawn(async move {
        expect(&mut peer, PRESET).await;
        peer.write_all(SLOT).await.unwrap();
        expect(&mut peer, &[0xff, 1, 0, 3, 0, 10, 4, 3, 2, 1, 4]).await;
        peer.write_all(&[FIRST, NEXT].concat()).await.unwrap();
        expect(&mut peer, PRESET).await;
        peer.write_all(SLOT).await.unwrap();
        peer
    });
    let result = link.read(Field::Band(4)).await;
    eprintln!("index 4, 1000 then 1256 Hz: {result:?}");
    assert_eq!(result, Err(Error::InvalidReply));
    assert_eq!(link.read(Field::Preset).await, Err(Error::Disconnected));
    finish(device).await;
}

// Only the two V1.2 record layouts are documented by protocol fixtures.
#[test]
fn exact_record_lengths() {
    for len in 0..=253 {
        let mut data = FIRST[10..].to_vec();
        data.resize(len, 0);
        assert_eq!(
            legacy_band(&data).is_ok(),
            matches!(len, 6 | 7),
            "length {len}"
        );
    }
}

// Model limits and wire layouts come from the V1.2 filter table in Architecture.
#[tokio::test(start_paused = true)]
async fn payload_and_model_limits() {
    for (model, max) in [(Model::Btr13, 6), (Model::Btr15, 2), (Model::Btr7, 2)] {
        for code in 0..=u8::MAX {
            let (mut link, mut peer) = pair(model, 128);
            let mut frame = FIRST.to_vec();
            frame[16] = code;
            peer.write_all(&[SLOT, &frame, SLOT].concat())
                .await
                .unwrap();
            let result = link.read(Field::Band(0)).await;
            if code <= max {
                let Ok(Value::Band(b)) = result else {
                    panic!("{model:?} {code}: {result:?}")
                };
                assert_eq!(b.shape.code(), code);
            } else {
                assert_eq!(result, Err(Error::InvalidReply));
            }
        }
        let (mut link, mut peer) = pair(model, 128);
        let six = [0xff, 1, 0, 8, 0, 10, 132, 3, 0, 2, 0, 0, 3, 232, 0, 100];
        peer.write_all(&[SLOT, &six, SLOT].concat()).await.unwrap();
        assert_eq!(link.read(Field::Band(0)).await, Ok(peak(1000)));
        eprintln!("{model:?}: six-byte Peak, allowed codes 0..={max}, remaining codes rejected");
    }
    let (mut link, mut peer) = pair(Model::Btr13, 128);
    let prefixed = [
        0xff, 1, 0, 11, 0, 10, 132, 3, 0, 2, 0, 4, 0, 0, 3, 232, 0, 100, 0,
    ];
    peer.write_all(&[SLOT, &prefixed, SLOT].concat())
        .await
        .unwrap();
    assert_eq!(link.read(Field::Band(4)).await, Err(Error::InvalidReply));
}

fn peak(hz: u32) -> Value {
    Value::Band(Band {
        hz,
        gain: 0,
        q: 100,
        shape: Shape::Peak,
    })
}

// V1.2 preset checks delimit one unaddressed reply, including the final band.
#[tokio::test(start_paused = true)]
async fn preset_windows() {
    for index in 0..10 {
        for capacity in [1, 128] {
            for extra in [None, Some(0), Some(1)] {
                for confirmed in [8, 9] {
                    let (mut link, mut peer) = pair(Model::Btr7, capacity);
                    let device = tokio::spawn(async move {
                        for phase in 0..=1 {
                            expect(&mut peer, PRESET).await;
                            let unrelated = [0xff, 1, 0, 3, 0, 10, 132, 3, 0, 1, 1];
                            peer.write_all(&unrelated).await.unwrap();
                            if extra == Some(phase) {
                                peer.write_all(FIRST).await.unwrap();
                                break;
                            }
                            let mut preset = SLOT.to_vec();
                            if phase == 1 {
                                preset[10] = confirmed;
                            }
                            peer.write_all(&preset).await.unwrap();
                            if phase == 0 {
                                expect(&mut peer, &[0xff, 1, 0, 3, 0, 10, 4, 3, 2, 1, index]).await;
                                let mut foreign = NEXT.to_vec();
                                foreign[5] = 11;
                                peer.write_all(&foreign).await.unwrap();
                                peer.write_all(FIRST).await.unwrap();
                            }
                        }
                        peer
                    });
                    let result = link.read(Field::Band(index)).await;
                    if extra.is_some() {
                        assert_eq!(result, Err(Error::InvalidReply));
                        assert_eq!(link.read(Field::Preset).await, Err(Error::Disconnected));
                    } else if confirmed != 8 {
                        assert_eq!(result, Err(Error::Stale));
                    } else {
                        assert_eq!(result, Ok(peak(1000)));
                    }
                    finish(device).await;
                }
            }
        }
    }
    eprintln!(
        "indices 0..9: both preset windows reject extra replies; changed presets rejected; unrelated commands and foreign headers skipped at capacities 1 and 128"
    );
}

// The command deadline applies to the trailing preset too, not just the band.
#[tokio::test(start_paused = true)]
async fn confirmation_deadline() {
    for delay in [1799, 1801] {
        let (mut link, mut peer) = pair(Model::Btr15, 128);
        let device = tokio::spawn(async move {
            expect(&mut peer, PRESET).await;
            peer.write_all(SLOT).await.unwrap();
            expect(&mut peer, &[0xff, 1, 0, 3, 0, 10, 4, 3, 2, 1, 9]).await;
            peer.write_all(NEXT).await.unwrap();
            expect(&mut peer, PRESET).await;
            tokio::time::advance(Duration::from_millis(delay)).await;
            peer.write_all(SLOT).await.unwrap();
            peer
        });
        let result = link.read(Field::Band(9)).await;
        eprintln!("last preset after {delay} ms: {result:?}");
        if delay < 1800 {
            assert_eq!(result, Ok(peak(1256)));
        } else {
            assert_eq!(result, Err(Error::Timeout));
            assert_eq!(link.read(Field::Preset).await, Err(Error::Disconnected));
        }
        finish(device).await;
    }
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    Duplicate,
    Rejected,
    OtherBank,
    LostAck,
    LostReadback,
}

async fn serve(mut peer: DuplexStream, fault: Fault) -> usize {
    let mut writes = 0;
    let mut initial = true;
    let mut before_four = false;
    let mut previous_band = None;
    let mut header = [0; 9];
    while peer.read_exact(&mut header).await.is_ok() {
        assert_eq!(&header[..3], &[255, 1, 0]);
        assert_eq!(&header[4..7], &[0, 10, 4]);
        let mut payload = vec![0; usize::from(header[3]) - 1];
        peer.read_exact(&mut payload).await.unwrap();
        let command = u16::from_be_bytes([header[7], header[8]]);
        let reply: &[u8] = match command {
            0x0304 => {
                let last = previous_band.take();
                if !initial && matches!(fault, Fault::Duplicate) && last == Some(4) {
                    // Both replies were queued before the check. The client closes without waiting.
                    continue;
                }
                let changed = before_four;
                before_four = !initial && matches!(fault, Fault::OtherBank) && last == Some(3);
                if changed {
                    &[255, 1, 0, 3, 0, 10, 132, 3, 0, 4, 9]
                } else if writes == 1 && last.is_some() && matches!(fault, Fault::LostReadback) {
                    continue;
                } else {
                    SLOT
                }
            }
            0x0301 => &[255, 1, 0, 3, 0, 10, 132, 3, 0, 1, 1],
            0x0308 => &[255, 1, 0, 5, 0, 10, 132, 3, 0, 8, 1, 0, 0],
            0x0302 => {
                assert_eq!(payload[0], 1);
                previous_band = Some(payload[1]);
                match (initial, payload[1], fault) {
                    (false, 4, Fault::Duplicate) => {
                        peer.write_all(FIRST).await.unwrap();
                        NEXT
                    }
                    (false, 9, Fault::Rejected) => &[255, 1, 0, 2, 0, 10, 132, 3, 1, 2],
                    (_, 4, _) if writes == 0 => NEXT,
                    _ => FIRST,
                }
            }
            0x0003 => {
                initial = false;
                &[255, 1, 0, 3, 0, 10, 132, 0, 0, 3, 80]
            }
            0x0802 => &[255, 1, 0, 3, 0, 10, 132, 8, 0, 2, 0],
            0x0209 => &[255, 1, 0, 3, 0, 10, 132, 2, 0, 9, 30],
            0x0206 => &[255, 1, 0, 4, 0, 10, 132, 2, 0, 6, 1, 0],
            0x1302 => {
                writes += 1;
                assert_eq!(payload, [1, 4, 0, 0, 3, 232, 0, 100, 0]);
                if matches!(fault, Fault::LostAck) {
                    continue;
                }
                &[255, 1, 0, 2, 0, 10, 132, 19, 0, 2]
            }
            _ => panic!("unexpected command {command:04x}"),
        };
        peer.write_all(reply).await.unwrap();
    }
    writes
}

// Session readback must never publish an incomplete bank or replay an uncertain edit.
#[tokio::test(start_paused = true)]
async fn session_requires_a_complete_curve() {
    for (fault, expected, writes) in [
        (Fault::Duplicate, Error::InvalidReply, 0),
        (Fault::Rejected, Error::Rejected, 0),
        (Fault::OtherBank, Error::Stale, 0),
        (Fault::LostAck, Error::UnknownOutcome, 1),
        (Fault::LostReadback, Error::UnknownOutcome, 1),
    ] {
        let (link, peer) = pair(Model::Btr13, 128);
        let device = tokio::spawn(serve(peer, fault));
        let endpoint = Endpoint {
            id: "classic".into(),
            name: "BTR13".into(),
            model: Model::Btr13,
            route: Route::Classic,
        };
        let mut session = Session::with_test_link(endpoint, Box::new(link));
        session.execute(Command::Refresh).await.unwrap();
        let snapshot = session.state().active.unwrap();
        let profile = snapshot.profile().unwrap();
        assert_eq!(profile.bands.len(), 10);
        assert_eq!(profile.bands[2], profile.bands[3]);
        assert_eq!(snapshot.value(Field::Band(3)), Some(peak(1000)));
        assert_eq!(snapshot.value(Field::Band(4)), Some(peak(1256)));
        let edit = || Command::Set {
            revision: snapshot.revision,
            field: Field::Band(4),
            value: peak(1000),
        };
        let result = session
            .execute(if writes == 0 {
                Command::Refresh
            } else {
                edit()
            })
            .await;
        let state = session.state();
        if matches!(fault, Fault::Rejected | Fault::OtherBank) {
            assert_eq!(state.active.as_ref(), Some(&snapshot));
        } else {
            assert!(state.active.is_none());
        }
        assert_eq!(result, Err(expected));
        assert!(state.blocked);
        assert!(session.verified().is_empty());
        assert_eq!(session.execute(edit()).await, Err(Error::Conflict));
        session.execute(Command::Disconnect).await.unwrap();
        let sent = device.await.unwrap();
        eprintln!(
            "{fault:?}: initial 10 bands incl. {:?} Hz, {result:?}, blocked={}, retained revision={:?}, writes={sent}",
            profile.bands[2..5].iter().map(|b| b.hz).collect::<Vec<_>>(),
            state.blocked,
            state.active.map(|s| s.revision)
        );
        assert_eq!(sent, writes);
    }
}
