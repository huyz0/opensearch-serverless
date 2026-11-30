# Documentation site

## Serves

The owner's request (2026-11-30) for a documentation site built from the repository's existing docs. No ADR: it adds no crate, format, default or request.

## Change

An mdBook site, built from the tree by `scripts/gen-docs-site.py` and by the `docs-site` workflow; nothing it produces is committed. Prose pages (`docs/`, `AGENTS.md`, the skills) are copied with their links re-pointed; the ADR status index, the spec verification index, the per-plugin status, the settings reference and the environment variable reference are generated from the tree on each build. Three short curated pages under `docs/site/` (overview, architecture map, building) link the rest. Does not change any existing doc, gate or crate; does not publish the site anywhere.

## Acceptance criteria

- AC-1: the generator and `mdbook build` run to completion on the tree and write a landing page, the ADR, spec, plugin, settings and environment pages.
- AC-2: the generator fails, naming the file, when an ADR has no `**Status:**` line.
- AC-3: the generator fails on a relative link in the book source that resolves to no file.
- AC-4: the `docs-site` workflow runs the generator and `mdbook build` with the mdBook version the author ran, on a change under `docs/`.
- AC-5: every default the settings page shows is the literal in that setting's `*Setting::new(` declaration, and a plugin row naming a setting or ADR that does not exist fails the build.

## Test plan

AC-2 and AC-3: plant the violation in the tree, see the generator exit non-zero, remove it, see it exit zero. AC-1, AC-5: run the commands and read the pages.

## S3 request budget

Unchanged: the site makes no object-store request.

## Switch

None: it is a build step outside the product; there is no downside to measure.

## Risks

A page's counts say what `VERIFIED.md` records, not that the evidence is true. A setting declared in a form the generator does not parse is missing from the page: the build fails only if no setting at all is found. The search index is about 24 MB.
