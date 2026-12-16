//! Reloading this node's edge certificates
//! ([ADR 0145](../../../../docs/adr/0145-certificate-info-reload-and-upgrade-check.md)): the
//! edge re-reads its files and swaps every listener's material, and the view follows.

use std::sync::Arc;

use super::{CertEntry, Certificates};

/// Reloads the edge's certificate files; set by the edge at start.
pub trait CertReload: Send + Sync {
    /// Re-reads the files: `Ok(None)` when they did not change, `Ok(Some(new))` with the
    /// certificates now served, client-CA certificates first.
    ///
    /// # Errors
    ///
    /// Why the files were refused; the listeners keep what they served.
    fn reload(&self, same_names: bool) -> Result<Option<Vec<CertEntry>>, String>;
}

/// A leaf certificate's serial number and end of validity, for the audit log.
pub type Leaf = Option<(String, String)>;

/// What one reload did.
#[derive(Debug, PartialEq, Eq)]
pub enum Reloaded {
    /// The node has no HTTP TLS to reload.
    NoTls,
    /// The files did not change.
    Unchanged(Leaf),
    /// The new files are served.
    Updated {
        /// The leaf before.
        old: Leaf,
        /// The leaf after.
        new: Leaf,
    },
    /// The files were refused, with why.
    Refused(Leaf, String),
}

fn leaf(entries: Option<&[CertEntry]>) -> Leaf {
    entries?
        .iter()
        .find(|c| c.has_private_key)
        // ALLOC: two short strings, once a reload.
        .map(|c| (c.serial_number.clone(), c.not_after.clone()))
}

impl Certificates {
    /// Sends reloads to `reload`; set once.
    pub fn set_reload(&self, reload: Arc<dyn CertReload>) {
        let _ = self.reload.set(reload);
    }

    /// Reloads the HTTP listener's certificates; with `same_names`, new names are refused.
    #[must_use]
    pub fn reload_http(&self, same_names: bool) -> Reloaded {
        let Some(reload) = self.reload.get() else {
            return Reloaded::NoTls;
        };
        let _one = self
            .reloading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old = leaf(self.http().as_deref());
        match reload.reload(same_names) {
            Ok(None) => Reloaded::Unchanged(old),
            Ok(Some(entries)) => {
                let new = leaf(Some(&entries));
                self.set_http(entries);
                Reloaded::Updated { old, new }
            }
            Err(why) => Reloaded::Refused(old, why),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Script(
        Mutex<Vec<Result<Option<Vec<CertEntry>>, String>>>,
        Mutex<Vec<bool>>,
    );

    impl CertReload for Script {
        fn reload(&self, same_names: bool) -> Result<Option<Vec<CertEntry>>, String> {
            self.1.lock().unwrap().push(same_names);
            self.0.lock().unwrap().remove(0)
        }
    }

    fn entry(serial: &str, key: bool) -> CertEntry {
        CertEntry {
            subject_dn: Some("CN=n".into()),
            issuer_dn: Some("CN=ca".into()),
            san: String::new(),
            serial_number: serial.into(),
            not_before: "2026-01-01T00:00:00Z".into(),
            not_after: format!("{serial}-end"),
            has_private_key: key,
        }
    }

    fn pair(serial: &str) -> Leaf {
        Some((serial.into(), format!("{serial}-end")))
    }

    // docs/specs/security-parity AC-66
    #[test]
    fn a_node_without_tls_has_nothing_to_reload() {
        let certs = Certificates::new("n1", "c");
        assert_eq!(certs.reload_http(true), Reloaded::NoTls);
    }

    // docs/specs/security-parity AC-66
    #[test]
    fn each_outcome_names_the_leaf_and_only_an_update_changes_the_view() {
        let certs = Certificates::new("n1", "c");
        certs.set_http(vec![entry("9", false), entry("1", true)]);
        let script = Arc::new(Script(
            Mutex::new(vec![
                Ok(None),
                Err("not valid now".into()),
                Ok(Some(vec![entry("9", false), entry("2", true)])),
            ]),
            Mutex::new(Vec::new()),
        ));
        certs.set_reload(Arc::clone(&script) as Arc<dyn CertReload>);
        assert_eq!(certs.reload_http(true), Reloaded::Unchanged(pair("1")));
        assert_eq!(
            certs.reload_http(false),
            Reloaded::Refused(pair("1"), "not valid now".into())
        );
        assert_eq!(certs.http().unwrap()[1].serial_number, "1");
        assert_eq!(
            certs.reload_http(true),
            Reloaded::Updated {
                old: pair("1"),
                new: pair("2"),
            }
        );
        assert_eq!(certs.http().unwrap()[1].serial_number, "2");
        assert_eq!(*script.1.lock().unwrap(), vec![true, false, true]);
    }
}
