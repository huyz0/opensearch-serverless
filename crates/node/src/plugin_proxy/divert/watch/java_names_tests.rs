use super::*;

#[test]
fn every_index_with_a_uuid_and_a_creation_time_is_read() {
    let body = br#"{
      "logs":{"settings":{"index.creation_date":"1700000000000","index.uuid":"U1",
        "index.routing.allocation.require.oss_storage_hybrid":"true"}},
      "moving":{"settings":{"index.creation_date":"1700000000001","index.uuid":"U2",
        "index.routing.allocation.require.oss_storage_hybrid":"TRUE",
        "index.routing.allocation.exclude.oss_release":"U2:r1"}},
      "plain":{"settings":{"index.creation_date":"5","index.uuid":"U3",
        "index.default_pipeline":"by-date"}},
      "unpiped":{"settings":{"index.creation_date":"6","index.uuid":"U5",
        "index.default_pipeline":"_none"}},
      "odd":{"settings":{"index.uuid":"U4"}},
      "bare":{}
    }"#;
    let read = read(body).expect("reads");
    assert_eq!(
        read,
        vec![
            JavaIndex {
                name: "logs".to_owned(),
                uuid: "U1".to_owned(),
                created_millis: 1_700_000_000_000,
                hybrid: true,
                mark: None,
                default_pipeline: false,
            },
            JavaIndex {
                name: "moving".to_owned(),
                uuid: "U2".to_owned(),
                created_millis: 1_700_000_000_001,
                hybrid: true,
                mark: Some("U2:r1".to_owned()),
                default_pipeline: false,
            },
            JavaIndex {
                name: "plain".to_owned(),
                uuid: "U3".to_owned(),
                created_millis: 5,
                hybrid: false,
                mark: None,
                default_pipeline: true,
            },
            JavaIndex {
                name: "unpiped".to_owned(),
                uuid: "U5".to_owned(),
                created_millis: 6,
                hybrid: false,
                mark: None,
                default_pipeline: false,
            },
        ]
    );
    assert!(read_err(b"[]"));
    assert!(read_err(b"{"));
}

fn read_err(body: &[u8]) -> bool {
    read(body).is_err()
}
