#!/usr/bin/env python3
"""Builds the documentation site's mdBook source from the files already in the tree.

  gen-docs-site.py OUT        write OUT/book.toml and OUT/src/ (then: mdbook build OUT)
  gen-docs-site.py --check    generate into a temporary directory and fail on a broken
                              input: an ADR with no status, a spec with no SPEC.md, a
                              plugin row naming an ADR or a setting that is not there

Nothing in OUT is committed. Prose pages are copied from docs/, AGENTS.md and the skills,
with relative links re-pointed (a link out of docs/ becomes a GitHub link). The pages
under generated/ are read from the tree each run: ADR status from each ADR's own Status
line, spec evidence counts from each SPEC.md and VERIFIED.md, settings and their defaults
from the `*Setting::new(` declarations in crates/, environment variables from the doc
comments in the node's boot config. The site claims no number the tree does not hold.

Cannot catch: a VERIFIED.md line that names a test that does not prove its criterion
(scripts/check-verified.py checks only that the test exists).
"""
import re
import shutil
import sys
import tempfile
from pathlib import Path

from checklib import ROOT

REPO = "https://github.com/huyz0/opensearch-serverless"
DOCS = ROOT / "docs"
CRATES = ROOT / "crates"

# Where each prose page of the repo lands in the site, and the repo path it is read from.
EXTRA_PAGES = {"AGENTS.md": "agents.md"}


def read(p):
    return Path(p).read_text(encoding="utf-8")


# ---------------------------------------------------------------------- link rewriting

LINK = re.compile(r"(\]\()(?!https?:|mailto:|#)([^)\s]+)((?:\s+\"[^\"]*\")?\))")
HREF_FENCE = re.compile(r"^```", re.M)


def site_path(repo_rel):
    """Where the repo file `repo_rel` (posix, relative to the root) is in the site, or None."""
    if repo_rel in EXTRA_PAGES:
        return EXTRA_PAGES[repo_rel]
    m = re.match(r"\.agents/skills/([^/]+)/SKILL\.md$", repo_rel)
    if m:
        return f"skills/{m.group(1)}.md"
    if repo_rel.startswith("docs/") and repo_rel.endswith(".md"):
        return repo_rel[len("docs/"):]
    return None


def rewrite(text, repo_rel, out_rel):
    """Point relative links at the site, or at GitHub when the target is not a site page."""
    src_dir = (ROOT / repo_rel).parent
    parts = HREF_FENCE.split(text)
    # even-numbered parts are prose, odd ones are fenced code: leave code alone
    for i in range(0, len(parts), 2):
        parts[i] = LINK.sub(lambda m: m.group(1) + fix(m.group(2), src_dir, out_rel) + m.group(3), parts[i])
    return "```".join(parts)


def fix(target, src_dir, out_rel):
    if target.startswith("site:"):
        # a link to a generated page, which has no file in the tree: written `site:generated/x.md`
        return __import__("os").path.relpath(target[5:], Path(out_rel).parent or ".").replace("\\", "/")
    path, _, anchor = target.partition("#")
    if not path:
        return target
    dest = (src_dir / path).resolve()
    try:
        rel = dest.relative_to(ROOT).as_posix()
    except ValueError:
        return target
    here = Path(out_rel).parent
    site = site_path(rel)
    if site is None and dest.is_dir():
        for readme in ("README.md", "readme.md"):
            if (dest / readme).exists():
                site = site_path(f"{rel}/{readme}")
                break
    if site is not None:
        link = Path(__import__("os").path.relpath(site, here or ".")).as_posix()
    else:
        link = f"{REPO}/{'tree' if dest.is_dir() else 'blob'}/main/{rel}"
    return link + (f"#{anchor}" if anchor else "")


# ---------------------------------------------------------------------- ADRs

def adrs():
    rows = []
    for f in sorted((DOCS / "adr").glob("[0-9][0-9][0-9][0-9]-*.md")):
        text = read(f)
        title = re.search(r"^#\s*(?:\d+:\s*)?(.+)$", text, re.M)
        status = re.search(r"^\*\*Status:\*\*\s*(.+)$", text, re.M)
        if not title or not status:
            raise SystemExit(f"gen-docs-site: {f.name} has no title or no **Status:** line")
        full = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", status.group(1).strip())
        short = re.split(r"[(;,:]| after | on ", full)[0].strip()
        rows.append((f.name[:4], title.group(1).strip(), short, full, f.name))
    return rows


