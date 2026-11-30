# Verified

- AC-1: `scripts/gen-docs-site.py --check` wrote the book source, and `mdbook build` 0.4.52 on the generated directory built `index.html` and the generated ADR, spec, plugin, settings and environment pages, run locally on 2026-11-30 (Linux).
- AC-2: `scripts/gen-docs-site.py --check` exited 1 with "0003-apache-2-licence.md has no title or no **Status:** line" with the Status line of that ADR deleted, and 0 with it restored. Seen red.
- AC-3: `scripts/gen-docs-site.py --check` exited 1 with "site/building.md -> nowhere.md" with a link to a missing file appended to that page, and 0 with it removed. Seen red.
- AC-4: NOT-RUN: the workflow's own run is on the pull request that adds it; the same two commands ran locally with mdBook 0.4.52, the version it pins.
- AC-5: `scripts/gen-docs-site.py --check` generated the settings page from the declarations (serverless.sql.enabled shows true, the literal in `crates/node/src/sql_setting.rs`); with the SQL plugin row's setting renamed to one that is not declared, the build exited with "names setting serverless.sql.enabledX, which is not declared". The second was run by loading the script and changing its table in memory, not a committed test.
