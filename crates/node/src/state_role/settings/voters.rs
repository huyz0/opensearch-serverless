//! The voter and seed lists of `serverless.state.voters` and
//! `serverless.state.join`: `id=node_id`, or `id=node_id@host:port` for a
//! member that must be reachable without a live lease.

use oss_state::NodeId;

/// The voters of `text` (`id=node_id,...`).
///
/// # Errors
/// A pair that does not parse, a repeated id or node, an id of 0, or a
/// count other than 1, 3 or 5.
pub fn parse_voters(text: &str) -> Result<Vec<(NodeId, String)>, String> {
    let out = parse_pairs(text)?;
    if ![1, 3, 5].contains(&out.len()) {
        return Err(format!("{} voters; the group needs 1, 3 or 5", out.len()));
    }
    Ok(out)
}

/// The members of `text` (`id=node_id,...`) a joiner is pointed at: one to
/// seven.
///
/// # Errors
/// A pair that does not parse, a repeat, an id of 0, or a count outside 1
/// to 7.
pub fn parse_seeds(text: &str) -> Result<Vec<(NodeId, String)>, String> {
    let out = parse_pairs(text)?;
    if !(1..=7).contains(&out.len()) {
        return Err(format!("{} seeds; 1 to 7 are allowed", out.len()));
    }
    Ok(out)
}

/// The listed addresses of `text`'s members, `(node id, host:port)`, for
/// those that give one.
///
/// # Errors
/// As [`parse_seeds`], and an address that is not `host:port`.
pub fn parse_addresses(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for pair in pairs(text) {
        let Some((_, member)) = pair.split_once('=') else {
            continue;
        };
        if let (node, Some(address)) = split_address(member)? {
            // ALLOC: one entry a listed member, at most seven.
            out.push((node.to_owned(), address.to_owned()));
        }
    }
    Ok(out)
}

fn pairs(text: &str) -> impl Iterator<Item = &str> {
    text.split(',').map(str::trim).filter(|p| !p.is_empty())
}

/// A member's node id and, after `@`, its `host:port`.
fn split_address(member: &str) -> Result<(&str, Option<&str>), String> {
    let Some((node, address)) = member.trim().split_once('@') else {
        return Ok((member.trim(), None));
    };
    let fine = address
        .rsplit_once(':')
        .is_some_and(|(host, port)| port.parse::<u16>().is_ok_and(|p| p > 0) && host_fine(host));
    if !fine {
        return Err(format!("[{member}] needs an address host:port after '@'"));
    }
    Ok((node.trim(), Some(address)))
}

/// A DNS name, an IPv4 address, or an IPv6 address in brackets.
fn host_fine(host: &str) -> bool {
    if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return inner.parse::<std::net::Ipv6Addr>().is_ok();
    }
    !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
}

fn parse_pairs(text: &str) -> Result<Vec<(NodeId, String)>, String> {
    let mut out: Vec<(NodeId, String)> = Vec::new();
    for pair in pairs(text) {
        let (id, member) = pair
            .split_once('=')
            .ok_or_else(|| format!("[{pair}] is not id=node_id"))?;
        let (node, _) = split_address(member)?;
        let id: NodeId = id
            .trim()
            .parse()
            .map_err(|_| format!("[{id}] is not a number"))?;
        if id == 0 || node.is_empty() || node.contains(['/', '@']) {
            return Err(format!(
                "[{pair}] needs a non-zero id and a node id without '/' or '@'"
            ));
        }
        if out.iter().any(|(i, n)| *i == id || n == node) {
            return Err(format!("[{pair}] repeats a voter"));
        }
        // ALLOC: one entry a voter, once at start.
        out.push((id, node.to_owned()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{parse_addresses, parse_voters};

    #[test]
    fn a_voter_may_give_its_address_and_a_bad_one_is_refused() {
        let text = "1=a@a.internal:9300, 2=b,3=c@10.0.0.3:9300";
        assert_eq!(
            parse_voters(text).unwrap(),
            [
                (1, "a".to_owned()),
                (2, "b".to_owned()),
                (3, "c".to_owned())
            ]
        );
        assert_eq!(
            parse_addresses(text).unwrap(),
            [
                ("a".to_owned(), "a.internal:9300".to_owned()),
                ("c".to_owned(), "10.0.0.3:9300".to_owned())
            ]
        );
        assert_eq!(
            parse_addresses("1=a@[::1]:9300").unwrap(),
            [("a".to_owned(), "[::1]:9300".to_owned())]
        );
        for bad in [
            "1=a@,2=b,3=c",
            "1=a@host,2=b,3=c",
            "1=a@:9300,2=b,3=c",
            "1=a@h:0,2=b,3=c",
            "1=a@x@h:9300,2=b,3=c",
            "1=a@::1:9300,2=b,3=c",
            "1=a@h st:9300,2=b,3=c",
        ] {
            assert!(parse_voters(bad).is_err(), "{bad}");
            assert!(parse_addresses(bad).is_err(), "{bad}");
        }
    }
}
