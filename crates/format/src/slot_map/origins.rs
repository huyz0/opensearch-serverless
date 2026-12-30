//! The origin each cluster's route nodes answer at, the value of
//! [`super::ORIGINS_KEY`]: `<id>=<origin>` pairs separated by `,`.

use super::check_cluster_id;

/// The most clusters one endpoint fronts: pairs in [`Origins`], and
/// clusters a [`super::SlotMap`] names.
pub const MAX_CLUSTERS: usize = 64;

/// Parsed cluster origins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Origins {
    pairs: Vec<(String, String)>,
}

impl Origins {
    /// `text` read as origins.
    ///
    /// # Errors
    ///
    /// The first rule `text` breaks, in words.
    pub fn parse(text: &str) -> Result<Self, String> {
        // ALLOC: one pair an entry, at most MAX_CLUSTERS.
        let mut pairs: Vec<(String, String)> = Vec::new();
        for part in text.split(',') {
            if pairs.len() == MAX_CLUSTERS {
                // ALLOC: error path; the refusal's words.
                return Err(format!("at most {MAX_CLUSTERS} cluster origins"));
            }
            let (id, origin) = part
                .split_once('=')
                // ALLOC: error path; the refusal's words.
                .ok_or_else(|| format!("[{part}] must read <cluster id>=<origin>"))?;
            check_cluster_id(id)?;
            check_origin(origin)?;
            if pairs.iter().any(|(seen, _)| seen == id) {
                // ALLOC: error path; the refusal's words.
                return Err(format!("cluster [{id}] is given two origins"));
            }
            // ALLOC: one copy of a value read, bounded by the setting.
            pairs.push((id.to_owned(), origin.to_owned()));
        }
        Ok(Self { pairs })
    }

    /// The clusters given an origin, in the order the value names them.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.pairs.iter().map(|(id, _)| id.as_str())
    }

    /// The origin of cluster `id`.
    pub fn get(&self, id: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(seen, _)| seen == id)
            .map(|(_, origin)| origin.as_str())
    }
}

/// Checks that `text` is `http` or `https`, a host and a port, and nothing
/// else.
fn check_origin(text: &str) -> Result<(), String> {
    let authority = text
        .strip_prefix("http://")
        .or_else(|| text.strip_prefix("https://"))
        // ALLOC: error path; the refusal's words.
        .ok_or_else(|| format!("[{text}] is not an http or https origin"))?;
    let bad = |c: char| matches!(c, '/' | '@' | '?' | '#') || c.is_whitespace() || c.is_control();
    let port_ok = |p: &str| {
        !p.is_empty()
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u16>().is_ok_and(|n| n > 0)
    };
    // A host is a name or an IPv4 address, or an IPv6 address in brackets.
    let host_ok = |h: &str| {
        let inner = h.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
        match inner {
            Some(v6) => v6.parse::<std::net::Ipv6Addr>().is_ok(),
            None => !h.is_empty() && !h.contains([':', '[', ']']),
        }
    };
    match authority.rsplit_once(':') {
        Some((host, port)) if host_ok(host) && !authority.contains(bad) && port_ok(port) => Ok(()),
        // ALLOC: error path; the refusal's words.
        _ => Err(format!(
            "[{text}] must be scheme, host and port only: no path, user or query"
        )),
    }
}
