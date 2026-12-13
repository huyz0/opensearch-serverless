# Reserve the analyze response's escaped bytes and buffer growth

The shared analyze emitter charges unescaped token length while JSON may expand
control characters sixfold. An array of short strings also defeats a reservation
based only on the largest input. Fix the response buffer independently of any
new analyzer exposure. Successful response bytes and the 10,000-token limit stay
the same; insufficient response capacity returns 429 before a response starts.

## Acceptance criteria

- AC-1: size escaped terms and token types before appending them. Tests compare
  lengths against the JSON writer for all ASCII control characters, quotes,
  backslashes and UTF-8, including empty input.
- AC-2: reserve each new String capacity before allocation, retaining the old
  capacity charge through growth. The cumulative reservation bounds old plus
  new allocations and stays below twice the final capacity for geometric growth.
  Tests cover no growth, exact admission, one byte below and overflow/refusal.
- AC-3: real keyword HTTP analysis of 3,000 array elements of 255 NULs produces
  the expected response digest with adequate memory, while measured allocation
  stays within the handler's reservation. A bounded streaming client excludes
  an uncharged whole-response client copy from this server-memory measurement.
  A 4 MiB pool refuses with 429, releases charges and still serves a small call.
- AC-4: existing standard/keyword/English responses, extension pins, token-limit
  errors and S3 budgets remain covered. Global calls add zero store operations
  and bytes. No analyzer, query, visibility, publication or storage change.

No store requests are added. No pool limit, default, gate or threshold changes.
The allocation behavior follows [ADR 0004](../../adr/0004-bounded-memory-and-streaming.md).
The analyzer exposure branch remains separate until this fix is qualified.
