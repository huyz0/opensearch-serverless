//! `discovery.seed_hosts` (`OSS_DISCOVERY_SEED_HOSTS`, the stock key): the
//! seed addresses a node with the `seeds` provider asks for its first fleet
//! view, a bootstrap value read before any setting can be. Read only with
//! that provider: a stock file that names seeds for another provider starts.

/// The most seed addresses a node takes.
pub const MAX_SEEDS: usize = 64;

/// The port a seed without one is asked on: the stock transport port.
pub const DEFAULT_PORT: u16 = 9300;

/// The longest host name a seed may give (a DNS name's limit).
const MAX_HOST: usize = 253;

/// Reads `text`, a comma-separated list of `host`, `host:port` or
/// `[ipv6]:port`, into `host:port` entries; empty entries are skipped.
///
/// # Errors
///
/// A message naming the entry that is not an address, or a list past
/// [`MAX_SEEDS`].
pub fn parse(text: &str) -> Result<Vec<String>, String> {
    // ALLOC: one entry a seed, at most MAX_SEEDS (refused past it).
    let mut out = Vec::new();
    for entry in text.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        if out.len() == MAX_SEEDS {
            return Err(format!(
                "discovery.seed_hosts lists more than {MAX_SEEDS} seeds"
            ));
        }
        out.push(one(entry).ok_or_else(|| {
            format!("discovery.seed_hosts entry [{entry}] is not host, host:port or [ipv6]:port")
        })?);
    }
    Ok(out)
}

/// One entry as `host:port`, or `None` when it is not one.
fn one(entry: &str) -> Option<String> {
    let (host, port) = if let Some(rest) = entry.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        host.parse::<std::net::Ipv6Addr>().ok()?;
        let port = match after {
            "" => DEFAULT_PORT,
            p => port(p.strip_prefix(':')?)?,
        };
        // ALLOC: one entry, at start.
        (format!("[{host}]"), port)
    } else {
        let (host, port) = match entry.rsplit_once(':') {
            Some((host, ports)) => (host, port(ports)?),
            None => (entry, DEFAULT_PORT),
        };
        let fine = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_';
        if host.is_empty() || host.len() > MAX_HOST || !host.bytes().all(fine) {
            return None;
        }
        // ALLOC: one entry, at start.
        (host.to_owned(), port)
    };
    (port != 0).then(|| format!("{host}:{port}"))
}

/// A port, or the first of a range `low-high` as stock writes one (stock
/// probes each port of a range; a seed here is asked on the first).
fn port(text: &str) -> Option<u16> {
    match text.split_once('-') {
        Some((low, high)) => {
            let low: u16 = low.parse().ok()?;
            (high.parse::<u16>().ok()? >= low).then_some(low)
        }
        None => text.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_read_with_the_default_port_and_bad_entries_refused() {
        assert_eq!(
            parse(" a.example , b:9400,,10.0.0.3:9301, [::1]:9302, [fe80::1], c:9300-9305, [::2]:9310-9310").unwrap(),
            [
                "a.example:9300",
                "b:9400",
                "10.0.0.3:9301",
                "[::1]:9302",
                "[fe80::1]:9300",
                "c:9300",
                "[::2]:9310"
            ]
        );
        assert_eq!(parse("").unwrap(), Vec::<String>::new());
        for bad in [
            "a:0",
            "a:70000",
            "a:x",
            "a:9305-9300",
            "a:9300-",
            "a:-9300",
            ":9300",
            "[::1",
            "[zz]:9300",
            "[::1]9300",
            "a/b",
            "a b",
            "http://a",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let many = vec!["h"; MAX_SEEDS].join(",");
        assert_eq!(parse(&many).unwrap().len(), MAX_SEEDS);
        assert!(parse(&format!("{many},h")).is_err());
        assert!(parse(&"a".repeat(MAX_HOST)).is_ok());
        assert!(parse(&"a".repeat(MAX_HOST + 1)).is_err());
    }
}
