# Security directory sets

## Serves

The owner's ask (2026-12-07): lift the 1,000-entry cap on security document sets without contradicting the scalability goal or the S3 request cost rules. [ADR 0190](../../adr/0190-sharded-security-directory-sets.md) decides the design; [ADR 0043](../../adr/0043-security-configuration-as-document-sets.md) and [ADR 0031](../../adr/0031-document-sets.md) still hold for every kind and every set below the cap.

## Change

Slices, each its own PR:

1. **Store** (`oss-format`, `oss-meta`): the root register format, `Directory` (a flat set that moves to 65,536 shards when a put would create its 1001st name; cached lookup by name; root refresh with a change log; paged listing by whole shards), and `DocSet` answering `MetaError::Moved` for a moved flat set. No node code uses it yet.
2. **Internal users**: the node's security state and management routes use `Directory` for `internalusers`; a lookup by name replaces the resident user map for a moved set; a per-node miss budget; unpaged lists of a moved set are refused with `size`/`from` paging.
3. **Tenants**: the same for `tenants`, with the requested tenant checked by name.

`roles`, `rolesmapping`, `actiongroups` and `settings` stay flat and capped at 1000 (ADR 0190).

## Acceptance criteria

- AC-1: A set below 1000 names stays one flat marker with ADR 0043's requests; the put that would create the 1001st name moves it, every name stays readable, and the flat marker then answers `Moved` to every other operation. Tests: `a_set_below_the_cap_stays_flat_and_the_1001st_name_moves_it`, `another_node_finds_a_moved_set_through_the_flat_marker`.
- AC-2: A lookup in a moved set is 1 root GET an interval, then 2 GETs cold, 1 for an absent name, 0 warm (absent names are remembered too). Test: `a_lookup_costs_two_requests_cold_one_for_a_missing_name_and_none_warm`.
- AC-3: A change reaches another node with one root GET and drops only the changed shard's cached names; a node further behind than the log drops all; a delete of an absent name still moves the root. Tests: `a_change_drops_only_the_changed_shard_from_another_nodes_cache`, `a_node_too_far_behind_drops_everything`, `a_delete_of_an_absent_name_still_moves_the_root`.
- AC-4: A writer that died between its shard swap and its root swap is caught by the cache's max age. Test: `a_writer_that_died_before_the_root_is_caught_by_the_max_age`.
- AC-5: A shard holds at most 64 names; the 65th new name is refused and a replace is not. Test: `a_full_shard_refuses_a_new_name_and_still_takes_a_replace`.
- AC-6: Pages cover every name exactly once, in whole shards. Test: `pages_cover_every_name_once_by_whole_shards`.
- AC-7: The root, the shard function and the change log round-trip and refuse what the crate does not write. Tests: `a_root_round_trips_with_its_log`, `the_log_names_what_changed_and_forgets_the_old`, `a_shard_is_stable_and_spread`, `a_malformed_root_is_refused`, `keys_sit_beside_the_flat_marker`.

Slice 2 (internal users):

- AC-8: The 1001st internal user moves the set; get, put, replace and delete by name then go to the shards, and a name that is not there is 404. Test: `the_1001st_user_moves_the_set_and_every_route_still_answers`.
- AC-9: A moved list is refused (400) without `size` and with a `size` over 1000; with it, pages by `from`/`_next_from` cover every user once. Test: `a_moved_list_needs_a_page_and_pages_cover_every_user_once`.
- AC-10: The node's snapshot finds a moved user by name, answers an unknown name as absent, and a cold name beyond the per-node budget is throttled (never "absent"); a cached name still answers. A JWT or directory login naming a user that could not be looked up is not admitted. Tests: `the_node_looks_a_moved_users_up_by_name_and_bounds_cold_lookups`, `the_bucket_allows_a_burst_then_the_refill_rate`.

Slice 3 (tenants):

- AC-11: The 1001st tenant moves the set; get and list work, the list by page. Test: `the_1001st_tenant_moves_the_set_and_lists_by_page`.
- AC-12: A requested tenant is checked by name, never by listing: the administrator holds a tenant that exists, anyone else one a role grants that exists, everyone their private one; a name that is not stored is held by nobody; a lookup that fails is a refusal. Test: `a_requested_tenant_is_checked_by_name_in_a_moved_set`.

In a moved tenants set the administrator's tenant lists (`authinfo`, account) name the global, admin and private tenants and the flat set's tenants only: they do not enumerate stored tenants. A recorded difference from stock.

## Test plan

`crates/meta/tests/it/descriptors/directory.rs` over the emulator with exact request counts; `crates/format/src/directory.rs` unit tests.

## S3 request budget

Slice 1 adds no caller. A moved set, per node with traffic: 1 root GET an interval in place of the flat marker's GET (unchanged); a cold name 2 GETs, bounded by the node's miss budget (slice 2); an administrator's change about 8 requests (root GET, optional root PUT, shard marker GET, content PUT, shard CAS, root GET, root CAS, a DELETE) against 4. Idle: none.

## Switch

None: the set stays flat until its 1001st name, so a deployment below the cap sees no change (ADR 0190, "Activation without a switch").

## Risks

A writer that dies between its two swaps leaves other nodes on the old document until a retry or the cache's max age (5 minutes). A shard that fills refuses a name. A flood of unknown names is bounded by slice 2's miss budget, not by this slice.
