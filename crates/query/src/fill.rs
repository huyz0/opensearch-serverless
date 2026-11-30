//! The PPL `fillnull` command: a constant in place of a missing value.

use crate::Error;
use crate::ast::Lit;
use crate::expr::Expr;
use crate::mapping::Mapping;
use crate::plan::{Column, Source, lookup};

/// Whether `lit` is a constant of the kind a field of SQL type `ty` holds.
fn fits(ty: &str, lit: &Lit) -> bool {
    matches!(
        (ty, lit),
        ("integer" | "long" | "short" | "byte", Lit::Int(_))
            | ("double" | "float", Lit::Int(_) | Lit::Float(_))
            | ("keyword" | "text", Lit::Str(_))
    )
}

/// Turns every plain column of a filled field into `ifnull(field, constant)`, keeping its type.
pub(crate) fn apply(
    fills: &[(String, Lit)],
    columns: &mut [Column],
    mapping: &Mapping,
) -> Result<(), Error> {
    for (name, lit) in fills {
        let field = lookup(mapping, name)?;
        if !fits(field.sql_type(), lit) {
            return Err(Error::unsupported(
                "a fillnull value must be a number for a numeric field and a string for a text one",
            ));
        }
        for c in columns
            .iter_mut()
            .filter(|c| c.source == Source::Field(name.clone()))
        {
            c.source = Source::Expr(Expr::Call(
                "ifnull".to_owned(),
                vec![Expr::Field(name.clone()), Expr::Lit(lit.clone())],
            ));
        }
    }
    Ok(())
}
