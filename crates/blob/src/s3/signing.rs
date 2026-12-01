//! The signing key of a SigV4 request: derived from the secret by an HMAC
//! chain over the day, the region and the service, so a day's requests share
//! one and derive it once.

use std::sync::{Arc, Mutex, PoisonError};

use super::sigv4::{Scope, hmac};

/// The last scope's signing key, shared by every clone of the credentials.
/// It is keyed by scope alone, which is sound because it lives inside the
/// one `Credentials` whose secret never changes: a rotated secret is a new
/// `Credentials` with an empty cache.
#[derive(Clone, Default)]
pub(super) struct SigningCache(Arc<Mutex<Option<Held>>>);

/// A derived signing key and the scope it is for.
struct Held {
    date: String,
    region: String,
    service: String,
    key: [u8; 32],
}

impl SigningCache {
    /// The signing key for `scope`, derived on the first request of a scope
    /// and reused after.
    pub(super) fn key(&self, secret_key: &str, scope: &Scope<'_>) -> [u8; 32] {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(k) = held.as_ref()
            && k.date == scope.date
            && k.region == scope.region
            && k.service == scope.service
        {
            return k.key;
        }
        let key = derive_signing_key(secret_key, scope);
        *held = Some(Held {
            // ALLOC: the scope's three parts, once a day.
            date: scope.date.to_owned(),
            // ALLOC: as above.
            region: scope.region.to_owned(),
            // ALLOC: as above.
            service: scope.service.to_owned(),
            key,
        });
        key
    }
}

/// The key a day, a region and a service sign under.
pub(super) fn derive_signing_key(secret_key: &str, scope: &Scope<'_>) -> [u8; 32] {
    // ALLOC: the secret with a four-byte prefix.
    let mut seed = String::with_capacity(secret_key.len().saturating_add(4));
    seed.push_str("AWS4");
    seed.push_str(secret_key);
    let k_date = hmac(seed.as_bytes(), scope.date.as_bytes());
    let k_region = hmac(&k_date, scope.region.as_bytes());
    let k_service = hmac(&k_region, scope.service.as_bytes());
    hmac(&k_service, b"aws4_request")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cached_key_is_the_derivation_of_its_own_scope() {
        let cache = SigningCache::default();
        // Two days, two regions, then the first scope again: every answer is
        // the uncached derivation's, so a stale key is never reused.
        for (date, region, service) in [
            ("20261201", "us-east-1", "s3"),
            ("20261201", "us-east-1", "s3"),
            ("20261202", "us-east-1", "s3"),
            ("20261202", "eu-west-1", "s3"),
            ("20261202", "eu-west-1", "sts"),
            ("20261201", "us-east-1", "s3"),
        ] {
            let scope = Scope {
                date,
                region,
                service,
            };
            assert_eq!(
                cache.key("secret", &scope),
                derive_signing_key("secret", &scope),
                "{date} {region} {service}"
            );
        }
    }
}
