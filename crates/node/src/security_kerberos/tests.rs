//! The acceptor against tokens Java's JGSS made (fixtures/kerberos) and against tokens built
//! here, one per check, each of which the check must refuse.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use super::crypto::{AES128, AES256, encrypt};
use super::*;
use crate::security_ldap::ber::tlv;

const SVC: &str = "HTTP/node.example.com";

fn fixture(name: &str) -> String {
    let path = format!(
        "{}/../../fixtures/kerberos/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    #[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
    let text = std::fs::read_to_string(path).expect("fixture");
    text
}

/// The string value after `"key":"` (after `within`'s first occurrence, when given).
fn value(text: &str, within: Option<&str>, key: &str) -> String {
    let from = within.map_or(0, |w| text.find(&format!("\"{w}\"")).expect("section"));
    let at = text[from..].find(&format!("\"{key}\":")).expect("key") + from + key.len() + 3;
    let rest = text[at..].trim_start().trim_start_matches('"');
    rest[..rest.find(['"', ',', '}']).expect("end")].to_owned()
}

fn recorded(text: &str) -> i64 {
    value(text, None, "recorded_ms").parse::<i64>().expect("ms") / 1000
}

fn acceptor_of(text: &str) -> Acceptor {
    let keytab = STANDARD.decode(value(text, None, "keytab")).expect("b64");
    Acceptor::new(keytab::parse(&keytab).expect("keytab"))
}

fn check(principals: &[String], now: i64) -> Check<'_> {
    Check {
        principals,
        skew: DEFAULT_SKEW_SECS,
        now,
    }
}

// docs/specs/security-parity AC-85
#[test]
fn jgss_tokens_are_accepted_as_stocks_acceptor_accepted_them() {
    let principals = vec![SVC.to_owned()];
    for file in ["aes256", "aes128"] {
        let text = fixture(file);
        let acceptor = acceptor_of(&text);
        let now = recorded(&text);
        for kind in ["spnego", "spnego_mutual", "krb5"] {
            let token = value(&text, Some(kind), "token");
            let got = acceptor.accept(&token, check(&principals, now));
            let got = got.unwrap_or_else(|e| panic!("{file} {kind}: {e}"));
            assert_eq!(
                got.user(false),
                value(&text, Some(kind), "accepted_as"),
                "{file} {kind}"
            );
            assert_eq!(got.user(true), "alice/admin");
            assert_eq!(
                acceptor.accept(&token, check(&principals, now)),
                Err("the authenticator was used before"),
                "{file} {kind}"
            );
        }
    }
}

// docs/specs/security-parity AC-85
#[test]
fn a_jgss_token_is_refused_out_of_time_for_another_principal_or_under_rc4() {
    let text = fixture("aes256");
    let token = value(&text, Some("spnego"), "token");
    let now = recorded(&text);
    let ours = vec![SVC.to_owned()];
    for (principals, at, why) in [
        (vec!["HTTP/other".to_owned()], now, "principal"),
        (vec![format!("{SVC}@OTHER.REALM")], now, "realm"),
        (
            ours.clone(),
            now + 2 * DEFAULT_SKEW_SECS,
            "authenticator time",
        ),
        (ours.clone(), now + 2 * 86_400, "ticket end"),
    ] {
        assert!(
            acceptor_of(&text)
                .accept(&token, check(&principals, at))
                .is_err(),
            "{why}"
        );
    }
    let with_realm = vec![format!("{SVC}@EXAMPLE.COM")];
    assert!(
        acceptor_of(&text)
            .accept(&token, check(&with_realm, now))
            .is_ok()
    );
    let rc4 = fixture("rc4");
    assert!(
        keytab::parse(&STANDARD.decode(value(&rc4, None, "keytab")).expect("b64")).is_err(),
        "a keytab of only rc4 keys is refused"
    );
    let rc4_token = value(&rc4, Some("spnego"), "token");
    assert_eq!(
        acceptor_of(&text).accept(&rc4_token, check(&ours, recorded(&rc4))),
        Err("the ticket's encryption type is not aes128 or aes256-cts-hmac-sha1-96")
    );
}

// --- tokens built here -------------------------------------------------------------------

fn ctx(n: u8, body: &[u8]) -> Vec<u8> {
    tlv(0xa0 | n, body)
}

fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

fn int(v: i64) -> Vec<u8> {
    let mut bytes = v.to_be_bytes().to_vec();
    while bytes.len() > 1
        && ((bytes[0] == 0 && bytes[1] < 0x80) || (bytes[0] == 0xff && bytes[1] >= 0x80))
    {
        bytes.remove(0);
    }
    tlv(0x02, &bytes)
}

fn gstr(s: &str) -> Vec<u8> {
    tlv(0x1b, s.as_bytes())
}

fn name(parts: &[&str]) -> Vec<u8> {
    let strings: Vec<Vec<u8>> = parts.iter().map(|p| gstr(p)).collect();
    seq(&[ctx(0, &int(1)), ctx(1, &seq(&strings))])
}

