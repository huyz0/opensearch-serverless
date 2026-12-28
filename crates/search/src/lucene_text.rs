//! The text a query analyses into a Lucene query on one field.

use lucene_search::Clause;
use lucene_search::query_builder::QueryBuilder;
use lucene_search::query_visitor::Occur;

use crate::failure::Failure;
use crate::lucene_query::QueryContext;

/// The query `text` makes on the text field `field`: with the pin the field
/// names when it has one, never with the standard analyzer. `quoted` and
/// `slop` make a phrase; `occur` joins the words of anything else.
///
/// # Errors
///
/// `illegal_argument_exception` for the analyzer's refusal, and
/// `extension_unavailable` when the pin cannot run here or fails: the
/// query is refused rather than answered from the standard analyzer.
pub(crate) fn text_query(
    cx: &QueryContext<'_>,
    field: &str,
    text: &str,
    occur: Occur,
    quoted: bool,
    slop: u32,
) -> Result<Option<Clause>, Failure> {
    let illegal = |e: lucene_search::Error| {
        // ALLOC: error path; one message.
        Failure::plain("illegal_argument_exception", e.to_string())
    };
    let mapped = cx.mapping.get(field);
    // A phrase is read by the field's quote analyzer when it has one; `standard`
    // there is the query context's own analyzer.
    let search = mapped
        .and_then(|f| f.search_analyzer.as_deref())
        .or_else(|| mapped.and_then(|f| f.analyzer.as_deref()));
    let pin = match mapped
        .and_then(|f| f.quote_analyzer.as_deref())
        .filter(|_| quoted)
    {
        Some(name) => Some(name),
        None => search,
    };
    // `standard` as a field's search analyzer is the query context's own.
    let pin = pin.filter(|p| !matches!(*p, "standard" | "default"));
    // A built-in analyzer a mapping names is the one that indexed the field.
    let defined = pin.and_then(|p| cx.custom.and_then(|c| c.get(p)));
    let builtin = pin
        .filter(|_| defined.is_none())
        .and_then(oss_doc::lucene::builtin::analyzer);
    let builder = QueryBuilder::new(defined.or(builtin.as_ref()).unwrap_or(cx.analyzer));
    let Some(pin) = pin.filter(|_| builtin.is_none() && defined.is_none()) else {
        return builder
            .create_field_query_from_text(occur, field, text, quoted, slop)
            .map_err(illegal);
    };
    let Some(pinned) = cx.pinned else {
        return Err(Failure::plain(
            "extension_unavailable",
            // ALLOC: error path; one message.
            format!("field [{field}] is analysed by [{pin}], which this node cannot run"),
        ));
    };
    cx.mark_volatile();
    let tokens = pinned.tokens(pin, text).map_err(|why| {
        // A call the host had no capacity for is the caller's to retry.
        let kind = if why.starts_with("extension_busy") {
            "extension_busy"
        } else {
            "extension_unavailable"
        };
        Failure::plain(kind, why)
    })?;
    let mut stream = crate::pinned::ListStream::new(tokens);
    builder
        .create_field_query(&mut stream, occur, field, quoted, slop)
        .map_err(illegal)
}
