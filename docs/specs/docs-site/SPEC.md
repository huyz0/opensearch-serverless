# Documentation site

## Serves

The owner's request (2026-11-30) for a documentation site built from the repository's existing docs. No ADR: it adds no crate, format, default or request.

## Change

An mdBook site, built from the tree by `scripts/gen-docs-site.py` and by the `docs-site` workflow, and published to GitHub Pages from main; nothing it produces is committed. The site is a chosen set of pages: five curated design pages that explain the architecture as requirement, decision and how the design meets it (with Mermaid diagrams); the repository's operating pages (principles, invariants, compatibility, request budgets, deployment, CI, gates, how-to guides, skills); and pages generated from the tree on each build (plugin status, spec evidence index, settings, environment variables). The site describes this implementation only: sentences, table rows and sections that describe the earlier Java implementation are removed from copied pages, architecture decision records are neither published nor linked, and spec pages stay in the repository (the site links to them on GitHub). Does not change any existing doc, gate or crate.

## Acceptance criteria

- AC-1: the generator, `mdbook-mermaid install` and `mdbook build` run to completion on the tree and write a landing page and the plugin, settings, environment and spec evidence pages.
- AC-2: the generator fails, naming the page and line, when a published page mentions the Java implementation or an architecture decision record by number.
- AC-3: the generator fails on a relative link in the book source that resolves to no file, and on a sidebar entry or page that is not written.
- AC-4: every Mermaid block in the source is drawn as a diagram in the built site, checked by counting blocks in the source and in the built pages, and by loading each page with diagrams in a browser.
- AC-5: every default the settings page shows is the literal in that setting's `*Setting::new(` declaration, and a plugin row naming a setting or spec directory that does not exist fails the build.
- AC-6: the `docs-site` workflow runs the same steps with the pinned tool versions on a change under `docs/`.

## Test plan

AC-2, AC-3 and AC-5: plant the violation, see the generator exit non-zero, remove it, see it exit zero. AC-1: run the commands and read the pages. AC-4: count blocks, and load every page with a diagram in a browser and count the drawn diagrams and error messages.

## S3 request budget

Unchanged: the site makes no object-store request.

## Switch

None: it is a build step outside the product; there is no downside to measure.

## Risks

A page's counts say what `VERIFIED.md` records, not that the evidence is true. A setting declared in a form the generator does not parse is missing from the page: the build fails only if no setting at all is found. The Java scrub works on sentences, rows and sections, so a copied page can read thinner where it dropped a sentence; the design pages are written without it. The rationale in the design pages is grounded in the repository's decision records and specs and was written from them by hand, so it can lag them.
