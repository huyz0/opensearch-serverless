// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use super::*;
use crate::security_ldap::ber::tlv;

#[test]
fn kerberos_times_read_as_seconds_since_the_epoch() {
    for (text, secs) in [
        ("19700101000000Z", Some(0)),
        ("20260101000000Z", Some(1_767_225_600)),
        ("20240229235959Z", Some(1_709_251_199)),
        ("20260101000000", None),
        ("2026010100000AZ", None),
        ("20261301000000Z", None),
        ("20260100000000Z", None),
    ] {
        assert_eq!(time(&tlv(TIME, text.as_bytes())), secs, "{text}");
    }
    assert_eq!(
        time(&tlv(0x04, b"19700101000000Z")),
        None,
        "the tag is checked"
    );
}

#[test]
fn integers_read_signed_and_bounded() {
    assert_eq!(int(&tlv(0x02, &[0x7f])), Some(127));
    assert_eq!(int(&tlv(0x02, &[0xff, 0x80])), Some(-128));
    assert_eq!(int(&tlv(0x02, &[])), None);
    assert_eq!(int(&tlv(0x02, &[1; 9])), None);
}

#[test]
fn a_spnego_token_naming_another_mechanism_first_is_refused() {
    let ntlm = tlv(
        0x06,
        &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x0a],
    );
    let init = tlv(
        0x30,
        &[tlv(0xa0, &tlv(0x30, &ntlm)), tlv(0xa2, &tlv(0x04, b"x"))].concat(),
    );
    let mut body = tlv(OID, SPNEGO);
    body.extend_from_slice(&tlv(0xa0, &init));
    assert_eq!(ap_req(&tlv(0x60, &body)), None);
}
