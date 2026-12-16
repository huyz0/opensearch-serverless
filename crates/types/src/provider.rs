//! Seams and their providers: the in-process way a deployment picks one
//! implementation of a trait by name.
//!
//! A [`Seam`] is declared once, beside the trait it serves. It names the
//! setting that selects a provider, says when that name is read ([`Scope`]),
//! and lists the built-in providers with their constructors. Selecting is
//! done at node start; nothing here runs per request, makes a store request
//! or reads the environment: the caller passes the name it read from the
//! place its [`Scope`] says.

use std::fmt;
use std::sync::Arc;

/// Where the name of a seam's provider is read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Node-local bootstrap configuration, read before the cluster state
    /// can be: the seam is what the cluster state is stored in.
    Bootstrap,
    /// A persisted cluster setting, read once when the node starts.
    ClusterAtStart,
}

impl Scope {
    /// The word `docs/providers.md` and the status table use.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bootstrap => "bootstrap",
            Self::ClusterAtStart => "cluster-at-start",
        }
    }
}

/// Builds one provider from the seam's context.
pub type Constructor<C, T> = fn(&C) -> Result<Arc<T>, String>;

/// Why a provider was not built.
#[derive(Debug, PartialEq, Eq)]
pub enum ProviderError {
    /// No provider has this name in this build.
    Unknown {
        /// The seam's id.
        seam: &'static str,
        /// The name asked for.
        name: String,
        /// The names this build has.
        valid: Vec<&'static str>,
    },
    /// The provider's constructor refused.
    Refused {
        /// The seam's id.
        seam: &'static str,
        /// The provider's name.
        name: String,
        /// The constructor's reason.
        why: String,
    },
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown { seam, name, valid } => {
                write!(
                    f,
                    "{seam} provider [{name}] is not one of {}",
                    valid.join(", ")
                )
            }
            Self::Refused { seam, name, why } => write!(f, "{seam} provider [{name}]: {why}"),
        }
    }
}

impl std::error::Error for ProviderError {}

/// One seam: a trait `T` whose implementation differs by deployment, built
/// from a context `C`.
pub struct Seam<C: ?Sized + 'static, T: ?Sized + 'static> {
    id: &'static str,
    setting_key: &'static str,
    scope: Scope,
    default: &'static str,
    providers: &'static [(&'static str, Constructor<C, T>)],
}

/// What a seam publishes about itself: one row of the status table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The seam's id.
    pub id: &'static str,
    /// The key (a cluster setting, or an environment name for a bootstrap seam).
    pub setting_key: &'static str,
    /// When the name is read.
    pub scope: Scope,
    /// The provider used when nothing names one.
    pub default: &'static str,
    /// The names this build has.
    pub valid: Vec<&'static str>,
}

impl<C: ?Sized + 'static, T: ?Sized + 'static> Seam<C, T> {
    /// A seam. `default` is one of `providers`' names.
    pub const fn new(
        id: &'static str,
        setting_key: &'static str,
        scope: Scope,
        default: &'static str,
        providers: &'static [(&'static str, Constructor<C, T>)],
    ) -> Self {
        Self {
            id,
            setting_key,
            scope,
            default,
            providers,
        }
    }

    /// The seam's id.
    pub const fn id(&self) -> &'static str {
        self.id
    }

    /// The provider names this build has, in declaration order.
    pub fn names(&self) -> Vec<&'static str> {
        self.providers.iter().map(|(name, _)| *name).collect() // ALLOC: a handful of names, at start.
    }

    /// Whether this build has a provider named `name`.
    pub fn has(&self, name: &str) -> bool {
        self.providers.iter().any(|(n, _)| *n == name)
    }

    /// The seam's row for the status table.
    pub fn row(&self) -> Row {
        Row {
            id: self.id,
            setting_key: self.setting_key,
            scope: self.scope,
            default: self.default,
            valid: self.names(),
        }
    }

    /// Builds the provider called `name`.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unknown`] for a name this build lacks, with the
    /// valid ones; [`ProviderError::Refused`] with the constructor's reason.
    pub fn build(&self, name: &str, context: &C) -> Result<Arc<T>, ProviderError> {
        let Some((_, construct)) = self.providers.iter().find(|(n, _)| *n == name) else {
            return Err(ProviderError::Unknown {
                seam: self.id,
                name: name.to_owned(), // ALLOC: error path; one name.
                valid: self.names(),
            });
        };
        construct(context).map_err(|why| ProviderError::Refused {
            seam: self.id,
            name: name.to_owned(), // ALLOC: error path; one name.
            why,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    trait Greeter: Send + Sync {
        fn hello(&self) -> String;
    }
    struct Plain(String);
    impl Greeter for Plain {
        fn hello(&self) -> String {
            format!("hello {}", self.0)
        }
    }

    fn plain(who: &str) -> Result<Arc<dyn Greeter>, String> {
        Ok(Arc::new(Plain(who.to_owned())))
    }
    fn picky(who: &str) -> Result<Arc<dyn Greeter>, String> {
        if who.is_empty() {
            Err("nobody to greet".to_owned())
        } else {
            plain(who)
        }
    }

    const SEAM: Seam<str, dyn Greeter> = Seam::new(
        "greeter",
        "serverless.greeter.provider",
        Scope::ClusterAtStart,
        "plain",
        &[("plain", plain), ("picky", picky)],
    );

    #[test]
    fn a_name_builds_its_provider() {
        let who = "you";
        assert_eq!(SEAM.build("plain", who).unwrap().hello(), "hello you");
        assert!(SEAM.has("picky") && !SEAM.has("other"));
        assert_eq!(SEAM.id(), "greeter");
    }

    #[test]
    fn an_unknown_name_is_refused_with_the_valid_ones() {
        let err = SEAM.build("other", "").err().unwrap();
        assert_eq!(
            err.to_string(),
            "greeter provider [other] is not one of plain, picky"
        );
    }

    #[test]
    fn a_constructor_refusal_names_the_seam_the_provider_and_why() {
        let err = SEAM.build("picky", "").err().unwrap();
        assert_eq!(err.to_string(), "greeter provider [picky]: nobody to greet");
    }

    #[test]
    fn the_row_carries_what_the_status_table_shows() {
        let row = SEAM.row();
        assert_eq!(row.id, "greeter");
        assert_eq!(row.setting_key, "serverless.greeter.provider");
        assert_eq!(row.scope, Scope::ClusterAtStart);
        assert_eq!(row.scope.label(), "cluster-at-start");
        assert_eq!(Scope::Bootstrap.label(), "bootstrap");
        assert_eq!(row.default, "plain");
        assert_eq!(row.valid, vec!["plain", "picky"]);
    }
}
