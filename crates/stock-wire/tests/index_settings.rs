//! `indices:admin/settings/update` as a stock 3.10.0 node sent it to its
//! manager, and the manager's answer (`fixtures/index-settings.txt`).

use oss_stock_wire::index_settings::{MAX_SETTINGS, UpdateSettingsRequest, read_acknowledged};
use oss_transport::stream::{Input, Output, TaskId};

fn row(kind: &str) -> Vec<u8> {
    let text = include_str!("fixtures/index-settings.txt");
    let hex = text
        .lines()
        .find_map(|line| {
            let mut parts = line.split('\t');
            (parts.next() == Some(kind)).then(|| parts.nth(1).unwrap_or(""))
        })
        .unwrap_or_else(|| panic!("no {kind} row"));
    hex.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn the_recorded_request_reads_and_writes_back_byte_for_byte() {
    let bytes = row("update_request");
    let request = UpdateSettingsRequest::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(request.indices, ["settings-fx"]);
    assert_eq!(
        request.cluster_manager_timeout,
        UpdateSettingsRequest::DEFAULT_TIMEOUT
    );
    assert_eq!(request.timeout, UpdateSettingsRequest::DEFAULT_TIMEOUT);
    assert_eq!(request.options, UpdateSettingsRequest::DEFAULT_OPTIONS);
    assert_eq!(
        request.settings,
        [
            (
                "index.routing.allocation.exclude.oss_storage_ebs".to_owned(),
                "true".to_owned()
            ),
            (
                "index.routing.allocation.exclude.oss_storage_hybrid".to_owned(),
                "true".to_owned()
            ),
        ]
    );
    assert!(!request.preserve_existing);
    let mut out = Vec::new();
    request.write(&mut Output::new(&mut out, 1 << 16)).unwrap();
    assert_eq!(out, bytes);
}

#[test]
fn a_request_built_with_the_defaults_is_the_recorded_one_but_its_parent() {
    let recorded = UpdateSettingsRequest::read(&mut Input::new(&row("update_request"))).unwrap();
    let built = UpdateSettingsRequest::new(recorded.indices.clone(), recorded.settings.clone());
    assert_eq!(
        built,
        UpdateSettingsRequest {
            parent: TaskId::EMPTY,
            ..recorded
        }
    );
}

#[test]
fn the_answer_reads_as_acknowledged() {
    assert!(read_acknowledged(&mut Input::new(&row("acknowledged"))).unwrap());
    assert!(
        read_acknowledged(&mut Input::new(&[1, 0])).is_err(),
        "bytes left over"
    );
}

#[test]
fn a_value_that_is_not_a_string_is_refused_by_type() {
    let mut bytes = row("update_request");
    // The first value's type byte follows its 48-character key.
    let key = b"index.routing.allocation.exclude.oss_storage_ebs";
    let at = bytes.windows(key.len()).position(|w| w == key).unwrap() + key.len();
    bytes[at] = 6;
    let err = UpdateSettingsRequest::read(&mut Input::new(&bytes)).unwrap_err();
    assert!(err.to_string().contains("type 6"), "{err}");
}

#[test]
fn truncated_bytes_are_an_error_never_a_panic() {
    let bytes = row("update_request");
    for end in 0..bytes.len() {
        assert!(UpdateSettingsRequest::read(&mut Input::new(&bytes[..end])).is_err());
    }
}

#[test]
fn settings_up_to_the_bound_read_and_one_more_is_refused() {
    let encode = |count: usize| {
        let settings = (0..count)
            .map(|i| (format!("k{i}"), "v".to_owned()))
            .collect();
        let request = UpdateSettingsRequest::new(vec!["i".to_owned()], settings);
        let mut body = Vec::new();
        request.write(&mut Output::new(&mut body, 1 << 20)).unwrap();
        body
    };
    let at = UpdateSettingsRequest::read(&mut Input::new(&encode(MAX_SETTINGS))).unwrap();
    assert_eq!(at.settings.len(), MAX_SETTINGS);
    let over = UpdateSettingsRequest::read(&mut Input::new(&encode(MAX_SETTINGS + 1)));
    assert!(format!("{:?}", over.unwrap_err()).contains("bound"));
}
