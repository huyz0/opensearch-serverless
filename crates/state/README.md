# oss-state

The state role's replicated register store ([ADR 0902](../../docs/adr/0902-the-state-role-is-a-raft-group-of-registers.md), [spec](../../docs/specs/ebs-state-role/SPEC.md)): one Raft group over per-key linearizable registers, a sans-IO state machine, with the deterministic simulation and linearizability checker that hold it to account.

## Owns
The Raft core (`Raft`, `Input`, `Action`), the registers it applies (`Kv`), the operation vocabulary (`Op`, `Query`, `Reply`), and under feature `sim` the simulation (`Sim`, `Chaos`, `SimStore`) and the checker (`sim::lin`).

## Depends on
`oss-blob` for the register vocabulary only (`SwapOutcome`, `bump_generation`, `check_key`, the `StateStore` trait for `SimStore`). It names no store type and makes no object-store request.

## Entry points
- `Raft::new(id, voters, config, hard_state, log)`, then `step(Input) -> Vec<Action>`: perform each `Persist` in order and answer with `Input::Synced`; send each `Send`; hand each `Respond` to its client.
- `sim::Sim::new(SimConfig)`, `add_clients`, `run`, `settle`, `verdict`; `sim::SimStore` for the conformance kit.

Slice 1 keeps the log and the registers in memory; persistence, transport, change feed, membership and ranges are later slices (ADR 0902 S8).
