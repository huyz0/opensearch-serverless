# Spec: security whoami and health

`GET|POST /_plugins/_security/whoami` and `/_plugins/_security/health` exist on stock and were missing here (compat report SEC-4, SEC-5). Both answer a signed-in caller; neither touches the object store.

## Acceptance criteria

- AC-1: `whoami` answers `{"dn":null,"is_admin":b,"is_node_certificate_request":false}` with `b` true for a holder of `all_access` and false for another user, on GET and POST; a caller with no credentials gets 401.
- AC-2: `health` answers `{"message":null,"mode":"strict","status":"UP"}` on GET and POST for a signed-in caller; no credentials is 401.
- AC-3: both routes have a row in the authorization table (`every_registered_route_has_an_action_row`).

## Not covered

`whoamiprotected` and unauthenticated health probes: a load balancer probe must send credentials here.

## Differences from stock

`is_admin` is true for any holder of `all_access`; stock sets it only for admin-certificate callers (ADR 0125).
