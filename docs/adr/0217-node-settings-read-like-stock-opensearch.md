# 0217: Node settings are read like stock OpenSearch reads `opensearch.yml`

**Status:** Accepted after independent review, 2026-12-15 (two subagent reviews, briefed with the code and the options, agreed: the legacy variable lowest, an explicit name table rather than a generic rule, unknown `serverless.*` refused, saphyr with size and depth bounds).

## Context

Node-local boot values (store, node id, ports, addresses, memory sizing, membership, TLS) are bare `OSS_*` environment variables ([ADR 0191](0191-operational-settings-are-persisted-not-env.md)). Stock OpenSearch reads them from `opensearch.yml`, `-E key=value`, `${VAR}` placeholders and, in the Docker image, from environment variables named like settings. Operators, Helm charts and Docker compose files written for stock expect that.

Stock, checked against `InternalSettingsPreparer` and the Docker entrypoint: `-E` settings go in first, the file is read, and `-E` is applied again over it, so `-E` beats the file; `${VAR}` placeholders are replaced in the result and an unresolved one is an error; a `force.` key replaces the key under it. `-E` with an empty value, or naming a key twice, is refused. The Docker image turns each environment variable matching `^[a-z0-9_]+\.[a-z0-9_]+` into `-E`. Stock has no other environment layer.

## Decision

One lookup built from `-E` (and Docker-shaped environment variables), then `opensearch.yml`, then the legacy `OSS_*` variable (lowest, deprecated, still works), then the built-in default; names from an explicit table (`names.tsv`) as in the [spec](../specs/node-settings-file/SPEC.md). The lookup is the function `NodeConfig::from_lookup` already takes, so no reader of a boot value changes. Cluster and index settings are never read from the file (the register is their one home).

## Alternatives rejected

Dropping the legacy variables at once (breaks every deployment). Reading cluster settings from the file as stock does (contradicts ADR 0191's no-environment-layer rule). A generic `OSS_X` to `serverless.node.x` rule (it would admit moved knobs and typos). A hand-written YAML reader (stock reads full YAML; a small reader drifts from it).

## Consequences

A stock-shaped Docker or Helm config boots a node. The `OSS_*` names stay valid for now and warn. Unread-key detection is a warning only, because some keys are read lazily. A new node-local value needs one row.
