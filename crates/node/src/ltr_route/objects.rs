//! The objects of a store as the plugin's API shapes them: a feature set
//! and a model, read from a request, checked, and written back.

use oss_reader::ltr::{Evaluator, MAX_FEATURES};
use oss_rest::RestError;
use serde_json::{Map, Value, json};

use super::normalizers;

const STRUCTURED_DEFINITION: &str = "_serverless_structured_definition";

/// A feature set: its name and the features, in order.
pub(super) struct FeatureSet {
    pub(super) name: String,
    pub(super) features: Vec<Value>,
}

/// A refusal's reason, the `illegal_argument_exception` of a 400.
pub(super) type Reason = String;

/// Bounds one materialization of JSON and its serialized strings.
pub(super) fn model_json_bytes(body: &[u8]) -> usize {
    // Each object can allocate a full map node. Arrays start with a handful
    // of Value slots, and each separator can grow a map or an array.
    let mut bytes = body.len().saturating_mul(8);
    let mut quoted = false;
    let mut escaped = false;
    for &byte in body {
        if quoted {
            if byte == b'"' && !escaped {
                quoted = false;
            }
            escaped = byte == b'\\' && !escaped;
        } else {
            let extra = match byte {
                b'"' => {
                    quoted = true;
                    0
                }
                b'{' => 1024,
                b'[' | b',' => 192,
                _ => 0,
            };
            bytes = bytes.saturating_add(extra);
        }
    }
    bytes
}

fn bad<T>(reason: impl Into<String>) -> Result<T, Reason> {
    Err(reason.into())
}

/// A name the plugin accepts: not empty, not `_`-prefixed.
fn check_name(what: &str, name: &str) -> Result<(), Reason> {
    if name.is_empty() {
        return bad(format!("{what} name must not be empty"));
    }
    if name.starts_with('_') {
        return bad(format!("{what} name [{name}] must not start with '_'"));
    }
    Ok(())
}

/// The features of an array, each as `{name, params, template_language,
/// template}`, names unique.
pub(super) fn features(value: &Value) -> Result<Vec<Value>, Reason> {
    let Some(array) = value.as_array() else {
        return bad("[features] must be an array");
    };
    if array.len() > MAX_FEATURES {
        return bad(format!(
            "a feature set holds at most {MAX_FEATURES} features"
        ));
    }
    // ALLOC: one entry per feature, at most MAX_FEATURES, bounded by the body.
    let mut out: Vec<Value> = Vec::new();
    for feature in array {
        let Some(object) = feature.as_object() else {
            return bad("a feature must be an object");
        };
        let Some(name) = object.get("name").and_then(Value::as_str) else {
            return bad("a feature needs a [name]");
        };
        check_name("feature", name)?;
        if out.iter().any(|f| f["name"] == name) {
            return bad(format!("feature [{name}] is defined twice"));
        }
        let template = match object.get("template") {
            Some(t @ (Value::Object(_) | Value::String(_))) => t.clone(),
            _ => {
                return bad(format!(
                    "feature [{name}] needs a [template], an object or a string"
                ));
            }
        };
        let params = match object.get("params") {
            None | Some(Value::Null) => json!([]),
            Some(p) if p.as_array().is_some_and(|a| a.iter().all(Value::is_string)) => p.clone(),
            Some(_) => {
                return bad(format!(
                    "feature [{name}] [params] must be an array of strings"
                ));
            }
        };
        let language = match object.get("template_language").and_then(Value::as_str) {
            None | Some("mustache") => "mustache",
            Some("derived_expression") => "derived_expression",
            Some("script_feature") => "script_feature",
            Some(other) => {
                return bad(format!(
                    "feature [{name}] template_language [{other}] is not supported; use mustache, derived_expression or script_feature"
                ));
            }
        };
        if language == "derived_expression" && !template.is_string() {
            return bad(format!(
                "feature [{name}] is a derived_expression and needs a [template] string"
            ));
        }
        out.push(json!({
            "name": name,
            "params": params,
            "template_language": language,
            "template": template,
        }));
    }
    check_scripts(&out)?;
    Ok(out)
}

