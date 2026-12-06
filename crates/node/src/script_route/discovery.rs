//! Script capability discovery over the execution paths served by this node.

use std::sync::Arc;

use oss_rest::{JSON, Method, Request, Response, RouteError, Router};
use serde_json::{Value, json};

#[path = "discovery_catalog.rs"]
mod catalog;
use catalog::{CONTEXTS, EXPRESSION, KNN, MUSTACHE, PAINLESS, ScriptMethod};

const LANGUAGES: &[(&str, u8)] = &[
    ("expression", EXPRESSION),
    ("knn", KNN),
    ("mustache", MUSTACHE),
    ("painless", PAINLESS),
];

#[derive(Clone, Copy, Default)]
pub(super) struct InstalledContexts {
    pub(super) ingest: bool,
    pub(super) alerting: bool,
}

impl InstalledContexts {
    fn includes(self, context: &str, native: bool) -> bool {
        match context {
            "ingest" => self.ingest,
            "trigger" => self.alerting,
            "aggregation_selector" | "bucket_aggregation" => native,
            _ => true,
        }
    }
}

struct Discovery {
    languages: Vec<u8>,
    contexts: Vec<u8>,
}

impl Discovery {
    fn for_native_compile(native: bool, installed: InstalledContexts) -> Self {
        let reader = if cfg!(feature = "reader") {
            EXPRESSION | KNN
        } else {
            0
        };
        let allowed = reader | MUSTACHE | if native { PAINLESS } else { 0 };
        // ALLOC: at boot, at most the registered languages and context names.
        let languages: Vec<Value> = LANGUAGES
            .iter()
            .filter(|(_, mask)| allowed & mask != 0)
            .map(|(name, mask)| {
                // ALLOC: at boot, at most the static contexts supported by this language.
                let contexts: Vec<_> = CONTEXTS
                    .iter()
                    .filter(|context| {
                        context.languages & mask != 0 && installed.includes(context.name, native)
                    })
                    .map(|context| context.name)
                    .collect();
                json!({"language": name, "contexts": contexts})
            })
            .collect();
        // ALLOC: at boot, the statically bounded context register.
        let contexts: Vec<Value> = CONTEXTS
            .iter()
            .filter(|context| {
                context.languages & allowed != 0 && installed.includes(context.name, native)
            })
            .map(|context| {
                // ALLOC: at boot, an entry for each method in the context.
                let methods: Vec<_> = context.methods.iter().map(describe_method).collect();
                json!({"name": context.name, "methods": methods})
            })
            .collect();
        Self {
            // ALLOC: at boot, the bounded language response.
            languages:
                json!({"types_allowed": ["inline", "stored"], "language_contexts": languages})
                    .to_string()
                    .into_bytes(),
            // ALLOC: at boot, the bounded context response.
            contexts: json!({"contexts": contexts}).to_string().into_bytes(),
        }
    }
}

fn describe_method(method: &ScriptMethod) -> Value {
    // ALLOC: at boot, at most the static parameters of one method.
    let params: Vec<_> = method
        .params
        .iter()
        .map(|(kind, name)| json!({"type": kind, "name": name}))
        .collect();
    json!({"name": method.name, "return_type": method.result, "params": params})
}

#[cfg(feature = "reader")]
fn painless_enabled() -> bool {
    oss_reader::painless_switch::native_compile()
}

#[cfg(not(feature = "reader"))]
fn painless_enabled() -> bool {
    false
}

pub(super) fn routes(router: Router, installed: InstalledContexts) -> Result<Router, RouteError> {
    // ALLOC: at boot, two immutable encodings of the bounded capability descriptions.
    let docs = Arc::new([
        Discovery::for_native_compile(false, installed),
        Discovery::for_native_compile(true, installed),
    ]);
    let languages = Arc::clone(&docs);
    router
        .route(
            Method::Get,
            "/_script_language",
            &[],
            move |_req: &mut Request<'_>, resp: &mut Response<'_>| {
                resp.send(
                    200,
                    JSON,
                    &languages[usize::from(painless_enabled())].languages,
                )
            },
        )?
        .route(
            Method::Get,
            "/_script_context",
            &[],
            move |_req: &mut Request<'_>, resp: &mut Response<'_>| {
                resp.send(200, JSON, &docs[usize::from(painless_enabled())].contexts)
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_discovery_filters_painless_contexts_with_the_compiler_switch() {
        let names = |doc: &[u8], field: &str, name: &str| {
            let body: Value = serde_json::from_slice(doc).expect("capability response");
            body[field]
                .as_array()
                .expect("records")
                .iter()
                .any(|entry| entry[name] == "painless")
        };
        let on = Discovery::for_native_compile(true, InstalledContexts::default());
        let off = Discovery::for_native_compile(false, InstalledContexts::default());
        assert!(names(&on.languages, "language_contexts", "language"));
        assert!(!names(&off.languages, "language_contexts", "language"));
        let contexts = |doc: &[u8]| -> Vec<String> {
            let body: Value = serde_json::from_slice(doc).expect("descriptions");
            body["contexts"]
                .as_array()
                .expect("contexts")
                .iter()
                .map(|entry| entry["name"].as_str().expect("name").to_owned())
                .collect()
        };
        assert!(
            contexts(&on.contexts)
                .iter()
                .any(|name| name == "aggs_init")
        );
        assert!(
            !contexts(&off.contexts)
                .iter()
                .any(|name| name == "aggs_init")
        );
        assert!(
            contexts(&off.contexts)
                .iter()
                .any(|name| name == "template")
        );
        #[cfg(feature = "reader")]
        for (enabled, docs) in [(true, &on), (false, &off)] {
            let language: Value = serde_json::from_slice(&docs.languages).expect("languages");
            let expression = &language["language_contexts"][0];
            assert_eq!(expression["language"], "expression");
            for name in ["aggregation_selector", "bucket_aggregation"] {
                let found = expression["contexts"]
                    .as_array()
                    .expect("contexts")
                    .iter()
                    .any(|entry| entry == name);
                assert_eq!(found, enabled);
                assert_eq!(
                    contexts(&docs.contexts).iter().any(|entry| entry == name),
                    enabled
                );
            }
        }
    }
}
