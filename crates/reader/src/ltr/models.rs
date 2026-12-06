//! Where a search finds a model: the node installs one [`Models`], which
//! reads the store (through its cache) and hands back what a rescore needs.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use super::Evaluator;

/// A node's accounting guard released when the last resolved reference drops.
pub type Charge = Box<dyn fmt::Debug + Send + Sync>;

/// One feature of a model's feature set.
#[derive(Debug)]
pub struct Feature {
    /// Its name.
    pub name: String,
    /// The names the template needs among a query's `params`.
    pub params: Vec<String>,
    /// The template's source: a query object as JSON text, or a string.
    pub template: String,
}

/// A model with the feature set it scores.
#[derive(Debug)]
pub struct Resolved {
    /// The parsed model.
    pub evaluator: Evaluator,
    /// The features, in the order the model reads them.
    pub features: Vec<Feature>,
    _held: Option<Charge>,
}

impl Resolved {
    /// A model and its ordered features, optionally charged to a node pool.
    pub fn new(evaluator: Evaluator, features: Vec<Feature>, held: Option<Charge>) -> Self {
        Self {
            evaluator,
            features,
            _held: held,
        }
    }
}

/// A stored feature set: what a log reads when it names no model.
#[derive(Debug)]
pub struct FeatureSet {
    /// The features, in the set's order.
    pub features: Vec<Feature>,
    _held: Option<Charge>,
}

impl FeatureSet {
    /// A feature set, optionally charged to a node pool.
    pub fn new(features: Vec<Feature>, held: Option<Charge>) -> Self {
        Self {
            features,
            _held: held,
        }
    }
}

/// Why a model could not be resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// The store or the model does not exist: a 404.
    NotFound(String),
    /// The model is larger than the cache may hold now: a 429.
    TooBig(String),
    /// The store failed: a 500.
    Failed(String),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(m) | Self::TooBig(m) | Self::Failed(m) => f.write_str(m),
        }
    }
}

/// Resolves a model by store and name.
pub trait Models: Send + Sync {
    /// The model `name` of `store` (the default store when `None`).
    ///
    /// # Errors
    ///
    /// [`ResolveError`].
    fn resolve(&self, store: Option<&str>, name: &str) -> Result<Arc<Resolved>, ResolveError>;

    /// The feature set `name` of `store` (the default store when `None`).
    ///
    /// # Errors
    ///
    /// [`ResolveError`].
    fn feature_set(&self, store: Option<&str>, name: &str)
    -> Result<Arc<FeatureSet>, ResolveError>;

    /// The most hits an `sltr` rescore scores (`serverless.ltr.max_window`).
    fn max_window(&self) -> usize;
}

/// The resolver, and the switch it is found through when it has one.
type Slot = Option<(Arc<dyn Models>, Option<Arc<AtomicBool>>)>;

static MODELS: RwLock<Slot> = RwLock::new(None);

/// Installs the node's resolver, replacing one installed before.
pub fn install(models: Arc<dyn Models>) {
    if let Ok(mut slot) = MODELS.write() {
        *slot = Some((models, None));
    }
}

/// Installs the node's resolver, found only while `on` reads true: a node
/// turns learning to rank off and on without a restart.
pub fn install_gated(models: Arc<dyn Models>, on: Arc<AtomicBool>) {
    if let Ok(mut slot) = MODELS.write() {
        *slot = Some((models, Some(on)));
    }
}

/// The installed resolver, none while learning to rank is off.
pub fn installed() -> Option<Arc<dyn Models>> {
    MODELS.read().ok().and_then(|slot| match slot.as_ref()? {
        (_, Some(on)) if !on.load(Ordering::Relaxed) => None,
        (models, _) => Some(Arc::clone(models)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(usize);

    impl Models for Fixed {
        fn resolve(&self, _: Option<&str>, _: &str) -> Result<Arc<Resolved>, ResolveError> {
            Err(ResolveError::NotFound(String::new()))
        }

        fn feature_set(&self, _: Option<&str>, _: &str) -> Result<Arc<FeatureSet>, ResolveError> {
            Err(ResolveError::NotFound(String::new()))
        }

        fn max_window(&self) -> usize {
            self.0
        }
    }

    #[test]
    fn an_installed_resolver_is_found_and_replaced() {
        install(Arc::new(Fixed(7)));
        assert_eq!(installed().map(|m| m.max_window()), Some(7));
        install(Arc::new(Fixed(9)));
        let m = installed().expect("installed");
        assert_eq!(m.max_window(), 9);
        assert!(matches!(
            m.resolve(None, "x"),
            Err(ResolveError::NotFound(_))
        ));
        // One test, as the slot is the process's.
        let on = Arc::new(AtomicBool::new(false));
        install_gated(Arc::new(Fixed(5)), Arc::clone(&on));
        assert!(installed().is_none(), "off: not found");
        on.store(true, Ordering::Relaxed);
        assert_eq!(installed().map(|m| m.max_window()), Some(5));
    }
}
