//! Operator access changes commit one descriptor generation. A committed
//! setting gives no evidence that previously admitted operations have drained.
use super::{
    JSON, Method, Request, Response, RestError, RouteError, Router, SettingsService, read_body,
};
use oss_format::CLOSED_KEY;
use std::sync::Arc;

pub(super) enum Update {
    Settings(bool),
    Access,
}

impl Update {
    pub(super) fn attempts(&self) -> u32 {
        match self {
            Self::Settings(_) => super::ATTEMPTS,
            Self::Access => 1,
        }
    }

    // Check the very generation that will be swapped. Restore completion
    // writes back the original settings and would erase an intervening change.
    pub(super) fn check(
        &self,
        index: &str,
        settings: &[u8],
        requested: &[super::Setting],
    ) -> Result<bool, RestError> {
        if let Self::Settings(preserve) = self {
            return Ok(*preserve);
        }
        if oss_format::is_restoring(settings) {
            return Err(super::refuse(
                409,
                "version_conflict_engine_exception",
                oss_format::RESTORING_WHY,
            ));
        }
        super::metadata_blocked(index, settings, requested)?;
        Ok(false)
    }
}

#[derive(Clone, Copy)]
enum Action {
    Block,
    Close,
    Open,
}

pub(super) fn routes(
    mut router: Router,
    service: &Arc<SettingsService>,
) -> Result<Router, RouteError> {
    for (method, path, action) in [
        (Method::Put, "/{index}/_block/{block}", Action::Block),
        (Method::Post, "/{index}/_close", Action::Close),
        (Method::Post, "/{index}/_open", Action::Open),
    ] {
        let service = Arc::clone(service);
        router = router.route(
            method,
            path,
            &["master_timeout", "cluster_manager_timeout", "timeout"],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.access(req, resp, action),
        )?;
    }
    Ok(router)
}

impl SettingsService {
    fn access(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        action: Action,
    ) -> Result<(), RestError> {
        read_body(req, 0, "index access changes take no body")?;
        let index = req.path_param("index").unwrap_or_default().into_owned();
        // Name validation also refuses _all, comma lists and wildcards.
        if oss_meta::validate_index_or_alias(&index).is_err() {
            return Err(RestError::illegal_argument("specify one concrete index"));
        }
        let key = match action {
            Action::Block => match req.path_param("block").as_deref() {
                Some("read") => "index.blocks.read",
                Some("write") => "index.blocks.write",
                Some("metadata") => "index.blocks.metadata",
                Some("read_only") => "index.blocks.read_only",
                _ => {
                    return Err(RestError::illegal_argument(
                        "expected read, write, metadata or read_only",
                    ));
                }
            },
            Action::Close | Action::Open => CLOSED_KEY,
        };
        req.body()
            .reserve(self.buffer_bytes.saturating_mul(2).saturating_add(4096))?;
        // ALLOC: one setting, two reserved descriptor buffers and one response name.
        let value = (!matches!(action, Action::Open)).then(|| "true".to_owned());
        let mut read = vec![0; self.buffer_bytes];
        let mut write = vec![0; self.buffer_bytes];
        // A conflict may be a delete and recreate. Leave retry to the caller.
        self.update_one(
            &index,
            &[(key.to_owned(), value)],
            Update::Access,
            &mut read,
            &mut write,
        )?;
        let mut out = String::from(r#"{"acknowledged":true,"shards_acknowledged":false"#);
        let mut name = String::new();
        let visible = req
            .raw_path_params()
            .find(|(k, _)| *k == "index")
            .map(|(_, v)| v)
            .unwrap_or_default();
        oss_doc::mapping::json::write_str(&mut name, &visible);
        match action {
            Action::Open => (),
            Action::Close => {
                out.push_str(r#","indices":{"#);
                out.push_str(&name);
                out.push_str(r#":{"closed":true}}"#);
            }
            Action::Block => {
                out.push_str(r#","indices":[{"name":"#);
                out.push_str(&name);
                out.push_str(r#","blocked":true}]"#);
            }
        }
        out.push('}');
        resp.send(200, JSON, out.as_bytes())
    }
}

#[test]
fn access_state_never_retries_a_replaced_generation() {
    assert_eq!(Update::Access.attempts(), 1);
    assert_eq!(Update::Settings(false).attempts(), super::ATTEMPTS);
    assert_eq!(Update::Settings(true).attempts(), super::ATTEMPTS);
}
