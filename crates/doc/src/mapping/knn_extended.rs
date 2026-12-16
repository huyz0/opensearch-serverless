//! Which parameters an `extended` k-NN method takes.

use super::json::Json;

/// Whether an extended method's parameters are the ones it takes: none, or
/// `quantizer`, for `ivf` (`bbq`, `osq4`, `erq2`, `erq3`, `erq4` or
/// `auto`), and for `disk_hnsw` (`bbq`, `nibble` or `int7`).
pub(super) fn extended_params_ok(name: &str, params: &[(String, Json)]) -> bool {
    match params {
        [] => true,
        [(key, Json::Str(value))] if key == "quantizer" => match name {
            "disk_hnsw" => matches!(value.as_str(), "bbq" | "nibble" | "int7"),
            "ivf" => matches!(
                value.as_str(),
                "bbq" | "osq4" | "erq2" | "erq3" | "erq4" | "auto"
            ),
            _ => false,
        },
        _ => false,
    }
}
