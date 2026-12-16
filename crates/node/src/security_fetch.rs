//! The bounded GET the node makes to an identity provider
//! ([ADR 0093](../../../docs/adr/0093-oidc-keys-come-from-a-background-fetch-never-the-request-path.md)).
//!
//! The address is the operator's, so private ranges are allowed. `https` is
//! required, or `http` to a loopback host. No redirect is followed, the whole
//! exchange has a deadline, and no more than [`MAX_BODY`] bytes are read.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use ureq::config::Config;
use ureq::http::Uri;

/// The most bytes read from one answer.
pub const MAX_BODY: u64 = 256 * 1024;
/// The deadline for one request.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// Gets a URL's body, or says why not; replaced in tests.
pub type Fetch = Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;

/// Whether `url` may be fetched: `https`, or `http` to a loopback host.
#[must_use]
pub fn allowed(url: &str) -> bool {
    let Ok(uri) = url.parse::<Uri>() else {
        return false;
    };
    match uri.scheme_str() {
        Some("https") => uri.host().is_some(),
        Some("http") => uri.host().is_some_and(|h| {
            let h = h.trim_matches(['[', ']']);
            h.eq_ignore_ascii_case("localhost")
                || h.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        }),
        _ => false,
    }
}

/// The real fetcher: one agent, no redirects, no proxy, no idle connections.
#[must_use]
pub fn http_fetch() -> Fetch {
    http_fetch_limited(MAX_BODY)
}

/// [`http_fetch`] reading at most `limit` bytes of an answer.
#[must_use]
pub fn http_fetch_limited(limit: u64) -> Fetch {
    fetch_with(ureq::Agent::new_with_config(config()), limit)
}

/// [`http_fetch_limited`] that reaches only public addresses unless `private_ok`: the check
/// runs in the connection's own name lookup, as the audit webhook's does. For an address a
/// cluster setting names.
#[must_use]
pub fn guarded_fetch(limit: u64, private_ok: bool) -> Fetch {
    let agent = ureq::Agent::with_parts(
        config(),
        ureq::unversioned::transport::DefaultConnector::default(),
        crate::security_audit::webhook::Guarded { private_ok },
    );
    fetch_with(agent, limit)
}

fn config() -> Config {
    Config::builder()
        .max_redirects(0)
        .proxy(None)
        .max_idle_connections(0)
        .timeout_global(Some(TIMEOUT))
        .build()
}

fn fetch_with(agent: ureq::Agent, limit: u64) -> Fetch {
    Arc::new(move |url| {
        if !allowed(url) {
            return Err("the address must be https, or http to a loopback host".to_owned());
        }
        let mut response = agent.get(url).call().map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(format!("the provider answered {}", response.status()));
        }
        response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|e| e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Answers the next request on a loopback port with `reply`.
    fn once(reply: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
        let url = format!("http://{}/doc", listener.local_addr().expect("addr"));
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(&reply);
            }
        });
        url
    }

    fn answer(status: &str, extra: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    // docs/specs/security-complete AC-30
    #[test]
    fn the_fetch_is_https_or_loopback_only() {
        for ok in [
            "https://idp.example/d",
            "http://127.0.0.1:8080/d",
            "http://localhost/d",
            "http://[::1]:8080/d",
        ] {
            assert!(allowed(ok), "{ok}");
        }
        for bad in [
            "http://idp.example/d",
            "http://10.0.0.1/d",
            "ftp://idp.example/d",
            "file:///etc/passwd",
            "idp.example/d",
            "https://",
            "",
        ] {
            assert!(!allowed(bad), "{bad}");
        }
        let fetch = http_fetch();
        assert!(fetch("http://idp.example/d").is_err());
    }

    #[test]
    fn a_loopback_answer_is_read() {
        let url = once(answer("200 OK", "", b"{\"ok\":true}"));
        assert_eq!(http_fetch()(&url).expect("fetched"), b"{\"ok\":true}");
    }

    // docs/specs/security-complete AC-30
    #[test]
    fn an_answer_over_the_bound_is_refused() {
        let body = vec![b'x'; usize::try_from(MAX_BODY).expect("fits") + 1];
        let url = once(answer("200 OK", "", &body));
        assert!(http_fetch()(&url).is_err());
        let exact = vec![b'x'; usize::try_from(MAX_BODY).expect("fits")];
        let url = once(answer("200 OK", "", &exact));
        assert_eq!(http_fetch()(&url).expect("at the bound").len(), exact.len());
    }

    #[test]
    fn a_limited_fetcher_reads_up_to_its_own_bound() {
        let url = once(answer("200 OK", "", b"12345"));
        assert!(http_fetch_limited(4)(&url).is_err());
        let url = once(answer("200 OK", "", b"1234"));
        assert_eq!(http_fetch_limited(4)(&url).expect("at the bound"), b"1234");
    }

    // docs/specs/security-complete AC-30
    #[test]
    fn a_redirect_and_an_error_status_are_refused() {
        let url = once(answer(
            "302 Found",
            "location: http://127.0.0.1:9/x\r\n",
            b"moved",
        ));
        assert!(http_fetch()(&url).is_err());
        let url = once(answer("500 Internal Server Error", "", b"no"));
        assert!(http_fetch()(&url).is_err());
    }

    // docs/specs/security-parity AC-59
    #[test]
    fn a_guarded_fetch_reaches_loopback_only_when_allowed() {
        let url = once(answer("200 OK", "", b"<md/>"));
        let refused = guarded_fetch(MAX_BODY, false)(&url).unwrap_err();
        assert!(!refused.is_empty());
        let url = once(answer("200 OK", "", b"<md/>"));
        assert_eq!(guarded_fetch(MAX_BODY, true)(&url).unwrap(), b"<md/>");
    }
}
