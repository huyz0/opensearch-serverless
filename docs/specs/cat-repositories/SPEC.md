# Spec: `GET /_cat/repositories`

Stock lists snapshot repositories as a cat table of `id` and `type`; exporters and Dashboards call it. Here it answered 400 (compat report headline 6).

## Acceptance criteria

- AC-1: `GET /_cat/repositories` answers one row per registered repository with columns `id` and `type`, honouring `v`, `h`, `s` and `format=json`; with none it answers an empty table.

## Cost

The same read `GET /_snapshot` makes (one LIST of the repositories container, asked for by the caller, never by a timer). No request when idle.

## Not covered

`_cat/snapshots/{repo}`, `_cat/allocation` and `_cat/tasks`.
