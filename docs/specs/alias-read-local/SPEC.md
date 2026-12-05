# Spec: alias reads take `local`

Compat report G-06: stock accepts `local` on `GET|HEAD /_alias/{name}` and `/{index}/_alias[/{name}]`; the routes declared no parameters, so a client that sends it got a 400.

## Acceptance criteria

- AC-1: the four alias read routes accept `local` and answer exactly as without it. `local` asks for the node's own copy of cluster state; every node here reads the same register, so it changes nothing.

## Not covered

`ignore_unavailable`, `allow_no_indices` and `expand_wildcards`: they change which names resolve, and wildcard names stay refused.
