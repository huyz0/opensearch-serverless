//! The PPL `bin` command: a number replaced by the text range of its fixed-width bucket.

use serde_json::Value;

use crate::Error;
use crate::ast::{Item, Lit};
use crate::expr::Expr;
use crate::lexer::Kind;
use crate::mapping::Mapping;
use crate::parser::Parser;

/// The internal call name of one bucket label; no statement can spell it.
pub(crate) const CALL: &str = "bin:";

/// The field types a bucket label can be made of.
const NUMBERS: &[&str] = &[
    "byte",
    "short",
    "integer",
    "long",
    "float",
    "double",
    "half_float",
    "scaled_float",
];

/// The label of the bucket of `value` for a width of `width`: `"30-40"` for 34 and 10; null
/// for a value that is not a number or a width that is not above zero.
pub(crate) fn label(value: &Value, width: &Value) -> Value {
    let Some(w) = width.as_i64().filter(|w| *w > 0) else {
        return Value::Null;
    };
    let low = match (value.as_i64(), value.as_f64()) {
        (Some(n), _) => n.div_euclid(w).checked_mul(w),
        (_, Some(f)) => {
            // ALLOC: none; a float bucket start is a whole multiple of the width.
            let q = (f / w as f64).floor();
            if q.abs() < 9.0e15 {
                Some((q as i64).checked_mul(w)).flatten()
            } else {
                None
            }
        }
        _ => None,
    };
    match low.and_then(|l| l.checked_add(w).map(|h| (l, h))) {
        Some((l, h)) => Value::String(format!("{l}-{h}")),
        None => Value::Null,
    }
}

/// Refuses a `bin` over a field that is not a number, where the plugin buckets by time or
/// answers nothing.
pub(crate) fn check(expr: &Expr, mapping: &Mapping) -> Result<(), Error> {
    if let Expr::Call(name, args) = expr
        && name == CALL
        && let Some(arg) = args.first()
        && !NUMBERS.contains(&arg.sql_type(mapping).as_str())
    {
        return Err(Error::unsupported("bin takes a numeric field"));
    }
    Ok(())
}

impl Parser {
    /// `bin <field> span=<n> [as <name>]` after the `bin` word: the select item that makes
    /// the column, also recorded among the columns `eval` made.
    pub(crate) fn ppl_bin(
        &mut self,
        evals: &mut Vec<(String, Expr, String)>,
    ) -> Result<Item, Error> {
        let field = self.path()?;
        let mut width = None;
        let mut name = field.clone();
        loop {
            match self.peek().cloned() {
                Some(Kind::Word(w)) if w.eq_ignore_ascii_case("span") && width.is_none() => {
                    self.bump();
                    self.expect_sym("=")?;
                    let Some(Kind::Int(n)) = self.peek().cloned() else {
                        return Err(Error::unsupported("bin takes a whole number span"));
                    };
                    self.bump();
                    width = Some(n);
                }
                Some(Kind::Word(w)) if w.eq_ignore_ascii_case("as") => {
                    self.bump();
                    let Some(Kind::Word(n) | Kind::Quoted(n)) = self.peek().cloned() else {
                        return Err(self.ppl_error("Expecting a name"));
                    };
                    self.bump();
                    name = n;
                }
                Some(Kind::Sym("|")) | None => break,
                _ => {
                    return Err(Error::unsupported(
                        "bin takes span=<whole number> and as <name> only",
                    ));
                }
            }
        }
        let Some(width) = width else {
            return Err(Error::unsupported("bin needs span=<whole number>"));
        };
        if width <= 0 {
            return Err(Error::semantic("bin needs a span above zero"));
        }
        let expr = Expr::Call(
            CALL.to_owned(),
            vec![Expr::Field(field), Expr::Lit(Lit::Int(width))],
        );
        let text = format!("bin {name}");
        evals.retain(|(e, ..)| *e != name);
        evals.push((name.clone(), expr.clone(), text.clone()));
        Ok(Item::Expr(expr, Some(name), text))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::label;

    #[test]
    fn whole_numbers_keep_every_digit() {
        assert_eq!(label(&json!(34), &json!(10)), json!("30-40"));
        assert_eq!(label(&json!(-5), &json!(10)), json!("-10-0"));
        assert_eq!(
            label(&json!(9_007_199_254_740_993_i64), &json!(1)),
            json!("9007199254740993-9007199254740994")
        );
    }

    #[test]
    fn decimals_floor_to_the_bucket() {
        assert_eq!(label(&json!(-5.25), &json!(10)), json!("-10-0"));
        assert_eq!(label(&json!(99.99), &json!(10)), json!("90-100"));
    }

    #[test]
    fn a_bad_width_or_value_is_null() {
        assert_eq!(label(&json!(5), &json!(0)), json!(null));
        assert_eq!(label(&json!(5), &json!(-1)), json!(null));
        assert_eq!(label(&json!("x"), &json!(10)), json!(null));
        assert_eq!(label(&json!(9.0e15), &json!(1)), json!(null));
        assert_eq!(
            label(&json!(8.9e15), &json!(1)),
            json!("8900000000000000-8900000000000001")
        );
    }
}
