# Named index access changes

## Acceptance criteria

- AC-1: PUT /{index}/_block/{block} sets read, write, read_only or metadata on one concrete index. Retry is idempotent. Reject invalid selectors, reserved blocks and bodies before store work.
- AC-2: POST /{index}/_close and POST /{index}/_open persist and lift an independent access restriction. The descriptor routes and fresh reader opens enforce it. Preserve concurrent manual settings and refuse lifecycle changes under a metadata block.
- AC-3: Use one descriptor read and at most one conditional swap. Never retry on a replacement generation. No discovery, polling, worker drain or background work. Enforce all_access and return shards_acknowledged false.
- AC-4: Document held reader lag, in-flight writes, mixed versions and the remaining prerequisites for items 15–21.
