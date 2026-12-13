//! Size JSON output and reserve every buffer allocation before growing it.

use oss_rest::{Body, RestError};

/// Jackson's string escaping, including the surrounding quotes.
pub(super) fn string_bytes(text: &str) -> usize {
    text.bytes().fold(2_usize, |n, byte| {
        n.saturating_add(match byte {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 2,
            0..=31 => 6,
            _ => 1,
        })
    })
}

pub(super) fn reserve(
    out: &mut String,
    additional: usize,
    body: &mut Body<'_>,
) -> Result<(), RestError> {
    grow(out, additional, |bytes| body.reserve(bytes))
}

fn grow<E>(
    out: &mut String,
    additional: usize,
    reserve: impl FnOnce(usize) -> Result<(), E>,
) -> Result<(), E> {
    let needed = out.len().saturating_add(additional);
    if needed > out.capacity() {
        let capacity = needed.max(out.capacity().saturating_mul(2));
        reserve(capacity)?;
        // ALLOC: the new capacity is reserved before allocation. Earlier
        // capacity charges remain held, covering both buffers during growth.
        // Geometric growth keeps their sum below twice the final capacity.
        out.reserve_exact(capacity.saturating_sub(out.len()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};

    // docs/specs/analyze-output-budget AC-1
    #[test]
    fn escaped_size_matches_the_writer_for_controls_quotes_and_utf8() {
        let ascii: String = (0_u8..=127).map(char::from).collect();
        for text in [
            "",
            ascii.as_str(),
            "plain",
            "\"\\\n\r\t\u{8}\u{c}",
            "𐐀 café İ",
        ] {
            let mut encoded = String::new();
            oss_doc::mapping::json::write_str(&mut encoded, text);
            assert_eq!(string_bytes(text), encoded.len());
        }
    }

    // docs/specs/analyze-output-budget AC-2
    #[test]
    fn exact_capacity_is_admitted_and_one_byte_below_refuses_before_growth() {
        for limit in [55, 56] {
            let budget = MemoryBudget::new(
                &BudgetConfig::new(1024)
                    .with_pool(Pool::RequestBodies, limit)
                    .unwrap(),
            );
            let mut charge = budget.try_reserve(Pool::RequestBodies, 0).unwrap();
            let mut out = String::new();
            grow(&mut out, 13, |n| charge.try_grow(n)).unwrap();
            out.push_str("{\"tokens\":[");
            let before = out.clone();
            let capacity = out.capacity();
            let result = grow(&mut out, 32, |n| charge.try_grow(n));
            assert_eq!(out, before);
            if limit == 55 {
                assert!(result.is_err());
                assert_eq!(out.capacity(), capacity);
                assert_eq!(budget.in_use(Pool::RequestBodies), 13);
            } else {
                result.unwrap();
                assert_eq!(out.capacity(), 43);
                assert_eq!(budget.in_use(Pool::RequestBodies), 56);
            }
            drop(charge);
            assert_eq!(budget.in_use(Pool::RequestBodies), 0);
        }
    }

    // docs/specs/analyze-output-budget AC-2
    #[test]
    fn growth_is_geometric_and_sufficient_for_each_append() {
        let mut out = String::new();
        let mut charged = 0_usize;
        for n in 0_usize..128 {
            grow(&mut out, n, |bytes| {
                charged = charged.saturating_add(bytes);
                Ok::<_, ()>(())
            })
            .unwrap();
            let capacity = out.capacity();
            out.extend(std::iter::repeat_n('x', n));
            assert_eq!(out.capacity(), capacity);
            assert!(charged >= capacity);
            assert!(charged <= capacity.saturating_mul(2));
        }
    }

    // docs/specs/analyze-output-budget AC-2
    #[test]
    fn overflow_is_refused_before_allocating_or_changing_the_text() {
        let mut out = String::from("x");
        let capacity = out.capacity();
        let result = grow(&mut out, usize::MAX, |bytes| {
            assert_eq!(bytes, usize::MAX);
            Err(())
        });
        assert_eq!(result, Err(()));
        assert_eq!(out, "x");
        assert_eq!(out.capacity(), capacity);
    }
}
