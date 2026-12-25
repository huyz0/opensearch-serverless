//! Query parameters read as a Java 3.10.0 node reads them.

use oss_rest::{Request, RestError};

/// `RestRequest.paramAsBoolean`: absent is `default`, a bare `?name` is
/// true, otherwise only `true` and `false`.
///
/// # Errors
///
/// Any other value, with Java's message.
pub(crate) fn boolean(req: &Request<'_>, name: &str, default: bool) -> Result<bool, RestError> {
    match req.param(name).as_deref() {
        None => Ok(default),
        Some("" | "true") => Ok(true),
        Some("false") => Ok(false),
        Some(other) => Err(RestError::illegal_argument(format!(
            "Failed to parse value [{other}] as only [true] or [false] are allowed."
        ))),
    }
}

/// Whether `local` asks for this node's applied state.
///
/// # Errors
///
/// A `local` value Java refuses.
pub(crate) fn local(req: &Request<'_>) -> Result<bool, RestError> {
    boolean(req, "local", false)
}

/// `cluster_manager_timeout` and the deprecated `master_timeout`, checked
/// as `parseDeprecatedMasterTimeoutParameter` checks them. A local read
/// asks no cluster manager, so the values are only validated.
///
/// # Errors
///
/// A value that is not a time, or both parameters given.
pub(crate) fn manager_timeout(req: &Request<'_>) -> Result<(), RestError> {
    let current = req.param("cluster_manager_timeout");
    if let Some(v) = &current {
        crate::time_value::time_millis("cluster_manager_timeout", v)?;
    }
    if let Some(v) = req.param("master_timeout") {
        if current.is_some() {
            return Err(RestError::exception(
                400,
                oss_rest::Exception::new(
                    "parse_exception",
                    "Please only use one of the request parameters [master_timeout, cluster_manager_timeout].",
                ),
            ));
        }
        crate::time_value::time_millis("master_timeout", &v)?;
    }
    Ok(())
}

/// `Strings.splitStringByCommaToArray`: Java's `split(",")`, which trims
/// nothing and drops only trailing empty parts.
pub(crate) fn split(text: &str) -> Vec<&str> {
    // ALLOC: one slice a part of a request parameter.
    let mut parts: Vec<&str> = if text.is_empty() {
        Vec::new()
    } else {
        text.split(',').collect()
    };
    while parts.last().is_some_and(|p| p.is_empty()) {
        parts.pop();
    }
    parts
}

/// The names of a comma-separated path parameter, split as Java splits it.
pub(crate) fn names(req: &Request<'_>, name: &str) -> Vec<String> {
    req.path_param(name)
        .map(|v| split(&v).into_iter().map(str::to_owned).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::split;

    #[test]
    fn commas_split_as_javas_string_split() {
        assert_eq!(split(""), Vec::<&str>::new());
        assert_eq!(split("a, b,,c,,"), ["a", " b", "", "c"]);
        assert_eq!(split(",,"), Vec::<&str>::new());
    }
}
