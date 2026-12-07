//! A node's edge certificates, asked of each node for the security plugin's
//! `GET _plugins/_security/api/certificates`
//! ([ADR 0145](../../../../docs/adr/0145-certificate-info-reload-and-upgrade-check.md)).
//! The call is this project's own: no Java node sends or answers it.

use crate::error::WireError;
use crate::stream::{Input, Output};

/// `internal:serverless/security/certs`.
pub const CERTS_ACTION: &str = "internal:serverless/security/certs";

/// The most bytes of one node's answer: some forty certificates, where a node holds a few.
pub const MAX_CERTS_BODY: usize = 16 * 1024;

/// Which certificates a call asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertType {
    /// Every type.
    All,
    /// The HTTP listener's.
    Http,
    /// The node transport's server side.
    Transport,
    /// The node transport's client side.
    TransportClient,
}

impl CertType {
    /// The type a `cert_type` parameter names, matched exactly as stock's registry matches its
    /// ids, or `None` for an unknown one.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "all" => Some(Self::All),
            "http" => Some(Self::Http),
            "transport" => Some(Self::Transport),
            "transport_client" => Some(Self::TransportClient),
            _ => None,
        }
    }

    /// The ids a call for this type answers, in the order stock's answer prints them.
    #[must_use]
    pub fn ids(self) -> &'static [&'static str] {
        match self {
            Self::All => &["http", "transport", "transport_client"],
            Self::Http => &["http"],
            Self::Transport => &["transport"],
            Self::TransportClient => &["transport_client"],
        }
    }

    fn code(self) -> u8 {
        match self {
            Self::All => 0,
            Self::Http => 1,
            Self::Transport => 2,
            Self::TransportClient => 3,
        }
    }

    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.byte(self.code())
    }

    /// Reads a request.
    ///
    /// # Errors
    ///
    /// A missing byte, or one that names no type.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a certificates request";
        match input.byte(WHAT)? {
            0 => Ok(Self::All),
            1 => Ok(Self::Http),
            2 => Ok(Self::Transport),
            3 => Ok(Self::TransportClient),
            _ => Err(WireError::malformed(WHAT, "an unknown certificate type")),
        }
    }
}

/// Writes one node's answer: its `certificates` object, as JSON.
///
/// # Errors
///
/// [`WireError::TooLarge`] past [`MAX_CERTS_BODY`] or the writer's limit.
pub fn write_answer(body: &str, out: &mut Output<'_>) -> Result<(), WireError> {
    if body.len() > MAX_CERTS_BODY {
        return Err(WireError::too_large(
            "a certificates answer",
            MAX_CERTS_BODY,
            body.len(),
        ));
    }
    out.string(body)
}

/// Reads one node's answer.
///
/// # Errors
///
/// As the read it makes, and an answer past [`MAX_CERTS_BODY`].
pub fn read_answer(input: &mut Input<'_>) -> Result<String, WireError> {
    const WHAT: &str = "a certificates answer";
    let body = input.string(WHAT)?;
    if body.len() > MAX_CERTS_BODY {
        return Err(WireError::too_large(WHAT, MAX_CERTS_BODY, body.len()));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(t: CertType) -> CertType {
        let mut buf = Vec::new();
        t.write(&mut Output::new(&mut buf, 16)).expect("write");
        assert_eq!(buf, [t.code()]);
        CertType::read(&mut Input::new(&buf)).expect("read")
    }

    // docs/specs/security-parity AC-62
    #[test]
    fn each_type_survives_the_wire_and_an_unknown_byte_is_refused() {
        for t in [
            CertType::All,
            CertType::Http,
            CertType::Transport,
            CertType::TransportClient,
        ] {
            assert_eq!(round_trip(t), t);
        }
        assert!(CertType::read(&mut Input::new(&[4])).is_err());
        assert!(CertType::read(&mut Input::new(&[])).is_err());
        assert_eq!(CertType::parse("http"), Some(CertType::Http));
        assert_eq!(CertType::parse("all"), Some(CertType::All));
        assert_eq!(CertType::parse("transport"), Some(CertType::Transport));
        assert_eq!(
            CertType::parse("transport_client"),
            Some(CertType::TransportClient)
        );
        assert_eq!(CertType::parse("HTTP"), None, "stock matches ids exactly");
        assert_eq!(CertType::parse("ssl"), None);
        assert_eq!(
            CertType::All.ids(),
            ["http", "transport", "transport_client"]
        );
        assert_eq!(CertType::Http.ids(), ["http"]);
        assert_eq!(CertType::Transport.ids(), ["transport"]);
        assert_eq!(CertType::TransportClient.ids(), ["transport_client"]);
    }

    // docs/specs/security-parity AC-62
    #[test]
    fn an_answer_is_bounded_both_ways() {
        assert_eq!(MAX_CERTS_BODY, 16_384);
        let mut buf = Vec::new();
        write_answer(r#"{"http":[]}"#, &mut Output::new(&mut buf, 1 << 20)).expect("write");
        assert_eq!(
            read_answer(&mut Input::new(&buf)).expect("read"),
            r#"{"http":[]}"#
        );
        let at_bound = "x".repeat(MAX_CERTS_BODY);
        let mut buf = Vec::new();
        write_answer(&at_bound, &mut Output::new(&mut buf, 1 << 20)).expect("at the bound");
        assert_eq!(
            read_answer(&mut Input::new(&buf)).expect("read").len(),
            MAX_CERTS_BODY
        );
        let past = "x".repeat(MAX_CERTS_BODY + 1);
        assert!(write_answer(&past, &mut Output::new(&mut Vec::new(), 1 << 20)).is_err());
        let mut buf = Vec::new();
        Output::new(&mut buf, 1 << 20).string(&past).expect("raw");
        assert!(read_answer(&mut Input::new(&buf)).is_err());
    }
}