fn ktime(secs: i64) -> Vec<u8> {
    // Seconds to a civil date (Howard Hinnant's algorithm).
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let text = format!(
        "{y:04}{m:02}{d:02}{:02}{:02}{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    );
    tlv(0x18, text.as_bytes())
}

fn sealed(etype: i32, kvno: Option<i64>, cipher: &[u8]) -> Vec<u8> {
    let mut parts = vec![ctx(0, &int(i64::from(etype)))];
    if let Some(k) = kvno {
        parts.push(ctx(1, &int(k)));
    }
    parts.push(ctx(2, &tlv(0x04, cipher)));
    seq(&parts)
}

/// What a built token holds; each test changes one thing.
#[derive(Clone)]
struct Build {
    service_key: Vec<u8>,
    etype: i32,
    kvno: Option<i64>,
    server: Vec<&'static str>,
    realm: &'static str,
    flags: u8,
    session: Vec<u8>,
    session_type: i32,
    auth_type: i32,
    start: i64,
    end: i64,
    ticket_client: Vec<&'static str>,
    auth_client: Vec<&'static str>,
    auth_realm: &'static str,
    ctime: i64,
    checksum: Option<(i64, Vec<u8>)>,
    spnego: bool,
    confounder: u8,
}

const NOW: i64 = 1_800_000_000;

fn base() -> Build {
    let mut gss = 16u32.to_le_bytes().to_vec();
    gss.extend_from_slice(&[0; 20]);
    Build {
        service_key: vec![5; 32],
        etype: AES256,
        kvno: Some(2),
        server: vec!["HTTP", "node.example.com"],
        realm: "EXAMPLE.COM",
        flags: 0,
        session: vec![6; 16],
        session_type: AES128,
        auth_type: AES128,
        start: NOW - 60,
        end: NOW + 3600,
        ticket_client: vec!["alice", "admin"],
        auth_client: vec!["alice", "admin"],
        auth_realm: "EXAMPLE.COM",
        ctime: NOW,
        checksum: Some((0x8003, gss)),
        spnego: true,
        confounder: 1,
    }
}

fn keytab_key(b: &Build) -> Key {
    Key {
        name: vec!["HTTP".to_owned(), "node.example.com".to_owned()],
        realm: "EXAMPLE.COM".to_owned(),
        kvno: 2,
        etype: AES256,
        key: b.service_key.clone(),
    }
}

fn token(b: &Build) -> String {
    let part = tlv(
        0x63,
        &seq(&[
            ctx(0, &tlv(0x03, &[0, b.flags, 0, 0, 0])),
            ctx(
                1,
                &seq(&[
                    ctx(0, &int(i64::from(b.session_type))),
                    ctx(1, &tlv(0x04, &b.session)),
                ]),
            ),
            ctx(2, &gstr(b.realm)),
            ctx(3, &name(&b.ticket_client)),
            ctx(4, &seq(&[ctx(0, &int(1)), ctx(1, &tlv(0x04, &[]))])),
            ctx(5, &ktime(b.start)),
            ctx(6, &ktime(b.start)),
            ctx(7, &ktime(b.end)),
        ]),
    );
    let ticket_cipher = encrypt(b.etype, &b.service_key, 2, [b.confounder; 16], &part)
        .unwrap_or_else(|| vec![0; 64]);
    let ticket = tlv(
        0x61,
        &seq(&[
            ctx(0, &int(5)),
            ctx(1, &gstr(b.realm)),
            ctx(2, &name(&b.server)),
            ctx(3, &sealed(b.etype, b.kvno, &ticket_cipher)),
        ]),
    );
    let mut auth_fields = vec![
        ctx(0, &int(5)),
        ctx(1, &gstr(b.auth_realm)),
        ctx(2, &name(&b.auth_client)),
    ];
    if let Some((t, c)) = &b.checksum {
        auth_fields.push(ctx(3, &seq(&[ctx(0, &int(*t)), ctx(1, &tlv(0x04, c))])));
    }
    auth_fields.push(ctx(4, &int(0)));
    auth_fields.push(ctx(5, &ktime(b.ctime)));
    let auth = tlv(0x62, &seq(&auth_fields));
    let auth_cipher =
        encrypt(b.session_type, &b.session, 11, [b.confounder; 16], &auth).expect("session key");
    let ap_req = tlv(
        0x6e,
        &seq(&[
            ctx(0, &int(5)),
            ctx(1, &int(14)),
            ctx(2, &tlv(0x03, &[0, 0, 0, 0, 0])),
            ctx(3, &ticket),
            ctx(4, &sealed(b.auth_type, None, &auth_cipher)),
        ]),
    );
    let krb5_oid = tlv(
        0x06,
        &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x12, 0x01, 0x02, 0x02],
    );
    let mut inner = krb5_oid.clone();
    inner.extend_from_slice(&[1, 0]);
    inner.extend_from_slice(&ap_req);
    let gss = tlv(0x60, &inner);
    let out = if b.spnego {
        let init = seq(&[ctx(0, &seq(&[krb5_oid])), ctx(2, &tlv(0x04, &gss))]);
        let mut body = tlv(0x06, &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x02]);
        body.extend_from_slice(&ctx(0, &init));
        tlv(0x60, &body)
    } else {
        gss
    };
    STANDARD.encode(out)
}

