# Providers

A **seam** is a Rust trait whose implementation differs by deployment. A **provider** is one built-in implementation, picked by name when the node starts. [ADR 0197](adr/0197-infrastructure-seams-are-in-process-providers-and-the-plugin-system-is-for-external-code.md) holds the reasoning: a seam inside the fencing, bill or acknowledgement argument is a provider and never a plugin; a seam off those paths may get a plugin adapter once a consumer asks.

A seam is declared with `Seam::new(id, key, scope, default, providers)` from `oss_types::provider`, beside the trait. The table below lists every declaration; `scripts/check-providers.py` fails when a declaration has no row, a row has no declaration, a row disagrees with its declaration, or a `cluster-at-start` key is not a `serverless.` setting.

| Seam | Key | Scope | Providers | Declared in |
|---|---|---|---|---|
| `membership` | `serverless.membership.provider` | cluster-at-start | `s3-lease` (default), `seeds` (first view from `discovery.seed_hosts`, then from random peers), `kubernetes`; `plugin:<id>` is served by a loaded `membership` plugin and resolved at assembly | `crates/node/src/boot/provider.rs` |
| `blob_store` | `OSS_STORE` | bootstrap | `fs` (default), `s3` | `crates/node/src/boot/seams.rs` |
| `coordination` | `OSS_NODE_COORDINATION` | bootstrap | `serverless` (default); set as `serverless.node.coordination` in `opensearch.yml` or `-E`. `stock` joins a stock cluster as a member holding no data, in a build with oss-node's `stock` feature; a build without it refuses `stock` at start naming the feature (ADR 0218) | `crates/node/src/profile/mod.rs` |

## Scope

- **bootstrap**: the name comes from node-local configuration read before the cluster state exists, because the register is stored in the seam itself. Only the blob store is one today; the state store and log durability of the EBS mode will be when they reach `main`. The key is an environment name (ADR 0191's bootstrap exception).
- **cluster-at-start**: the name is a persisted cluster setting read once when the node starts. A change lands with a rolling restart; nothing switches a provider while the node runs. A register value that would refuse the node's start (an unknown name) is answered by the default with a warning, as for every moved setting.

## What the node says

At start the node prints one line for each seam: its id, the provider it runs, the key, the scope and the names this build has. Nodes that disagree during a rollout show it there.

## Adding a seam

1. Declare it beside its trait with `Seam::new`, constructors taking the context and returning `Arc<dyn Trait>` or a reason.
2. Add its row above and its line to `crates/node/src/boot/seams.rs::table`.
3. A `cluster-at-start` key is a registered setting ([add a setting](how-to/add-a-setting.md)); a new environment name is only for a seam built before the register can be read, and the row says why.
4. Addresses and files that decide where a credential is sent stay in the environment, so a settings write cannot redirect them.