def adr_page(rows):
    counts = {}
    for _, _, short, _, _ in rows:
        counts[short] = counts.get(short, 0) + 1
    out = ["# ADR status index", "",
           "Read from each ADR's own `**Status:**` line when the site is built. "
           "How a decision is made and accepted: [the ADR process](../adr/README.md).", "",
           "Totals: " + ", ".join(f"{n} {s}" for s, n in sorted(counts.items(), key=lambda x: -x[1])) + ".", "",
           "| ADR | Title | Status |", "|---|---|---|"]
    for num, title, short, full, name in rows:
        note = "" if full == short else f" ({full[len(short):].strip(' ;,()')[:90]})"
        out.append(f"| [{num}](../adr/{name}) | {title.replace('|', '/')} | {short}{note.replace('|', '/')} |")
    return "\n".join(out) + "\n"


# ---------------------------------------------------------------------- specs

def spec_stats(d):
    spec = read(d / "SPEC.md") if (d / "SPEC.md").exists() else None
    if spec is None:
        raise SystemExit(f"gen-docs-site: {d.relative_to(ROOT)} has no SPEC.md")
    title = re.search(r"^#\s+(.+)$", spec, re.M)
    acs = set(re.findall(r"^\s*-\s*\**AC-(\d+)", spec, re.M))
    done, notrun = set(), []
    ver = d / "VERIFIED.md"
    if ver.exists():
        for line in read(ver).splitlines():
            m = re.match(r"\s*-\s*\**AC-(\d+)\**:?\s*(.*)", line)
            if not m:
                continue
            if m.group(2).lstrip("*` ").startswith("NOT-RUN"):
                notrun.append((m.group(1), m.group(2)))
            else:
                done.add(m.group(1))
    return {"dir": d.name, "title": title.group(1).strip() if title else d.name, "acs": len(acs),
            "done": len(done & acs) if acs else len(done), "notrun": notrun, "verified": ver.exists()}


def all_specs():
    return [spec_stats(d) for d in sorted((DOCS / "specs").iterdir()) if d.is_dir()]


def spec_page(specs):
    have = sum(s["verified"] for s in specs)
    out = ["# Spec verification index", "",
           f"{len(specs)} specs, {have} with a `VERIFIED.md`. Counts are lines: acceptance criteria "
           "(`AC-n`) in `SPEC.md`, criteria with evidence in `VERIFIED.md`, and criteria recorded "
           "`NOT-RUN`. A spec with no `VERIFIED.md` has no evidence written yet. "
           "The counts say what is recorded, not that the evidence is true: "
           "`scripts/check-verified.py` checks only that every named test exists.", "",
           "| Spec | Criteria | With evidence | NOT-RUN | VERIFIED.md |", "|---|---|---|---|---|"]
    for s in specs:
        v = f"[yes](../specs/{s['dir']}/VERIFIED.md)" if s["verified"] else "none"
        out.append(f"| [{s['dir']}](../specs/{s['dir']}/SPEC.md) | {s['acs']} | {s['done']} | {len(s['notrun'])} | {v} |")
    return "\n".join(out) + "\n"


# ---------------------------------------------------------------------- settings

KINDS = r"(?:Bool|Int|Long|Str|Choice|Float|Double|Bytes|Time)Setting"
STR = re.compile(r'"((?:[^"\\]|\\.)*)"', re.S)


def literal(arg):
    parts = STR.findall(arg)
    if not parts:
        return arg.strip()
    text = "".join(parts)
    return re.sub(r"\\\n\s*", "", text).replace('\\"', '"').replace("\\n", " ")


def split_args(src, start):
    """The comma-separated arguments of the call whose `(` is at src[start-1], and the end index."""
    depth, i, cur, args = 1, start, [], []
    while depth:
        c = src[i]
        if c == '"':
            j = i + 1
            while src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            cur.append(src[i:j + 1])
            i = j + 1
            continue
        if c in "([{":
            depth += 1
        elif c in ")]}":
            depth -= 1
            if not depth:
                break
        if c == "," and depth == 1:
            args.append("".join(cur))
            cur = []
        else:
            cur.append(c)
        i += 1
    if "".join(cur).strip():
        args.append("".join(cur))
    return args, i


