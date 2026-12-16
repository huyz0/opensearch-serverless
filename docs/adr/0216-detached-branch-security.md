# 0216 Detached branch security

**Status** Accepted after independent review, 2026-12-15. Two independent
reviews compared live inheritance with registrations (current), live
inheritance on a refresh window, and detached security; both chose
detached and their corrections (sharded directories ride the cut,
credentials do not cross, fork authority is storage access, upgrade
refusal, withdrawn criteria kept) are folded in above.

## Context

A live branch is a point-in-time cut of its source (ADR 0213; spec AC-2,
AC-3). It sees the source's data as of the fork and never the source's
later writes. Its security is inherited live, though. A managed child
replaces the router's authorizer with a branch gateway
(`crates/node/src/boot/gateway.rs`). On every request the gateway:

- reads the source's current security configuration,
- checks a per-branch grant,
- and registers a ticket in the source's access register.

A source security or cluster-settings write fences that register. It
then waits up to 10 s for every gateway to drain or cancel its in-flight
requests and TLS streams, and answers 503 if they don't finish in time.

Interrupting work already running on a branch is the only thing this
machinery buys that a request-start check would not. Its costs:

- **Request path.** An admission costs 9 store requests on the emulator,
  or 6 when it joins a standing registration (pinned by
  `a_request_joining_a_standing_registration_skips_the_index_check`).
  Each registration adds a GET and a conditional PUT. The register is
  polled once a second while anything is tracked, idle keepalive TLS
  connections included.
- **Source writes.** Security and `_cluster/settings` writes wait on
  gateways and fail while any gateway is slow.
- **Reliability.** A gateway that dies without positive termination
  evidence strands its registrations, and source policy writes stay
  blocked until something clears them. Clearing them needs process
  supervision, per-host boot identities, external termination receipts
  and a peer recovery protocol. Both independent reviews kept ADR 0213
  Proposed partly for this reason.
- **Scope.** The machinery accounts for spec AC-18 and AC-20 to AC-37:
  19 of 44 criteria.

Comparable products give a branch or clone its own permissions after it
is created. The following are from their public documentation, not
tested:

- Snowflake: a table clone copies grants only with `COPY GRANTS`. A
  database or schema clone keeps the grants on the objects it contains,
  but not on the container itself.
- Databricks: a Unity Catalog shallow clone has access privileges
  separate from its source table.
- PlanetScale: passwords are per branch.
- Neon: roles belong to a branch, and a child branch diverges after
  creation.

None of them interrupts in-flight work on a branch when the parent's
permissions change.

## Decision

A branch owns its security from the fork onwards.

1. **Security rides the cut.** Add `security/` to the prefixes the live
   store journals (`LiveStore::indexed`).
   - The flat doc sets and the directory roots then join the cut, along
     with the sharded user and tenant directories (ADR 0190, under
     `shards/security/`, which are already journaled).
   - The fork captures security atomically with the data, at no extra
     cost and with no copy to race. It doesn't scale with users.
   - Cluster forks and scoped forks both inherit the source's `security/`
     and `shards/security/` keys through the cut.
   - Existing sources migrate once. The first open by a binary that
     journals `security/` publishes the current sets into the journal and
     records that it has done so. That costs one GET and one PUT per flat
     set and root, bounded by the existing limit on set counts.
2. **The branch diverges freely.** Writes on the child (users, roles,
   mappings, document and field rules) are copy-on-write like any other
   key and stay on the child. Source writes never reach an existing
   branch.
3. **Credentials do not cross.**
   - The child refuses API token documents inherited from the cut: a
     token is valid only on the deployment that issued it, so tokens are
     re-issued per branch.
   - On-behalf-of tokens carry the issuing deployment's ID as their
     audience, and a node refuses any other audience. A shared
     `OSS_SECURITY_OBO_KEY` then cannot replay tokens between source and
     branch.
   - Audit events on a child carry the branch name. A child whose audit
     sink is inherited from the source keeps it only if the operator
     confirms it at fork.
4. **Who may fork.** Forking stays an operator action that needs write
   access to the source's storage prefix, the same authority that can
   already read every blob. The how-to says so, and says that a child
   administrator can loosen document and field rules on data copied at
   the fork, exposing what the source hid. Granting fork rights is
   granting that.
5. **Retire the gateway.** Remove:
   - the managed child's deployment policy and gateway,
   - gateway registrations and the access register's drain fence,
   - cancellation polling and its relay,
   - gateway process and host supervision, and termination receipts,
   - `branch access` grants,
   - and the settings `serverless.branch.cancellation_peer`,
     `cancellation_poll_millis`, `gateway_max_operations` and
     `index_check_reuse_millis`.

   Source security and settings writes no longer consult the access
   register. Persisted values of the removed settings are ignored.
6. **Keep the data protections.** Pins, the collector's fencing of racing
   pins, journal cuts, retirement and the branch registry are unchanged.
   Sealed-prefix branches (ADR 0215) had no gateway; they now inherit
   their sealed base's security the same way, since the scope rule is
   shared.

