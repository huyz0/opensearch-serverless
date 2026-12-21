//! Reserve setup and input scratch before constructing a native analyzer.

use lucene_analysis::Analyzer;
use oss_rest::RestError;

/// Bytes reserved for fixed English stop words, components and token scratch.
/// Per-token response growth is reserved separately by the analyze handler.
pub const SETUP_BYTES: usize = 64 << 10;

/// Include the classic scanner's lazy table decompression on first use.
pub const CLASSIC_SETUP_BYTES: usize = 512 << 10;

pub(crate) fn supports(name: &str) -> bool {
    matches!(
        name,
        "english" | "simple" | "whitespace" | "stop" | "classic" | "pattern" | "fingerprint"
    )
}

pub(crate) fn make_with(
    name: &str,
    max_text_bytes: usize,
    reserve: impl FnOnce(usize) -> Result<(), RestError>,
) -> Result<Analyzer, RestError> {
    // StrReader owns UTF-8 input. Cover the old buffer and its doubled
    // replacement during reuse, separately from fixed analyzer scratch.
    if matches!(name, "pattern" | "fingerprint") {
        use lucene_analysis::factory::CustomAnalyzer;
        // Pattern owns input, UTF-16 offset tables and term copies. Its fixed
        // ASCII delimiter has no nested repetition or user-supplied regex.
        // Fingerprint stops collecting after 255 UTF-16 units plus one
        // standard token. Cover the set and folded terms in fixed setup.
        let factor = if name == "pattern" { 32 } else { 3 };
        reserve(
            max_text_bytes
                .saturating_mul(factor)
                .saturating_add(CLASSIC_SETUP_BYTES),
        )?;
        // ALLOC: component factories, streams and scratch charged above.
        let chain = if name == "pattern" {
            CustomAnalyzer::builder()
                .with_tokenizer("pattern", &["pattern", r"\W+"])
                .and_then(|b| b.add_token_filter("lowercase", &[]))
        } else {
            CustomAnalyzer::builder()
                .with_tokenizer("standard", &[])
                .and_then(|b| b.add_token_filter("lowercase", &[]))
                .and_then(|b| b.add_token_filter("asciiFolding", &[]))
                .and_then(|b| b.add_token_filter("fingerprint", &["maxOutputTokenSize", "255"]))
        };
        return chain
            .and_then(|b| b.build())
            .map(CustomAnalyzer::into_analyzer)
            .map_err(|e| RestError::illegal_argument(e.to_string()));
    }
    if name == "classic" {
        // JFlex doubles a UTF-16 buffer even for tokens that exceed the
        // length limit. Allow 6 bytes per input byte for both buffers.
        reserve(
            max_text_bytes
                .saturating_mul(9)
                .saturating_add(CLASSIC_SETUP_BYTES),
        )?;
        // ALLOC: scanner, stop set and input charged above.
        return Ok(Analyzer::new(
            lucene_analysis::classic::ClassicAnalyzer::default(),
        ));
    }
    reserve(max_text_bytes.saturating_mul(3).saturating_add(SETUP_BYTES))?;
    // ALLOC: stop words and token components, reserved above.
    Ok(oss_doc::lucene::builtin::analyzer(name)
        .expect("the non-classic native analyzers are registered built-ins"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};

    // docs/specs/native-english-analyze AC-3
    #[test]
    fn setup_refuses_one_byte_below_and_runs_at_its_reservation_limit() {
        for (name, fixed, factor, expected) in [
            ("pattern", CLASSIC_SETUP_BYTES, 32, "running"),
            ("fingerprint", CLASSIC_SETUP_BYTES, 3, "running"),
            ("classic", CLASSIC_SETUP_BYTES, 9, "running"),
            ("simple", SETUP_BYTES, 3, "running"),
            ("stop", SETUP_BYTES, 3, "running"),
            ("whitespace", SETUP_BYTES, 3, "Running"),
            ("english", SETUP_BYTES, 3, "run"),
        ] {
            for max_text_bytes in [0_usize, 4097] {
                let required = max_text_bytes.saturating_mul(factor).saturating_add(fixed);
                for limit in [required.saturating_sub(1), required] {
                    let budget = MemoryBudget::new(
                        &BudgetConfig::new(1 << 20)
                            .with_pool(Pool::RequestBodies, limit)
                            .unwrap(),
                    );
                    let mut charge = None;
                    let result = make_with(name, max_text_bytes, |bytes| {
                        charge = Some(
                            budget
                                .try_reserve(Pool::RequestBodies, bytes)
                                .map_err(|e| RestError::circuit_breaking(&e, "analyzer setup"))?,
                        );
                        Ok(())
                    });
                    if limit < required {
                        assert!(result.is_err());
                        assert_eq!(budget.in_use(Pool::RequestBodies), 0);
                    } else {
                        let analyzer = result.unwrap();
                        let mut stream = analyzer.token_stream("", "Running").unwrap();
                        let mut terms = Vec::new();
                        lucene_analysis::token_stream::consume(&mut stream, |a| {
                            terms.push(a.term().to_owned())
                        })
                        .unwrap();
                        assert_eq!(terms, [expected]);
                        assert_eq!(budget.in_use(Pool::RequestBodies), required);
                    }
                    drop(charge);
                    assert_eq!(budget.in_use(Pool::RequestBodies), 0);
                }
            }
        }
    }
}
