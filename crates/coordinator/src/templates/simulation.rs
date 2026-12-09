//! Resolves a composable template preview from immutable snapshots.
//!
//! Stock OpenSearch 3.10.0's TransportSimulateTemplateAction and
//! TransportSimulateIndexTemplateAction use the same composition as index
//! creation and include legacy and composable template overlaps.

use std::collections::BTreeMap;

use oss_doc::mapping::json::{Json, parse_with_key_budget};

use super::{TemplateError, java_order, list, priority, put};
use crate::glob::glob;
use crate::route::resolve::Refusal;

mod settings;

/// Which composable template a preview selects.
#[derive(Clone, Copy)]
pub enum Target<'a> {
    /// The highest-priority match for this index.
    Index(&'a str),
    /// A stored template by name.
    Template {
        /// The stored template to preview.
        name: &'a str,
        /// The temporary index name used for alias resolution.
        index: &'a str,
    },
}

struct Pattern {
    raw: String,
    literal: String,
}

struct Definition<'a> {
    name: &'a str,
    body: Json,
    patterns: Vec<Pattern>,
    legacy: bool,
    priority: i64,
}

impl<'a> Definition<'a> {
    fn parse(
        name: &'a str,
        source: &[u8],
        legacy: bool,
        budget: &mut usize,
    ) -> Result<Self, Refusal> {
        let body = read_preview(name, source, budget)?;
        let priority = if legacy {
            0
        } else {
            priority(&body).map_err(|_| {
                Refusal::new(
                    400,
                    "action_request_validation_exception",
                    "Validation Failed: 1: index template priority must be >= 0;",
                )
            })?
        };
        // ALLOC: at most one pair of strings per pattern in the bounded document.
        let patterns = list(body.get("index_patterns"))
            .into_iter()
            .map(super::text_of)
            .map(|raw| Pattern {
                literal: raw.replace('*', ""),
                raw,
            })
            // ALLOC: one pattern pair per input pattern in the reserved snapshot tree.
            .collect();
        Ok(Self {
            name,
            body,
            patterns,
            legacy,
            priority,
        })
    }
}

fn read_preview(name: &str, source: &[u8], budget: &mut usize) -> Result<Json, Refusal> {
    match parse_with_key_budget(source, budget) {
        Ok(body @ Json::Obj(_)) => Ok(body),
        Err(error) if error.ty == "circuit_breaking_exception" => Err(composition_limit()),
        // ALLOC: one bounded template name on the unreadable metadata path.
        _ => Err(invalid(TemplateError::Unreadable(name.to_owned()))),
    }
}

fn invalid(error: TemplateError) -> Refusal {
    // ALLOC: one error per request with the failed template or component name.
    Refusal::new(400, "invalid_index_template_exception", error.to_string())
}

fn bad(reason: impl Into<String>) -> Refusal {
    Refusal::new(400, "illegal_argument_exception", reason)
}

/// Limit pattern work even when many stored templates contain long patterns.
/// A glob can revisit the input after a star, so budget the product of the
/// two lengths before matching.
const MAX_PATTERN_WORK: usize = 32 << 20;

fn matches(pattern: &str, name: &str, left: &mut usize) -> Result<bool, Refusal> {
    let cost = pattern
        .len()
        .saturating_add(1)
        .saturating_mul(name.len().saturating_add(1));
    *left = left.checked_sub(cost).ok_or_else(|| {
        Refusal::new(
            429,
            "circuit_breaking_exception",
            "template preview exceeds the pattern work limit",
        )
    })?;
    Ok(glob(pattern, name))
}

/// The stock check tries both directions with stars stripped from the input.
fn overlaps(a: &[Pattern], b: &[Pattern], left: &mut usize) -> Result<bool, Refusal> {
    for first in a {
        for second in b {
            if matches(&first.raw, &second.literal, left)?
                || matches(&second.raw, &first.literal, left)?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The selected stored template and its overlapping entries.
pub struct Preview<'a> {
    winner: Definition<'a>,
    index: &'a str,
    overlapping: Vec<Json>,
    key_check_bytes_left: usize,
}

impl Preview<'_> {
    /// Whether resolving this preview needs the component template set.
    pub fn needs_components(&self) -> bool {
        match self.winner.body.get("composed_of") {
            Some(Json::Arr(names)) => !names.is_empty(),
            Some(Json::Null) | None => false,
            Some(_) => true,
        }
    }

    /// Composes and renders the selected preview using a component lookup.
    ///
    /// # Errors
    ///
    /// A missing, invalid, unsupported or over-budget component or template.
    pub fn render<'a>(
        mut self,
        component: impl Fn(&str) -> Option<&'a [u8]>,
        mut reserve: impl FnMut(usize) -> Result<(), Refusal>,
    ) -> Result<Json, Refusal> {
        let template = compose(
            &self.winner,
            &component,
            self.index,
            &mut reserve,
            &mut self.key_check_bytes_left,
        )?;
        // ALLOC: two result keys.
        Ok(Json::Obj(vec![
            ("template".into(), template),
            ("overlapping".into(), Json::Arr(self.overlapping)),
        ]))
    }
}

