//! The quorum log's ensemble register bytes (docs/specs/ebs-quorum-writer AC-1).

#![allow(clippy::disallowed_methods)]

use oss_format::{
    EnsembleEpoch, EnsembleFragment, EnsembleReplica, EnsembleState, FormatError, LogEnsemble,
    MAX_ENSEMBLE_EPOCHS, MAX_ENSEMBLE_NUMBER, decode_log_ensemble, encode_log_ensemble,
    log_ensemble_key,
};

fn replica(node: &str, byte: u8) -> EnsembleReplica {
    EnsembleReplica {
        node_id: node.to_owned(),
        incarnation: [byte; 16],
    }
}

fn fragment(first: u64) -> EnsembleFragment {
    EnsembleFragment {
        first,
        replicas: vec![replica("w", 1), replica("p=1", 2), replica("p2", 0xab)],
    }
}

fn sample() -> LogEnsemble {
    LogEnsemble {
        floor: 9,
        epochs: vec![
            EnsembleEpoch {
                epoch: 3,
                opener: [7; 16],
                state: EnsembleState::Closed(Some(41)),
                fragments: vec![fragment(0), fragment(17)],
            },
            EnsembleEpoch {
                epoch: 5,
                opener: [8; 16],
                state: EnsembleState::Closed(None),
                fragments: vec![],
            },
            EnsembleEpoch {
                epoch: 9,
                opener: [0xfe; 16],
                state: EnsembleState::Open,
                fragments: vec![fragment(0)],
            },
        ],
    }
}

fn corrupt(text: &str) -> bool {
    matches!(
        decode_log_ensemble(text.as_bytes()),
        Err(FormatError::Corrupt { .. })
    )
}

const OPENER: &str = "07070707070707070707070707070707";

#[test]
fn every_field_round_trips_through_the_text() {
    let value = encode_log_ensemble(&sample()).unwrap();
    assert!(
        value.starts_with("log-ensemble 1\nfloor 9\nepoch 3 "),
        "{value}"
    );
    assert!(value.contains(" closed 41\nfrag 3 0 w=0101"), "{value}");
    assert!(
        value.contains(" p=1=0202"),
        "a node id holding '=' splits at the last one"
    );
    assert!(value.contains("epoch 5 08080808080808080808080808080808 closed -\n"));
    assert!(value.contains("fefefefefefefefefefefefefefefefe open\nfrag 9 0"));
    assert_eq!(decode_log_ensemble(value.as_bytes()).unwrap(), sample());
    let empty = LogEnsemble::default();
    let text = encode_log_ensemble(&empty).unwrap();
    assert_eq!(text, "log-ensemble 1\nfloor 0\n");
    assert_eq!(decode_log_ensemble(text.as_bytes()).unwrap(), empty);
}

#[test]
fn the_key_names_the_node_under_the_base() {
    assert_eq!(
        log_ensemble_key("t/", "node-1").unwrap(),
        "t/cluster/log-ensembles/node-1"
    );
    assert_eq!(
        log_ensemble_key("", "n").unwrap(),
        "cluster/log-ensembles/n"
    );
    assert!(log_ensemble_key("t", "n").is_err());
    assert!(log_ensemble_key("t/", "a/b").is_err());
    assert!(log_ensemble_key("t/", "").is_err());
}

#[test]
fn malformed_values_are_refused() {
    let opener = &OPENER[..32];
    let ok = format!("log-ensemble 1\nfloor 4\nepoch 4 {opener} open\n");
    assert!(decode_log_ensemble(ok.as_bytes()).is_ok());
    for bad in [
        String::new(),
        "log-ensemble 2\nfloor 0\n".to_owned(),
        "log-ensemble 1\n".to_owned(),
        "log-ensemble 1\nfloor x\n".to_owned(),
        "log-ensemble 1\nfloor -1\n".to_owned(),
        "log-ensemble 1\nfloor +1\n".to_owned(),
        format!("log-ensemble 1\nfloor {}\n", MAX_ENSEMBLE_NUMBER + 1),
        // An epoch above the floor, out of order, or repeated.
        format!("log-ensemble 1\nfloor 3\nepoch 4 {opener} open\n"),
        format!("log-ensemble 1\nfloor 9\nepoch 4 {opener} open\nepoch 2 {opener} open\n"),
        format!("log-ensemble 1\nfloor 9\nepoch 4 {opener} open\nepoch 4 {opener} open\n"),
        // States.
        format!("log-ensemble 1\nfloor 9\nepoch 4 {opener} opened\n"),
        format!("log-ensemble 1\nfloor 9\nepoch 4 {opener} closed\n"),
        format!("log-ensemble 1\nfloor 9\nepoch 4 {opener} open 3\n"),
        format!("log-ensemble 1\nfloor 9\nepoch 4 {opener} closed 3 4\n"),
        format!("log-ensemble 1\nfloor 9\nepoch 4 {opener}\n"),
        // Openers and incarnations are 32 lowercase hex digits.
        "log-ensemble 1\nfloor 9\nepoch 4 07 open\n".to_owned(),
        format!(
            "log-ensemble 1\nfloor 9\nepoch 4 {} open\n",
            opener.to_uppercase().replace('0', "A")
        ),
        format!("log-ensemble 1\nfloor 9\nepoch 4 {}g open\n", &opener[..31]),
        // Fragments: after their epoch, ascending, 1 to 3 replicas.
        format!("log-ensemble 1\nfloor 9\nfrag 4 0 w={opener}\n"),
        format!("log-ensemble 1\nfloor 9\nepoch 4 {opener} open\nfrag 5 0 w={opener}\n"),
        format!("log-ensemble 1\nfloor 9\nepoch 4 {opener} open\nfrag 4 0\n"),
        format!(
            "log-ensemble 1\nfloor 9\nepoch 4 {opener} open\nfrag 4 3 w={opener}\nfrag 4 3 w={opener}\n"
        ),
        format!(
            "log-ensemble 1\nfloor 9\nepoch 4 {opener} open\nfrag 4 0 a={opener} b={opener} c={opener} d={opener}\n"
        ),
        format!("log-ensemble 1\nfloor 9\nepoch 4 {opener} open\nfrag 4 0 w\n"),
        format!("log-ensemble 1\nfloor 9\nepoch 4 {opener} open\nfrag 4 0 ={opener}\n"),
        format!("log-ensemble 1\nfloor 9\nepoch 4 {opener} open\nfrag 4\n"),
        // The same node twice in a fragment.
        format!("log-ensemble 1\nfloor 9\nepoch 4 {opener} open\nfrag 4 0 w={opener} w={opener}\n"),
        // One spelling a value: no leading zero, `\n` after every line.
        "log-ensemble 1\nfloor 09\n".to_owned(),
        format!("log-ensemble 1\nfloor 9\nepoch 04 {opener} open\n"),
        "log-ensemble 1\r\nfloor 0\r\n".to_owned(),
        "log-ensemble 1\nfloor 0".to_owned(),
        "log-ensemble 1\nfloor 0\n\n".to_owned(),
        // Lines nothing names.
        "log-ensemble 1\nfloor 9\nwhat 4\n".to_owned(),
    ] {
        assert!(corrupt(&bad), "accepted {bad:?}");
    }
    assert!(corrupt("log-ensemble 1\nfloor 0\n\u{fffd}"));
    assert!(matches!(
        decode_log_ensemble(&[0xff, 0xfe]),
        Err(FormatError::Corrupt { .. })
    ));
}

