# 0134: Index gc_deletes controls writer version retention

**Status:** Accepted after independent review, 2026-12-06

The shard version map retains delete versions temporarily so that a retried write still observes the delete. Use the index's existing descriptor setting for this duration, with a default of 60 seconds and immediate expiration for `-1`. This selection does not change durable soft deletes, log retention, or the number of requests to object storage.

Read the setting at writer open, as with other descriptor settings. Reading the descriptor in the write path would add object-store requests to writes. Live propagation to an already-open shard belongs with the settings delivery path.

Realtime visibility and sequenced replay still consult the unexpired or expired tombstone while it is buffered. The writer physically keeps at least the pre-existing 60-second replay window, including when logical version checks expire earlier.
