//! docs/specs/replicas-accepted: `index.number_of_replicas` above 0 at
//! create, in a template and on `_settings`, with the switch on and off. Its
//! own test binary: the switch is process-wide.

use oss_coordinator::indices::create::parse as create;
use oss_coordinator::indices::replicas::set_accepted;
use oss_coordinator::indices::settings_update::{Kind, Scope, parse as update};
use oss_coordinator::template_admin::{Kind as Template, validate};

struct Known;

impl Scope for Known {
    fn classify(&self, _: &str, _: Option<&str>) -> Kind {
        Kind::Core { dynamic: true }
    }
}

const CREATE: &[u8] = br#"{"settings":{"index":{"number_of_replicas":1}}}"#;
const TEMPLATE: &[u8] =
    br#"{"index_patterns":["a-*"],"template":{"settings":{"number_of_replicas":1}}}"#;
const UPDATE: &[u8] = br#"{"index":{"number_of_replicas":2}}"#;

#[test]
fn a_replica_count_is_accepted_by_default_and_refused_when_the_switch_is_off() {
    set_accepted(true);
    assert!(create(1, Some(CREATE)).is_ok());
    assert!(validate(Template::Index, TEMPLATE).is_ok());
    assert!(update(Some(UPDATE), &Known).is_ok());
    let bad = br#"{"settings":{"number_of_replicas":"many"}}"#;
    assert_eq!(create(1, Some(bad)).err().map(|r| r.status), Some(400));

    // The old behaviour, unchanged, with the switch off.
    set_accepted(false);
    for refusal in [
        create(1, Some(CREATE)).err(),
        validate(Template::Index, TEMPLATE).err(),
        update(Some(UPDATE), &Known).err(),
    ] {
        let refusal = refusal.expect("refused");
        assert_eq!(refusal.status, 501);
        assert_eq!(refusal.kind, "unsupported_setting");
        assert!(
            refusal
                .reason
                .contains("number_of_replicas is not supported")
        );
    }
    assert!(create(1, Some(br#"{"settings":{"number_of_replicas":0}}"#)).is_ok());
    set_accepted(true);
}
