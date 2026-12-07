//! The names a document set accepts.

use oss_format::{DocKind, MAX_DOC_NAME_BYTES};

use crate::error::MetaError;

/// Refuses a name the Java refuses for a template or pipeline
/// (`Names.validateId`), with its message.
pub(super) fn validate_doc_name(name: &str, kind: DocKind) -> Result<(), MetaError> {
    let what = match kind {
        DocKind::IndexTemplate | DocKind::ComponentTemplate => "template",
        DocKind::IngestPipeline | DocKind::SearchPipeline => "pipeline",
        DocKind::StoredScript => "script",
        DocKind::LtrStores => "store",
        DocKind::LtrFeatureSets => "feature set",
        DocKind::LtrFeatures => "feature",
        DocKind::LtrModels | DocKind::KnnModels | DocKind::MlModels => "model",
        DocKind::KnnModelRefs => "index",
        DocKind::KnnModelTombstone => "tombstone",
        DocKind::IsmPolicies => "policy",
        DocKind::MlModelGroups => "model group",
        DocKind::MlConnectors => "connector",
        DocKind::MlAgents => "agent",
        DocKind::AdDetectors => "detector",
        DocKind::IsmManaged => "managed index",
        DocKind::NotificationConfigs | DocKind::NotificationCatalogue => "notification config",
        DocKind::IsmTemplates => "template",
        DocKind::ObservabilityObjects => "observability object",
        DocKind::ReportDefinitions => "report definition",
        DocKind::PluginState => "plugin state key",
        DocKind::SecurityRoles
        | DocKind::SecurityRolesMapping
        | DocKind::SecurityInternalUsers
        | DocKind::SecurityTenants
        | DocKind::SecurityActionGroups
        | DocKind::SecuritySettings => "security document",
    };
    let refuse = |why: String| {
        // ALLOC: one message, once, for a refused name
        Err(MetaError::InvalidDocName(format!(
            "Invalid {what} name [{name}], {why}"
        )))
    };
    if name.is_empty() {
        // ALLOC: one message, once, for a refused name
        return refuse("must not be empty".to_owned());
    }
    if name.len() > MAX_DOC_NAME_BYTES {
        // ALLOC: one message, once, for a refused name
        return refuse(format!(
            "name is too long: ({} > {MAX_DOC_NAME_BYTES})",
            name.len()
        ));
    }
    if name.chars().any(char::is_control) {
        // ALLOC: one message, once, for a refused name
        return refuse("must not contain control characters".to_owned());
    }
    if let Some(c) = name.chars().find(|c| {
        matches!(
            c,
            '/' | '\\' | '#' | '*' | '?' | '"' | '<' | '>' | '|' | ','
        )
    }) {
        // ALLOC: one message, once, for a refused name
        return refuse(format!("must not contain '{c}'"));
    }
    if name == "." || name == ".." {
        // ALLOC: one message, once, for a refused name
        return refuse("must not be '.' or '..'".to_owned());
    }
    if name.starts_with('_') {
        // ALLOC: one message, once, for a refused name
        return refuse("must not start with '_'".to_owned());
    }
    Ok(())
}