/// Selects a preview from the stored template documents. The legacy list
/// uses public names.
///
/// # Errors
///
/// Malformed definitions, a missing named template or component, an
/// unsupported preview, or a work limit.
pub fn prepare<'a>(
    templates: impl Iterator<Item = (&'a str, &'a [u8])>,
    legacy: impl Iterator<Item = (&'a str, &'a [u8])>,
    target: Target<'a>,
) -> Result<Option<Preview<'a>>, Refusal> {
    let mut left = MAX_PATTERN_WORK;
    let mut key_check_bytes_left = 1 << 20;
    let mut definitions = Vec::new(); // ALLOC: one parsed definition a template, at most the set cap.
    for (name, source) in templates {
        definitions.push(Definition::parse(
            name,
            source,
            false,
            &mut key_check_bytes_left,
        )?);
    }
    for (name, source) in legacy {
        definitions.push(Definition::parse(
            name,
            source,
            true,
            &mut key_check_bytes_left,
        )?);
    }

    let (winner, index) = match target {
        Target::Index(index) => {
            let Some(winner) = for_index(index, &definitions, &mut left)? else {
                return Ok(None);
            };
            (winner, index)
        }
        Target::Template { name, index } => {
            // ALLOC: one template name on an error.
            let winner = definitions
                .iter()
                .find(|d| !d.legacy && d.name == name)
                .ok_or_else(|| {
                    // ALLOC: one error with the requested, bounded template name.
                    bad(format!(
                        "unable to simulate template [{name}] that does not exist"
                    ))
                })?;
            (winner, index)
        }
    };
    if winner.body.get("data_stream").is_some() || winner.body.get("context").is_some() {
        return Err(unsupported("previewing a data stream or context template"));
    }

    // ALLOC: at most one result per stored name.
    let mut matching = BTreeMap::new();
    // Stock gives a same-named composable overlap precedence over a legacy one.
    for entry in definitions
        .iter()
        .filter(|d| d.legacy)
        .chain(definitions.iter().filter(|d| !d.legacy))
    {
        if (entry.legacy || entry.name != winner.name)
            && overlaps(&entry.patterns, &winner.patterns, &mut left)?
        {
            matching.insert(entry.name, entry);
        }
    }
    // ALLOC: one result entry per overlapping template, at most the set cap.
    let overlapping = matching
        .into_iter()
        .map(|(name, d)| {
            // ALLOC: two settings members per overlapping template in the reserved response.
            Json::Obj(vec![
                // ALLOC: one name per overlapping template in the reserved response.
                ("name".into(), Json::Str(name.to_owned())),
                (
                    "index_patterns".into(),
                    Json::Arr(
                        d.patterns
                            .iter()
                            .map(|p| Json::Str(p.raw.clone()))
                            // ALLOC: one response string per input pattern.
                            .collect(),
                    ),
                ),
            ])
        })
        // ALLOC: one response object per overlapping template.
        .collect();
    let name = winner.name;
    Ok(definitions
        .into_iter()
        .find(|definition| !definition.legacy && definition.name == name)
        .map(|winner| Preview {
            winner,
            index,
            overlapping,
            key_check_bytes_left,
        }))
}

fn unsupported(what: &'static str) -> Refusal {
    // ALLOC: one bounded message describing the unsupported template item.
    Refusal::new(
        501,
        "unsupported_template_preview",
        // ALLOC: one error with a bounded option name.
        format!("{what} is not supported yet"),
    )
}

fn for_index<'a, 'source>(
    name: &str,
    definitions: &'a [Definition<'source>],
    left: &mut usize,
) -> Result<Option<&'a Definition<'source>>, Refusal> {
    let mut winner: Option<&Definition<'_>> = None;
    for current in definitions.iter().filter(|d| !d.legacy) {
        if winner.is_some_and(|d| {
            d.priority > current.priority
                || (d.priority == current.priority && !java_order(current.name, d.name).is_lt())
        }) {
            continue;
        }
        for pattern in &current.patterns {
            if matches(&pattern.raw, name, left)? {
                winner = Some(current);
                break;
            }
        }
    }
    Ok(winner)
}

