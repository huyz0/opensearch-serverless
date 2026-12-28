//! A `knn` query over a nested field, inside the `nested` query that parents
//! it: the plugin ranks the best child of each parent
//! (`OSDiversifyingChildrenFloatKnnVectorQuery`), and its `filter` is a query
//! over the parent documents, mapped to their children.

use std::sync::Arc;

use lucene_search::join::{QueryBitSetProducer, ToChildBlockJoinQuery};
use lucene_search::{BooleanQuery, Clause};

use crate::dsl::queries::nested_build::{non_nested, type_filter};
use crate::mapping::Mapping;

/// The parent documents of the nested object a `nested` query names: the
/// root documents, or the documents of the enclosing nested object.
pub(super) struct Parents {
    query: BooleanQuery,
    producer: Arc<QueryBitSetProducer>,
}

impl Parents {
    /// The parents of the children at `path`.
    pub(super) fn of(mapping: &Mapping, path: &str) -> Self {
        let query = match mapping.nested_parent(path) {
            None => non_nested(),
            Some(parent) => BooleanQuery {
                // ALLOC: one clause.
                filter: vec![type_filter(parent)],
                ..BooleanQuery::default()
            },
        };
        Self {
            // ALLOC: one producer a nested knn query.
            producer: Arc::new(QueryBitSetProducer::new(query.clone())),
            query,
        }
    }

    /// The bit set producer of the parents.
    pub(super) fn producer(&self) -> &QueryBitSetProducer {
        &self.producer
    }

    /// The children of the parents `filter` matches: the filter is run on
    /// the parent documents alone.
    pub(super) fn children_of(&self, filter: Clause) -> Clause {
        let parents = BooleanQuery {
            // ALLOC: two clauses.
            must: vec![filter],
            filter: vec![Clause::Boolean(Box::new(self.query.clone()))],
            ..BooleanQuery::default()
        };
        ToChildBlockJoinQuery::new(
            // ALLOC: one box a nested knn filter.
            Clause::Boolean(Box::new(parents)),
            self.producer.clone(),
        )
        .into()
    }
}
