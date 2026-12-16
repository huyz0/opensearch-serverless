//! Stock's address settings, as the listen addresses this node reads.

/// A listen address from stock's `host` and `port` settings, or `None` when
/// neither is set.
///
/// `host` is an address literal or `_local_` (loopback); a `port` range
/// (`9200-9300`) uses its first port. An unset half is the default's.
///
/// # Errors
///
/// A host that is not a literal or `_local_`, or a port that is not a number.
pub fn listen(
    host: Option<&str>,
    port: Option<&str>,
    default: &str,
) -> Result<Option<String>, String> {
    if host.is_none() && port.is_none() {
        return Ok(None);
    }
    let (default_host, default_port) = default
        .rsplit_once(':')
        .ok_or_else(|| format!("the default [{default}] is not host:port"))?;
    let host = match host {
        None => default_host.trim_matches(['[', ']']).to_owned(),
        Some("_local_") => "127.0.0.1".to_owned(),
        Some(literal) => literal
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.to_string())
            .map_err(|_| format!("[{literal}] is not an address literal or _local_"))?,
    };
    let port = match port {
        None => default_port.to_owned(),
        Some(range) => {
            let first = range.split('-').next().unwrap_or(range).trim();
            first
                .parse::<u16>()
                .map_err(|_| format!("[{range}] is not a port or a port range"))?
                .to_string()
        }
    };
    Ok(Some(if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neither_half_set_leaves_the_default_to_the_config() {
        assert_eq!(listen(None, None, "127.0.0.1:9200").unwrap(), None);
    }

    #[test]
    fn an_unset_half_takes_the_defaults() {
        assert_eq!(
            listen(None, Some("9201"), "127.0.0.1:9200")
                .unwrap()
                .as_deref(),
            Some("127.0.0.1:9201")
        );
        assert_eq!(
            listen(Some("0.0.0.0"), None, "127.0.0.1:9200")
                .unwrap()
                .as_deref(),
            Some("0.0.0.0:9200")
        );
    }

    #[test]
    fn local_is_loopback_a_range_is_its_first_port_and_v6_is_bracketed() {
        assert_eq!(
            listen(Some("_local_"), Some("9200-9300"), "0.0.0.0:1")
                .unwrap()
                .as_deref(),
            Some("127.0.0.1:9200")
        );
        assert_eq!(
            listen(Some("::1"), Some("9300"), "0.0.0.0:1")
                .unwrap()
                .as_deref(),
            Some("[::1]:9300")
        );
    }

    #[test]
    fn what_cannot_be_an_address_is_refused() {
        assert!(listen(Some("_site_"), None, "127.0.0.1:9200").is_err());
        assert!(listen(Some("example.com"), None, "127.0.0.1:9200").is_err());
        assert!(listen(None, Some("http"), "127.0.0.1:9200").is_err());
        assert!(listen(None, Some("70000"), "127.0.0.1:9200").is_err());
    }
}
