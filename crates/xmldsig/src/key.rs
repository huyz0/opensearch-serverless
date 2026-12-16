//! Verification keys, taken from X.509 certificates, and the signature algorithms the profile
//! accepts. HMAC is never accepted, and an algorithm checks only a key of its own type.

use ring::signature::{self, UnparsedPublicKey, VerificationAlgorithm};
use x509_parser::prelude::{FromDer, X509Certificate};

use crate::Error;

/// A signature algorithm of the profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    /// `rsa-sha256`.
    RsaSha256,
    /// `rsa-sha512`.
    RsaSha512,
    /// `ecdsa-sha256`, P-256.
    EcdsaSha256,
    /// `ecdsa-sha384`, P-384.
    EcdsaSha384,
}

impl Algorithm {
    /// The algorithm a `SignatureMethod` URI names.
    ///
    /// # Errors
    ///
    /// Any other URI, HMAC and SHA-1 included.
    pub fn from_uri(uri: &str) -> Result<Self, Error> {
        match uri {
            "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256" => Ok(Self::RsaSha256),
            "http://www.w3.org/2001/04/xmldsig-more#rsa-sha512" => Ok(Self::RsaSha512),
            "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256" => Ok(Self::EcdsaSha256),
            "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha384" => Ok(Self::EcdsaSha384),
            _ => Err(Error::Refused("a signature method outside the profile")),
        }
    }
}

/// A public key that may verify signatures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublicKey {
    /// An RSA key: the PKCS#1 `RSAPublicKey`.
    Rsa(Vec<u8>),
    /// A P-256 key: the uncompressed point.
    P256(Vec<u8>),
    /// A P-384 key: the uncompressed point.
    P384(Vec<u8>),
}

const RSA: &str = "1.2.840.113549.1.1.1";
const EC: &str = "1.2.840.10045.2.1";
const P256: &str = "1.2.840.10045.3.1.7";
const P384: &str = "1.3.132.0.34";

impl PublicKey {
    /// The key of the DER certificate `der`.
    ///
    /// # Errors
    ///
    /// The certificate does not parse, or its key is neither RSA nor P-256/P-384.
    pub fn from_certificate(der: &[u8]) -> Result<Self, Error> {
        let (_, cert) = X509Certificate::from_der(der)
            .map_err(|_| Error::Key("a certificate that does not parse"))?;
        let spki = cert.public_key();
        let bits = spki.subject_public_key.data.to_vec();
        match spki.algorithm.algorithm.to_id_string().as_str() {
            RSA => Ok(Self::Rsa(bits)),
            EC => {
                let curve = spki
                    .algorithm
                    .parameters
                    .as_ref()
                    .and_then(|p| p.as_oid().ok())
                    .map(|o| o.to_id_string());
                match curve.as_deref() {
                    Some(P256) => Ok(Self::P256(bits)),
                    Some(P384) => Ok(Self::P384(bits)),
                    _ => Err(Error::Key("an EC curve other than P-256 or P-384")),
                }
            }
            _ => Err(Error::Key("a key that is neither RSA nor EC")),
        }
    }

    /// Whether `sig` over `message` verifies under this key with `alg`; false when the
    /// algorithm is for another key type.
    #[must_use]
    pub fn verify(&self, alg: Algorithm, message: &[u8], sig: &[u8]) -> bool {
        let (scheme, key): (&'static dyn VerificationAlgorithm, &[u8]) = match (alg, self) {
            (Algorithm::RsaSha256, Self::Rsa(k)) => (&signature::RSA_PKCS1_2048_8192_SHA256, k),
            (Algorithm::RsaSha512, Self::Rsa(k)) => (&signature::RSA_PKCS1_2048_8192_SHA512, k),
            (Algorithm::EcdsaSha256, Self::P256(k)) => (&signature::ECDSA_P256_SHA256_FIXED, k),
            (Algorithm::EcdsaSha384, Self::P384(k)) => (&signature::ECDSA_P384_SHA384_FIXED, k),
            _ => return false,
        };
        UnparsedPublicKey::new(scheme, key)
            .verify(message, sig)
            .is_ok()
    }
}