fn run(b: &Build) -> Result<Accepted, Refusal> {
    let acceptor = Acceptor::new(vec![keytab_key(&base())]);
    acceptor.accept(&token(b), check(&[SVC.to_owned()], NOW))
}

// docs/specs/security-parity AC-85
#[test]
fn a_built_token_is_accepted_and_every_check_refuses_its_own_fault() {
    assert_eq!(
        run(&base()).map(|a| a.user(false)),
        Ok("alice/admin@EXAMPLE.COM".to_owned())
    );
    assert!(
        run(&Build {
            spnego: false,
            ..base()
        })
        .is_ok(),
        "raw krb5"
    );
    let mut short_gss = base();
    short_gss.checksum = Some((0x8003, vec![16, 0, 0, 0]));
    let mut other_gss = base();
    other_gss.checksum = Some((1, vec![0; 24]));
    let cases: Vec<(Build, Refusal)> = vec![
        (
            Build {
                server: vec!["HTTP", "other"],
                ..base()
            },
            "the ticket is for a principal this node does not accept for",
        ),
        (
            Build {
                etype: 23,
                ..base()
            },
            "the ticket's encryption type is not aes128 or aes256-cts-hmac-sha1-96",
        ),
        (
            Build {
                kvno: Some(3),
                ..base()
            },
            "the keytab has no key of the ticket's principal, version and type",
        ),
        (
            Build {
                service_key: vec![9; 32],
                ..base()
            },
            "the ticket does not decrypt",
        ),
        (
            Build {
                flags: 0x01,
                ..base()
            },
            "the ticket is marked invalid",
        ),
        (
            Build {
                start: NOW + 3600,
                ..base()
            },
            "the ticket is not valid now",
        ),
        (
            Build {
                end: NOW - 3600,
                ..base()
            },
            "the ticket is not valid now",
        ),
        (
            Build {
                auth_type: AES256,
                ..base()
            },
            "the authenticator's encryption type is not the session key's",
        ),
        (
            Build {
                ctime: NOW - DEFAULT_SKEW_SECS - 1,
                ..base()
            },
            "the authenticator's time is outside the clock skew",
        ),
        (
            Build {
                auth_client: vec!["alice"],
                ..base()
            },
            "the authenticator names another client than the ticket",
        ),
        (
            Build {
                auth_realm: "OTHER.COM",
                ..base()
            },
            "the authenticator names another client than the ticket",
        ),
        (
            Build {
                ctime: NOW + DEFAULT_SKEW_SECS + 1,
                ..base()
            },
            "the authenticator's time is outside the clock skew",
        ),
        (
            Build {
                checksum: None,
                ..base()
            },
            "the authenticator has no GSS checksum",
        ),
        (short_gss, "the authenticator has no GSS checksum"),
        (other_gss, "the authenticator has no GSS checksum"),
    ];
    for (b, why) in cases {
        assert_eq!(run(&b), Err(why));
    }
    // At the edge of the window an authenticator is taken once, and its replay refused.
    let acceptor = Acceptor::new(vec![keytab_key(&base())]);
    let edge = token(&Build {
        ctime: NOW - DEFAULT_SKEW_SECS,
        ..base()
    });
    let principals = [SVC.to_owned()];
    assert!(acceptor.accept(&edge, check(&principals, NOW)).is_ok());
    assert_eq!(
        acceptor.accept(&edge, check(&principals, NOW)),
        Err("the authenticator was used before")
    );
    // A ticket without a key version takes the keytab's key.
    assert!(
        run(&Build {
            kvno: None,
            ..base()
        })
        .is_ok()
    );
}

// docs/specs/security-parity AC-85
#[test]
fn junk_is_refused_without_a_panic() {
    let acceptor = Acceptor::new(vec![keytab_key(&base())]);
    let good = STANDARD.decode(token(&base())).expect("b64");
    let principals = [SVC.to_owned()];
    assert!(acceptor.accept("!!", check(&principals, NOW)).is_err());
    assert!(
        acceptor
            .accept(&"A".repeat(MAX_HEADER + 1), check(&principals, NOW))
            .is_err()
    );
    // Every truncation and every single-byte change of a good token is refused or accepted
    // without a panic; none but the token itself is accepted as another user.
    let mut seed = 0x2545_f491_u32;
    for cut in 0..good.len() {
        let t = STANDARD.encode(&good[..cut]);
        assert!(
            acceptor.accept(&t, check(&principals, NOW)).is_err(),
            "{cut}"
        );
    }
    for _ in 0..2000 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let mut t = good.clone();
        let at = usize::try_from(seed).expect("fits") % t.len();
        t[at] = t[at].wrapping_add(u8::try_from(seed >> 24).expect("byte") | 1);
        if let Ok(a) = acceptor.accept(&STANDARD.encode(&t), check(&principals, NOW)) {
            assert_eq!(a.user(false), "alice/admin@EXAMPLE.COM", "{at}");
        }
    }
}
