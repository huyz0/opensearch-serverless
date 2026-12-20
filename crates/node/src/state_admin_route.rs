//! `GET` and `PUT /_serverless/state/members`: the members of the state
//! role's group 1 and the ones the operator wants. `GET` and
//! `PUT /_serverless/state/pool`: the nodes data groups are placed on and
//! their replica count (`replicas=3,4=node-4@a,...`, ADR 0909); writing it
//! moves data groups toward their place, one step a pass. The `PUT` body is
//! `id=node,id=node` (1 to 7 pairs); group 1's leader brings the group to
//! it one single-server step at a time, so the answer says the wish was
//! recorded, not that the change is done: read it again to see. Answers
//! 503 on a node that does not run the state role, or while group 1 has no
//! leader.

use std::sync::{Arc, OnceLock};

use oss_rest::{Exception, JSON, Method, Request, Response, RestError, RouteError, Router};

use crate::route_util::read_body_or;
use crate::state_role::{AdminError, StateAdmin};

/// Where boot puts the admin once the state role runs.
pub type AdminSlot = Arc<OnceLock<Arc<StateAdmin>>>;

/// The longest body: seven pairs of long names.
const MAX_BODY: usize = 4 << 10;
const PATH: &str = "/_serverless/state/members";
/// The longest pool body: 512 entries of 255-byte names and zones.
const MAX_POOL_BODY: usize = 288 << 10;
const POOL_PATH: &str = "/_serverless/state/pool";

fn refuse(status: u16, kind: &'static str, reason: &str) -> RestError {
    RestError::exception(status, Exception::new(kind, reason))
}

fn admin(slot: &AdminSlot) -> Result<&Arc<StateAdmin>, RestError> {
    slot.get().ok_or_else(|| {
        refuse(
            503,
            "state_role_unavailable_exception",
            "this node does not run the state role",
        )
    })
}

fn failed_pool(e: &AdminError) -> RestError {
    match e {
        AdminError::Invalid => refuse(
            400,
            "illegal_argument_exception",
            "the body is `replicas=<1|3|5|7>,id=node[@zone],...`: at least `replicas` and at most \
             512 entries, ids above 0 and names not repeated, zones on every entry or on none",
        ),
        other => failed(other),
    }
}

fn failed(e: &AdminError) -> RestError {
    match e {
        AdminError::Invalid => refuse(
            400,
            "illegal_argument_exception",
            "the body is `id=node,id=node`: 1 to 7 pairs, ids not repeated, names not empty",
        ),
        AdminError::Conflict => refuse(
            409,
            "version_conflict_engine_exception",
            "another change of the wanted members won, or this one already applied; read and retry",
        ),
        AdminError::Refused(why) => refuse(400, "illegal_argument_exception", why),
        AdminError::Unavailable => refuse(
            503,
            "state_role_unavailable_exception",
            "the state group did not answer",
        ),
    }
}

/// Mounts the routes on `router` and returns it with the slot boot fills.
///
/// # Errors
/// A route registered twice.
pub fn mount(router: Router) -> Result<(Router, AdminSlot), RouteError> {
    let slot = AdminSlot::default();
    Ok((routes(router, Arc::clone(&slot))?, slot))
}

/// Mounts the routes on `router`, answering through `slot`.
///
/// # Errors
/// A route registered twice.
pub fn routes(router: Router, slot: AdminSlot) -> Result<Router, RouteError> {
    let reading = Arc::clone(&slot);
    let pool_reading = Arc::clone(&slot);
    let pool_writing = Arc::clone(&slot);
    router
        .route(
            Method::Get,
            PATH,
            &[],
            move |_req: &mut Request<'_>, resp: &mut Response<'_>| {
                let body = admin(&reading)?.describe().map_err(|e| failed(&e))?;
                resp.send(200, JSON, body.as_bytes())
            },
        )?
        .route(
            Method::Put,
            PATH,
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let admin = admin(&slot)?;
                let body = read_body_or(req, MAX_BODY, &|| {
                    refuse(413, "illegal_argument_exception", "the body is over 4 KiB")
                })?;
                admin.set(&body).map_err(|e| failed(&e))?;
                resp.send(200, JSON, br#"{"acknowledged":true}"#)
            },
        )?
        .route(
            Method::Get,
            POOL_PATH,
            &[],
            move |_req: &mut Request<'_>, resp: &mut Response<'_>| {
                let body = admin(&pool_reading)?
                    .describe_pool()
                    .map_err(|e| failed_pool(&e))?;
                resp.send(200, JSON, body.as_bytes())
            },
        )?
        .route(
            Method::Put,
            POOL_PATH,
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let admin = admin(&pool_writing)?;
                let body = read_body_or(req, MAX_POOL_BODY, &|| {
                    refuse(
                        413,
                        "illegal_argument_exception",
                        "the body is over 288 KiB",
                    )
                })?;
                admin.set_pool(&body).map_err(|e| failed_pool(&e))?;
                resp.send(200, JSON, br#"{"acknowledged":true}"#)
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_without_the_role_and_each_failure_answer_their_status() {
        let slot = AdminSlot::default();
        assert_eq!(admin(&slot).err().map(|e| e.status()), Some(503));
        assert_eq!(failed(&AdminError::Invalid).status(), 400);
        assert_eq!(failed(&AdminError::Conflict).status(), 409);
        assert_eq!(failed(&AdminError::Refused("no")).status(), 400);
        assert_eq!(failed(&AdminError::Unavailable).status(), 503);
        assert_eq!(failed_pool(&AdminError::Invalid).status(), 400);
        assert_eq!(failed_pool(&AdminError::Conflict).status(), 409);
    }
}
