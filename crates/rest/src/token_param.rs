//! A credential sent as a query parameter (stock's `jwt_url_parameter`): taken out of the
//! query before routing, so no handler, parameter check, error body or log sees it, and handed
//! to the guard alone.

use crate::router::Router;

impl Router {
    /// Takes query parameter `name` out of every request and hands its value to the guard.
    #[must_use]
    pub fn with_token_param(mut self, name: &str) -> Self {
        self.token_param = Some(name.into());
        self
    }

    /// The query parameter a token is taken from, if one is set.
    #[must_use]
    pub fn token_param(&self) -> Option<&str> {
        self.token_param.as_deref()
    }

    /// Whether any route, or every route, takes query parameter `name`: a credential
    /// parameter of that name would hide it.
    #[must_use]
    pub fn takes_param(&self, name: &str) -> bool {
        crate::checks::GLOBAL_PARAMS.contains(&name)
            || self.all_routes().any(|route| route.accepts(name))
    }
}

/// The query a request is routed with, which `kept` holds when the router's credential
/// parameter was taken out of it, and that parameter's value: empty when it does not decode,
/// so a sent but unreadable token is still a sent one.
pub(crate) fn split<'q>(
    router: &Router,
    query: &'q str,
    kept: &'q mut Option<String>,
) -> (&'q str, Option<String>) {
    let Some((rest, value)) = router.token_param.as_deref().and_then(|n| take(query, n)) else {
        return (query, None);
    };
    (kept.insert(rest).as_str(), Some(value))
}

/// The request target to show in an error body: `target` itself, or its path and `query`
/// when the credential parameter was taken out, so no error repeats the token.
pub(crate) fn shown_target<'t>(
    target: &'t str,
    path: &'t str,
    query: &str,
    taken: bool,
) -> std::borrow::Cow<'t, str> {
    if !taken {
        return std::borrow::Cow::Borrowed(target);
    }
    if query.is_empty() {
        return std::borrow::Cow::Borrowed(path);
    }
    // ALLOC: one copy of the request target, bounded by the request line; errors only.
    std::borrow::Cow::Owned(format!("{path}?{query}"))
}

/// The query without parameter `name`, and the decoded value of its last occurrence (empty
/// when it does not decode); `None` when the query does not hold it.
pub(crate) fn take(query: &str, name: &str) -> Option<(String, String)> {
    let named = |pair: &str| {
        let key = pair.split_once('=').map_or(pair, |(k, _)| k);
        crate::query::decode_component(key, true).is_ok_and(|k| k == name)
    };
    if !query.split('&').any(named) {
        return None;
    }
    // ALLOC: one copy of the query, bounded by the request line.
    let mut kept = String::with_capacity(query.len());
    let mut value = String::new();
    for pair in query.split('&') {
        if named(pair) {
            let raw = pair.split_once('=').map_or("", |(_, v)| v);
            // ALLOC: the token, bounded by the request line.
            value = crate::query::decode_component(raw, true)
                .map_or_else(|_| String::new(), std::borrow::Cow::into_owned);
        } else if !pair.is_empty() {
            if !kept.is_empty() {
                kept.push('&');
            }
            kept.push_str(pair);
        }
    }
    Some((kept, value))
}

#[cfg(test)]
mod tests {
    use super::take;

    #[test]
    fn the_parameter_is_taken_out_and_its_last_value_decoded() {
        assert_eq!(take("pretty&q=x", "token"), None);
        assert_eq!(
            take("q=x&token=a%2Eb&pretty&tok%65n=c.d", "token"),
            Some(("q=x&pretty".to_owned(), "c.d".to_owned()))
        );
        assert_eq!(take("token", "token"), Some((String::new(), String::new())));
        assert_eq!(
            take("token=%zz", "token"),
            Some((String::new(), String::new()))
        );
    }

    #[test]
    fn an_error_shows_the_target_without_the_parameter() {
        use super::shown_target;
        assert_eq!(shown_target("/a?t=x", "/a", "t=x", false), "/a?t=x");
        assert_eq!(shown_target("/a?t=x", "/a", "", true), "/a");
        assert_eq!(shown_target("/a?q=1&t=x", "/a", "q=1", true), "/a?q=1");
    }
}
