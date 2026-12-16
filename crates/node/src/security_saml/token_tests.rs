//! The exchanged token against values a JDK recorded (`javax.crypto.Mac` HmacSHA512 and
//! `StringUtils.rightPad` as stock's `padSecret` uses them).

use super::*;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn padded(prefix: &str) -> String {
    let mut out = prefix.to_owned();
    while out.len() < 128 {
        out.push_str("00");
    }
    out
}

#[test]
fn the_key_is_derived_as_the_jdk_derives_it() {
    let b64 = |s: &str| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(s)
            .unwrap()
    };
    for (key, want) in [
        ("c2VjcmV0", padded("736563726574")),
        // One supplementary character is two UTF-16 units, so 62 NULs follow its 4 bytes.
        ("8J-YgA", format!("f09f9880{}", "00".repeat(62))),
        // Bad bytes read as U+FFFD, one for each maximal bad run, as the JDK does.
        (
            "_4CA8ICA",
            format!("{}{}", "efbfbd".repeat(6), "00".repeat(58)),
        ),
        // A two-byte character is one UTF-16 unit, so 63 NULs follow it: 65 bytes.
        ("w6k", format!("c3a9{}", "00".repeat(63))),
    ] {
        assert_eq!(hex(&stock_key(&b64(key))), want, "{key}");
    }
    let long = "c2VjcmV0".repeat(10);
    let derived = derive_key(&long).unwrap();
    assert_eq!(derived.len(), 64);
    assert_eq!(&derived[..60], "secret".repeat(10).as_bytes());
    let key = "dGhlIHNhbWwgZXhjaGFuZ2Uga2V5IG9mIHRoaXMgdGVzdCBpZHA";
    assert_eq!(derive_key(key).unwrap(), stock_key(&b64(key)));
    assert_eq!(
        derive_key(&format!("  {key}\n")).unwrap(),
        derive_key(key).unwrap(),
        "surrounding space is trimmed"
    );
}

#[test]
fn a_key_the_jdk_refuses_is_refused() {
    for bad in ["c2VjcmV0==", "c2Vj*mV0", "", "  ", "c2VjcmV0+/"] {
        assert!(derive_key(bad).is_err(), "{bad:?}");
    }
    assert!(derive_key("!!").unwrap_err().contains("base64url"));
}

#[test]
fn a_short_key_or_one_stock_would_rewrite_is_refused() {
    // 31 bytes is refused and 32 accepted.
    assert!(
        derive_key("dGhpcnR5LW9uZSBieXRlcywgb25lIHRvbyBzaG9ydA")
            .unwrap_err()
            .contains("at least 32 bytes")
    );
    assert!(derive_key("dGhpcnR5LXR3byBieXRlcywganVzdCBsb25nIGVub3U").is_ok());
    assert!(derive_key("").unwrap_err().contains("at least 32 bytes"));
    // Random bytes are not UTF-8, and stock would replace them with U+FFFD.
    let random = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([0xFF_u8; 40]);
    assert!(derive_key(&random).unwrap_err().contains("UTF-8"));
}

#[test]
fn a_token_is_signed_as_stock_signs_it() {
    let grant = Grant {
        subject: "alice".to_owned(),
        name_id: None,
        name_id_format: Some("email".to_owned()),
        session_index: Some("_s1".to_owned()),
        roles: Some(vec!["admin".to_owned(), "dev".to_owned()]),
        not_before: 1_700_000_000,
        expires: 1_700_003_600,
    };
    let token = mint(&stock_key(b"secret"), &grant);
    assert_eq!(
        token,
        "eyJhbGciOiJIUzUxMiJ9.eyJuYmYiOjE3MDAwMDAwMDAsImV4cCI6MTcwMDAwMzYwMCwic3ViIjoiYWxpY2UiLCJzYW1sX25pZiI6ImVtYWlsIiwic2FtbF9zaSI6Il9zMSIsInJvbGVzIjpbImFkbWluIiwiZGV2Il19.3P9Ow1qr8D-vn8E4NpbVgfBKdBD8KJQZL2AUeCrMF-i3IOee2FeO6pG6A0aPzVOKzYqC0G7zD5k3nF8p_HFeSQ"
    );
    assert!(is_hs512(&token));
    assert_eq!(claim(&token, "sub").as_deref(), Some("alice"));
    assert_eq!(claim(&token, "saml_si").as_deref(), Some("_s1"));
    assert_eq!(
        claim(&token, "saml_ni"),
        None,
        "absent unless the subject comes from an attribute"
    );
    assert_eq!(claim(&token, "nbf"), None, "a number is not a string claim");
}

