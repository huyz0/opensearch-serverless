//! A mapping's `context_aware_grouping.script` run by Painless: `ctx` holds
//! the grouping field's value under the field's name and the script returns
//! the partition's name, as stock's `ContextAwareGroupingScript` does.

use lucene_painless::grouping::bucket;
use lucene_painless::ingest::IngestError;
use lucene_painless::ir::Constant;
use oss_writer::index::{GroupingScript, GroupingValue};

/// The Painless source that names partitions.
pub(crate) struct PainlessGrouping {
    source: String,
}

impl PainlessGrouping {
    /// A script over `source`.
    pub(crate) fn new(source: &str) -> Self {
        // ALLOC: one script source a shard, for its lifetime.
        Self {
            source: source.to_owned(),
        }
    }
}

/// The value as a Painless constant: a number stays a number.
fn constant(value: &GroupingValue) -> Constant {
    match value {
        // ALLOC: one value a document, freed with the call.
        GroupingValue::Str(s) => Constant::Str(s.clone()),
        GroupingValue::Bool(b) => Constant::Bool(*b),
        GroupingValue::Num(n) => n
            .parse::<i32>()
            .map(Constant::Int)
            .or_else(|_| n.parse::<i64>().map(Constant::Long))
            .or_else(|_| n.parse::<f64>().map(Constant::Double))
            .unwrap_or_else(|_| Constant::Str(n.clone())),
    }
}

fn message(e: &IngestError) -> String {
    match e {
        IngestError::Compile { message, .. } => message.clone(),
        IngestError::Thrown { class, message } => {
            format!("{class}: {}", message.as_deref().unwrap_or_default())
        }
        other => format!("{other:?}"),
    }
}

impl GroupingScript for PainlessGrouping {
    fn bucket(&self, field: &str, value: &GroupingValue) -> Result<String, String> {
        // ALLOC: the one-entry `ctx` map, freed with the call.
        let ctx = Constant::Map(vec![(Constant::Str(field.to_owned()), constant(value))]);
        bucket(&self.source, &ctx).map_err(|e| message(&e))
    }
}

/// Refuses a script Painless cannot compile or this runtime cannot run, so a
/// bad script is turned away with the mapping and not at the first write. A
/// script that throws on the probe value is accepted: it may throw only for
/// some values, and a write it throws on is refused.
///
/// # Errors
/// The message to put in the mapping refusal.
pub(crate) fn check(source: &str) -> Result<(), String> {
    let probe = Constant::Map(vec![(
        Constant::Str("probe".to_owned()),
        Constant::Str(String::new()),
    )]);
    match bucket(source, &probe) {
        Err(
            e @ (IngestError::Compile { .. }
            | IngestError::Unsupported(_)
            | IngestError::Refused(_)),
        ) => Err(message(&e)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_names_the_partition_from_the_field_under_its_name() {
        let s = PainlessGrouping::new("ctx.tenant + \"-p\"");
        let out = s.bucket("tenant", &GroupingValue::Str("a".into()));
        assert_eq!(out.as_deref(), Ok("a-p"));
    }

    #[test]
    fn a_number_reaches_the_script_as_a_number() {
        let s = PainlessGrouping::new("String.valueOf(ctx.n / 100)");
        assert_eq!(
            s.bucket("n", &GroupingValue::Num("250".into())).as_deref(),
            Ok("2")
        );
        assert_eq!(
            s.bucket("n", &GroupingValue::Num("5000000000".into()))
                .as_deref(),
            Ok("50000000")
        );
    }

    #[test]
    fn a_throwing_or_non_string_script_fails_the_call() {
        let v = GroupingValue::Str("a".into());
        assert!(PainlessGrouping::new("1 / 0").bucket("t", &v).is_err());
        assert!(
            PainlessGrouping::new("ctx.t.length()")
                .bucket("t", &v)
                .is_err()
        );
    }

    #[test]
    fn a_script_that_does_not_compile_is_refused_up_front() {
        assert!(check("ctx.t +").is_err());
        assert!(check("ctx.t").is_ok());
        // Throws for the probe, but may not for every value.
        assert!(check("ctx.probe.substring(5)").is_ok());
    }
}
