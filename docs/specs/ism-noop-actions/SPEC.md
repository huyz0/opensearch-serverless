# ISM actions accepted as skipped

`force_merge` and `index_priority` only tune cost or recovery order. Hot-warm policies from stock tutorials and Dashboards carry them, and the put answered 400. Two independent reviews (2026-12-07) agreed: accept both and skip them at run; refuse `close` and `open`, which stock makes unsearchable and here would stay live (a silent wrong answer, and `read_only` is the honest equivalent). `shrink`, `allocation`, `rollup` and `transform` stay refused.

## Acceptance criteria

- AC-1: with `serverless.ism.actions.accept_noop` on (default, dynamic), a policy may carry `force_merge` (`max_num_segments` a whole number of 1 or more) and `index_priority` (`priority` a whole number of 0 or more). A missing key, another key or a bad value is 400.
- AC-2: with the setting off both are refused at put as before ("is not supported"); `close` and `open` are refused in both modes.
- AC-3: at run the action completes with the message `Skipped <action>: it has no effect on this node [index=...]` and makes no backend call, so no blob request.

## Switch

`serverless.ism.actions.accept_noop`, default `true`: no measured downside (answers unchanged, nothing stored or requested), as `serverless.indices.replicas.accept`. Existing refusal tests pin the off mode, new tests the on mode.
