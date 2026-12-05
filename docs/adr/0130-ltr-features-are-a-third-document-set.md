# 0130. LTR features are a third document set

Status: accepted (two independent reviews, both for A).

## Context

Stock learning to rank stores single features beside feature sets and models. Here a store has two document sets, `featuresets/` and `models/`. Three ways to serve `_feature`: (A) a new `DocKind::LtrFeatures` with directory `features/`; (B) keep features inside one reserved feature-set document; (C) keep refusing.

## Decision

A. The new kind sits under the store's own base like the other two; it changes no existing key or byte.

## Consequences

- A put is a marker read, one content blob and a marker swap; a read is a marker read and one blob; a page is the marker and one blob per hit, at most 100. Nothing lists and requests do not grow with the number of features.
- Each feature is its own blob, so a lost update is limited to one name. B would rewrite one shared 1 MiB document on every put, contend on one marker, show in `_featureset` listings and stats, and need a reserved name.
- Every set caps at 1,000 documents, so a store holds at most 1,000 features.
- A store made before this kind has no `features/` marker. Its feature set reads as empty and the first put creates it, so no migration is needed.
- The Java shell never reads `ltr/<store>/features/`.

## Reviews

Both reviewers read the DocSet code and chose A for the cost, contention and compatibility reasons above; C was rejected as leaving stock-plugin clients broken for little saving.
