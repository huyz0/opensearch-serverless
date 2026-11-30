//! The references from an index to the trained k-NN models its mapping names.

use std::sync::Arc;

use oss_rest::RestError;

use super::IndexService;

/// Records that an index names a model, as `(model, index)`.
pub type AddRef = Arc<dyn Fn(&str, &str) -> Result<(), RestError> + Send + Sync>;

/// Records which indices name a trained k-NN model, so that a delete of the
/// model can refuse while one does. A create that names models also accepts
/// them in its mapping; without hooks a model-mapped field is unsupported.
///
/// A reference is never taken back when a create fails: it is keyed by the
/// index name, which a failed create (the name already exists) may share with
/// a live index, and a reference to an index that is gone or no longer maps
/// the model is pruned by the next delete of the model.
#[derive(Clone)]
pub struct ModelRefHooks {
    /// Records that the index (second) names the model (first).
    pub add: AddRef,
}

impl IndexService {
    /// Records the models a created index's mapping names through `hooks`
    /// before the index exists, and accepts a `knn_vector` that names one.
    #[must_use]
    pub fn with_model_refs(mut self, hooks: ModelRefHooks) -> Self {
        self.model_refs = Some(hooks);
        self
    }

    /// Records that `index` names each of `models`.
    pub(super) fn name_models(&self, index: &str, models: &[String]) -> Result<(), RestError> {
        let Some(hooks) = &self.model_refs else {
            return Ok(());
        };
        models
            .iter()
            .try_for_each(|model| (hooks.add)(model, index))
    }
}