## Upgrade

A gateway-era child depends on the source fence, which a new source
binary no longer runs. So:

- A new source refuses to open while its access register holds a
  registration or an unfinished policy fence. Grants alone are inert and
  do not block it.
- The operator first retires every gateway-era child, with the previous
  build; its `oss-node branch access-status` shows what remains.
- An existing source runs `oss-node branch journal-security` once before
  its first new fork; a fork before that is refused.
- A gateway-era child started by a new binary finds no `security/` keys
  in its cut, so it serves with an empty security configuration: only the
  static administrator gets in. That fails closed; retire such children
  rather than run them. (Amended at build: the first draft said such a
  child refuses to boot, which would need a per-fork marker the old cut
  does not have.)

## As built (2026-12-16)

The code review of the first build found four gaps; they are closed as
follows, and where the build differs from the decision above, this
section wins.

- **Migration (Decision 1).** Not on first open: an operator runs
  `oss-node branch journal-security` once. It LISTs the source's
  `security/` prefix once, copies each object into the journal, and
  swaps each copied register in the backing store to a fence value no
  security document parses. A node still on the backing copy then fails
  its next write (its generation is stale) and its next read (the fence
  is no set), instead of losing a change behind the journal; restart the
  source's nodes afterwards and run the command once more, which sweeps
  any register a node not yet restarted created meanwhile. The copy runs
  in passes, each a fresh LIST, until a pass fences no register, so a
  content blob written before its register was fenced is always copied.
  A rerun skips fenced keys and copies what changed. The copy is refused
  while any branch holds a pin, checked again in the control write that
  marks the source, and a mount is refused while the source is unmarked,
  so no branch can read a cut without security or the source's live
  security. Cost: a LIST page per 1,000 keys a pass (two passes when no
  one writes) and a few requests per key, once. The backing content blobs
  are left in place.
- **Credentials (Decision 3).** An API token record carries the
  deployment that issued it (`deployment`, absent on a source or plain
  cluster); a node admits a token only when that matches the deployment
  it serves, so a source token admits no one on a branch and the other
  way round. An on-behalf-of token's audience is the issuer alone on a
  source or plain cluster, so their tokens are unchanged, and the issuer
  plus the deployment on a branch. The deployment of a branch is its
  source prefix and branch name, which are never reused. Audit tagging of
  branch events and the inherited audit sink confirmation are not built
  yet.
- **Removal.** The blob `access` module (grants, registrations, drain
  fence, supervision, host receipts, recovery) is deleted. A source reads
  the gateway-era access register only at start
  (`LiveStore::gateway_era`): one register read, more only for overflow
  pages.
- **Unsecured children.** A managed child without security serves only
  a local test (a filesystem store on a loopback address), as before.
- **Upgrade and rollback.** A previous build cannot open a source whose
  control register records journaled security, so there is no rollback
  after the copy. Existing sealed-prefix branches (ADR 0215) gain their
  base's security at the next start of a new build: a sealed child that
  never wrote its own users or mappings then admits the base's users
  under the base's mappings.
- **Cost on a branched source (corrects the first bullet below).** On a
  live source, security reads and writes now go through the journal like
  index metadata: a refresh read costs a HEAD and a GET where it cost one
  GET, and a write is a journal publish. That scales with nodes and the
  security refresh interval, never with indices, and plain clusters
  without a branch catalog are unchanged. A counted test of it is not
  written yet.

## Consequences

- No store request is added for security on any path: none without
  branches, none for idle branches, and none per request on busy ones. A
  child refreshes its own security like any cluster. The source pays
  nothing for its branches.
- Security and `_cluster/settings` writes on the source return to their
  pre-branch cost and never wait on a branch.
- A dead branch node strands nothing outside its own pins, which
  retirement already handles.
- Revoking a user on the source does not revoke them on existing
  branches. They can still read data as of the fork, which they could
  read at that moment. A policy loosened on the source between the cut
  and the fork's completion is not visible on the child, because the cut
  fixes it. Operators revoke on the branch or retire it. The how-to says
  so beside the fork command.
- Spec criteria AC-18 and AC-20 to AC-37 are marked withdrawn, not
  renumbered. Their VERIFIED.md lines are kept, marked withdrawn. New
  criteria start at AC-45:
  - a child's security equals the source's at the cut, including sharded
    directories;
  - a later source change is not visible on the child;
  - a child change is not visible on the source;
  - inherited API tokens and foreign-audience on-behalf-of tokens are
    refused;
  - the migration publishes existing sets once;
  - a new source refuses to open with gateway-era registrations;
  - admitting a request on a child makes no store request beyond an
    ordinary cluster's.
- ADR 0213's gateway, supervision and recovery sections, the rows for
  the removed gates in `docs/mechanical-gates.md`, and the related rows
  in `docs/invariants.md` are marked superseded by this ADR.