/// Checks every derived expression of a set against the set's names and its
/// own declared params.
pub(super) fn check_derived(features: &[Value]) -> Result<(), Reason> {
    // ALLOC: one name a feature, at most MAX_FEATURES.
    let names: Vec<&str> = features.iter().filter_map(|f| f["name"].as_str()).collect();
    for feature in features {
        if feature["template_language"] != "derived_expression" {
            continue;
        }
        let params: Vec<String> = feature["params"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| p.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let template = feature["template"].as_str().unwrap_or_default();
        oss_reader::ltr::derived::validate(template, &names, &params).map_err(|reason| {
            // ALLOC: error path; one message.
            format!(
                "feature [{}]: {reason}",
                feature["name"].as_str().unwrap_or_default()
            )
        })?;
    }
    Ok(())
}

/// Checks every script feature of a set can run on this node.
fn check_scripts(features: &[Value]) -> Result<(), Reason> {
    for feature in features {
        if feature["template_language"] != "script_feature" {
            continue;
        }
        let template = match &feature["template"] {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        oss_reader::ltr::script_feature::validate(&template).map_err(|reason| {
            // ALLOC: error path; one message.
            format!(
                "feature [{}]: {reason}",
                feature["name"].as_str().unwrap_or_default()
            )
        })?;
    }
    Ok(())
}

/// The `validation` block of a put body, when it carries one: each feature
/// renders and parses with `validation.params`, as stock's validation search
/// would build it. The search against `validation.index` is not run.
pub(super) fn validate(features: &[Value], body: &Value) -> Result<(), Reason> {
    let Some(validation) = body.get("validation") else {
        return Ok(());
    };
    let Some(params) = validation.get("params") else {
        return bad("[validation] needs [params] and [index]");
    };
    let params = params.to_string();
    for feature in features {
        let language = match feature["template_language"].as_str() {
            Some("derived_expression") => oss_reader::ltr::models::Language::Derived,
            Some("script_feature") => oss_reader::ltr::models::Language::Script,
            _ => oss_reader::ltr::models::Language::Mustache,
        };
        let template = match &feature["template"] {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let wanted: Vec<String> = feature["params"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| p.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let checked = oss_reader::ltr::models::Feature {
            name: feature["name"].as_str().unwrap_or_default().to_owned(),
            params: wanted,
            template,
            language,
        };
        oss_reader::ltr::validation::check(&checked, &params).map_err(|reason| {
            // ALLOC: error path; one message.
            format!(
                "Cannot store element, validation failed: feature [{}]: {reason}",
                checked.name
            )
        })?;
    }
    Ok(())
}

/// Reads a standalone feature put, `{"feature":{"name"?,"params"?,"template"..}}`; the
/// name is the path's. Returns the stored document.
pub(super) fn feature_from_put(name: &str, body: &Value) -> Result<Value, Reason> {
    check_name("feature", name)?;
    let Some(feature) = body.get("feature").and_then(Value::as_object) else {
        return bad("the body must hold a [feature] object");
    };
    if let Some(inner) = feature.get("name").and_then(Value::as_str)
        && inner != name
    {
        return bad(format!(
            "the feature [{inner}] does not match the path name [{name}]"
        ));
    }
    let mut one = feature.clone();
    one.insert("name".to_owned(), json!(name));
    let mut checked = features(&Value::Array(vec![Value::Object(one)]))?;
    let Some(feature) = checked.pop() else {
        return bad("the body must hold a [feature] object");
    };
    // Its variables name other features, which are known once it joins a set.
    if feature["template_language"] == "derived_expression" {
        oss_reader::ltr::derived::check_syntax(feature["template"].as_str().unwrap_or_default())
            .map_err(|reason| format!("feature [{name}]: {reason}"))?;
    }
    Ok(json!({"name": name, "type": "feature", "feature": feature}))
}

impl FeatureSet {
    /// Reads a put's body, `{"featureset":{"name"?,"features":[..]}}`; the
    /// name is the path's.
    pub(super) fn from_put(name: &str, body: &Value) -> Result<Self, Reason> {
        check_name("feature set", name)?;
        let Some(set) = body.get("featureset").and_then(Value::as_object) else {
            return bad("the body must hold a [featureset] object");
        };
        if let Some(inner) = set.get("name").and_then(Value::as_str)
            && inner != name
        {
            return bad(format!(
                "the feature set [{inner}] does not match the path name [{name}]"
            ));
        }
        let features = features(set.get("features").unwrap_or(&Value::Null))?;
        check_derived(&features)?;
        // ALLOC: one name, once.
        Ok(Self {
            name: name.to_owned(),
            features,
        })
    }

    /// Reads the `{"name","features"}` object a model put embeds.
    pub(super) fn from_embedded(set: &Value) -> Result<Self, Reason> {
        let Some(name) = set.get("name").and_then(Value::as_str) else {
            return bad("the [feature_set] needs a [name]");
        };
        check_name("feature set", name)?;
        let features = features(set.get("features").unwrap_or(&Value::Null))?;
        check_derived(&features)?;
        // ALLOC: one name, once.
        Ok(Self {
            name: name.to_owned(),
            features,
        })
    }

    /// Reads a stored document.
    pub(super) fn from_stored(doc: &Value) -> Result<Self, Reason> {
        let set = doc.get("featureset").and_then(Value::as_object);
        let (Some(set), Some(name)) = (set, doc.get("name").and_then(Value::as_str)) else {
            return bad("a stored feature set is unreadable");
        };
        Ok(Self {
            // ALLOC: one name, once.
            name: name.to_owned(),
            features: set
                .get("features")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        })
    }

    /// The names of the features, in order.
    pub(super) fn names(&self) -> Vec<String> {
        // ALLOC: one name per feature, at most MAX_FEATURES.
        self.features
            .iter()
            .filter_map(|f| f["name"].as_str().map(str::to_owned))
            .collect()
    }

    /// The `{"featureset":{..}}` object as the plugin's API nests it.
    pub(super) fn body(&self) -> Value {
        json!({"name": self.name, "features": self.features})
    }

    /// The stored document.
    pub(super) fn stored(&self) -> Value {
        json!({"name": self.name, "type": "featureset", "featureset": self.body()})
    }
}

/// A model read from a request, checked against its feature set.
pub(super) struct Model {
    pub(super) name: String,
    kind: String,
    definition: String,
    structured: bool,
    normalizers: Option<Value>,
}

impl Model {
    /// Reads `{"model":{"name"?,"model":{"type","definition"}}}`; the name
    /// is the path's when given, else the body's.
    pub(super) fn from_body(
        path_name: Option<&str>,
        mut body: Value,
    ) -> Result<(Self, Option<Value>), Reason> {
        let Some(outer) = body.get_mut("model").and_then(Value::as_object_mut) else {
            return bad("the body must hold a [model] object");
        };
        let body_name = outer.get("name").and_then(Value::as_str);
        let name = match (path_name, body_name) {
            (Some(p), Some(b)) if p != b => {
                return bad(format!(
                    "the model [{b}] does not match the path name [{p}]"
                ));
            }
            (Some(n), _) | (None, Some(n)) => n,
            (None, None) => return bad("a model needs a [name]"),
        };
        check_name("model", name)?;
        let Some(inner) = outer.get("model").and_then(Value::as_object) else {
            return bad("a model needs a [model] with a [type] and a [definition]");
        };
        let Some(kind) = inner.get("type").and_then(Value::as_str) else {
            return bad("a model needs a [type]");
        };
        let (definition, structured) = match inner.get("definition") {
            Some(Value::String(s)) => (s.clone(), false),
            Some(v @ Value::Object(_)) => (v.to_string(), true),
            Some(v @ Value::Array(_)) if kind.starts_with("model/xgboost+json") => {
                (v.to_string(), true)
            }
            _ => return bad("a model needs a [definition], a string or an object"),
        };
        // ALLOC: two strings, once, bounded by the body.
        Ok((
            Self {
                name: name.to_owned(),
                kind: kind.to_owned(),
                definition,
                structured,
                normalizers: inner.get("feature_normalizers").cloned(),
            },
            outer.remove("feature_set"),
        ))
    }

    /// The temporary memory needed to validate the definition.
    pub(super) fn reserve_parse<E>(
        &self,
        features: usize,
        mut reserve: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.kind.starts_with("model/xgboost+json") {
            reserve(oss_reader::ltr::parse_tokenizer_bytes())?;
            reserve(oss_reader::ltr::parse_scratch_bytes(
                &self.definition,
                features,
            ))
        } else {
            reserve(self.definition.len().saturating_mul(32))
        }
    }

    /// Checks that the definition parses against the set's features.
    pub(super) fn check(&self, set: &FeatureSet) -> Result<Map<String, Value>, Reason> {
        let names = set.names();
        Evaluator::parse(&self.kind, &self.definition, &names)
            .map_err(|e| e.reason().to_owned())?;
        normalizers::canonical(self.normalizers.as_ref(), &names)
    }

    /// The stored document, the set embedded as the plugin keeps it.
    pub(super) fn stored(&self, set: &FeatureSet, normalizers: Map<String, Value>) -> Value {
        let mut inner = Map::new();
        inner.insert("type".into(), json!(self.kind));
        inner.insert("definition".into(), json!(self.definition));
        if self.structured {
            // Keep the text readable by older readers. Only REST exports use the marker.
            inner.insert(STRUCTURED_DEFINITION.into(), Value::Bool(true));
        }
        if !normalizers.is_empty() {
            inner.insert("feature_normalizers".into(), Value::Object(normalizers));
        }
        json!({
            "name": self.name,
            "type": "model",
            "model": {"name": self.name, "model": inner, "feature_set": set.body()},
        })
    }
}

/// Restores the uploaded definition's shape in a model GET response.
pub(super) fn export_model(
    mut source: Value,
    mut reserve: impl FnMut(usize) -> Result<(), RestError>,
) -> Result<Value, RestError> {
    let unreadable = || super::refuse(500, "ltr_store_failure", "a stored model is unreadable");
    let inner = source
        .pointer_mut("/model/model")
        .and_then(Value::as_object_mut)
        .ok_or_else(unreadable)?;
    if inner.remove(STRUCTURED_DEFINITION) == Some(Value::Bool(true)) {
        let definition = inner.get_mut("definition").ok_or_else(unreadable)?;
        let text = definition.as_str().ok_or_else(unreadable)?;
        reserve(model_json_bytes(text.as_bytes()))?;
        // ALLOC: the expanded definition, reserved above.
        *definition = serde_json::from_str(text).map_err(|_| unreadable())?;
    }
    inner
        .entry("feature_normalizers")
        .or_insert_with(|| Value::Object(Map::new()));
    Ok(source)
}
