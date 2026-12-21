# Cursor walks for metadata and CAT snapshots

## Acceptance criteria

- AC-1: Root mappings, field mappings and settings preserve the named projection for each index. Use one LIST and at most size descriptor GETs, including aliases and tombstones.
- AC-2: Global and repository CAT snapshot pages include every published current or legacy capture, with running and finished states distinguished. Validate marker ownership before rendering. Never read shard files.
- AC-3: A cursor resumes after the last raw candidate, even on an empty page. Bound size to 1–16 and reject bad or wrong-path tokens before storage. Reject tenant projections and require all_access under security.
- AC-4: Keep running snapshot status behavior unchanged. No persisted cursor, writes or polling. Test multi-page walks and metered request ceilings.
