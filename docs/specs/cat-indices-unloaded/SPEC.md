# Spec: `_cat/indices` takes `include_unloaded_segments`

Compat report G-11: stock accepts `include_unloaded_segments` on `_cat/indices`; the route did not list it, so a client sending it got a 400.

## Acceptance criteria

- AC-1: `GET /_cat/indices?include_unloaded_segments=true` answers 200 as without it. The parameter asks stock to load frozen indices' segments for the size columns; nothing here is frozen or unloaded, so it changes nothing.