def is_test_path(p):
    s = p.as_posix()
    return "/tests/" in s or s.endswith(("tests.rs", "_tests.rs")) or "/tests.rs" in s


def settings():
    found = {}
    for f in sorted(CRATES.glob("*/src/**/*.rs")):
        if is_test_path(f):
            continue
        src = read(f)
        for m in re.finditer(rf"({KINDS})::new\(", src):
            args, end = split_args(src, m.end())
            args = [a.strip() for a in args]
            if len(args) < 4 or not args[0].startswith('"'):
                continue
            key = literal(args[0])
            if ".t." in key or not re.match(r"(index\.)?serverless\.", key):
                continue
            kind = m.group(1)[:-len("Setting")].lower()
            scope = next((re.sub(r"Scope::", "", a) for a in args if a.startswith("Scope::")), "?")
            tail = src[end + 1:end + 40]
            found[key] = {"key": key, "kind": kind, "default": literal(args[1]), "scope": scope.lower(),
                          "dynamic": bool(re.match(r"\s*\.dynamic\(\)", tail)), "doc": literal(args[-1]),
                          "file": f.relative_to(ROOT).as_posix()}
            if kind in ("int", "long") and len(args) >= 6:
                found[key]["range"] = f"{literal(args[2])} to {literal(args[3])}"
            if kind == "choice" and len(args) >= 5:
                found[key]["range"] = ", ".join(STR.findall(args[2]))
    if not found:
        raise SystemExit("gen-docs-site: no settings found; has the Setting::new form changed?")
    return found


def settings_page(found):
    out = ["# Settings reference", "",
           "Every `serverless.*` setting declared in `crates/`, read from its `*Setting::new(` "
           "declaration when the site is built, so the default shown is the default in the code. "
           "Scope `node` is set at start; scope `index` can also be set on an index "
           "(`index.serverless.*` overrides the cluster, which overrides the node). "
           "Dynamic settings can change while a node runs. How a setting is added and why a switch "
           "exists: [Add a setting](../how-to/add-a-setting.md) and "
           "[Switches and defaults](../principles.md#switches-and-defaults).", "",
           f"{len(found)} settings.", "",
           "| Key | Type | Default | Range or choices | Scope | Dynamic | What it does |", "|---|---|---|---|---|---|---|"]
    for k in sorted(found):
        s = found[k]
        d = s["default"] if s["default"] != "" else "(empty)"
        out.append(f"| `{k}` | {s['kind']} | `{d}` | {s.get('range', '')} | {s['scope']} | "
                   f"{'yes' if s['dynamic'] else 'no'} | {s['doc'].replace('|', '/')} |")
    return "\n".join(out) + "\n"


# ---------------------------------------------------------------------- environment

def env_blocks():
    blocks, seen = [], set()
    files = [p for p in sorted((CRATES / "node" / "src").rglob("*.rs")) if not is_test_path(p)]
    for f in files:
        lines = read(f).splitlines()
        i = 0
        while i < len(lines):
            if lines[i].lstrip().startswith("///"):
                j = i
                while j < len(lines) and lines[j].lstrip().startswith("///"):
                    j += 1
                text = " ".join(l.lstrip()[3:].strip() for l in lines[i:j])
                names = re.findall(r"OSS_[A-Z0-9_]+\*?", text)
                if names:
                    blocks.append((names, text, f.relative_to(ROOT).as_posix()))
                    seen.update(names)
                i = j
            else:
                i += 1
    defaults = {}
    for f in files:
        for m in re.finditer(r'\b(?:flag|bool_or|optional|var)\(\s*"(OSS_[A-Z0-9_]+)"\s*,\s*"([^"]*)"', read(f)):
            defaults[m.group(1)] = m.group(2)
    others = {}
    for f in files:
        for n in set(re.findall(r'"(OSS_[A-Z0-9_]+)"', read(f))):
            if n not in seen:
                others.setdefault(n, f.relative_to(ROOT).as_posix())
    return blocks, defaults, others


