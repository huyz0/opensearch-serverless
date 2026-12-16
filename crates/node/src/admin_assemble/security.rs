//! The security routes and request guards a node assembles.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_mem::MemoryBudget;
use oss_rest::Router;

use crate::assemble::{AssembleError, Config};
use crate::get_route::security::Security;
use crate::security_auth::{AuthGuard, Authenticator};
use crate::security_authz::RouteAuthorizer;
use crate::security_route::{self, SecurityService};
use crate::security_state::{Clock, SecurityState};

/// The security routes and request guards over one configuration snapshot.
pub(super) fn security(
    router: Router,
    store: &Arc<dyn BlobStore>,
    config: &Config,
    budget: &MemoryBudget,
    cluster: &Arc<crate::cluster_route::ClusterService>,
) -> Result<(Router, Security), AssembleError> {
    let admin = config.security_admin.clone().ok_or_else(|| {
        AssembleError::Security(
            "serverless.security.enabled needs an administrator (OSS_SECURITY_ADMIN_USER and OSS_SECURITY_ADMIN_HASH)"
                .to_owned(),
        )
    })?;
    if bcrypt::verify("", &admin.1).is_err() {
        return Err(AssembleError::Security(
            "OSS_SECURITY_ADMIN_HASH is not a bcrypt hash".to_owned(),
        ));
    }
    if config.security_refresh_millis < 1000 {
        return Err(AssembleError::Security(
            "the security refresh interval is at least 1 s".to_owned(),
        ));
    }
    let clock: Clock = Arc::new(crate::clock::monotonic_millis);
    // Recovery: a node started with this set neither reads nor writes the stored
    // configuration, so a bad document cannot keep an operator out.
    let stored = std::env::var_os("OSS_SECURITY_IGNORE_STORED_CONFIG").is_none();
    let live = Arc::clone(&config.live.security);
    let mut state = SecurityState::new(
        store,
        &config.base,
        config.pit_buffer_bytes,
        config.security_refresh_millis,
        admin,
        budget,
        Arc::clone(&clock),
    )
    .map_err(AssembleError::Security)?
    .with_runtime(Arc::clone(&live))
    .with_deployment(config.deployment.clone())
    .with_tenancy(crate::security_tenant::Tenancy {
        enabled: Arc::clone(&config.live.tenancy),
        private: Arc::clone(&config.live.private_tenant),
    });
    if stored {
        state = state
            .with_stored_config(store, &config.base, budget)
            .map_err(AssembleError::Security)?;
    }
    let state = Arc::new(state);
    let mut service = SecurityService::new(
        store,
        &config.base,
        config.pit_buffer_bytes,
        config.security_bcrypt_cost,
    )
    .map_err(|e| AssembleError::Store(e.to_string()))?
    .with_state(Arc::clone(&state))
    .with_cluster(Arc::clone(cluster))
    .with_runtime(live);
    if stored {
        service = service
            .with_stored_config(store, &config.base)
            .map_err(|e| AssembleError::Store(e.to_string()))?;
    }
    let service = match &config.security_ldap {
        Some(l) => service.with_ldap(l.clone()),
        None => service,
    };
    let saml = saml_slot(config);
    let service = service.with_saml(Arc::clone(&saml));
    let service = Arc::new(match &config.security_jwt {
        Some(crate::security_setting::JwtSettings {
            keys: crate::security_setting::Keys::Discovered(d),
            rules,
        }) => service.with_openid(rules.clone(), d.url.clone()),
        other => service.with_jwt_rules(other.as_ref().map(|j| j.rules.clone())),
    });
    let gate = Arc::clone(&service);
    let boot = config.security_saml.clone();
    cluster.with_security_admin(
        Box::new(move |req| Ok(gate.admin_only(req)?.map(|a| (a.status, a.body)))),
        Box::new(move |merged| {
            use oss_types::settings::Source as _;
            crate::security_setting::knobs::check_merged(merged)?;
            let pairs = merged.with_prefix(crate::security_runtime::SAML_PREFIX);
            let get = |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| (*v).to_owned())
            };
            match crate::security_setting::saml::saml_settings(&get, &boot)? {
                Some(crate::security_saml::settings::SamlSettings {
                    metadata: crate::security_saml::settings::Metadata::Content(xml),
                    idp_entity_id,
                    ..
                }) => crate::security_saml::metadata::parse(&xml, &idp_entity_id).map(drop),
                _ => Ok(()),
            }
        }),
    );
    let obo = match std::env::var("OSS_SECURITY_OBO_KEY") {
        Ok(key) => {
            let previous = std::env::var("OSS_SECURITY_OBO_KEY_PREVIOUS").ok();
            let now: crate::security_jwt::WallClock = Arc::new(crate::security_jwt::wall_secs);
            Some(Arc::new(
                crate::security_tokens::Obo::new(
                    &key,
                    previous.as_deref(),
                    now,
                    config.deployment.as_deref(),
                )
                .map_err(AssembleError::Security)?,
            ))
        }
        Err(_) => None,
    };
    let certs = config.security_certs.clone().unwrap_or_else(|| {
        Arc::new(crate::security_certs::Certificates::new(
            &config.node_id,
            "",
        ))
    });
    let router =
        security_route::all(router, &service, &state, &certs).map_err(AssembleError::Route)?;
    let router = security_route::token_routes(router, &service, obo.clone())
        .map_err(AssembleError::Route)?;
    let audit = if stored {
        crate::security_audit::Audit::start_with(
            config.security_audit.clone(),
            None,
            Box::new(crate::security_audit::wall_millis),
            Some((Arc::clone(&state), Arc::clone(&config.live.security))),
        )
    } else {
        crate::security_audit::Audit::for_node(config.security_audit.clone())
    }
    .map_err(AssembleError::Security)?;
    let _ = config.write_audit.set(Arc::clone(&audit));
    let router = crate::security_route::audit_routes(router, &service, &audit)
        .map_err(AssembleError::Route)?;
    let router = crate::security_route::reload_routes(router, &service, &state, (&certs, &audit))
        .map_err(AssembleError::Route)?;
    let authorizer = RouteAuthorizer::new(Arc::clone(&state))
        .with_audit(Arc::clone(&audit))
        .with_system(crate::security_authz::SystemGuard::live(Arc::clone(
            &config.live.system_indices,
        )));
    if config.security_jwt.is_none()
        && (config.security_front.jwt_header.is_some()
            || config.security_front.jwt_url_parameter.is_some())
    {
        return Err(AssembleError::Security(
            "serverless.security.authn.jwt.header and .url_parameter need a JWT or OIDC domain"
                .into(),
        ));
    }
    let mut authenticator = Authenticator::new(Arc::clone(&state), Arc::clone(&clock))
        .with_domain(config.security_jwt.as_ref())
        .with_front(&config.security_front, Arc::clone(&clock));
    if let Some(settings) = &config.security_ldap {
        let directory =
            crate::security_ldap::Ldap::new(settings.clone()).map_err(AssembleError::Security)?;
        authenticator = authenticator.with_directory(directory);
        if let Some(authz) = &settings.authz {
            let ldap = crate::security_ldap::Ldap::new(settings.clone())
                .map_err(AssembleError::Security)?;
            let roles = crate::security_ldap_authz::DirectoryRoles::new(
                Arc::new(ldap),
                authz.clone(),
                Arc::clone(&state),
                clock,
            );
            authenticator = authenticator.with_directory_roles(Arc::new(roles));
        }
    }
    if let Some(obo) = obo {
        authenticator = authenticator.with_obo(obo, Arc::clone(&config.live.security));
    }
    // The keytab is a node-local secret; the principals and skew are cluster settings (ADR 0192).
    if let Ok(path) = std::env::var(crate::security_kerberos::KEYTAB_VAR) {
        let acceptor = crate::security_kerberos::Acceptor::from_file(std::path::Path::new(&path))
            .map_err(AssembleError::Security)?;
        authenticator =
            authenticator.with_kerberos(Arc::new(acceptor), Arc::clone(&config.live.security));
    }
    let runtime = Arc::downgrade(&config.live.security);
    let follow = Arc::clone(&saml);
    let followed = config.live.security.on_change(Box::new(move |_| {
        follow.follow(&|| {
            runtime
                .upgrade()
                .map(|r| r.current().saml.clone())
                .unwrap_or_default()
        });
    }));
    if !followed {
        return Err(AssembleError::Security(
            "the security settings already have a SAML follower".to_owned(),
        ));
    }
    authenticator = authenticator.with_saml(saml);
    let router = crate::security_proxy::proxy_headers(router, &authenticator);
    let guard = AuthGuard(Arc::new(authenticator), Some(Arc::clone(&audit)));
    let router = router
        .with_guard(Arc::new(guard))
        .with_authorizer(Arc::new(authorizer));
    // Compliance events need the stored audit document (docs/adr/0193).
    let router = if stored {
        router.with_response_hook(Arc::new(
            crate::security_audit::internal::InternalConfig::new(
                Arc::clone(&audit),
                &config.node_id,
            ),
        ))
    } else {
        router
    };
    Ok((router, Security { state, audit }))
}

/// The SAML slot, which follows the `plugins.security.saml.*` settings: URL metadata is
/// fetched with a 1 MiB bound by the domain's own task, through a lookup that reaches private
/// addresses only when its setting allows (docs/adr/0146).
fn saml_slot(config: &Config) -> Arc<crate::security_saml::slot::SamlSlot> {
    let bound = crate::security_saml::metadata::MAX_METADATA as u64;
    crate::security_saml::slot::SamlSlot::new(
        config.security_saml.clone(),
        Arc::new(move |private| crate::security_fetch::guarded_fetch(bound, private)),
        Arc::new(crate::security_jwt::wall_secs),
    )
}
