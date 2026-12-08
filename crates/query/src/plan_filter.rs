//! A request body's `filter`: a query DSL the plugin ANDs to a statement that reads rows.

use serde_json::{Value, json};

use crate::error::Error;
use crate::plan::{Plan, Shape};

impl Plan {
    /// Adds the request's `filter` to the search of a statement that reads rows. A statement
    /// that reads aggregations or constants is left as it was, as the plugin leaves it.
    ///
    /// # Errors
    ///
    /// A filter that is not a JSON object.
    pub fn with_filter(&mut self, filter: &Value) -> Result<(), Error> {
        if !filter.is_object() {
            return Err(Error::bad_payload());
        }
        if !matches!(self.shape, Shape::Hits | Shape::Window(_)) {
            return Ok(());
        }
        let own = self.body.get("query").cloned();
        let query = match own {
            Some(q) => json!({"bool": {"must": [q], "filter": [filter]}}),
            None => json!({"bool": {"filter": [filter]}}),
        };
        self.body["query"] = query;
        Ok(())
    }
}
