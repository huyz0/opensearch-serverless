//! An `sltr` query with a `model` outside a rescore: the model scores every
//! hit, as the stock plugin's `RankerQuery` does, up to a bound on the
//! documents it scores in one search (`serverless.ltr.max_window`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lucene_search::function::docvalues::{Float, FloatDocValues};
use lucene_search::function::valuesource::QueryValueSource;
use lucene_search::function::{BoxValues, FunctionContext, FunctionQuery, ValueLeaf, ValueSource};
use lucene_search::{Clause, Error};

use crate::dsl::queries::sltr::Sltr;
use crate::failure::Failure;
use crate::ltr::derived::Derived;
use crate::ltr::models::{Resolved, installed};
use crate::lucene_query::QueryContext;
use crate::search_ltr::{
    LtrScope, derived_features, feature_queries, resolve_failure, zero_feature_score,
};

/// The model over the features' scores, per document.
struct ModelSource {
    model: Arc<Resolved>,
    /// One per feature; `None` for one not active or derived.
    sources: Vec<Option<QueryValueSource>>,
    derived: Arc<Vec<Option<Derived>>>,
    /// Documents scored so far in this search, and the most allowed.
    scored: Arc<AtomicUsize>,
    limit: usize,
}

struct ModelValues<'a> {
    model: Arc<Resolved>,
    derived: Arc<Vec<Option<Derived>>>,
    scored: Arc<AtomicUsize>,
    limit: usize,
    features: Vec<Option<BoxValues<'a>>>,
    row: Vec<f32>,
}

impl ValueSource for ModelSource {
    fn get_values<'a>(
        &self,
        fcx: &FunctionContext,
        leaf: &ValueLeaf<'a>,
    ) -> lucene_search::Result<BoxValues<'a>> {
        // ALLOC: one slot a feature of the set, at most MAX_FEATURES, once a segment.
        let mut features = Vec::with_capacity(self.sources.len());
        for source in &self.sources {
            features.push(match source {
                Some(s) => Some(s.get_values(fcx, leaf)?),
                None => None,
            });
        }
        // ALLOC: one entry a feature of the set, at most MAX_FEATURES, or one message on an error path.
        Ok(Box::new(Float(ModelValues {
            model: Arc::clone(&self.model),
            derived: Arc::clone(&self.derived),
            scored: Arc::clone(&self.scored),
            limit: self.limit,
            features,
            // ALLOC: one row a segment.
            row: vec![f32::NAN; self.sources.len()],
        })))
    }

    fn description(&self) -> String {
        // ALLOC: one entry a feature of the set, at most MAX_FEATURES, or one message on an error path.
        "ltr_model".to_owned()
    }

    fn sources(&self) -> Vec<&dyn ValueSource> {
        self.sources
            .iter()
            .flatten()
            .map(|s| s as &dyn ValueSource)
            // ALLOC: one entry a feature of the set, at most MAX_FEATURES, or one message on an error path.
            .collect()
    }
}

impl FloatDocValues for ModelValues<'_> {
    fn float_val(&mut self, doc: i32) -> lucene_search::Result<f32> {
        if self.scored.fetch_add(1, Ordering::Relaxed) >= self.limit {
            // ALLOC: one entry a feature of the set, at most MAX_FEATURES, or one message on an error path.
            return Err(Error::IllegalArgument(format!(
                "an [sltr] query scores at most serverless.ltr.max_window [{}] documents; narrow the query or rescore a window",
                self.limit
            )));
        }
        for (slot, values) in self.row.iter_mut().zip(self.features.iter_mut()) {
            if let Some(values) = values {
                *slot = values.float_val(doc)?;
            }
        }
        for (i, derived) in self.derived.iter().enumerate() {
            if let Some(derived) = derived {
                let value = derived.eval(&self.row);
                if let Some(target) = self.row.get_mut(i) {
                    *target = value;
                }
            }
        }
        Ok(self.model.rescore_row(&mut self.row))
    }
}

/// The query that scores every hit with `q`'s model.
pub(crate) fn model_clause(q: &Sltr, cx: &QueryContext<'_>) -> Result<Clause, Failure> {
    match cx.shard.map_or(LtrScope::Unresolved, |s| s.ltr) {
        LtrScope::Unresolved => return Ok(zero_feature_score(cx)),
        LtrScope::Shard(_) => {}
        LtrScope::Template => {
            return Err(crate::lucene_query::unsupported(
                "a model [sltr] query inside a feature template",
            ));
        }
    }
    let models = installed().ok_or_else(|| {
        Failure::opensearch(
            "illegal_argument_exception",
            "an [sltr] query needs serverless.ltr.enabled on this node",
        )
    })?;
    let model = models
        .resolve(q.store.as_deref(), &q.model)
        .map_err(resolve_failure)?;
    let queries = feature_queries(&model.features, (q, &q.model), cx, None)?;
    let derived = derived_features(&model.features, q)?;
    // ALLOC: one source a feature of the set, at most MAX_FEATURES.
    let sources = queries
        .into_iter()
        .map(|query| query.map(|query| QueryValueSource::new(query, f32::NAN)))
        // ALLOC: one source a feature of the set, at most MAX_FEATURES.
        .collect();
    let source = ModelSource {
        model,
        sources,
        derived: Arc::new(derived),
        scored: Arc::new(AtomicUsize::new(0)),
        limit: models.max_window(),
    };
    // ALLOC: one query a sltr clause.
    Ok(FunctionQuery::new(Arc::new(source)).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ltr::Evaluator;

    #[test]
    fn a_search_scores_at_most_the_limit_documents() {
        let names = vec!["a".to_owned()];
        let evaluator = Evaluator::parse("model/linear", r#"{"a":1.0}"#, &names).expect("parses");
        let model = Arc::new(Resolved::new(evaluator, Vec::new(), None));
        let mut values = ModelValues {
            model,
            derived: Arc::new(vec![None]),
            scored: Arc::new(AtomicUsize::new(0)),
            limit: 2,
            features: vec![None],
            row: vec![f32::NAN],
        };
        assert!(values.float_val(0).is_ok());
        assert!(values.float_val(1).is_ok());
        let e = values.float_val(2).expect_err("over the limit");
        assert!(e.to_string().contains("max_window"), "{e}");
    }
}