/// Members of a preview's `template` object, in the order they are merged.
type Members = Vec<(String, Json)>;

fn overlay(
    (settings, aliases): (&mut Members, &mut Members),
    body: &Json,
    index: &str,
) -> Result<(), Refusal> {
    let Some(template) = body.get("template") else {
        return Ok(());
    };
    if !matches!(template, Json::Obj(_)) {
        return Err(unsupported("previewing this stored template shape"));
    }
    if template
        .get("mappings")
        .is_some_and(|value| !matches!(value, Json::Obj(fields) if fields.is_empty()))
    {
        return Err(unsupported("previewing stored mappings"));
    }
    match template.get("aliases") {
        Some(Json::Obj(given)) => {
            for (name, value) in given {
                // A later template's alias of a name replaces an earlier one, `{index}` the index's name.
                let name = name.replace("{index}", index);
                match aliases.iter_mut().find(|(n, _)| *n == name) {
                    Some(slot) => slot.1 = value.clone(),
                    // ALLOC: one entry an alias of the composed templates, at most 100 each.
                    None => aliases.push((name, value.clone())),
                }
            }
        }
        None => {}
        _ => return Err(unsupported("previewing this stored template alias shape")),
    }
    match template.get("settings") {
        Some(Json::Obj(values)) => settings::overlay(settings, values),
        None => Ok(()),
        _ => Err(unsupported("previewing this stored template setting shape")),
    }
}

fn compose<'a>(
    winner: &Definition<'_>,
    component: &impl Fn(&str) -> Option<&'a [u8]>,
    index: &str,
    reserve: &mut impl FnMut(usize) -> Result<(), Refusal>,
    key_check_bytes_left: &mut usize,
) -> Result<Json, Refusal> {
    // ALLOC: merged settings bounded by the charged overlay work.
    let mut settings = Vec::new();
    // ALLOC: merged aliases bounded by the charged overlay work.
    let mut aliases = Vec::new();
    let components = list(winner.body.get("composed_of"));
    if components.len() > MAX_COMPONENT_REFERENCES {
        return Err(composition_limit());
    }
    let mut budget = CompositionBudget::default();
    for named in components {
        let name = super::text_of(named);
        let source = component(&name).ok_or_else(|| {
            invalid(TemplateError::MissingComponent {
                // ALLOC: two bounded names for a missing component.
                template: winner.name.to_owned(),
                component: name.clone(),
            })
        })?;
        reserve(source.len())?;
        let parsed = read_preview(&name, source, key_check_bytes_left)?;
        budget.overlay(&parsed)?;
        overlay((&mut settings, &mut aliases), &parsed, index)?;
    }
    budget.overlay(&winner.body)?;
    overlay((&mut settings, &mut aliases), &winner.body, index)?;
    settings::validate(&settings, winner.name, index)?;
    // ALLOC: two response fields.
    Ok(Json::Obj(vec![
        ("settings".into(), Json::Obj(settings)),
        ("aliases".into(), Json::Obj(aliases)),
    ]))
}

const MAX_COMPONENT_REFERENCES: usize = 256;
const MAX_COMPOSITION_WORK: usize = 64 << 20;

fn composition_limit() -> Refusal {
    Refusal::new(
        429,
        "circuit_breaking_exception",
        "template preview exceeds the composition work limit",
    )
}

/// Count each occurrence, including repeated references to the same component.
#[derive(Default)]
struct CompositionBudget {
    retained_members: usize,
    work: usize,
}

impl CompositionBudget {
    fn overlay(&mut self, body: &Json) -> Result<(), Refusal> {
        let (members, key_bytes) = body.get("template").map_or((0, 0), shape);
        self.retained_members = self.retained_members.saturating_add(members);
        let units = members.saturating_add(key_bytes);
        self.work = self
            .work
            .saturating_add(units.saturating_mul(self.retained_members));
        if self.work > MAX_COMPOSITION_WORK {
            return Err(composition_limit());
        }
        Ok(())
    }
}

fn shape(body: &Json) -> (usize, usize) {
    let Json::Obj(fields) = body else {
        return (0, 0);
    };
    fields
        .iter()
        .fold((fields.len(), 0usize), |(members, bytes), (key, value)| {
            let (children, nested_bytes) = shape(value);
            // Normalized settings may also turn each dotted segment into a member.
            let dots = key.bytes().filter(|byte| *byte == b'.').count();
            (
                members.saturating_add(children).saturating_add(dots),
                bytes.saturating_add(key.len()).saturating_add(nested_bytes),
            )
        })
}