def env_page(blocks, defaults, others):
    out = ["# Environment variables", "",
           "A node is configured by `OSS_*` environment variables, read in `crates/node/src/boot/`. "
           "This page lists each doc comment there that names one, and then the names the code reads "
           "that have no such comment. Generated when the site is built; the `Default` column is shown "
           "only where the code gives the variable its default in the same call.", "",
           "| Variable(s) | Default | What it does | Where |", "|---|---|---|---|"]
    for names, text, where in blocks:
        uniq = list(dict.fromkeys(names))
        d = ", ".join(f"`{defaults[n]}`" for n in uniq if n in defaults)
        out.append(f"| {', '.join(f'`{n}`' for n in uniq)} | {d} | {text.replace('|', '/')} | "
                   f"[{where}]({REPO}/blob/main/{where}) |")
    if others:
        out += ["", "## Read by the code, with no doc comment naming them", "",
                "| Variable | Default | Read in |", "|---|---|---|"]
        for n in sorted(others):
            d = f"`{defaults[n]}`" if n in defaults else ""
            out.append(f"| `{n}` | {d} | [{others[n]}]({REPO}/blob/main/{others[n]}) |")
    return "\n".join(out) + "\n"


# ---------------------------------------------------------------------- plugins

# (name, ADRs, spec directory prefixes, the switch's key)
PLUGINS = [
    ("SQL", ["0082"], ["sql-"], "serverless.sql.enabled"),
    ("PPL", ["0082"], ["ppl-"], "serverless.ppl.enabled"),
    ("Index State Management", ["0077"], ["ism"], "serverless.ism.enabled"),
    ("Alerting", ["0075"], ["alerting"], None),
    ("Anomaly detection", ["0078"], ["anomaly-detection"], "serverless.ad.enabled"),
    ("ML Commons", ["0079"], ["ml-commons"], "serverless.ml.enabled"),
    ("Notifications", ["0081"], ["notifications"], "serverless.notifications.enabled"),
    ("Observability", ["0088"], ["observability"], "serverless.observability.enabled"),
    ("Reports", ["0089"], ["reports"], "serverless.reports.enabled"),
    ("Asynchronous search", ["0084"], ["async-search"], "serverless.async_search.enabled"),
    ("Learning to rank", ["0071"], ["ltr"], "serverless.ltr.enabled"),
    ("k-NN", ["0039", "0086", "0087"], ["knn-"], "serverless.knn.enabled"),
    ("Geospatial", [], ["geospatial"], "serverless.geospatial.index_fields"),
    ("Security", ["0043", "0051", "0091"], ["security-"], "serverless.security.enabled"),
    ("Painless scripting", ["0069", "0073"], ["painless-"], "serverless.scripting.painless.native_compile"),
    ("Cross-cluster replication", ["0085"], ["replication"], None),
    ("Plugin system (native, WASM and gRPC tiers)", ["0052", "0080"], ["plugin-system", "extension-"], None),
    ("Plugin proxy to Java nodes", ["0046"], ["plugin-proxy"], None),
]


