# The checkpoint age and the Painless limits are cluster settings a node follows

## Serves

Two follow-ups from the Rust-vs-Java default reviews ([commit-cost-soak](../commit-cost-soak/SPEC.md), [painless-default-on](../painless-default-on/SPEC.md)), under the settings rule: an operational knob is a persisted cluster setting, not a variable, and a moved variable is warned about and ignored. Builds on [node-cluster-visibility](../node-cluster-visibility/SPEC.md) and the persisted plugin switches, which have every node follow the register, and on [painless-limits](../painless-limits/SPEC.md) (the bounds).

## Change

- `serverless.wal.node_log.commits.checkpoint_millis` in the cluster register is the age a node that stages commits uses for its next publish. Removing it returns to 60,000. A value out of bounds is refused by `PUT /_cluster/settings` (400) and, if the register holds one anyway, the node keeps the age in force and says so on stderr. `OSS_COMMIT_CHECKPOINT_MS` is no longer read: a node that has it set starts at the default and warns that the setting moved.
- Five dynamic node-scope settings bound a Painless script, each at most the engine's default and at least 1, so the register can only tighten them:

  | Setting | Default and most |
  |---|---|
  | `serverless.scripting.painless.max_invocation_bytes` | 4 MiB |
  | `serverless.scripting.painless.max_value_bytes` | 1 MiB |
  | `serverless.scripting.painless.max_ir_nodes` | 20,000 (checked at compile) |
  | `serverless.scripting.painless.max_statements` | 10,000,000 |
  | `serverless.scripting.painless.max_search_statements` | 1,000,000,000 |

  They are applied only while the node compiles Painless; with it off the limits stay lifted, since no script runs. A lowered limit fails a running script that goes over it. `max_ir_nodes` is checked when a script compiles, so a script compiled before it was lowered runs until it leaves the compile cache. The five are stored one at a time, so an invocation running while they change may see some new and some old.
- Staging, logging and opening from logged commits (`serverless.wal.node_log.commits.staging`, `.logged`, `.open_from_logged`, each default `true`) are cluster settings read once at node start, like the other moved knobs (`boot::persisted`): their variables `OSS_COMMIT_STAGING`, `OSS_COMMIT_LOGGED` and `OSS_COMMIT_OPEN_FROM_LOGGED` are ignored with a warning. They change what a node builds at start (its publisher, its log and its opener), so a change takes effect as each node restarts. Logging needs staging and opening needs logging: a register that turns off the one needed turns the other off too, rather than stopping the node from starting, and the node names each switch so turned off in a warning at start.
- Every node applies the checkpoint age and the limits from the register read it already makes: at start, and whenever it finds a newer generation (a peer's change hint, the digest probe, or the poll, `OSS_CLUSTER_SETTINGS_POLL_MS`).

## Decision

Two independent reviews chose dynamic cluster settings for both (over a static setting read at start, and over keeping the variable). They split on a node with the tail overlay off, which then did not read the register at all: one would leave it on defaults with no request, the other read the register once at start; a third review chose the start read. Before this merged, the persisted plugin switches made every node follow the register whatever the overlay, so both settings ride that read and the question no longer arises.

Moving the three commit switches had its own two reviews; both chose a read at start over a live switch (each builds something at assembly, and turning staging off under running shards would change when the log is trimmed, for no request saved) and deriving an inconsistent combination over refusing it (one bad PUT would stop every node from restarting, and with no node up nothing could undo it), with a start warning naming what was turned off.

## Acceptance criteria

- AC-1: a checkpoint age in the register is the one in force; removing it gives 60,000; a value outside 1,000..150,000, under two commit periods or not a number keeps the age in force.
- AC-2: `OSS_COMMIT_CHECKPOINT_MS` is never refused and never read: whatever it says, the node starts at 60,000, and a node that has it set warns that it moved.
- AC-3: each Painless limit in the register is the one in force; one not set is the engine's default; a value of 0, negative, above the default or not a number keeps the limit in force; the five settings' bounds are 1 and the default.
- AC-4: in a booted node, a `PUT /_cluster/settings` of the checkpoint age and of a Painless limit is in force within a few polls; out-of-bounds values are refused with 400; removing them returns to the defaults.
- AC-5: a booted node with the overlay off starts with the checkpoint age and the Painless limits the register names, and follows a change made after it started.
- AC-6: the commit cost soak's staged runs set their 10 s checkpoint age through the cluster setting, written before the node starts, and its bounds hold as before.
- AC-7: a node reads staging, logging and opening from logged commits from the register at start, each `true` when not set; the three variables are ignored and each named in a warning.
- AC-8: with staging off, logging and opening are off; with logging off, opening is off; neither combination stops a node from starting, and each switch turned off this way is named in a warning.
- AC-9: a checked register update judges the settings as the update leaves them, read in the attempt that writes them, and writes nothing it refuses.
- AC-10: `PUT /_cluster/settings` refuses (400) an update that names a commit switch and leaves logging on with staging off, or opening on with logging off, judged against what the register already holds, naming every switch to turn off in one message; an update that names no commit switch is not refused for a combination the register already holds; a node's start still derives such a register off (AC-8), for a register written another way.
- AC-11: the in-process test rig starts its nodes with the knobs that moved to the register read from it when the register sets them, so a test sets the commit switches with a register write; where the register does not, the rig keeps its own variable.

## Test plan

AC-1: `crates/node/src/writer/publishing/checkpoint_age.rs`. AC-2: `crates/node/src/boot/config/commit_tests.rs`. AC-3: `crates/node/src/painless_setting.rs` and `crates/search/src/painless_switch.rs`. AC-4, AC-5: `crates/node/tests/follow_settings.rs`, a process of its own since the limits are process-wide. AC-6: `crates/node/tests/commit_cost.rs`. AC-7, AC-8: `crates/node/src/boot/persisted_tests.rs` and `crates/node/src/boot/config/commit_tests.rs`. AC-9: `crates/meta/tests/it/descriptors/cluster_config.rs`. AC-10: `crates/writer/src/publish/staging.rs` and `crates/node/tests/it/cluster_commit_switches.rs`. AC-11: `crates/node/tests/commit_cost.rs` over `crates/node/tests/suite_rig/mod.rs`.

## S3 request budget

No request added: the three switches ride the register read a node already makes at start, and the age and limits ride the register reads every node already makes (at start, on a change hint or digest probe, and on the poll). No LIST, no PUT. CPU: on a read that finds a new generation, one setting parse and up to six atomic stores; on each publish, one relaxed atomic load.

## Switch

None: the defaults are the values a node used before, and a cluster with nothing in the register behaves exactly as it did.

## Risks

- The coordinator's checkpoint bounds and the writer's (`staging::check`) are separate constants with the same values; the node's `PUT` route checks both.
- Lowering a Painless limit on a live cluster can fail scripts that ran before; raising above the default needs a code change, on purpose.
- Turning staging off now takes logging and opening off in the same update: an operator who sends staging alone gets a 400 naming what to add. The refusal is judged in the compare-and-swap attempt that writes, so two updates cannot together leave what one alone would be refused.
