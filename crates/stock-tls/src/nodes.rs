//! The plugin's answer to "is this peer a node of the cluster": its principal matches
//! `plugins.security.nodes_dn`, or its certificate carries the node OID in a subject
//! alternative name (`DefaultInterClusterRequestEvaluator`). A peer that is not one is refused
//! for every request, and every request carrying a header the plugin reserves for its own
//! transient values is refused, as `SecurityRequestHandler` and `SecuritySSLRequestHandler`
//! refuse them.

use oss_transport::exception::{ExceptionKind, RemoteException};
use regex::Regex;
use x509_parser::prelude::{FromDer, GeneralName, X509Certificate};

/// `OpenSearchException`'s id in the exception registry.
const OPENSEARCH_EXCEPTION: i32 = 68;

/// The prefix of the headers a peer may never send (`SecuritySSLRequestHandler`).
const RESERVED_HEADERS: &str = "_opendistro_security_ssl_";

/// `ExceptionUtils.createBadHeaderException`, with Linux's line separator.
const BAD_HEADER: &str = "Illegal parameter in http or transport request found.\n\
This means that one node is trying to connect to another with \n\
a non-node certificate (no OID or security.nodes_dn incorrect configured) or that someone \n\
is spoofing requests. Check your TLS certificate setup as described here: \
See https://opendistro.github.io/for-elasticsearch-docs/docs/troubleshoot/tls/";

/// One `nodes_dn` entry, as `WildcardMatcher.from(pattern).ignoreCase()` reads it.
#[derive(Debug)]
enum Pattern {
    Any,
    Exact(String),
    Glob(Vec<char>),
    Regex(Regex),
}

/// The `plugins.security.nodes_dn` list.
#[derive(Debug, Default)]
pub struct NodeNames {
    patterns: Vec<Pattern>,
}

impl NodeNames {
    /// Reads the list; blank entries match nothing, as the plugin's do.
    ///
    /// # Errors
    ///
    /// A `/regex/` entry this build cannot compile, named.
    pub fn new(list: &[String]) -> Result<Self, String> {
        // ALLOC: one pattern per configured node name, once at start.
        let mut patterns = Vec::with_capacity(list.len());
        for entry in list {
            if entry.trim().is_empty() {
                continue;
            }
            patterns.push(if entry == "*" {
                Pattern::Any
            } else if entry.len() > 1 && entry.starts_with('/') && entry.ends_with('/') {
                let inner = &entry[1..entry.len().saturating_sub(1)];
                // ALLOC: one compiled pattern, once at start.
                let regex = Regex::new(&format!("(?i)^(?:{inner})$"))
                    .map_err(|e| format!("plugins.security.nodes_dn entry [{entry}]: {e}"))?;
                Pattern::Regex(regex)
            } else if entry.contains(['*', '?']) {
                // ALLOC: one pattern, once at start.
                Pattern::Glob(entry.to_lowercase().chars().collect())
            } else {
                // ALLOC: one pattern, once at start.
                Pattern::Exact(entry.to_lowercase())
            });
        }
        Ok(Self { patterns })
    }

    /// Whether `principal`, or `principal` without its spaces, names a node.
    #[must_use]
    pub fn matches(&self, principal: &str) -> bool {
        if principal.is_empty() {
            return false;
        }
        // ALLOC: the principal lowered and without spaces, once per channel.
        let lower = principal.to_lowercase();
        let squeezed = lower.replace(' ', "");
        self.patterns.iter().any(|p| {
            p.matches(principal, &lower) || p.matches(&principal.replace(' ', ""), &squeezed)
        })
    }
}

impl Pattern {
    fn matches(&self, raw: &str, lower: &str) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(p) => p == lower,
            Self::Regex(r) => r.is_match(raw),
            Self::Glob(p) => {
                // ALLOC: the candidate's characters, once per channel and pattern.
                let text: Vec<char> = lower.chars().collect();
                glob(p, &text)
            }
        }
    }
}

/// `WildcardMatcher.SimpleMatcher.test`: `*` any run, `?` any one character.
fn glob(pattern: &[char], text: &[char]) -> bool {
    let (mut i, mut j) = (0usize, 0usize);
    let (mut text_backup, mut wild_backup) = (None::<usize>, None::<usize>);
    while i < text.len() {
        if pattern.get(j) == Some(&'*') {
            text_backup = Some(i);
            j = j.saturating_add(1);
            wild_backup = Some(j);
        } else if pattern
            .get(j)
            .is_some_and(|c| *c == '?' || Some(c) == text.get(i))
        {
            i = i.saturating_add(1);
            j = j.saturating_add(1);
        } else {
            let (Some(t), Some(w)) = (text_backup, wild_backup) else {
                return false;
            };
            i = t.saturating_add(1);
            text_backup = Some(i);
            j = w;
        }
    }
    pattern.iter().skip(j).all(|c| *c == '*')
}

/// Whether the certificate `der` names the node OID `oid` in a registered-ID alternative
/// name. The plugin joins every such name as `8::<oid>` and looks for `8::` and its setting
/// anywhere in the result, so an OID the setting is a prefix of matches too.
#[must_use]
pub fn carries_oid(der: &[u8], oid: &str) -> bool {
    let Ok((_, cert)) = X509Certificate::from_der(der) else {
        return false;
    };
    let Ok(Some(san)) = cert.subject_alternative_name() else {
        return false;
    };
    // ALLOC: the certificate's registered IDs, once per channel.
    let mut joined = String::new();
    for name in &san.value.general_names {
        if let GeneralName::RegisteredID(id) = name {
            joined.push_str("8::");
            joined.push_str(&id.to_id_string());
        }
    }
    // ALLOC: the needle, once per channel.
    joined.contains(&format!("8::{oid}"))
}

/// The check of each request read on one accepted channel.
#[derive(Debug)]
pub struct NodeCheck {
    /// The peer's principal, as the plugin prints it.
    pub principal: Option<String>,
    /// Whether the peer is a node of the cluster.
    pub node: bool,
}

impl oss_transport::secure::Authorize for NodeCheck {
    fn check(&self, action: &str, headers: &[(String, String)]) -> Result<(), RemoteException> {
        // `SSLRequestHelper.containsBadHeader`: the key trimmed and lower-cased.
        if headers
            .iter()
            .any(|(k, _)| k.trim().to_ascii_lowercase().starts_with(RESERVED_HEADERS))
        {
            return Err(refusal(BAD_HEADER));
        }
        if self.node {
            return Ok(());
        }
        // `SecurityRequestHandler` refuses an internal or shard request from a peer that is
        // no node before it looks at the principal.
        if action != "internal:transport/handshake"
            && (action.starts_with("internal:") || action.contains('['))
        {
            return Err(RemoteException::security(
                "Internal or shard requests not allowed from a non-server node for transport type transport",
                "INTERNAL_SERVER_ERROR",
            ));
        }
        let principal = self.principal.as_deref().unwrap_or_default();
        // ALLOC: one message per refused request.
        Err(refusal(&format!(
            "Node presenting certificate with SSL Principal {{{principal}}} could not securely \
             connect to the cluster. Please ensure the principal is correct and present in the \
             nodes_dn list."
        )))
    }
}

fn refusal(message: &str) -> RemoteException {
    RemoteException {
        kind: Some(ExceptionKind::OpenSearch(OPENSEARCH_EXCEPTION)),
        // ALLOC: one message per refused request.
        message: Some(message.to_owned()),
        complete: true,
        ..RemoteException::default()
    }
}

#[cfg(test)]
#[path = "nodes_tests.rs"]
mod tests;