def plugin_page(specs, found, adr_rows):
    names = {r[0]: r[4] for r in adr_rows}
    out = ["# Plugin and API compatibility status", "",
           "What is built and what is verified for each ported plugin, from the repository's own "
           "records. For each plugin the table gives its decision (ADR), its switch and that switch's "
           "default as the code declares it, and the evidence counts of its specs. "
           "A `NOT-RUN` line is a criterion whose evidence the spec says was not produced; "
           "the lists below quote them. The REST-level differences per endpoint are in "
           "[Compatibility](../compatibility.md); the milestone table is in the [roadmap](../roadmap.md).", "",
           "| Plugin | ADR | Switch | Default | Specs | Specs with VERIFIED.md | Criteria | With evidence | NOT-RUN |", "|---|---|---|---|---|---|---|---|---|"]
    detail = []
    for name, adr_nums, prefixes, key in PLUGINS:
        for n in adr_nums:
            if n not in names:
                raise SystemExit(f"gen-docs-site: plugin {name} names ADR {n}, which does not exist")
        mine = [s for s in specs if any(s["dir"] == p or s["dir"].startswith(p) for p in prefixes)]
        if not mine:
            raise SystemExit(f"gen-docs-site: plugin {name} matches no spec directory")
        if key and key not in found:
            raise SystemExit(f"gen-docs-site: plugin {name} names setting {key}, which is not declared")
        adrs_ = ", ".join(f"[{n}](../adr/{names[n]})" for n in adr_nums) or "none"
        switch = f"`{key}`" if key else "no switch found"
        default = f"`{found[key]['default']}`" if key else ""
        links = ", ".join(f"[{s['dir']}](../specs/{s['dir']}/SPEC.md)" for s in mine[:4])
        links += f" and {len(mine) - 4} more" if len(mine) > 4 else ""
        acs, done = sum(s["acs"] for s in mine), sum(s["done"] for s in mine)
        nr = sum(len(s["notrun"]) for s in mine)
        hv = sum(s["verified"] for s in mine)
        out.append(f"| {name} | {adrs_} | {switch} | {default} | {links} | {hv} of {len(mine)} | {acs} | {done} | {nr} |")
        lines = [f"- [{s['dir']}](../specs/{s['dir']}/VERIFIED.md) AC-{n}: {t.strip()[:200]}" for s in mine for n, t in s["notrun"]]
        missing = [s["dir"] for s in mine if not s["verified"]]
        if lines or missing:
            detail += [f"## {name}", ""]
            if missing:
                detail += ["No `VERIFIED.md` yet: " + ", ".join(f"[{m}](../specs/{m}/SPEC.md)" for m in missing) + ".", ""]
            detail += lines[:15]
            if len(lines) > 15:
                detail.append(f"- and {len(lines) - 15} more `NOT-RUN` lines in the specs above.")
            detail.append("")
    return "\n".join(out + ["", "# What is recorded as not run", ""] + detail) + "\n"


# ---------------------------------------------------------------------- summary and assembly

def summary(adr_rows, specs, skills):
    s = ["# Summary", "",
         "[Introduction](site/overview.md)", "",
         "# Start", "",
         "- [Principles](principles.md)", "- [Roadmap and status](roadmap.md)", "",
         "# Architecture", "",
         "- [Architecture](architecture.md)", "- [Architecture map: where each part is decided](site/architecture-map.md)",
         "- [Deployment: roles and ingress](deployment.md)", "- [Protocols](protocols.md)",
         "- [Request budgets](request-budgets.md)", "- [Invariants](invariants.md)",
         "- [Porting from the Java](porting.md)", "- [Java dependencies](java-dependencies.md)",
         "- [k-NN measurements](knn-measurements.md)", "",
         "# Compatibility", "",
         "- [OpenSearch compatibility](compatibility.md)", "- [Plugin status](generated/plugins.md)", "",
         "# Decisions", "",
         "- [The ADR process](adr/README.md)", "- [ADR status index](generated/adrs.md)"]
    s += [f"  - [{n} {t[:80].replace('[', '(').replace(']', ')')}](adr/{f})" for n, t, _, _, f in adr_rows]
    s += ["", "# Operations", "",
          "- [Settings reference](generated/settings.md)", "- [Environment variables](generated/environment.md)",
          "- [Cloud setup](cloud-setup.md)", "",
          "# Contributing", "",
          "- [Orientation for people and agents](agents.md)", "- [Building this site](site/building.md)",
          "- [How-to guides](how-to/README.md)"]
    s += [f"  - [{t}](how-to/{f})" for f, t in
          [("add-a-crate.md", "Add a crate"), ("add-an-s3-call.md", "Add an S3 call"), ("add-a-setting.md", "Add a setting"),
           ("add-a-rest-endpoint.md", "Add a REST endpoint"), ("add-an-extension-point.md", "Add an extension point")]]
    s += ["- [CI](ci.md)", "- [Mechanical gates](mechanical-gates.md)", "- [Unsafe code](unsafe.md)",
          "- [Harness review](harness-review.md)", "- [Skills](skills/index.md)"]
    s += [f"  - [{n}](skills/{n}.md)" for n in skills]
    s += ["", "# Specs", "", "- [The spec process](specs/README.md)", "  - [Spec template](specs/TEMPLATE.md)",
          "- [Spec verification index](generated/specs.md)"]
    for sp in specs:
        s.append(f"  - [{sp['dir']}](specs/{sp['dir']}/SPEC.md)")
        for extra in sorted((DOCS / "specs" / sp["dir"]).glob("*.md")):
            if extra.name != "SPEC.md":
                s.append(f"    - [{extra.stem.title()}](specs/{sp['dir']}/{extra.name})")
    return "\n".join(s) + "\n"


