//! `_analyze` with `explain`: the tokens of each stage of a custom analyzer
//! (each char filter's text, the tokenizer's tokens, each token filter's
//! tokens), or of the whole analyzer when it is not a custom one, with the
//! attributes stock lists beside each token.

use std::fmt::Write as _;

use lucene_analysis::{AttrValue, TokenStream};
use oss_doc::lucene::custom::Staged;
use oss_rest::{Exception, RestError};

use super::{Emitter, push_str};

/// What an explained token lists beyond its position: which attributes, and
/// whether its stream has a keyword attribute.
pub(super) struct Ext {
    /// The attributes asked for, lower-cased; all when none.
    pub(super) attributes: Vec<String>,
    /// Whether the stream carries a keyword attribute.
    pub(super) keyword: bool,
}

impl Ext {
    pub(super) fn wants(&self, key: &str) -> bool {
        self.attributes.is_empty() || self.attributes.iter().any(|a| a.eq_ignore_ascii_case(key))
    }

    /// Appends `,"key":value` for every attribute of a token, in key order.
    pub(super) fn write(&self, a: &lucene_analysis::AttributeSource, out: &mut String) {
        let mut found: Vec<(&'static str, String)> = Vec::new();
        let mut take = |key: &'static str, value: &AttrValue<'_>| {
            let json = match value {
                AttrValue::Str(None) | AttrValue::Bytes(None) | AttrValue::List(None) => {
                    "null".to_owned()
                }
                AttrValue::Int(_) | AttrValue::Bool(_) => value.to_string(),
                other => {
                    let mut quoted = String::new();
                    push_str(&mut quoted, &other.to_string());
                    quoted
                }
            };
            if self.wants(key) {
                // ALLOC: one entry an attribute of a token, a few.
                found.push((key, json));
            }
        };
        a.reflect_with(&mut |_, key, value| match key {
            "bytes" | "positionLength" | "termFrequency" => take(key, &value),
            "keyword" if self.keyword => take(key, &value),
            _ => {}
        });
        a.reflect_custom(&mut |_, key, value| take(key, &value));
        found.sort_by(|x, y| x.0.cmp(y.0));
        for (key, json) in found {
            out.push(',');
            push_str(out, key);
            out.push(':');
            out.push_str(&json);
        }
    }
}

fn failed(e: impl std::fmt::Display) -> RestError {
    RestError::exception(
        500,
        Exception::new("exception", format!("failed to analyze: {e}")),
    )
}

/// One stage's tokens, over every text, into `out` as a JSON array body.
fn tokens(
    out: &mut String,
    analyzer: &lucene_analysis::Analyzer,
    texts: &[&str],
    (gap, ext): (i32, Ext),
    body: &mut oss_rest::Body<'_>,
) -> Result<(), RestError> {
    let mut emitter = Emitter {
        out: std::mem::take(out),
        last_position: -1,
        last_offset: 0,
        count: 0,
        gap,
        ext: Some(ext),
    };
    for text in texts {
        let mut stream = analyzer.token_stream("", text).map_err(failed)?;
        emitter.stream(&mut stream, body)?;
        stream.close().map_err(failed)?;
        emitter.last_offset = emitter.last_offset.saturating_add(analyzer.offset_gap());
    }
    *out = emitter.out;
    Ok(())
}

/// The text each of `texts` is after the char filters `analyzer` holds.
fn filtered(
    out: &mut String,
    analyzer: &lucene_analysis::Analyzer,
    texts: &[&str],
) -> Result<(), RestError> {
    for (i, text) in texts.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let mut stream = analyzer.token_stream("", text).map_err(failed)?;
        stream.reset().map_err(failed)?;
        let mut seen = String::new();
        if stream.increment_token().map_err(failed)? {
            seen.push_str(stream.attributes().term());
        }
        stream.end().map_err(failed)?;
        stream.close().map_err(failed)?;
        push_str(out, &seen);
    }
    Ok(())
}

/// The `detail` of an analyzer built of parts: its char filters, tokenizer and token filters.
pub(super) fn detail(
    staged: &Staged,
    texts: &[&str],
    (gap, attributes): (i32, &[String]),
    body: &mut oss_rest::Body<'_>,
) -> Result<String, RestError> {
    let ext = |keyword: bool| Ext {
        attributes: attributes.to_vec(),
        keyword,
    };
    let built = |e: oss_doc::lucene::custom::AnalysisError| {
        RestError::illegal_argument(e.message().to_owned())
    };
    let mut out = String::from("{\"detail\":{\"custom_analyzer\":true,\"charfilters\":[");
    for (i, part) in staged.char_filters.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"name\":");
        push_str(&mut out, &part.name);
        out.push_str(",\"filtered_text\":[");
        let stage = staged.text_after(i.saturating_add(1)).map_err(built)?;
        filtered(&mut out, &stage, texts)?;
        out.push_str("]}");
    }
    out.push_str("],\"tokenizer\":{\"name\":");
    push_str(&mut out, &staged.tokenizer.name);
    out.push_str(",\"tokens\":[");
    let stage = staged.tokens_after(0).map_err(built)?;
    tokens(&mut out, &stage, texts, (gap, ext(false)), body)?;
    out.push_str("]},\"tokenfilters\":[");
    for (j, part) in staged.filters.iter().enumerate() {
        if j > 0 {
            out.push(',');
        }
        let upto = j.saturating_add(1);
        out.push_str("{\"name\":");
        push_str(&mut out, &part.name);
        out.push_str(",\"tokens\":[");
        let stage = staged.tokens_after(upto).map_err(built)?;
        tokens(
            &mut out,
            &stage,
            texts,
            (gap, ext(staged.marks_keywords(upto))),
            body,
        )?;
        out.push_str("]}");
    }
    let _ = write!(out, "]}}}}");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_builtins_charge_json_escapes_and_requested_bytes() {
        let mut emitter = Emitter {
            out: String::new(),
            last_position: -1,
            last_offset: 0,
            count: 0,
            gap: 0,
            ext: None,
        };
        let fixed = emitter.token_bytes("");
        for (term, encoded) in [("\u{1}", 6), ("\"", 2), ("\\", 2), ("é", 2)] {
            assert_eq!(emitter.token_bytes(term), fixed + 3 * encoded);
        }
        emitter.ext = Some(Ext {
            attributes: vec!["BYTES".into()],
            keyword: false,
        });
        assert_eq!(emitter.token_bytes("é"), fixed + 3 * (2 + 6));
    }
}