#[test]
fn bounds_are_kept_both_ways() {
    let epoch = |e: u64| EnsembleEpoch {
        epoch: e,
        opener: [1; 16],
        state: EnsembleState::Open,
        fragments: vec![],
    };
    let full = LogEnsemble {
        floor: 1000,
        epochs: (0..MAX_ENSEMBLE_EPOCHS as u64).map(epoch).collect(),
    };
    let text = encode_log_ensemble(&full).unwrap();
    assert_eq!(decode_log_ensemble(text.as_bytes()).unwrap(), full);
    let mut over = full.clone();
    over.epochs.push(epoch(999));
    assert!(encode_log_ensemble(&over).is_err());
    let line = "epoch 999 01010101010101010101010101010101 open\n";
    assert!(corrupt(&format!("{text}{line}")), "65 epochs decode");

    let mut frags = sample();
    frags.epochs[2].fragments = (0..9).map(fragment).collect();
    assert!(encode_log_ensemble(&frags).is_err(), "9 fragments");
    frags.epochs[2].fragments.pop();
    let eight = encode_log_ensemble(&frags).unwrap();
    assert!(corrupt(&format!(
        "{eight}frag 9 99 w=01010101010101010101010101010101\n"
    )));

    let mut no_replicas = sample();
    no_replicas.epochs[2].fragments[0].replicas.clear();
    assert!(encode_log_ensemble(&no_replicas).is_err());
    let mut bad_node = sample();
    bad_node.epochs[2].fragments[0].replicas[0].node_id = "a b".to_owned();
    assert!(encode_log_ensemble(&bad_node).is_err());
    let mut unordered = sample();
    unordered.epochs.swap(0, 1);
    assert!(encode_log_ensemble(&unordered).is_err());
    let mut high = sample();
    high.epochs[0].state = EnsembleState::Closed(Some(MAX_ENSEMBLE_NUMBER + 1));
    assert!(encode_log_ensemble(&high).is_err());

    // Long node ids pass the 64 KiB bound before the counts do.
    let long = "n".repeat(128);
    let big = LogEnsemble {
        floor: 1000,
        epochs: (0..MAX_ENSEMBLE_EPOCHS as u64)
            .map(|e| EnsembleEpoch {
                fragments: (0..8)
                    .map(|f| EnsembleFragment {
                        first: f,
                        replicas: vec![replica(&long, 1), replica(&long, 2), replica(&long, 3)],
                    })
                    .collect(),
                ..epoch(e)
            })
            .collect(),
    };
    assert!(encode_log_ensemble(&big).is_err(), "over 64 KiB");
    // A value keeping every other rule but past 64 KiB, as text.
    let mut over = String::from("log-ensemble 1\nfloor 63\n");
    for e in 0..64 {
        over.push_str(&format!("epoch {e} {} open\n", "01".repeat(16)));
        for f in 0..8 {
            over.push_str(&format!("frag {e} {f}"));
            for r in 0..3 {
                over.push_str(&format!(" {}{r}={}", "n".repeat(120), "02".repeat(16)));
            }
            over.push('\n');
        }
    }
    assert!(over.len() > 64 << 10);
    assert!(corrupt(&over));

    let mut dup = sample();
    dup.epochs[2].fragments[0].replicas[1].node_id = "w".to_owned();
    assert!(
        encode_log_ensemble(&dup).is_err(),
        "a node twice in a fragment"
    );
}
