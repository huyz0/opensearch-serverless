//! Describes registered setting metadata without loading configured values.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::io::Write;

use oss_coordinator::cluster::settings::Shown;
use oss_rest::{Exception, JSON, Length, Request, Response, RestError, write_json_str};
use oss_types::settings::{Kind, Scope, Setting};

use super::ClusterService;

impl ClusterService {
    /// The node settings this node declares: its registry's and the plugins'.
    pub(super) fn node_definitions(&self) -> impl Iterator<Item = &'static Setting> + '_ {
        self.registry
            .iter()
            .flat_map(|registry| registry.all())
            .chain(
                self.plugin_settings
                    .iter()
                    .flat_map(|plugins| plugins.definitions()),
            )
            .filter(|setting| {
                setting.scope == Scope::Node
                    && valid_key(setting.key)
                    && !setting.key.ends_with(".0")
            })
    }

    /// What `include_defaults` shows: every declared node setting that
    /// `held` does not set, with its default, and `extra` for the keys the
    /// declarations do not carry. Declared metadata only: no store reads.
    pub(super) fn defaults(
        &self,
        held: &[(String, Shown)],
        extra: Vec<(String, Shown)>,
    ) -> Vec<(String, Shown)> {
        // ALLOC: one entry a declared setting, bounded by the registry (a few hundred).
        let mut out: BTreeMap<String, Shown> = BTreeMap::new();
        for setting in self.node_definitions() {
            if held.iter().any(|(key, _)| key == setting.key) {
                continue;
            }
            let value = match setting.kind {
                Kind::Bool { default } => default.to_string(),
                Kind::Int { default, .. } => default.to_string(),
                Kind::Long { default, .. } => default.to_string(),
                Kind::Str { default } | Kind::Choice { default, .. } => default.to_owned(),
            };
            out.insert(setting.key.to_owned(), Shown::Value(value));
        }
        for (key, value) in extra {
            out.entry(key).or_insert(value);
        }
        out.into_iter().collect()
    }

    pub(super) fn describe(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let selector_bytes = req.raw_query().len();
        req.body()
            .reserve(selector_bytes.saturating_mul(48).saturating_add(4 << 10))?;
        let selector = req.param("settings");
        let matches = Selection::parse(selector.as_deref().unwrap_or_default())?;
        let definitions = || self.node_definitions();
        let named = definitions().filter(|setting| matches.contains(setting.key));
        let selected = named.count();
        req.body().reserve(selected.saturating_mul(128))?;
        // ALLOC: one admitted pair of borrowed references per selected definition.
        let defs: BTreeMap<_, _> = definitions()
            .filter(|setting| matches.contains(setting.key))
            .map(|setting| (setting.key, setting))
            .collect();
        let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
        out.write_all(b"{\"settings\":{")?;
        for (position, (name, setting)) in defs.into_iter().enumerate() {
            if position != 0 {
                out.write_all(b",")?;
            }
            write_json_str(&mut out, name)?;
            write!(out, ":{{\"dynamic\":{}", setting.dynamic)?;
            write_definition(&mut out, setting)?;
            out.write_all(b"}")?;
        }
        out.write_all(b"}}")?;
        out.finish()
    }
}

struct Selection<'a> {
    exact: BTreeSet<&'a str>,
    prefixes: BTreeSet<&'a str>,
}

impl<'a> Selection<'a> {
    fn parse(value: &'a str) -> Result<Self, RestError> {
        let value = value.trim_end_matches(',');
        if value.is_empty() {
            return Err(invalid(
                "settings must contain at least one setting name or prefix",
            ));
        }
        // ALLOC: at most one borrowed selector per bounded name in the URL.
        let mut selected = Self {
            exact: BTreeSet::new(),
            prefixes: BTreeSet::new(),
        };
        for name in value.split(',') {
            if name.chars().all(java_whitespace) {
                return Err(invalid("settings must not contain blank names"));
            }
            if name.contains('*') {
                let Some(prefix) = name.strip_suffix(".*").filter(|key| valid_key(key)) else {
                    // ALLOC: one diagnostic for the bounded wildcard.
                    return Err(invalid(format!(
                        "settings may use a single trailing wildcard such as cluster.routing.allocation.*; got [{name}]"
                    )));
                };
                selected.prefixes.insert(prefix);
            } else {
                if !valid_key(name) {
                    // ALLOC: one diagnostic for the bounded setting name.
                    return Err(invalid(format!(
                        "settings must contain exact setting names; got [{name}]"
                    )));
                }
                selected.exact.insert(name);
            }
        }
        Ok(selected)
    }

    fn contains(&self, name: &str) -> bool {
        self.exact.contains(name)
            || name.match_indices('.').any(|(end, _)| {
                name.get(..end)
                    .is_some_and(|prefix| self.prefixes.contains(prefix))
            })
    }
}

fn valid_key(text: &str) -> bool {
    text.split('.').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    })
}

fn java_whitespace(c: char) -> bool {
    matches!(c, '\t'..='\r' | '\u{1c}'..='\u{1f}' | ' ' | '\u{1680}'
        | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200a}'
        | '\u{2028}' | '\u{2029}' | '\u{205f}' | '\u{3000}')
}

fn invalid(reason: impl Display) -> RestError {
    // ALLOC: one stock validation exception for the bounded selector.
    RestError::exception(
        400,
        Exception::new(
            "action_request_validation_exception",
            format!("Validation Failed: 1: {reason};"),
        ),
    )
}

fn write_definition(out: &mut impl Write, setting: &Setting) -> std::io::Result<()> {
    match setting.kind {
        Kind::Bool { default } => write!(
            out,
            ",\"default\":\"{default}\",\"validation\":{{\"type\":\"boolean\"}}"
        )?,
        Kind::Int { default, min, max } => write_range(
            out,
            "integer",
            default,
            (min != i32::MIN).then_some(min),
            (max != i32::MAX).then_some(max),
        )?,
        Kind::Long { default, min, max } => write_range(
            out,
            "long",
            default,
            (min != i64::MIN).then_some(min),
            (max != i64::MAX).then_some(max),
        )?,
        Kind::Str { default } | Kind::Choice { default, .. } => {
            if !default.is_empty() {
                out.write_all(b",\"default\":")?;
                write_json_str(&mut *out, default)?;
            }
        }
    }
    if !setting.doc.is_empty() {
        out.write_all(b",\"description\":")?;
        write_json_str(out, setting.doc)?;
    }
    Ok(())
}

fn write_range<T: Display>(
    out: &mut impl Write,
    kind: &str,
    default: T,
    min: Option<T>,
    max: Option<T>,
) -> std::io::Result<()> {
    write!(
        out,
        ",\"default\":\"{default}\",\"validation\":{{\"type\":\"{kind}\""
    )?;
    if let Some(min) = min {
        write!(out, ",\"min\":\"{min}\"")?;
    }
    if let Some(max) = max {
        write!(out, ",\"max\":\"{max}\"")?;
    }
    out.write_all(b"}")
}
