//! `generateonbehalfoftoken` and `apitokens`
//! ([ADR 0172](../../../../docs/adr/0172-on-behalf-of-and-api-tokens.md)).

use std::sync::Arc;

use oss_coordinator::security::{
    Answer, ApiToken, MAX_API_TOKENS, MAX_REQUEST_BYTES, Who, access_denied, doc_name,
    parse_request, valid_id,
};
use oss_doc::mapping::json::{Json, parse, write_str};
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};

use super::certs::CERTS_INFO_ACTION;
use super::reload::CERTS_RELOAD_ACTION;
use super::{SecurityService, failure, who_of};
use crate::route_util::{read_body, refuse};
use crate::security_audit::wall_millis;
use crate::security_tokens::{OBO_DEFAULT_SECS, OBO_MAX_SECS, Obo, issue};

fn error(status: u16, reason: &str) -> Answer {
    // ALLOC: one message a request.
    let mut text = String::new();
    write_str(&mut text, reason);
    Answer {
        status,
        // ALLOC: one message a request.
        body: format!(r#"{{"status":"error","reason":{text}}}"#),
    }
}

fn unavailable() -> RestError {
    refuse(
        503,
        "security_exception",
        "the security configuration is unavailable",
    )
}

/// The lifetime a request to mint an on-behalf-of token asks for, in seconds.
fn duration(body: &[u8]) -> Result<u64, Answer> {
    if body.is_empty() {
        return Ok(OBO_DEFAULT_SECS);
    }
    let Ok(Json::Obj(members)) = parse(body) else {
        return Err(error(400, "the body is not a JSON object"));
    };
    let mut secs = OBO_DEFAULT_SECS;
    for (key, value) in members {
        match (key.as_str(), value) {
            ("description", Json::Str(_)) => {}
            ("durationSeconds", Json::Num(n)) => {
                secs = n
                    .parse::<u64>()
                    .ok()
                    .filter(|s| (1..=OBO_MAX_SECS).contains(s))
                    .ok_or_else(|| error(400, "durationSeconds is 1 to 600"))?;
            }
            _ => return Err(error(400, &format!("unknown or mistyped key [{key}]"))),
        }
    }
    Ok(secs)
}

impl SecurityService {
    fn mint(&self, obo: &Obo, req: &mut Request<'_>) -> Result<Answer, RestError> {
        let (Some(state), Some(runtime)) = (&self.state, &self.runtime) else {
            return Ok(error(400, "on-behalf-of tokens are not enabled"));
        };
        if !runtime.current().obo_enabled {
            return Ok(error(400, "on-behalf-of tokens are not enabled"));
        }
        let Some(identity) = req.identity() else {
            return Ok(error(401, "sign in to mint a token"));
        };
        if identity.is_delegated() {
            return Ok(error(403, "a token cannot mint another token"));
        }
        let config = state.config().map_err(|_| unavailable())?;
        let who = who_of(req);
        let roles = config.backend_roles_of(who);
        if config.is_admin(who) || roles.is_empty() {
            return Ok(error(
                400,
                "this user has no backend roles to act on behalf of",
            ));
        }
        let (name, roles) = (who.name.to_owned(), roles.to_vec());
        let body = read_body(req, 1024, "the request is larger than 1 KiB")?;
        let secs = match duration(&body) {
            Ok(secs) => secs,
            Err(answer) => return Ok(answer),
        };
        let token = obo.mint(&name, &roles, secs, wall_millis() / 1000);
        // ALLOC: one answer a request.
        Ok(Answer {
            status: 200,
            body: format!(r#"{{"authenticationToken":"{token}","durationSeconds":{secs}}}"#),
        })
    }

    fn create_token(&self, req: &mut Request<'_>) -> Result<Answer, RestError> {
        let (Some(state), Some(set)) = (&self.state, &self.stored) else {
            return Ok(access_denied());
        };
        let body = read_body(req, MAX_REQUEST_BYTES, "the request is larger than 4 KiB")?;
        let request = match parse_request(&body) {
            Ok(r) => r,
            Err(answer) => return Ok(answer),
        };
        let config = state.config().map_err(|_| unavailable())?;
        if config.api_tokens().count() >= MAX_API_TOKENS {
            return Ok(error(400, "the cluster holds the most API tokens (100)"));
        }
        let held = Who::token("api_token", &request.roles);
        if config.all_access(held) || config.grants_admin(&config.roles_of(held)) {
            return Ok(error(400, "an API token cannot hold administrator access"));
        }
        let role = (!request.permissions.is_empty()).then(|| request.permissions.role());
        if let Some(role) = &role {
            let own = held.with_permissions(role);
            let lists = Who::token("api_token", &[]).with_permissions(role);
            if config.all_access(own)
                || [CERTS_INFO_ACTION, CERTS_RELOAD_ACTION]
                    .iter()
                    .any(|action| config.cluster_allows(lists, action))
            {
                return Ok(error(400, "an API token cannot hold administrator access"));
            }
            if !config.allows_role(who_of(req), role) {
                return Ok(error(
                    400,
                    "the token's permissions are not all held by its creator, without document or field rules",
                ));
            }
        }
        let Some(fresh) = issue() else {
            return Ok(error(500, "no randomness to make a token"));
        };
        let now = wall_millis();
        let token = ApiToken {
            id: fresh.id.clone(),
            name: request.name,
            creator: who_of(req).name.to_owned(),
            roles: request.roles,
            created: now,
            expires: request.lifetime.map(|l| now.saturating_add(l)),
            hash: fresh.hash,
            permissions: request.permissions,
            role,
            deployment: state.deployment().map(str::to_owned),
        };
        req.body().reserve(self.buffer_bytes)?;
        // ALLOC: one marker buffer a request, buffer_bytes, reserved above.
        let mut marker = vec![0u8; self.buffer_bytes];
        let put = self.not_mirrored().and_then(|()| {
            set.put(
                &doc_name(&token.id),
                token.to_stored().as_bytes(),
                true,
                &mut marker,
            )
        });
        self.changed();
        put.map_err(|e| failure(&e))?;
        let mut shown = token.render();
        shown.pop();
        // ALLOC: one answer a request.
        Ok(Answer {
            status: 200,
            body: format!(r#"{shown},"token":"{}"}}"#, fresh.token),
        })
    }

    fn list_tokens(&self) -> Result<Answer, RestError> {
        let Some(state) = &self.state else {
            return Ok(access_denied());
        };
        let config = state.config().map_err(|_| unavailable())?;
        let items: Vec<String> = config.api_tokens().map(ApiToken::render).collect();
        // ALLOC: one answer a request, at most 100 tokens.
        Ok(Answer {
            status: 200,
            body: format!(r#"{{"tokens":[{}]}}"#, items.join(",")),
        })
    }

    fn revoke_token(&self, req: &mut Request<'_>) -> Result<Answer, RestError> {
        let Some(set) = &self.stored else {
            return Ok(access_denied());
        };
        let id = req
            .path_param("id")
            .map(|i| i.into_owned())
            .ok_or_else(|| RestError::illegal_argument("an id is required"))?;
        if !valid_id(&id) {
            return Ok(error(400, "not an API token id"));
        }
        req.body().reserve(self.buffer_bytes)?;
        // ALLOC: one marker buffer a request, buffer_bytes, reserved above.
        let mut marker = vec![0u8; self.buffer_bytes];
        let gone = self
            .not_mirrored()
            .and_then(|()| set.delete(&doc_name(&id), &mut marker));
        self.changed();
        if gone.map_err(|e| failure(&e))? {
            Ok(Answer {
                status: 200,
                body: r#"{"status":"OK","message":"token revoked."}"#.to_owned(),
            })
        } else {
            Ok(error(404, "no such API token"))
        }
    }
}

/// The token routes: `generateonbehalfoftoken` for any signed-in user and
/// `apitokens` for administrators.
///
/// # Errors
///
/// A route registered twice.
pub fn token_routes(
    router: Router,
    service: &Arc<SecurityService>,
    obo: Option<Arc<Obo>>,
) -> Result<Router, RouteError> {
    router.mount_for("security", |router| {
        let mint = Arc::clone(service);
        let router = router.route(
            Method::Post,
            "/_plugins/_security/api/generateonbehalfoftoken",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let answer = match &obo {
                    Some(obo) => mint.mint(obo, req)?,
                    None => error(400, "on-behalf-of tokens are not enabled"),
                };
                resp.send(answer.status, JSON, answer.body.as_bytes())
            },
        )?;
        let (list, create) = (Arc::clone(service), Arc::clone(service));
        let router = router
            .route(
                Method::Get,
                "/_plugins/_security/api/apitokens",
                &[],
                move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                    let answer = match list.admin_only(req)? {
                        Some(refused) => refused,
                        None => list.list_tokens()?,
                    };
                    resp.send(answer.status, JSON, answer.body.as_bytes())
                },
            )?
            .route(
                Method::Post,
                "/_plugins/_security/api/apitokens",
                &[],
                move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                    let answer = match create.admin_only(req)? {
                        Some(refused) => refused,
                        None => create.create_token(req)?,
                    };
                    resp.send(answer.status, JSON, answer.body.as_bytes())
                },
            )?;
        let revoke = Arc::clone(service);
        router.route(
            Method::Delete,
            "/_plugins/_security/api/apitokens/{id}",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let answer = match revoke.admin_only(req)? {
                    Some(refused) => refused,
                    None => revoke.revoke_token(req)?,
                };
                resp.send(answer.status, JSON, answer.body.as_bytes())
            },
        )
    })
}
