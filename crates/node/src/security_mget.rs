//! Whole-document multi-get authorization against one policy per check.

use std::sync::Arc;

use oss_rest::{Exception, Request, RestError};

use crate::get_route::MultiGetAuthorizer;
use crate::security_audit::{Audit, Event};
use crate::security_setting::Category;
use crate::security_state::SecurityState;
use crate::security_tenant::{Refusal, access};
use crate::security_who::who;

const ACTION: &str = "indices:data/read/mget";

/// The state and audit sink shared by the authenticated route services.
pub(crate) struct Security {
    pub state: Arc<SecurityState>,
    pub audit: Arc<Audit>,
}

pub(crate) fn install(
    gets: &crate::get_route::GetService,
    security: Option<Security>,
) -> Result<Option<Arc<SecurityState>>, crate::assemble::AssembleError> {
    security
        .map(|security| {
            if !gets.set_mget_authorizer(Arc::new(MultiGetSecurity::new(
                Arc::clone(&security.state),
                security.audit,
            ))) {
                return Err(crate::assemble::AssembleError::Security(
                    "multi get authorization is already configured".to_owned(),
                ));
            }
            Ok(security.state)
        })
        .transpose()
}

pub(crate) struct MultiGetSecurity {
    state: Arc<SecurityState>,
    audit: Arc<Audit>,
}

fn forbidden() -> RestError {
    RestError::exception(
        403,
        Exception::new(
            "security_exception",
            "no unrestricted permissions for [indices:data/read/mget] on every requested name and alias target",
        ),
    )
}

impl MultiGetSecurity {
    pub(crate) fn new(state: Arc<SecurityState>, audit: Arc<Audit>) -> Self {
        Self { state, audit }
    }

    fn check(&self, req: &Request<'_>, names: &[&str]) -> Result<(), RestError> {
        let identity = req.identity().ok_or_else(forbidden)?;
        let config = self
            .state
            .config()
            .map_err(|_| RestError::simple(503, "The security configuration is unavailable"))?;
        let user = who(identity);
        access(&config, user, req.tenant(), self.state.tenancy()).map_err(
            |refusal| match refusal {
                Refusal::Malformed => RestError::simple(400, "Invalid securitytenant header"),
                Refusal::Forbidden(_) => forbidden(),
                Refusal::Unsupported => RestError::exception(
                    501,
                    Exception::new(
                        "unsupported_operation_exception",
                        "Named and private tenant namespaces are not isolated",
                    ),
                ),
            },
        )?;
        if names.is_empty() {
            return Err(forbidden());
        }
        match config.index_scope(user, ACTION, names) {
            None => Err(forbidden()),
            Some(scope)
                if scope.query.is_none()
                    && scope.include.is_empty()
                    && scope.hidden.is_empty()
                    && scope.masked.is_empty() =>
            {
                Ok(())
            }
            Some(_) => Err(RestError::exception(
                501,
                Exception::new(
                    "unsupported_operation_exception",
                    "Multi get cannot apply document or field restrictions",
                ),
            )),
        }
    }

    fn record_refusal(&self, req: &Request<'_>, error: RestError) -> RestError {
        if matches!(error.status(), 403 | 501) && self.audit.enabled(Category::MissingPrivileges) {
            self.audit.record(&Event {
                category: Category::MissingPrivileges,
                user: req.principal(),
                roles: req.identity().and_then(|identity| identity.token_roles()),
                method: req.method().as_str(),
                path: req.raw_path().split('?').next().unwrap_or(""),
                pattern: None,
                status: Some(error.status()),
                source: None,
                remote: req.remote_address().map(|a| a.ip()),
            });
        }
        error
    }
}

impl MultiGetAuthorizer for MultiGetSecurity {
    fn authorize(&self, req: &Request<'_>, names: &[&str]) -> Result<(), RestError> {
        self.check(req, names)
            .map_err(|error| self.record_refusal(req, error))
    }

    fn unresolved(&self, req: &Request<'_>) -> RestError {
        self.record_refusal(
            req,
            RestError::exception(
                501,
                Exception::new(
                    "unsupported_operation_exception",
                    "Multi get cannot authorize this index or alias resolution",
                ),
            ),
        )
    }
}

#[cfg(test)]
#[path = "security_mget_tests.rs"]
mod tests;
