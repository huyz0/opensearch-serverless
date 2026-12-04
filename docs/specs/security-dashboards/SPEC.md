# Security: `dashboardsinfo` and `tenancy/config`

## Serves

Stock-client compatibility sweep, gaps S-1 and S-2 (high impact for Dashboards): the Dashboards security plugin calls `GET /_plugins/_security/dashboardsinfo` at login and `GET /_plugins/_security/api/tenancy/config` for its multi-tenancy settings page; both answered 400 "no handler", which breaks login on a security-enabled node.

## Change

- `GET /_plugins/_security/dashboardsinfo` answers any authenticated caller: `user_name`, `not_fail_on_forbidden_enabled` (false), `opensearch_dashboards_mt_enabled` (false), `opensearch_dashboards_index` (`.kibana`), `opensearch_dashboards_server_user` (`kibanaserver`), `multitenancy_enabled` (false), `private_tenant_enabled` (false), `default_tenant` (`""`), `sign_in_options` (`["BASIC"]`). The values are those the recorded 3.10.0 `securityconfig` answer holds for a node with tenancy off, which is what `securityconfig` here already says.
- `GET /_plugins/_security/api/tenancy/config` answers administrators with `multitenancy_enabled`, `private_tenant_enabled`, `default_tenant` and `sign_in_options`; others get the plugin's 403.
- `PUT /_plugins/_security/api/tenancy/config` by an administrator is 501 `not_implemented`: tenancy here is a check, not isolation, and is off.
- **Unverified:** the exact key set of both answers is from the plugin source as remembered; the repo's recording holds neither route. Dashboards reads the keys above.

## Acceptance criteria

- AC-1: `dashboardsinfo` answers the keys above to an administrator and to a user with no role, and 401 without credentials.
- AC-2: `tenancy/config` GET answers an administrator and is 403 for a user without `all_access`; PUT is 501.

## Test plan

`crates/node/tests/server/security_dashboards.rs` (including a test that the answers agree with `securityconfig`'s `kibana` block), observed red (no handler) before the routes.

## S3 request budget

None beyond what any security request already costs: the answer is built from constants and the caller's identity, from the cached authentication snapshot.

## Decision record

[ADR 0122](../../adr/0122-dashboards-login-routes-report-tenancy-off.md), accepted after two independent reviews that agreed.

## Switch

None: the routes exist where security is on. No measured downside.
