//! What the security plugin's certificate APIs show of a certificate, each value printed as
//! stock's Java prints it
//! ([ADR 0145](../../../docs/adr/0145-certificate-info-reload-and-upgrade-check.md)): DNs as
//! `X500Principal.getName()`, subject alternative names as its `SanParser`, the serial in
//! decimal and dates as `Instant.toString()`.

use std::fmt::Write as _;

use x509_parser::prelude::{FromDer, GeneralName, X509Certificate};

/// One certificate as the APIs list it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertInfo {
    /// The subject DN, or `None` when it cannot be printed.
    pub subject_dn: Option<String>,
    /// The issuer DN, or `None` when it cannot be printed.
    pub issuer_dn: Option<String>,
    /// The subject alternative names, `""` when there are none.
    pub san: String,
    /// The serial number in decimal.
    pub serial_number: String,
    /// The first moment the certificate is valid.
    pub not_before: String,
    /// The last moment the certificate is valid.
    pub not_after: String,
    /// Whether the node holds this certificate's private key.
    pub has_private_key: bool,
}

/// The certificate `der` as the APIs list it, or `None` when it does not parse.
#[must_use]
pub fn describe(der: &[u8], has_private_key: bool) -> Option<CertInfo> {
    let (_, cert) = X509Certificate::from_der(der).ok()?;
    let validity = cert.validity();
    Some(CertInfo {
        subject_dn: crate::subject_dn::print(cert.subject()),
        issuer_dn: crate::subject_dn::print(cert.issuer()),
        san: san(&cert),
        // ALLOC: one serial a certificate, read on an administrator request or a load.
        serial_number: cert.tbs_certificate.serial.to_string(),
        not_before: instant(validity.not_before.timestamp()),
        not_after: instant(validity.not_after.timestamp()),
        has_private_key,
    })
}

/// The certificates the HTTP listener loaded, as the certificates API lists them: the client-CA
/// certificates first (no private key), then the key material's chain.
///
/// # Errors
///
/// A file that cannot be read or holds a certificate that does not parse.
pub(crate) fn of_files(
    cert: &std::path::Path,
    client_ca: Option<&std::path::Path>,
) -> Result<Vec<CertInfo>, String> {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    // ALLOC: one entry a certificate in the files the edge loaded, once at start.
    let mut out = Vec::new();
    let files = client_ca
        .map(|ca| (ca, false))
        .into_iter()
        .chain(std::iter::once((cert, true)));
    for (path, key) in files {
        for der in CertificateDer::pem_file_iter(path)
            // ALLOC: error text at start, once.
            .map_err(|e| format!("edge certificate {}: {e}", path.display()))?
        {
            // ALLOC: error text at start, once.
            let der = der.map_err(|e| format!("edge certificate {}: {e}", path.display()))?;
            out.push(describe(&der, key).ok_or_else(|| {
                // ALLOC: error text at start, once.
                format!("edge certificate {} does not parse", path.display())
            })?);
        }
    }
    Ok(out)
}

/// The subject alternative names as `SanParser` prints them: `[type, value]` pairs sorted by
/// type then value, in Java's list form, or `""` when there are none.
fn san(cert: &X509Certificate<'_>) -> String {
    let Ok(Some(ext)) = cert.subject_alternative_name() else {
        // ALLOC: an empty string, which does not allocate.
        return String::new();
    };
    // ALLOC: one entry a name, at most the certificate's extension.
    let mut names: Vec<(u8, String)> = Vec::new();
    for name in &ext.value.general_names {
        let entry = match name {
            // ALLOC: one field of one certificate, on an administrator request or a load.
            GeneralName::RFC822Name(s) => (1, (*s).to_owned()),
            // ALLOC: one field of one certificate, on an administrator request or a load.
            GeneralName::DNSName(s) => (2, (*s).to_owned()),
            // ALLOC: one field of one certificate, on an administrator request or a load.
            GeneralName::DirectoryName(n) => (4, n.to_string()),
            // ALLOC: one field of one certificate, on an administrator request or a load.
            GeneralName::URI(s) => (6, (*s).to_owned()),
            GeneralName::IPAddress(octets) => match ip(octets) {
                Some(text) => (7, text),
                None => continue,
            },
            GeneralName::RegisteredID(oid) => (8, oid.to_id_string()),
            // Stock prints these only as their encodings; they are left out here.
            GeneralName::OtherName(..)
            | GeneralName::X400Address(_)
            | GeneralName::EDIPartyName(_) => continue,
        };
        if !names.contains(&entry) {
            names.push(entry);
        }
    }
    if names.is_empty() {
        // ALLOC: one field of one certificate, on an administrator request or a load.
        return String::new();
    }
    names.sort();
    let mut out = String::from("[");
    for (i, (kind, value)) in names.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "[{kind}, {value}]");
    }
    out.push(']');
    out
}

/// An address as Java's `InetAddress.getHostAddress()` prints it: IPv4 dotted, IPv6 as eight
/// lowercase hex groups without leading zeros and without `::` compression.
fn ip(octets: &[u8]) -> Option<String> {
    match octets.len() {
        // ALLOC: one field of one certificate, on an administrator request or a load.
        4 => Some(format!(
            "{}.{}.{}.{}",
            octets[0], octets[1], octets[2], octets[3]
        )),
        16 => {
            let groups: Vec<String> = octets
                .chunks_exact(2)
                // ALLOC: one field of one certificate, on an administrator request or a load.
                .map(|p| format!("{:x}", u16::from_be_bytes([p[0], p[1]])))
                // ALLOC: one field of one certificate, on an administrator request or a load.
                .collect();
            Some(groups.join(":"))
        }
        _ => None,
    }
}

/// Seconds since the epoch as `Instant.toString()` prints a whole second:
/// `YYYY-MM-DDTHH:MM:SSZ`.
// ARITH: an X.509 time is between the years 0 and 9999, so every value below is within a few
// million and no step can overflow an i64.
#[allow(clippy::arithmetic_side_effects)]
fn instant(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    // ALLOC: one field of one certificate, on an administrator request or a load.
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
#[path = "cert_info_tests.rs"]
mod tests;
