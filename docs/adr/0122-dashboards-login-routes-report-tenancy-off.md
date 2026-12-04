# 0122: The Dashboards login routes report tenancy off

**Status:** Accepted after two independent reviews, 2026-12-04. Each reviewer was briefed with the code and the options, not the author's choice, and both picked the same one.

## Context

The Dashboards security plugin calls `GET /_plugins/_security/dashboardsinfo` at login and `GET|PUT /_plugins/_security/api/tenancy/config` on its multi-tenancy page; all answered 400 "no handler", leaving a required capability call unavailable on a security-enabled node. Multi-tenancy here is a header check only: saved objects are not isolated per tenant, and the node's `securityconfig` already reports it off.

## Decision

1. `dashboardsinfo` answers any authenticated caller (`Rule::Open`, as `authinfo`): constants for the tenancy-off node, plus the caller's own name. Nothing is exposed that `authinfo` does not.
2. `tenancy/config` GET answers administrators with the same tenancy-off values; others get the plugin's 403. The route is administrator-only by the authorization table and again in the handler.
3. `PUT tenancy/config` by an administrator is 501 `not_implemented`: stock accepts it, this node cannot honour it, and a 403 "Access denied" would misreport why. Accepting and storing it was rejected because nothing would enforce the setting and Dashboards would show tenancy as on.
4. The tenancy values equal the `kibana` block of the recorded `securityconfig` answer; a test keeps the two from drifting.

## Consequences

- These routes provide metadata consumed by Dashboards. They alone do not prove a real login or saved-object migration; tenancy remains off.
- The key sets of both answers are from the plugin source as remembered, not a recording; the spec says so.
- No object-store request: the answers come from constants and the cached authentication snapshot.

## Reviewers

Both picked this option (any signed-in caller for `dashboardsinfo`, administrators for the config read, 501 on the write) and verified the authorization rows. Their notes: the constants duplicate `securityconfig`'s block (now tested); the no-credentials 401 depends on the guard (pinned by the existing test); the unverified key sets stay flagged.

## Amendment: pinned methods and truthful fields (2026-12-04)

Status: Accepted after two independent security/quality reviews.

The pinned Security 3.10.0.0 source at
`45ba0787d56b0958c6ab39c984ed83f8ec064c8a` declares read-only POST as well as
GET for dashboardsinfo. Its fifteen-key response and the tenancy config's
five-key response supersede the remembered key sets above. Both now include
empty preferred_tenants. Unsupported resource sharing and API-token issuance
are false, with token duration zero. BASIC is the implemented browser flow;
bearer verification does not imply browser redirect support.

The advertised password rule is derived from this node's minimum Unicode-char
count rather than copying stock's unimplemented character-class policy. The
ECMAScript pattern counts a valid UTF-16 surrogate pair as one Rust character,
including line breaks, without requiring caller-supplied regex flags. The
backend policy does not change. Duration zero intentionally describes the
unsupported issuer rather than the inactive duration in the recorded config.

Information reads refuse nonempty bodies with typed 400. This safe refusal is
explicit; stock body-error equivalence is not claimed. GET/POST share one
handler and authorization row, all answers remain from constants plus the
admitted identity, and no state, polling, cache or fan-out is added. A two-node
warm request/byte budget covers successful reads and refusals.

A real Dashboards login is a separate verification step. The matching plugin
3.10.0.0 at `1fc47a4af335a57d5ac847296deed992ca371972` targets Dashboards 3.10.0.
Its source API contract is evidence, not a stock HTTP recording or UI test.
The later bounded isolated pass successfully pulled and started the official
3.10.0 Docker image with Security enabled and multi-tenancy off. It reached
saved-object migration, then exited 1 after `.kibana_1` creation returned HTTP
400 `mapper_parsing_exception: root option [_meta]`. Actual UI login and an
end-to-end UI S3 budget remain unverified. The earlier archive HEAD 403 did not
establish artifact inaccessibility. No migration check, Security setting or
backend response was weakened or fabricated. The historical API/source and
scoped metadata-budget evidence remains distinct from UI verification and
from future exact-head publication gates.
