//! `#[cfg(test)]` tests of the state frame (docs/specs/ebs-state-role AC-23).

use super::*;

fn bytes(frame: &StateFrame) -> Vec<u8> {
    let mut buf = Vec::new();
    frame.write(&mut Output::new(&mut buf, 64 << 20)).unwrap();
    buf
}

#[test]
fn a_frame_round_trips_and_nothing_else_reads() {
    let frame = StateFrame {
        parent: TaskId::default(),
        group: u64::MAX,
        body: vec![1, 2, 3],
    };
    let b = bytes(&frame);
    assert_eq!(StateFrame::read(&mut Input::new(&b)).unwrap(), frame);
    for n in 0..b.len() {
        assert!(StateFrame::read(&mut Input::new(&b[..n])).is_err(), "{n}");
    }
    let mut long = b.clone();
    long.push(0);
    assert!(StateFrame::read(&mut Input::new(&long)).is_err());
    // Another version is refused.
    let mut other = Vec::new();
    {
        let mut out = Output::new(&mut other, 64);
        TaskId::default().write(&mut out).unwrap();
        out.byte(VERSION + 1).unwrap();
        out.long(1).unwrap();
        out.bytes_reference(&[]).unwrap();
    }
    assert!(StateFrame::read(&mut Input::new(&other)).is_err());
}

#[test]
fn a_body_past_the_cap_is_not_written_and_the_ack_is_one_byte() {
    let big = StateFrame {
        body: vec![0; MAX_BODY_BYTES + 1],
        ..StateFrame::default()
    };
    let mut buf = Vec::new();
    assert!(big.write(&mut Output::new(&mut buf, 64 << 20)).is_err());
    let mut ack = Vec::new();
    StateFrame::ack(&mut Output::new(&mut ack, 8)).unwrap();
    assert_eq!(ack, vec![0]);
}
