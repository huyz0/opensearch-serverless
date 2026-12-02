# 0106: the write-log window lengthens to hold a PUT-rate budget

**Status:** Accepted, amended 2026-12-02: the budget is off by default

**Amendment.** The owner turned the default off the same day: a booted node runs the flat 100 ms window (`OSS_LOG_MAX_PUTS_PER_SECOND` 0), and the budget is an opt-in, for example 5. The measurements below show what it buys (about 25% fewer PUTs at 8 to 16 bulks/s) and costs (p99 up to 2.4 times), and an operator who wants fewer PUTs over p99 turns it on. Where the text below says the default is 5, read 0.

## Context

[ADR 0104](0104-the-write-log-window-is-100-ms-by-default.md) made the window 100 ms: lower latency, but a busy node PUTs its log up to 10 times a second where 250 ms allowed 4. Below about 4 bulks a second the window length does not change the PUT count (one PUT a bulk either way), so a long window there only adds latency. Above about 8 bulks a second a long window saves PUTs. The owner chose (2026-12-02) a window that stays short while arrivals are light and lengthens when the log would exceed a PUT-rate budget, default about 5 a second (turned off by the amendment above).

## Decision

`CommitterConfig` gains `put_interval` (zero: off) and `max_window` (250 ms). When a window opens it closes at `max(now + window, min(last_log_PUT_start + put_interval, now + max_window))`. A node whose last PUT began long ago keeps the short window; a busy node's windows start about `put_interval` apart, never more than `max_window` long. No timer, no state beyond the start time of the last PUT already kept, and no extra request.

The budget is the setting `serverless.wal.node_log.max_puts_per_second` (0 to 1,000, default 0 after the amendment, 5 as first chosen, `put_interval` = 1,000 / budget ms; 0 is off and every window is `window_millis`). Like the window setting, only the environment variable `OSS_LOG_MAX_PUTS_PER_SECOND` is read at boot. `CommitterConfig::default()` has no budget, so test rigs keep their fixed window.

This is a switch with a measured downside (higher p99 on a busy node), so it is a setting. The default was on at 5 because the owner chose that default and the numbers below show fewer PUTs a second, p50 within 14% of the 100 ms window and p99 up to about 2.4 times higher at 8 bulks/s. With `idle_flush` on, its rule (close at the last blob plus the window) decides and the budget does not apply; idle flush is off by default. [ADR 0104](0104-the-write-log-window-is-100-ms-by-default.md) is amended: a booted node's default log rate is no longer one PUT a window.

## Measurements

Booted node, fs store, shared 4-vCPU sandbox, open loop (4 clients, fixed offered rate, 50 docs a bulk, about 20 s a row), single runs, provisional. PUTs count every PUT the node made (log, segment and commit), not the log alone; at 2 bulks/s about 2 of the 6.1 a second are log PUTs, so roughly 4 a second are not.

| Bulks/s | Window | All PUTs/s | bulk p50 | bulk p99 |
|---|---|---|---|---|
| 2 | 100 ms | 6.1 | 103 | 128 |
| 2 | 100 ms + budget 5 | 6.1 | 103 | 382 (one outlier) |
| 2 | 250 ms | 5.3 | 254 | 261 |
| 4 | 100 ms | 8.3 | 103 | 119 |
| 4 | 100 ms + budget 5 | 8.3 | 103 | 111 |
| 4 | 250 ms | 7.8 | 253 | 261 |
| 8 | 100 ms | 12.3 | 103 | 107 |
| 8 | 100 ms + budget 5 | 9.3 | 104 | 257 |
| 8 | 250 ms | 7.5 | 133 | 386 |
| 16 | 100 ms | 12.5 | 102 | 149 |
| 16 | 100 ms + budget 5 | 9.3 | 116 | 265 |
| 16 | 250 ms | 7.7 | 254 | 261 |

The 32 bulks/s rows are not comparable: four clients cannot offer 32 a second once a bulk takes 200 ms or more, so the budget and 250 ms rows ran closed-loop at lower throughput.

## Consequences

- At 4 bulks/s and below the budget changes nothing (same PUTs, same latency).
- At 8 to 16 bulks/s all PUTs fall about 25% (12.3 to 9.3, 12.5 to 9.3), the log PUTs about 35 to 40% (an estimate: about 4 of the 6.1 PUTs a second at 2 bulks/s are not log PUTs, from one row), and p50 stays at 104 and 116 ms (up to 14% over the fixed 100 ms window's 103 and 102), against 254 ms at a fixed 250.
- The price is p99: 107 to 257 ms at 8 bulks/s and 149 to 265 at 16, about the 250 ms window's p99. `max_puts_per_second` 0 restores the 100 ms behaviour.
- A window that fills early (`max_bytes`, `max_records`) and a hedged PUT still add PUTs beyond the budget; it paces windows, it is not a hard cap.
- At 32 bulks/s offered, four clients could not keep up under the budget (p50 200 ms, 8.9 PUTs a second against 12.5 at p50 72 ms with no budget): a node offered more than about 20 bulks/s over 4 connections sees the 200 to 250 ms window as throughput. Raise the budget (or set 0) for such a node.
- The 2 bulks/s budget row's p99 (382 ms) was not repeated; by the formula a 2/s arrival cannot get a window over 200 ms, so the budget is unlikely to be its cause.
- Single runs on a shared sandbox: the 382 ms p99 at 2 bulks/s is one unexplained outlier in one run and was not repeated.
