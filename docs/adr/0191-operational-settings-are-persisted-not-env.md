# 0191: Operational settings are persisted settings, not environment variables

**Status:** Accepted by the owner's direct decision (Huy, 2026-12-08), not by reviewer vote: it is a standing rule, not a design choice between options.

## Context

About 350 distinct `OSS_*` environment variables are read in the code, most of them operational knobs (security, search, load, warm copy, edge, write window and others). An environment variable is per node, static until a restart, invisible to the settings API and absent from the cluster's persisted state, so a fleet can disagree with itself and an operator cannot see or change a value centrally. OpenSearch keeps these in cluster and index settings.

## Decision

- **Operational behaviour is a persisted setting:** a cluster setting in the cluster register or an index setting in the descriptor, changed through the settings API, dynamic wherever the code can apply a change live (see the settings registry, ADR 0013).
- **Environment variables are for bootstrap and node-local values only:** what is needed before the cluster state can be read (store endpoint and credentials, roles, ports, paths, node id, memory sizing, TLS).
- **No new operational `OSS_*` knob.** A knob that is touched is moved.
- **A moved knob has no environment layer.** Precedence is index, then cluster, then the built-in default. An old variable is logged as deprecated, naming the setting, and ignored; it never seeds the register (a boot-time compare-and-swap race).
- **Cost:** a setting is read from the cluster register that nodes already poll; nothing per index is added.

## Alternatives rejected

Keeping env as a layer under the cluster value (it contradicts persistence and makes the effective value depend on which node answers). Seeding the register from env at boot (races across nodes).