def check_links(out_src):
    """Every relative link in the book source resolves to a file in it."""
    bad = []
    for f in sorted(out_src.rglob("*.md")):
        text = "".join(HREF_FENCE.split(read(f))[::2])
        for m in re.finditer(r"\]\((?!https?:|mailto:|#)([^)\s]+)\)", text):
            target = m.group(1).split("#")[0]
            if target and not (f.parent / target).resolve().exists():
                bad.append(f"{f.relative_to(out_src).as_posix()} -> {target}")
    if bad:
        raise SystemExit("gen-docs-site: broken links in the book source:\n  " + "\n  ".join(bad[:20]))


def copy_page(repo_rel, out_src):
    site = site_path(repo_rel)
    dest = out_src / site
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(rewrite(read(ROOT / repo_rel), repo_rel, site), encoding="utf-8")


def build(out):
    out_src = out / "src"
    if out_src.exists():
        shutil.rmtree(out_src)
    out_src.mkdir(parents=True)
    for md in sorted(DOCS.rglob("*.md")):
        copy_page(md.relative_to(ROOT).as_posix(), out_src)
    copy_page("AGENTS.md", out_src)
    skills = sorted(p.parent.name for p in (ROOT / ".agents/skills").glob("*/SKILL.md"))
    for n in skills:
        copy_page(f".agents/skills/{n}/SKILL.md", out_src)
    (out_src / "skills" / "index.md").write_text(
        "# Skills\n\nProcedures the repository's agents and contributors follow, one per page. "
        "Each says when to use it. The rules they carry are checked by the gates in "
        "[Mechanical gates](../mechanical-gates.md).\n", encoding="utf-8")

    adr_rows, specs, found = adrs(), all_specs(), settings()
    blocks, defaults, others = env_blocks()
    gen = out_src / "generated"
    gen.mkdir()
    (gen / "adrs.md").write_text(adr_page(adr_rows), encoding="utf-8")
    (gen / "specs.md").write_text(spec_page(specs), encoding="utf-8")
    (gen / "settings.md").write_text(settings_page(found), encoding="utf-8")
    (gen / "environment.md").write_text(env_page(blocks, defaults, others), encoding="utf-8")
    (gen / "plugins.md").write_text(plugin_page(specs, found, adr_rows), encoding="utf-8")
    (out_src / "SUMMARY.md").write_text(summary(adr_rows, specs, skills), encoding="utf-8")
    for line in (out_src / "SUMMARY.md").read_text().splitlines():
        m = re.search(r"\]\(([^)]+\.md)\)", line)
        if m and not (out_src / m.group(1)).exists():
            raise SystemExit(f"gen-docs-site: SUMMARY names {m.group(1)}, which was not written")
    listed = set(re.findall(r"\]\(([^)]+\.md)\)", (out_src / "SUMMARY.md").read_text()))
    unlisted = sorted(p.relative_to(out_src).as_posix() for p in out_src.rglob("*.md")) 
    unlisted = [u for u in unlisted if u not in listed and u != "SUMMARY.md"]
    if unlisted:
        raise SystemExit("gen-docs-site: pages the sidebar does not list (a link to one would break): " + ", ".join(unlisted))
    check_links(out_src)
    (out / "book.toml").write_text(
        '[book]\ntitle = "opensearch-serverless"\n'
        'description = "A Rust serverless OpenSearch over object storage"\n'
        'language = "en"\nsrc = "src"\n\n'
        f'[output.html]\ngit-repository-url = "{REPO}"\ndefault-theme = "light"\n\n'
        "[output.html.fold]\nenable = true\nlevel = 1\n\n"
        "[output.html.search]\nlimit-results = 20\nheading-split-level = 1\n", encoding="utf-8")
    print(f"gen-docs-site: {len(adr_rows)} ADRs, {len(specs)} specs, {len(found)} settings, {len(blocks)} env docs -> {out}")


def main(argv):
    if argv == ["--check"]:
        with tempfile.TemporaryDirectory() as d:
            build(Path(d))
        return 0
    if len(argv) != 1:
        print(__doc__)
        return 2
    build(Path(argv[0]).resolve())
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
