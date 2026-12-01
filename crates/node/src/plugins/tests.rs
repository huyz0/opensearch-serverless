//! The policy reader and the registry's refusals
//! (docs/specs/plugin-system AC-3, AC-4, AC-5).

use std::collections::HashMap;
use std::sync::Arc;

use oss_ext::CallError;
use oss_ext::native::NativeInstance;

use super::{Policy, Registry, State, Taken};

struct Fixed(String);

impl NativeInstance for Fixed {
    fn manifest(&self) -> Vec<u8> {
        self.0.clone().into_bytes()
    }

    fn call(&self, _p: &str, input: &[u8], _m: usize) -> Result<Vec<u8>, CallError> {
        Ok(input.to_vec())
    }
}

fn manifest(id: &str, routes: &str, caps: &str) -> String {
    format!(
        r#"{{"plugin":{{"id":"{id}","version":"1.0.0","api":"1.0"}},
"points":[{{"name":"rest","version":1}}],
"routes":[{routes}],"capabilities":[{caps}]}}"#
    )
}

fn route(path: &str) -> String {
    format!(r#"{{"method":"GET","path":"{path}","action":"read"}}"#)
}

fn linked(items: &[(&str, String)]) -> HashMap<String, Arc<dyn NativeInstance>> {
    items
        .iter()
        .map(|(n, m)| {
            (
                (*n).to_owned(),
                Arc::new(Fixed(m.clone())) as Arc<dyn NativeInstance>,
            )
        })
        .collect()
}

type Linked<'a> = &'a [(&'a str, String)];
/// A policy, the plugins linked in, and the words a refusal must hold.
type Case<'a> = (&'a str, Vec<(&'a str, String)>, &'a str);

fn load(policy: &str, items: Linked<'_>, builtin: &[Taken]) -> Registry {
    Registry::load(
        &Policy::parse(policy).expect("policy"),
        &linked(items),
        builtin,
    )
}

fn refusal(r: &Registry, i: usize) -> String {
    match r.plugins()[i].state() {
        State::Refused(why) => why.clone(),
        State::Ready => panic!("plugin {i} is ready"),
    }
}

const ECHO: &str = r#"{"plugins":[{"id":"echo","tier":"native"}]}"#;

#[test]
fn a_policy_names_plugins_and_nothing_else() {
    let p = Policy::parse(
        r#"{"plugins":[{"id":"a","tier":"native","name":"x","grants":["identity","egress:h.io"],
"claim":["/_ltr"],"actions":{"GET /_ltr/x":"read"}}]}"#,
    )
    .expect("parses");
    let e = &p.entries()[0];
    assert_eq!((e.id.as_str(), e.name.as_str()), ("a", "x"));
    assert_eq!(e.grants.len(), 2);
    assert_eq!(e.claims, ["/_ltr"]);
    assert_eq!(e.actions, [("GET /_ltr/x".to_owned(), "read".to_owned())]);
    assert!(Policy::parse("{}").expect("empty").entries().is_empty());
    // The name defaults to the id.
    assert_eq!(Policy::parse(ECHO).expect("ok").entries()[0].name, "echo");
}

