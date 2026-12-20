//! Tests for the node selector path split and how addresses and roles are drawn.

use super::roles::abbreviations;
use super::*;

#[test]
fn one_segment_is_metrics_only_when_every_name_is_one() {
    let (n, m) = split("/_nodes/http", Some("http"), None).expect("ok");
    assert_eq!((n, m), (None, Some(vec!["http".to_owned()])));
    let (n, m) = split("/_nodes/n1", Some("n1,http"), None).expect("ok");
    assert_eq!(n, Some(vec!["n1".to_owned(), "http".to_owned()]));
    assert_eq!(m, None);
    let (n, m) = split("/_nodes/_all", Some("_all"), None).expect("ok");
    assert_eq!((n, m), (None, None));
    assert!(split("/_nodes/n1/nope", Some("n1"), Some("nope")).is_err());
}

#[test]
fn addresses_and_roles_are_drawn_as_stock_draws_them() {
    assert_eq!(host_of("10.0.0.1:9300"), "10.0.0.1");
    assert_eq!(host_of("[::1]:9300"), "::1");
    assert_eq!(host_of("nohost"), "nohost");
    let any: SocketAddr = "0.0.0.0:9200".parse().expect("addr");
    assert_eq!(publish_address(any, "10.0.0.1"), "10.0.0.1:9200");
    let one: SocketAddr = "10.0.0.2:9200".parse().expect("addr");
    assert_eq!(publish_address(one, "10.0.0.1"), "10.0.0.2:9200");
    assert_eq!(publish_address(any, ""), "0.0.0.0:9200");
    let roles = ["ingest", "search", "other"].map(str::to_owned);
    assert_eq!(abbreviations(&roles), "is-");
    assert_eq!(abbreviations(&[]), "-");
    let all = [
        "cluster_manager",
        "data",
        "remote_cluster_client",
        "warm",
        "ml",
    ];
    assert_eq!(abbreviations(&all.map(str::to_owned)), "mdrwl");
}
