# 0125: whoami and health answer any signed-in caller

**Status:** Accepted after two independent reviews, 2026-12-04. Each reviewer was briefed with the code and the options, not the author's choice, and both picked the same one.

## Context

Stock security serves `GET|POST /_plugins/_security/whoami` and `/health`; this node had no route for them.

## Decision

1. Both are `Rule::Open`: any authenticated caller, as `authinfo`. `whoami` exposes only the caller's own administrator bit (derived from the roles `authinfo` already shows); `health` is a constant `UP`.
2. `is_admin` is true for a holder of `all_access`; stock sets it only for admin-certificate callers. Without security state it is false (fail closed).
3. Unauthenticated health probes were rejected: a deliberate unauthenticated rule is not needed for the compatibility goal, and a probe can send credentials.

## Consequences

No object-store request; answers come from the cached configuration.

## Reviewers

Both picked `Rule::Open`, found nothing blocking, and asked for the fail-closed `is_admin` (done) and the role-based `is_admin` difference to be recorded (here and in the spec).