// docs/specs/plugin-system AC-31: `allow_unmetered` is a boolean on a native library entry only.
#[test]
fn allow_unmetered_is_a_boolean_of_a_native_library_entry() {
    let hash = "ab".repeat(32);
    let lib = |extra: &str| {
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"native","library":"/x.so","sha256":"{hash}"{extra}}}]}}"#
        )
    };
    let p = Policy::parse(&lib("")).expect("absent");
    assert!(!p.entries()[0].allow_unmetered);
    let p = Policy::parse(&lib(r#","allow_unmetered":true"#)).expect("true");
    assert!(p.entries()[0].allow_unmetered);
    let p = Policy::parse(&lib(r#","allow_unmetered":false"#)).expect("false");
    assert!(!p.entries()[0].allow_unmetered);
    let e = Policy::parse(&lib(r#","allow_unmetered":"yes""#)).unwrap_err();
    assert!(format!("{e:?}").contains("not true or false"), "{e:?}");
    let linked = r#"{"plugins":[{"id":"a","tier":"native","allow_unmetered":true}]}"#;
    let e = Policy::parse(linked).unwrap_err();
    assert!(
        format!("{e:?}").contains("only a native library is metered"),
        "{e:?}"
    );
}

#[test]
fn a_policy_that_is_not_exactly_that_is_refused() {
    let bad = [
        "",
        "[]",
        r#"{"plugin":[]}"#,
        r#"{"plugins":{}}"#,
        r#"{"plugins":[{"tier":"native"}]}"#,
        r#"{"plugins":[{"id":"","tier":"native"}]}"#,
        r#"{"plugins":[{"id":"a","tier":"java"}]}"#,
        r#"{"plugins":[{"id":"a","tier":"native","extra":1}]}"#,
        r#"{"plugins":[{"id":"a","tier":"native","grants":["root"]}]}"#,
        r#"{"plugins":[{"id":"a","tier":"native","grants":"identity"}]}"#,
        r#"{"plugins":[{"id":"a","tier":"native","claim":["x"]}]}"#,
        r#"{"plugins":[{"id":"a","tier":"native","claim":["/{a}"]}]}"#,
        r#"{"plugins":[{"id":"a","tier":"native","actions":{"GET /x":1}}]}"#,
        r#"{"plugins":[{"id":"a","tier":"native"},{"id":"a","tier":"native"}]}"#,
        r#"{"plugins":[{"id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","tier":"native"}]}"#,
        r#"{"plugins":[{"id":"a","tier":"wasm","sha256":"abc"}]}"#,
        r#"{"plugins":[{"id":"a","tier":"native","sha256":"0000000000000000000000000000000000000000000000000000000000000000"}]}"#,
    ];
    for text in bad {
        assert!(Policy::parse(text).is_err(), "{text}");
    }
    let hash = "ab".repeat(32);
    let wasm = Policy::parse(&format!(
        r#"{{"plugins":[{{"id":"a","tier":"wasm","sha256":"{hash}"}}]}}"#
    ))
    .expect("a wasm entry names its module");
    assert_eq!(wasm.entries()[0].sha256.as_deref(), Some(hash.as_str()));
    assert!(
        Policy::parse(&format!(
            r#"{{"plugins":[{{"id":"a","tier":"wasm","sha256":"{}"}}]}}"#,
            hash.to_uppercase()
        ))
        .is_err(),
        "the hash is lowercase hex"
    );
    let lib = Policy::parse(&format!(
        r#"{{"plugins":[{{"id":"a","tier":"native","library":"/opt/a.so","sha256":"{hash}"}}]}}"#
    ))
    .expect("a native entry names its library and its hash");
    assert_eq!(lib.entries()[0].library.as_deref(), Some("/opt/a.so"));
    assert_eq!(lib.entries()[0].sha256.as_deref(), Some(hash.as_str()));
    for bad in [
        // A library is trusted by its hash alone, so one is required.
        r#"{"plugins":[{"id":"a","tier":"native","library":"/opt/a.so"}]}"#.to_owned(),
        // Only a native plugin is a library.
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"wasm","library":"/a.so","sha256":"{hash}"}}]}}"#
        ),
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"grpc","library":"/a.so","sha256":"{hash}"}}]}}"#
        ),
        format!(r#"{{"plugins":[{{"id":"a","tier":"grpc","sha256":"{hash}"}}]}}"#),
        format!(r#"{{"plugins":[{{"id":"a","tier":"native","library":"","sha256":"{hash}"}}]}}"#),
        format!(r#"{{"plugins":[{{"id":"a","tier":"native","library":3,"sha256":"{hash}"}}]}}"#),
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"native","library":"{}","sha256":"{hash}"}}]}}"#,
            "a".repeat(1025)
        ),
    ] {
        assert!(Policy::parse(&bad).is_err(), "{bad}");
    }
    // A gRPC plugin is a Unix socket and a deadline, and nothing else names a socket.
    let g = Policy::parse(
        r#"{"plugins":[{"id":"a","tier":"grpc","socket":"/run/a.sock","deadline_ms":250}]}"#,
    )
    .expect("a grpc entry names its socket and its deadline");
    assert_eq!(g.entries()[0].grpc.socket.as_deref(), Some("/run/a.sock"));
    assert_eq!(g.entries()[0].grpc.deadline_ms, Some(250));
    let bare =
        Policy::parse(r#"{"plugins":[{"id":"a","tier":"grpc","socket":"/s"}]}"#).expect("ok");
    assert_eq!(bare.entries()[0].grpc.deadline_ms, None);
    for bad in [
        r#"{"plugins":[{"id":"a","tier":"native","socket":"/s"}]}"#.to_owned(),
        r#"{"plugins":[{"id":"a","tier":"wasm","socket":"/s"}]}"#.to_owned(),
        r#"{"plugins":[{"id":"a","tier":"grpc","socket":""}]}"#.to_owned(),
        r#"{"plugins":[{"id":"a","tier":"grpc","socket":3}]}"#.to_owned(),
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"grpc","socket":"{}"}}]}}"#,
            "a".repeat(1025)
        ),
        r#"{"plugins":[{"id":"a","tier":"grpc","socket":"/s","deadline_ms":0}]}"#.to_owned(),
        r#"{"plugins":[{"id":"a","tier":"grpc","socket":"/s","deadline_ms":60001}]}"#.to_owned(),
        r#"{"plugins":[{"id":"a","tier":"grpc","socket":"/s","deadline_ms":"5"}]}"#.to_owned(),
        r#"{"plugins":[{"id":"a","tier":"wasm","deadline_ms":100}]}"#.to_owned(),
        r#"{"plugins":[{"id":"a","tier":"native","deadline_ms":0}]}"#.to_owned(),
    ] {
        assert!(Policy::parse(&bad).is_err(), "{bad}");
    }
    // A native library's calls have a deadline too.
    let native = Policy::parse(r#"{"plugins":[{"id":"a","tier":"native","deadline_ms":100}]}"#)
        .expect("a native entry may name a deadline");
    assert_eq!(native.entries()[0].grpc.deadline_ms, Some(100));
    for ok in [1, 60_000] {
        let text = format!(
            r#"{{"plugins":[{{"id":"a","tier":"grpc","socket":"/s","deadline_ms":{ok}}}]}}"#
        );
        assert!(Policy::parse(&text).is_ok(), "{ok}");
    }
    // A gRPC plugin on TCP names an IP address and port and its mutual TLS
    // files; a socket and an endpoint never come together, and only an
    // endpoint has tls.
    let tls = r#"{"ca":"/c.pem","cert":"/n.pem","key":"/n.key","server_name":"plugin.test"}"#;
    let tcp = Policy::parse(&format!(
        r#"{{"plugins":[{{"id":"a","tier":"grpc","endpoint":"10.0.0.7:7443","tls":{tls}}}]}}"#
    ))
    .expect("a grpc entry names its endpoint and tls");
    let keys = &tcp.entries()[0].grpc;
    assert_eq!(keys.endpoint, Some("10.0.0.7:7443".parse().expect("addr")));
    assert_eq!(
        keys.tls,
        Some(super::policy::TlsPaths {
            ca: "/c.pem".into(),
            cert: "/n.pem".into(),
            key: "/n.key".into(),
            server_name: "plugin.test".into(),
        })
    );
    assert_eq!(keys.socket, None);
    let ok_v6 = format!(
        r#"{{"plugins":[{{"id":"a","tier":"grpc","endpoint":"[::1]:7443","tls":{tls}}}]}}"#
    );
    assert!(Policy::parse(&ok_v6).is_ok());
    let long_name = format!(
        r#"{{"ca":"/c","cert":"/n","key":"/k","server_name":"{}"}}"#,
        "a".repeat(254)
    );
    let max_name = format!(
        r#"{{"ca":"/c","cert":"/n","key":"/k","server_name":"{}"}}"#,
        "a".repeat(253)
    );
    let tcp_with = |t: &str| {
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"grpc","endpoint":"10.0.0.7:7443","tls":{t}}}]}}"#
        )
    };
    assert!(
        Policy::parse(&tcp_with(&max_name)).is_ok(),
        "a name of 253 bytes is taken"
    );
    for bad in [
        // a host name: nothing is resolved
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"grpc","endpoint":"plugin.local:7443","tls":{tls}}}]}}"#
        ),
        format!(r#"{{"plugins":[{{"id":"a","tier":"grpc","endpoint":"10.0.0.7","tls":{tls}}}]}}"#),
        format!(r#"{{"plugins":[{{"id":"a","tier":"grpc","endpoint":7443,"tls":{tls}}}]}}"#),
        // no tls, or tls without an endpoint
        r#"{"plugins":[{"id":"a","tier":"grpc","endpoint":"10.0.0.7:7443"}]}"#.to_owned(),
        format!(r#"{{"plugins":[{{"id":"a","tier":"grpc","socket":"/s","tls":{tls}}}]}}"#),
        // both a socket and an endpoint
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"grpc","socket":"/s","endpoint":"10.0.0.7:7443","tls":{tls}}}]}}"#
        ),
        // another tier
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"native","endpoint":"10.0.0.7:7443","tls":{tls}}}]}}"#
        ),
        format!(r#"{{"plugins":[{{"id":"a","tier":"wasm","tls":{tls}}}]}}"#),
        // tls that is incomplete or not an object
        tcp_with(r#""/c.pem""#),
        tcp_with(r#"{"ca":"/c","cert":"/n","key":"/k"}"#),
        tcp_with(r#"{"ca":"/c","cert":"/n","server_name":"p"}"#),
        tcp_with(r#"{"cert":"/n","key":"/k","server_name":"p"}"#),
        tcp_with(r#"{"ca":"/c","key":"/k","server_name":"p"}"#),
        tcp_with(r#"{"ca":"","cert":"/n","key":"/k","server_name":"p"}"#),
        tcp_with(r#"{"ca":"/c","cert":"/n","key":"/k","server_name":""}"#),
        tcp_with(r#"{"ca":"/c","cert":"/n","key":"/k","server_name":"p","extra":1}"#),
        tcp_with(&long_name),
    ] {
        assert!(Policy::parse(&bad).is_err(), "{bad}");
    }
    // A library is trusted by a signature instead of a hash: a key and its
    // signature together, and not both ways at once.
    let key = "cd".repeat(32);
    let sig = "ef".repeat(64);
    let signed = Policy::parse(&format!(
        r#"{{"plugins":[{{"id":"a","tier":"native","library":"/opt/a.so","signer":"{key}","signature":"{sig}"}}]}}"#
    ))
    .expect("a native entry may be signed");
    assert_eq!(signed.entries()[0].signer.as_deref(), Some(key.as_str()));
    assert_eq!(signed.entries()[0].signature.as_deref(), Some(sig.as_str()));
    assert_eq!(signed.entries()[0].sha256, None);
    for bad in [
        // A key without its signature, and a signature without its key.
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"native","library":"/a.so","signer":"{key}"}}]}}"#
        ),
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"native","library":"/a.so","signature":"{sig}"}}]}}"#
        ),
        // Both ways at once.
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"native","library":"/a.so","sha256":"{hash}","signer":"{key}","signature":"{sig}"}}]}}"#
        ),
        // Not hex, not the right length, in capitals.
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"native","library":"/a.so","signer":"zz","signature":"{sig}"}}]}}"#
        ),
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"native","library":"/a.so","signer":"{key}","signature":"{}"}}]}}"#,
            "ef".repeat(63)
        ),
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"native","library":"/a.so","signer":"{}","signature":"{sig}"}}]}}"#,
            "CD".repeat(32)
        ),
        // Only a library is signed.
        format!(
            r#"{{"plugins":[{{"id":"a","tier":"wasm","signer":"{key}","signature":"{sig}"}}]}}"#
        ),
    ] {
        assert!(Policy::parse(&bad).is_err(), "{bad}");
    }
    let longest = Policy::parse(&format!(
        r#"{{"plugins":[{{"id":"a","tier":"native","library":"{}","sha256":"{hash}"}}]}}"#,
        "a".repeat(1024)
    ));
    assert!(longest.is_ok(), "a path of exactly the limit is read");
    let many: Vec<String> = (0..65)
        .map(|i| format!(r#"{{"id":"p{i}","tier":"native"}}"#))
        .collect();
    assert!(Policy::parse(&format!(r#"{{"plugins":[{}]}}"#, many.join(","))).is_err());
    assert!(Policy::parse(&format!(r#"{{"plugins":[{}]}}"#, many[..64].join(","))).is_ok());
}

#[test]
fn a_plugin_that_meets_every_rule_is_ready_with_its_routes() {
    let m = manifest("echo", &route("/_plugins/echo/{word}"), "");
    let r = load(ECHO, &[("echo", m)], &[]);
    let p = &r.plugins()[0];
    assert_eq!(*p.state(), State::Ready);
    assert_eq!(p.manifest().expect("manifest").routes().len(), 1);
    assert!(p.instance().is_some());
}

#[test]
fn each_refusal_names_its_reason_and_keeps_the_node_serving() {
    let ok = manifest("echo", &route("/_plugins/echo/x"), "");
    let cases: [Case; 7] = [
        (
            r#"{"plugins":[{"id":"echo","tier":"grpc"}]}"#,
            vec![],
            "this tier is not available",
        ),
        (ECHO, vec![], "no plugin is registered as `echo`"),
        (ECHO, vec![("echo", "{}".to_owned())], "manifest:"),
        (
            ECHO,
            vec![("echo", manifest("other", &route("/_plugins/other/x"), ""))],
            "the manifest's id is not the policy's",
        ),
        (
            ECHO,
            vec![(
                "echo",
                manifest("echo", &route("/_plugins/echo/x"), r#""identity""#),
            )],
            "asks for identity which the policy does not grant",
        ),
        (
            ECHO,
            vec![("echo", manifest("echo", &route("/_ltr/x"), ""))],
            "outside /_plugins/echo/ and not claimed",
        ),
        (
            r#"{"plugins":[{"id":"echo","tier":"wasm"}]}"#,
            vec![("echo", manifest("echo", &route("/_plugins/echo/x"), ""))],
            "is registered as a native plugin, and the policy says wasm",
        ),
    ];
    for (policy, items, want) in cases {
        let r = load(policy, &items, &[]);
        assert!(refusal(&r, 0).contains(want), "{want}: {}", refusal(&r, 0));
    }
    // The granted capability and the claimed prefix are accepted.
    let granted =
        r#"{"plugins":[{"id":"echo","tier":"native","grants":["identity"],"claim":["/_ltr"]}]}"#;
    let m = manifest("echo", &route("/_ltr/x"), r#""identity""#);
    assert_eq!(
        *load(granted, &[("echo", m)], &[]).plugins()[0].state(),
        State::Ready
    );
    // A claim is on whole segments: `/_ltrx` is not under `/_ltr`.
    let m = manifest("echo", &route("/_ltrx/x"), "");
    assert!(refusal(&load(granted, &[("echo", m)], &[]), 0).contains("not claimed"));
    let _ = ok;
}

#[test]
fn a_route_that_collides_is_refused_naming_both() {
    let policy = r#"{"plugins":[{"id":"pa","tier":"native","claim":["/_cat"]},{"id":"pb","tier":"native","claim":["/_cat"]}]}"#;
    let builtin = [Taken {
        method: Some("GET".to_owned()),
        pattern: "/_cat/{what}".to_owned(),
        holder: "the built-in".to_owned(),
    }];
    let a = manifest("pa", &route("/_cat/{other}"), "");
    let r = load(policy, &[("pa", a)], &builtin);
    let why = refusal(&r, 0);
    assert!(
        why.contains("GET /_cat/{other} collides with the built-in /_cat/{what}"),
        "{why}"
    );
    // Two plugins on one shape: the second is refused naming the first.
    let a = manifest("pa", &route("/_cat/x/{p}"), "");
    let b = manifest("pb", &route("/_cat/x/{q}"), "");
    let r = load(policy, &[("pa", a), ("pb", b)], &[]);
    assert_eq!(*r.plugins()[0].state(), State::Ready);
    assert!(
        refusal(&r, 1).contains("collides with plugin pa"),
        "{}",
        refusal(&r, 1)
    );
    // A refused plugin holds no route: the next may use its path.
    let bad = manifest("pa", &route("/_cat/x/{p}"), r#""identity""#);
    let b = manifest("pb", &route("/_cat/x/{q}"), "");
    let r = load(policy, &[("pa", bad), ("pb", b)], &[]);
    assert!(matches!(r.plugins()[0].state(), State::Refused(_)));
    assert_eq!(*r.plugins()[1].state(), State::Ready);
    // A different method is not a collision.
    let other = Taken {
        method: Some("POST".to_owned()),
        ..builtin[0].clone()
    };
    let a = manifest("pa", &route("/_cat/{x}"), "");
    assert_eq!(
        *load(policy, &[("pa", a)], &[other]).plugins()[0].state(),
        State::Ready
    );
}

#[test]
fn an_action_row_must_name_a_declared_route() {
    let m = manifest("echo", &route("/_plugins/echo/x"), "");
    let good = r#"{"plugins":[{"id":"echo","tier":"native","actions":{"GET /_plugins/echo/x":"indices:data/read/search"}}]}"#;
    assert_eq!(
        *load(good, &[("echo", m.clone())], &[]).plugins()[0].state(),
        State::Ready
    );
    let bad =
        r#"{"plugins":[{"id":"echo","tier":"native","actions":{"POST /_plugins/echo/x":"a"}}]}"#;
    assert!(refusal(&load(bad, &[("echo", m)], &[]), 0).contains("names no route"));
}
