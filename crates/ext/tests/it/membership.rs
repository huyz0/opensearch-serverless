//! The membership point's catalogue row and codec (docs/specs/membership-plugin-point AC-1, AC-2).

use oss_ext::membership::{Answer, Call, Candidate, MAX_CANDIDATES, MAX_PART_BYTES};
use oss_ext::rest::CodecError;
use oss_ext::{Tier, point};

fn me() -> Candidate {
    Candidate {
        node_id: Some("n1".into()),
        address: "10.0.0.1:9300".into(),
    }
}

#[test]
fn the_row_is_in_the_catalogue_on_native_and_grpc_only() {
    let p = point("membership").expect("row");
    assert_eq!((p.version, p.max_in, p.max_out), (1, 4 * 1024, 1 << 20));
    assert!(p.served_on(Tier::Native) && p.served_on(Tier::Grpc));
    assert!(!p.served_on(Tier::Wasm));
}

#[test]
fn every_call_and_answer_round_trips() {
    for call in [Call::Start(me()), Call::Poll(u64::MAX), Call::Stop(me())] {
        assert_eq!(Call::decode(&call.encode()), Ok(call));
    }
    let none = Candidate {
        node_id: None,
        address: "[fd00::1]:9300".into(),
    };
    for answer in [
        Answer {
            token: 7,
            items: None,
        },
        Answer {
            token: 8,
            items: Some(vec![]),
        },
        Answer {
            token: 9,
            items: Some(vec![me(), none]),
        },
    ] {
        assert_eq!(Answer::decode(&answer.encode()), Ok(answer));
    }
}

#[test]
fn golden_bytes() {
    let mut want = vec![1, 1, 2, 0];
    want.extend_from_slice(b"n1");
    want.extend_from_slice(&[13, 0]);
    want.extend_from_slice(b"10.0.0.1:9300");
    assert_eq!(Call::Start(me()).encode(), want);
    let poll = Call::Poll(0x0102).encode();
    assert_eq!(poll, [1, 2, 2, 1, 0, 0, 0, 0, 0, 0]);
    let answer = Answer {
        token: 3,
        items: Some(vec![me()]),
    }
    .encode();
    let mut want = vec![1, 1, 3, 0, 0, 0, 0, 0, 0, 0, 1, 0, 2, 0];
    want.extend_from_slice(b"n1");
    want.extend_from_slice(&[13, 0]);
    want.extend_from_slice(b"10.0.0.1:9300");
    assert_eq!(answer, want);
    assert_eq!(
        Answer {
            token: 3,
            items: None
        }
        .encode(),
        [1, 0, 3, 0, 0, 0, 0, 0, 0, 0]
    );
}

#[test]
fn malformed_bytes_are_refused() {
    let good = Call::Start(me()).encode();
    let mut bad = good.clone();
    bad[0] = 2;
    assert_eq!(Call::decode(&bad), Err(CodecError::Version));
    assert_eq!(Call::decode(&[]), Err(CodecError::Short));
    assert_eq!(
        Call::decode(&good[..good.len() - 1]),
        Err(CodecError::Short)
    );
    let mut trailing = good.clone();
    trailing.push(0);
    assert_eq!(Call::decode(&trailing), Err(CodecError::Trailing));
    let mut op = good.clone();
    op[1] = 9;
    assert!(Call::decode(&op).is_err());
    let mut text = good.clone();
    text[4] = 0xff;
    assert_eq!(Call::decode(&text), Err(CodecError::Text));
}

#[test]
fn a_part_or_a_list_over_its_bound_is_refused_before_it_is_read() {
    let mut long = vec![1, 1];
    long.extend_from_slice(&u16::try_from(MAX_PART_BYTES + 1).unwrap().to_le_bytes());
    assert_eq!(Call::decode(&long), Err(CodecError::Bound));
    let mut many = vec![1, 1, 0, 0, 0, 0, 0, 0, 0, 0];
    many.extend_from_slice(&u16::try_from(MAX_CANDIDATES + 1).unwrap().to_le_bytes());
    assert_eq!(Answer::decode(&many), Err(CodecError::Bound));
    let mut trailing = Answer {
        token: 1,
        items: None,
    }
    .encode();
    trailing.push(7);
    assert_eq!(Answer::decode(&trailing), Err(CodecError::Trailing));
}

#[test]
fn a_manifest_naming_it_loads_on_native_and_grpc_and_is_refused_on_wasm() {
    let text = r#"{"plugin":{"id":"kube","version":"1.0.0","api":"1.0"},"points":[{"name":"membership","version":1}]}"#;
    let m = oss_ext::manifest::Manifest::parse(text.as_bytes()).expect("parses");
    assert!(m.for_tier(Tier::Native).is_ok() && m.for_tier(Tier::Grpc).is_ok());
    let e = m.for_tier(Tier::Wasm).expect_err("wasm");
    assert_eq!(e.key(), "points[0].name");
    assert!(e.reason().contains("wasm"), "{}", e.reason());
}
