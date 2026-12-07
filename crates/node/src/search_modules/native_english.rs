//! The English setup reservation, also used by the simpler core analyzers.

use lucene_analysis::Analyzer;
use oss_rest::RestError;

/// Bytes reserved for fixed stop words, components and token scratch.
/// Per-token response growth is reserved separately by the analyze handler.
pub const SETUP_BYTES: usize = 64 << 10;

pub(crate) fn make_with(
    name: &str,
    max_text_bytes: usize,
    reserve: impl FnOnce(usize) -> Result<(), RestError>,
) -> Result<Analyzer, RestError> {
    // StrReader owns UTF-8 input. Cover the old buffer and its doubled
    // replacement during reuse, separately from fixed analyzer scratch.
    let bytes = max_text_bytes.saturating_mul(3).saturating_add(SETUP_BYTES);
    reserve(bytes)?;
    // ALLOC: fixed stop words and components, reserved above.
    Ok(oss_doc::lucene::builtin::analyzer(name)
        .expect("the caller selects a registered built-in analyzer"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};

    // docs/specs/native-english-analyze AC-3
    #[test]
    fn setup_refuses_one_byte_below_and_runs_at_its_reservation_limit() {
        for (name, expected) in [
            ("english", "run"),
            ("simple", "running"),
            ("whitespace", "Running"),
            ("stop", "running"),
        ] {
            for max_text_bytes in [0_usize, 4097] {
                let required = max_text_bytes.saturating_mul(3).saturating_add(SETUP_BYTES);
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
                                .map_err(|e| RestError::circuit_breaking(&e, "English setup"))?,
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