#[test]
fn every_optional_claim_is_written_and_escaped() {
    let grant = Grant {
        subject: "a\"b".to_owned(),
        name_id: Some("n\\i".to_owned()),
        name_id_format: None,
        session_index: None,
        roles: Some(Vec::new()),
        not_before: 1,
        expires: 2,
    };
    let token = mint(b"k", &grant);
    let payload = URL_SAFE_NO_PAD
        .decode(token.split('.').nth(1).unwrap())
        .unwrap();
    assert_eq!(
        String::from_utf8(payload).unwrap(),
        r#"{"nbf":1,"exp":2,"sub":"a\"b","saml_ni":"n\\i","roles":[]}"#
    );
    assert_eq!(claim(&token, "sub").as_deref(), Some("a\"b"));
    let bare = mint(
        b"k",
        &Grant {
            roles: None,
            ..grant
        },
    );
    assert!(
        !String::from_utf8(
            URL_SAFE_NO_PAD
                .decode(bare.split('.').nth(1).unwrap())
                .unwrap()
        )
        .unwrap()
        .contains("roles")
    );
}

#[test]
fn only_an_hs512_header_counts_and_bad_tokens_have_no_claims() {
    let rs = format!("{}.e30.x", URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256"}"#));
    assert!(!is_hs512(&rs));
    assert!(!is_hs512("!!.e30.x"));
    assert!(!is_hs512(""));
    assert_eq!(claim("a", "sub"), None);
    assert_eq!(claim("a.!!.c", "sub"), None);
    assert_eq!(
        claim(&format!("a.{}.c", URL_SAFE_NO_PAD.encode("[1]")), "sub"),
        None
    );
    assert_eq!(
        claim(&format!("a.{}.c", URL_SAFE_NO_PAD.encode("{")), "sub"),
        None
    );
}

#[test]
fn name_id_formats_map_both_ways_and_unknown_ones_are_their_own_name() {
    for (uri, short) in FORMATS {
        assert_eq!(short_format(uri), *short);
        assert_eq!(format_uri(short), *uri);
    }
    assert_eq!(short_format("urn:other"), "urn:other");
    assert_eq!(format_uri("zz"), "zz");
    assert_eq!(FORMATS.len(), 7);
}

#[test]
fn expiry_follows_stock_grammar_and_bases() {
    let now = 1_000;
    assert_eq!(Expiry::default(), Expiry::parse("auto").unwrap());
    assert_eq!(Expiry::parse("auto").unwrap().at(now, None), Ok(now + 3600));
    assert_eq!(
        Expiry::parse("auto").unwrap().at(now, Some(5_000)),
        Ok(5_000)
    );
    assert_eq!(
        Expiry::parse(" AUTO + 2 ").unwrap().at(now, None),
        Ok(now + 120)
    );
    assert_eq!(
        Expiry::parse("auto+2").unwrap().at(now, Some(5_000)),
        Ok(5_000),
        "auto ignores the offset with a session end"
    );
    assert_eq!(Expiry::parse("now").unwrap().at(now, Some(5_000)), Ok(now));
    assert_eq!(
        Expiry::parse("Now + 10").unwrap().at(now, None),
        Ok(now + 600)
    );
    assert_eq!(
        Expiry::parse("session + 1").unwrap().at(now, Some(5_000)),
        Ok(5_060)
    );
    assert_eq!(
        Expiry::parse("session").unwrap().at(now, Some(5_000)),
        Ok(5_000)
    );
    assert!(Expiry::parse("session").unwrap().at(now, None).is_err());
    assert_eq!(
        Expiry::parse("now + 0").unwrap().at(u64::MAX, None),
        Ok(u64::MAX)
    );
    for bad in ["", "later", "now + x", "now + -1", "now + 1 + 2", "+ 5"] {
        let err = Expiry::parse(bad).unwrap_err();
        assert!(err.contains("plugins.security.saml.jwt.expiry"), "{bad:?}");
    }
}
