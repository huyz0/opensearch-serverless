# Building this site

The site is an [mdBook](https://rust-lang.github.io/mdBook/) built from the files already in the tree. Nothing it produces is committed.

```bash
cargo install mdbook --version 0.4.52 --locked          # once; CI installs the same tools
cargo install mdbook-mermaid --version 0.16.2 --locked
python3 scripts/gen-docs-site.py target/docs-site
mdbook-mermaid install target/docs-site  # the diagram script, once per output directory
mdbook build target/docs-site          # output in target/docs-site/book
mdbook serve target/docs-site          # live preview
```

`scripts/gen-docs-site.py` does three things:

1. **Copies the prose** from `docs/`, `AGENTS.md` and the skills into the book's source, re-pointing relative links. A link to a file outside `docs/` becomes a link to that file on GitHub.
2. **Generates the reference pages** from the tree each time: the spec evidence index and the per-plugin status (criteria, evidence and `NOT-RUN` lines counted from each `SPEC.md` and `VERIFIED.md`), the settings reference (each `*Setting::new(` declaration, so the default is the code's), and the environment variables (the doc comments in the node's boot config).
3. **Writes the sidebar** (`SUMMARY.md`) and `book.toml`.

`python3 scripts/gen-docs-site.py --check` generates into a temporary directory and fails on a broken input: a spec with no `SPEC.md`, a plugin row naming a spec directory or a setting that does not exist, a broken relative link, or a published page that fails the content check (the site describes this implementation only). The `docs-site` workflow runs the generator and `mdbook build` on every pull request that changes `docs/`, `AGENTS.md`, the skills, the generator, a settings or boot-config file in a crate (the settings and environment pages read them) or the workflow itself, so a change that breaks the site fails its pull request.

## Publishing

A push to `main` that changes what the site is built from deploys it to GitHub Pages (the `deploy` job of the `docs-site` workflow). The repository's Pages source must be set to **GitHub Actions** once, in Settings > Pages; until then the deploy job fails and the build job is unaffected. A pull request only builds.

## Editing

Edit the source page in `docs/`; never the generated output. To add a plugin to the status table, add a row to `PLUGINS` in `scripts/gen-docs-site.py`; the generator refuses a row whose spec prefix or setting is not in the tree.

## Limits

- Only a chosen set of pages is published. The spec pages and the architecture decision records stay in the repository; the site links to specs on GitHub.
- Diagrams are Mermaid blocks, drawn in the browser by `mdbook-mermaid`'s script.
- A page's `VERIFIED.md` counts say what is recorded, not that the evidence is true; see the [spec verification index](site:generated/specs.md).
