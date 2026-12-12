//! The value check of a `constant_keyword` field.

use super::values::Taken;
use crate::mapping::MappingError;

/// `ConstantKeywordFieldMapper.validateConstantValue`: the document's value
/// must be the mapping's. The field is added to every document once the
/// document is read, so a value that passes adds nothing here.
pub(super) fn check(constant: &str, value: Option<String>) -> Result<Taken, MappingError> {
    match value {
        None => Err(MappingError::illegal_argument(
            "constant keyword field must have a value",
        )),
        Some(t) if t != constant => Err(MappingError::illegal_argument(&format!(
            "constant keyword field must have a value of [{constant}]"
        ))),
        Some(_) => Ok(Taken::Nothing),
    }
}
