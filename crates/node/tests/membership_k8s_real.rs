//! The Kubernetes membership provider against a real API server over TLS.
//!
//! Skipped unless `OSS_K8S_API`, `OSS_K8S_TOKEN_FILE` and `OSS_K8S_CA_FILE`
//! are set; `scripts/k8s-membership.sh` starts a k3s cluster and sets them.
//! Needs `kubectl` on the path. Prints the time from an EndpointSlice change
//! to the provider listing it, for a created slice, an added endpoint and a
//! removed endpoint, each after the provider has been quiet for a gap.
#![cfg(feature = "kubernetes")]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use oss_cluster::provider::MembershipProvider;
use oss_node::membership_k8s::{KubernetesProvider, Settings, Timing};

const NAMESPACE: &str = "default";
const SERVICE: &str = "oss";

fn kubectl(stdin: &str, args: &[&str]) {
    use std::io::Write;
    let mut child = Command::new("kubectl")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .expect("kubectl");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write");
    assert!(child.wait().expect("wait").success(), "kubectl {args:?}");
}

fn slice(addresses: &[&str]) -> String {
    let endpoints: Vec<String> = addresses
        .iter()
        .enumerate()
        .map(|(i, a)| {
            format!(
                r#"{{"addresses":["{a}"],"conditions":{{"ready":true}},"targetRef":{{"kind":"Pod","name":"n{i}","namespace":"{NAMESPACE}"}}}}"#
            )
        })
        .collect();
    format!(
        r#"{{"apiVersion":"discovery.k8s.io/v1","kind":"EndpointSlice","metadata":{{"name":"{SERVICE}-1","namespace":"{NAMESPACE}","labels":{{"kubernetes.io/service-name":"{SERVICE}"}}}},"addressType":"IPv4","ports":[{{"name":"transport","port":9300,"protocol":"TCP"}}],"endpoints":[{}]}}"#,
        endpoints.join(",")
    )
}

/// Lets the provider's one-list-a-second gap pass, so the next change meets
/// a quiet provider, as a join in a steady fleet does.
fn quiet() {
    std::thread::sleep(Duration::from_millis(1_500));
}

fn until_listed(provider: &KubernetesProvider, want: usize, limit: Duration) -> Duration {
    let begun = Instant::now();
    loop {
        let now = provider
            .start(&oss_cluster::provider::Candidate {
                node_id: None,
                address: String::new(),
            })
            .expect("list");
        if now.items.len() == want {
            return begun.elapsed();
        }
        assert!(
            begun.elapsed() < limit,
            "still {} not {want}",
            now.items.len()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_provider_sees_slice_changes_on_a_real_api_server() {
    let (Ok(api), Ok(token), Ok(ca)) = (
        std::env::var("OSS_K8S_API"),
        std::env::var("OSS_K8S_TOKEN_FILE"),
        std::env::var("OSS_K8S_CA_FILE"),
    ) else {
        eprintln!("skipped: no cluster (see scripts/k8s-membership.sh)");
        return;
    };
    let settings = Settings {
        api,
        namespace: NAMESPACE.to_owned(),
        service: SERVICE.to_owned(),
        token_file: token.into(),
        ca_file: Some(ca.into()),
        port_name: "transport".to_owned(),
        pod_is_node_id: true,
        label_selector: None,
    };
    let provider = KubernetesProvider::spawn(settings, Timing::production(Duration::from_secs(2)))
        .expect("spawn");
    let limit = Duration::from_secs(30);
    kubectl(
        "",
        &[
            "delete",
            "endpointslice",
            &format!("{SERVICE}-1"),
            "--ignore-not-found",
        ],
    );
    until_listed(&provider, 0, limit);

    let mut report = Vec::new();
    for _ in 0..5 {
        quiet();
        let t = Instant::now();
        kubectl(&slice(&["10.0.0.1"]), &["apply", "-f", "-"]);
        let applied = t.elapsed();
        report.push(("create", until_listed(&provider, 1, limit)));
        quiet();
        kubectl(&slice(&["10.0.0.1", "10.0.0.2"]), &["apply", "-f", "-"]);
        report.push(("add", until_listed(&provider, 2, limit)));
        quiet();
        kubectl(&slice(&["10.0.0.1"]), &["apply", "-f", "-"]);
        report.push(("remove", until_listed(&provider, 1, limit)));
        kubectl("", &["delete", "endpointslice", &format!("{SERVICE}-1")]);
        until_listed(&provider, 0, limit);
        eprintln!("kubectl apply took {applied:?}");
    }
    for (what, took) in &report {
        eprintln!("{what}: listed {took:?} after kubectl returned");
    }
    let worst = report.iter().map(|(_, d)| *d).max().expect("some");
    assert!(worst < Duration::from_secs(1), "worst {worst:?}");
}
