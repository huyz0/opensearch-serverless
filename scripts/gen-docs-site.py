#!/usr/bin/env python3
"""Builds the documentation site's mdBook source from the files already in the tree.

  gen-docs-site.py OUT        write OUT/book.toml and OUT/src/ (then: mdbook-mermaid install OUT; mdbook build OUT)
  gen-docs-site.py --check    generate into a temporary directory and fail on a broken
                              input (see below)

Nothing in OUT is committed. The site is a chosen set of pages: the prose in PAGES (docs/,
AGENTS.md and the skills) and the pages under docs/site/, with relative links re-pointed (a
link to a file that is not a site page becomes a GitHub link, and a link to an architecture
decision record is dropped to its text). The pages under generated/ are read from the tree
each run: spec evidence counts from each SPEC.md and VERIFIED.md, settings and their
defaults from the `*Setting::new(` declarations in crates/, environment variables from the
doc comments in the node's boot config. The site claims no number the tree does not hold.

The build fails when: a spec has no SPEC.md; a plugin row names a setting or spec
directory that is not there; a relative link in the book source resolves to no file; a
page of the sidebar is not written; or any published page still mentions the Java
implementation after the sentences that do are removed (the site describes this
implementation only).

Cannot catch: a VERIFIED.md line that names a test that does not prove its criterion
(scripts/check-verified.py checks only that the test exists).
"""
import os
import re
import shutil
import sys
import tempfile
from pathlib import Path

from checklib import ROOT

REPO = "https://github.com/huyz0/opensearch-serverless"
DOCS = ROOT / "docs"
CRATES = ROOT / "crates"

# Prose pages copied into the site: repo path -> site path.
PAGES = {
    "docs/architecture.md": "design/crate-map.md",
    "docs/principles.md": "principles.md",
    "docs/invariants.md": "invariants.md",
    "docs/compatibility.md": "compatibility.md",
    "docs/request-budgets.md": "request-budgets.md",
    "docs/deployment.md": "deployment.md",
    "docs/knn-measurements.md": "knn-measurements.md",
    "docs/ebs-cost.md": "ebs-cost.md",
    "docs/cloud-setup.md": "cloud-setup.md",
    "docs/ci.md": "ci.md",
    "docs/mechanical-gates.md": "mechanical-gates.md",
    "docs/unsafe.md": "unsafe.md",
    "AGENTS.md": "agents.md",
}
HOWTO = ["README", "add-a-crate", "add-an-s3-call", "add-a-setting", "add-a-rest-endpoint", "add-an-extension-point"]
for _n in HOWTO:
    PAGES[f"docs/how-to/{_n}.md"] = f"how-to/{_n}.md"
SKILLS = sorted(p.parent.name for p in (ROOT / ".agents/skills").glob("*/SKILL.md"))
for _n in SKILLS:
    PAGES[f".agents/skills/{_n}/SKILL.md"] = f"skills/{_n}.md"
CURATED = sorted(p.relative_to(DOCS).as_posix() for p in (DOCS / "site").rglob("*.md"))
for _c in CURATED:
    PAGES[f"docs/{_c}"] = _c

# One flat light theme and one neutral dark theme replace mdBook's tinted defaults (navy, ayu,
# rust, coal all share a blue or brown wash). The dark one also answers navy, ayu and coal, so
# a reader whose browser or earlier choice picked one of them gets it.
THEME_CSS = """\
:root { --content-max-width: 1100px; }
html { font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "Helvetica Neue", Arial, sans-serif; }
code, pre, .hljs { font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; }
.light, .rust {
  --bg: #ffffff; --fg: #1f2328; --sidebar-bg: #f6f8fa; --sidebar-fg: #1f2328;
  --sidebar-non-existant: #8c959f; --sidebar-active: #0969da; --sidebar-spacer: #d0d7de;
  --scrollbar: #d0d7de; --icons: #656d76; --icons-hover: #1f2328; --links: #0969da;
  --inline-code-color: #1f2328; --theme-popup-bg: #ffffff; --theme-popup-border: #d0d7de;
  --theme-hover: #f6f8fa; --quote-bg: #f6f8fa; --quote-border: #d0d7de;
  --table-border-color: #d0d7de; --table-header-bg: #f6f8fa; --table-alternate-bg: #ffffff;
  --searchbar-border-color: #d0d7de; --searchbar-bg: #ffffff; --searchbar-fg: #1f2328;
  --searchbar-shadow-color: #d0d7de; --searchresults-header-fg: #656d76;
  --searchresults-border-color: #d0d7de; --searchresults-li-bg: #f6f8fa; --search-mark-bg: #fff8c5;
}
.coal, .navy, .ayu {
  --bg: #0d1117; --fg: #e6edf3; --sidebar-bg: #010409; --sidebar-fg: #c9d1d9;
  --sidebar-non-existant: #6e7681; --sidebar-active: #58a6ff; --sidebar-spacer: #21262d;
  --scrollbar: #30363d; --icons: #8b949e; --icons-hover: #e6edf3; --links: #58a6ff;
  --inline-code-color: #e6edf3; --theme-popup-bg: #161b22; --theme-popup-border: #30363d;
  --theme-hover: #21262d; --quote-bg: #161b22; --quote-border: #30363d;
  --table-border-color: #30363d; --table-header-bg: #161b22; --table-alternate-bg: #0d1117;
  --searchbar-border-color: #30363d; --searchbar-bg: #0d1117; --searchbar-fg: #e6edf3;
  --searchbar-shadow-color: #010409; --searchresults-header-fg: #8b949e;
  --searchresults-border-color: #30363d; --searchresults-li-bg: #161b22; --search-mark-bg: #9e6a03;
}
.content a { text-decoration: none; }
.content a:hover { text-decoration: underline; }
.content :not(pre) > code { background: rgba(110, 118, 129, .15); border-radius: 4px; padding: .1em .35em; }
.content pre { border: 1px solid var(--table-border-color); border-radius: 6px; }
.content table td, .content table th { border-color: var(--table-border-color); }
.content table { display: block; max-width: 100%; overflow-x: auto; scrollbar-width: thin; }
.content table td { vertical-align: top; }
.content table td:last-child { min-width: 22em; }
.content table.table-tall { max-height: 70vh; overflow-y: auto; }
.content table.table-tall thead th { position: sticky; top: 0; background: var(--table-header-bg); z-index: 1; }
h1, h2, h3 { font-weight: 600; }
"""

# Click a diagram to open it full screen: wheel zooms about the pointer, a drag pans, the close
# button, Escape or a click on the backdrop closes it. Mermaid draws the SVG in the browser, so
# the script waits for it.
VIEWER_JS = """\
(function () {
  function open(svg) {
    var vb = svg.viewBox && svg.viewBox.baseVal;
    var w = vb && vb.width ? vb.width : svg.getBoundingClientRect().width;
    var h = vb && vb.height ? vb.height : svg.getBoundingClientRect().height;
    var overlay = document.createElement("div");
    overlay.className = "diagram-overlay";
    overlay.setAttribute("role", "dialog");
    overlay.setAttribute("aria-label", "Diagram viewer");
    var stage = document.createElement("div");
    stage.className = "diagram-stage";
    var copy = svg.cloneNode(true);
    copy.removeAttribute("style");
    copy.setAttribute("width", w);
    copy.setAttribute("height", h);
    stage.appendChild(copy);
    var close = document.createElement("button");
    close.className = "diagram-close";
    close.type = "button";
    close.setAttribute("aria-label", "Close diagram");
    close.textContent = "\\u00d7";
    var hint = document.createElement("div");
    hint.className = "diagram-hint";
    hint.textContent = "Scroll to zoom, drag to pan, double-click to reset";
    overlay.appendChild(stage);
    overlay.appendChild(close);
    overlay.appendChild(hint);
    document.body.appendChild(overlay);
    document.body.classList.add("diagram-open");

    var s = 1, x = 0, y = 0;
    function apply() { stage.style.transform = "translate(" + x + "px," + y + "px) scale(" + s + ")"; }
    function fit() {
      var r = overlay.getBoundingClientRect();
      s = Math.min(1, (r.width * 0.9) / w, (r.height * 0.85) / h);
      if (s < 0.05) s = 0.05;
      x = (r.width - w * s) / 2;
      y = (r.height - h * s) / 2;
      apply();
    }
    fit();
    overlay.addEventListener("wheel", function (e) {
      e.preventDefault();
      var f = Math.exp(-e.deltaY * 0.0015);
      var n = Math.min(20, Math.max(0.05, s * f));
      var r = overlay.getBoundingClientRect();
      var px = e.clientX - r.left, py = e.clientY - r.top;
      x = px - (px - x) * (n / s);
      y = py - (py - y) * (n / s);
      s = n;
      apply();
    }, { passive: false });
    var drag = null;
    overlay.addEventListener("pointerdown", function (e) {
      if (e.target === close) return;
      drag = { id: e.pointerId, px: e.clientX, py: e.clientY, x: x, y: y, moved: false };
      overlay.setPointerCapture(e.pointerId);
      overlay.classList.add("panning");
    });
    overlay.addEventListener("pointermove", function (e) {
      if (!drag || drag.id !== e.pointerId) return;
      var dx = e.clientX - drag.px, dy = e.clientY - drag.py;
      if (Math.abs(dx) + Math.abs(dy) > 3) drag.moved = true;
      x = drag.x + dx; y = drag.y + dy;
      apply();
    });
    function end(e) {
      if (!drag || drag.id !== e.pointerId) return;
      var click = !drag.moved && e.target === overlay;
      drag = null;
      overlay.classList.remove("panning");
      if (click) shut();
    }
    overlay.addEventListener("pointerup", end);
    overlay.addEventListener("pointercancel", end);
    overlay.addEventListener("dblclick", fit);
    function key(e) { if (e.key === "Escape") shut(); }
    function shut() {
      document.removeEventListener("keydown", key);
      overlay.remove();
      document.body.classList.remove("diagram-open");
    }
    close.addEventListener("click", shut);
    document.addEventListener("keydown", key);
    close.focus();
  }

  function arm() {
    document.querySelectorAll(".mermaid").forEach(function (box) {
      var svg = box.querySelector("svg");
      if (!svg || box.dataset.viewer) return;
      box.dataset.viewer = "1";
      box.classList.add("diagram-zoomable");
      box.setAttribute("title", "Click to view full screen");
      box.addEventListener("click", function () { open(box.querySelector("svg")); });
    });
  }
  document.querySelectorAll(".content table").forEach(function (tb) {
    if (tb.rows.length > 25) tb.classList.add("table-tall");
  });
  new MutationObserver(arm).observe(document.body, { childList: true, subtree: true });
  window.addEventListener("load", arm);
  arm();
})();
"""

VIEWER_CSS = """\
.diagram-zoomable { cursor: zoom-in; }
body.diagram-open { overflow: hidden; }
.diagram-overlay {
  position: fixed; inset: 0; z-index: 1000; overflow: hidden; cursor: grab; touch-action: none;
  background: var(--bg); user-select: none;
}
.diagram-overlay.panning { cursor: grabbing; }
.diagram-stage { position: absolute; left: 0; top: 0; transform-origin: 0 0; will-change: transform; }
.diagram-stage svg { display: block; max-width: none; }
.diagram-close {
  position: absolute; top: 16px; right: 16px; width: 40px; height: 40px; border-radius: 50%;
  border: 1px solid var(--table-border-color); background: var(--theme-popup-bg); color: var(--fg);
  font-size: 26px; line-height: 1; cursor: pointer;
}
.diagram-close:hover { background: var(--theme-hover); }
.diagram-hint {
  position: absolute; left: 50%; bottom: 16px; transform: translateX(-50%); font-size: 13px;
  color: var(--icons); pointer-events: none;
}
"""


def read(p):
    return Path(p).read_text(encoding="utf-8")


# ---------------------------------------------------------------------- the Java scrub

JAVA = re.compile(r"(?<![A-Za-z])Java(?![a-z])|\bJVM\b|(?<![A-Za-z])java(?![a-z])|serverlessshell|\b(?:the|a|serverless) shell\b|\bshell's\b|\bstrangler\b|\bport-map\b|\bport map\b", re.I)
ADRREF = re.compile(r"\bADRs? \d{4}\b|\bdocs/adr/")
SENT = re.compile(r"(?<=[.!?;])\s+(?=[A-Z`*(\[|])")
MARK = re.compile(r"^(\s*(?:[-*]|\d+\.)\s+|\s*>\s*)")


def drop_parens(s):
    """Remove each parenthetical that mentions Java, innermost first, and an ADR number
    that trails other words in a parenthetical or a list."""
    prev = None
    while prev != s:
        prev = s
        s = re.sub(r"\s*\([^()]*(?:Java|JVM)[^()]*\)", "", s)
    s = re.sub(r"\s*\(\s*(?:slice \d+ of )?ADRs? \d{4}\s*\)", "", s)
    s = re.sub(r",\s*(?:slice \d+ of )?ADRs? \d{4}(?:(?:,| and|/)\s*(?:ADR )?\d{4})*(?=\s*[,;)])", "", s)
    return s


def unwanted(s):
    return bool(JAVA.search(s) or ADRREF.search(s))


def drop_sentences(s):
    return " ".join(x for x in SENT.split(s) if not unwanted(x))


def scrub(text):
    """Remove what describes the Java implementation: parentheticals, then sentences,
    then table cells, then whole rows and sections that cannot be saved."""
    out, skip, in_fence = [], None, False
    for line in drop_parens(text).split("\n"):
        if line.lstrip().startswith("```"):
            in_fence = not in_fence
            if skip is None:
                out.append(line)
            continue
        if in_fence:
            if skip is None and not unwanted(line):
                out.append(line)
            continue
        h = re.match(r"(#+)\s", line)
        if h:
            level = len(h.group(1))
            if skip is not None and level <= skip:
                skip = None
            if skip is None:
                if unwanted(line):
                    skip = level
                else:
                    out.append(line)
            continue
        if skip is not None:
            continue
        if not unwanted(line):
            out.append(line)
        elif line.lstrip().startswith("|"):
            cells = [c.strip() for c in line.strip().strip("|").split("|")]
            fixed = [drop_sentences(c) if unwanted(c) else c for c in cells]
            if any(c and not f for c, f in zip(cells, fixed)):
                continue
            out.append("| " + " | ".join(fixed) + " |")
        else:
            m = MARK.match(line)
            kept = drop_sentences(line[m.end():] if m else line)
            if kept.strip():
                out.append((m.group(1) if m else "") + kept)
    return re.sub(r"\n{3,}", "\n\n", "\n".join(out))


ADR_TARGET = re.compile(r"(?:^|/)adr/")
LINK = re.compile(r"\[([^\]]*)\]\((?!https?:|mailto:|#)([^)\s]+)((?:\s+\"[^\"]*\")?)\)")
FENCE = re.compile(r"^```", re.M)


def rewrite(text, repo_rel, out_rel):
    """Point relative links at the site, or at GitHub; unlink architecture decision records."""
    src_dir = (ROOT / repo_rel).parent
    parts = FENCE.split(text)
    for i in range(0, len(parts), 2):  # even parts are prose, odd ones are fenced code
        parts[i] = LINK.sub(lambda m: link(m, src_dir, out_rel), parts[i])
        parts[i] = re.sub(r"\s*\((?:see |under )?ADRs? \d{4}(?:(?:,| and|/)\s*(?:ADR )?\d{4})*\)", "", parts[i])
    return "```".join(parts)


def link(m, src_dir, out_rel):
    label, target, title = m.group(1), m.group(2), m.group(3)
    if target.startswith("site:"):
        # a link to a generated page, which has no file in the tree: written `site:generated/x.md`
        return f"[{label}]({os.path.relpath(target[5:], Path(out_rel).parent or '.').replace(chr(92), '/')})"
    path, _, anchor = target.partition("#")
    if not path:
        return m.group(0)
    dest = (src_dir / path).resolve()
    try:
        rel = dest.relative_to(ROOT).as_posix()
    except ValueError:
        return m.group(0)
    if ADR_TARGET.search(rel) and rel.startswith("docs/adr"):
        return label
    if not dest.exists():
        raise SystemExit(f"gen-docs-site: {out_rel} links to {target}, which is not in the tree")
    if dest.is_dir() and (dest / "README.md").exists() and f"{rel}/README.md" in PAGES:
        rel = f"{rel}/README.md"
    if rel in PAGES:
        here = Path(out_rel).parent
        url = Path(os.path.relpath(PAGES[rel], here or ".")).as_posix()
    else:
        url = f"{REPO}/{'tree' if dest.is_dir() else 'blob'}/main/{rel}"
    return f"[{label}]({url}{'#' + anchor if anchor else ''}{title})"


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
           "`scripts/check-verified.py` checks only that every named test exists. "
           "Each name links to the spec in the repository.", "",
           "| Spec | Criteria | With evidence | NOT-RUN | VERIFIED.md |", "|---|---|---|---|---|"]
    base = f"{REPO}/blob/main/docs/specs"
    for s in specs:
        v = f"[yes]({base}/{s['dir']}/VERIFIED.md)" if s["verified"] else "none"
        out.append(f"| [{s['dir']}]({base}/{s['dir']}/SPEC.md) | {s['acs']} | {s['done']} | {len(s['notrun'])} | {v} |")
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

# (name, spec directory prefixes, the switch's key)
PLUGINS = [
    ("SQL", ["sql-"], "serverless.sql.enabled"),
    ("PPL", ["ppl-"], "serverless.ppl.enabled"),
    ("Index State Management", ["ism"], "serverless.ism.enabled"),
    ("Alerting", ["alerting"], None),
    ("Anomaly detection", ["anomaly-detection"], "serverless.ad.enabled"),
    ("ML Commons", ["ml-commons"], "serverless.ml.enabled"),
    ("Notifications", ["notifications"], "serverless.notifications.enabled"),
    ("Observability", ["observability"], "serverless.observability.enabled"),
    ("Reports", ["reports"], "serverless.reports.enabled"),
    ("Asynchronous search", ["async-search"], "serverless.async_search.enabled"),
    ("Learning to rank", ["ltr"], "serverless.ltr.enabled"),
    ("k-NN", ["knn-"], "serverless.knn.enabled"),
    ("Geospatial", ["geospatial"], "serverless.geospatial.index_fields"),
    ("Security", ["security-"], "serverless.security.enabled"),
    ("Painless scripting", ["painless-"], "serverless.scripting.painless.native_compile"),
    ("Cross-cluster replication", ["replication"], None),
    ("Plugin system (native, WASM and gRPC tiers)", ["plugin-system", "extension-"], None),
]


def plain(line):
    """A quoted evidence line as plain text: links reduced to their labels."""
    return re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", line).strip()


def plugin_page(specs, found):
    base = f"{REPO}/blob/main/docs/specs"
    out = ["# Plugin status", "",
           "What is built and what is verified for each plugin, from the repository's own records. "
           "For each plugin the table gives its switch and that switch's default as the code declares it, "
           "and the evidence counts of its specs. A `NOT-RUN` line is a criterion whose evidence the spec "
           "says was not produced; the lists below quote them. The REST-level differences per endpoint are in "
           "[Compatibility](../compatibility.md). A spec with no `VERIFIED.md` has no evidence written yet, "
           "which is different from evidence that failed.", "",
           "| Plugin | Switch | Default | Specs | With VERIFIED.md | Criteria | With evidence | NOT-RUN |", "|---|---|---|---|---|---|---|---|"]
    detail = []
    for name, prefixes, key in PLUGINS:
        mine = [s for s in specs if any(s["dir"] == p or s["dir"].startswith(p) for p in prefixes)]
        if not mine:
            raise SystemExit(f"gen-docs-site: plugin {name} matches no spec directory")
        if key and key not in found:
            raise SystemExit(f"gen-docs-site: plugin {name} names setting {key}, which is not declared")
        switch = f"`{key}`" if key else "no switch"
        default = f"`{found[key]['default']}`" if key else ""
        links = ", ".join(f"[{s['dir']}]({base}/{s['dir']}/SPEC.md)" for s in mine[:4])
        links += f" and {len(mine) - 4} more" if len(mine) > 4 else ""
        acs, done = sum(s["acs"] for s in mine), sum(s["done"] for s in mine)
        nr = sum(len(s["notrun"]) for s in mine)
        hv = sum(s["verified"] for s in mine)
        out.append(f"| {name} | {switch} | {default} | {links} | {hv} of {len(mine)} | {acs} | {done} | {nr} |")
        lines = []
        for s in mine:
            for n, t in s["notrun"]:
                q = plain(f"[{s['dir']}]({base}/{s['dir']}/VERIFIED.md) AC-{n}: {t.strip()[:200]}")
                if not JAVA.search(q):
                    lines.append(f"- {s['dir']} AC-{n}: {plain(t.strip()[:200])}")
        missing = [s["dir"] for s in mine if not s["verified"]]
        if lines or missing:
            detail += [f"## {name}", ""]
            if missing:
                detail += ["No `VERIFIED.md` yet: " + ", ".join(f"[{m}]({base}/{m}/SPEC.md)" for m in missing) + ".", ""]
            detail += lines[:15]
            if len(lines) > 15:
                detail.append(f"- and {len(lines) - 15} more `NOT-RUN` lines in the specs above.")
            detail.append("")
    return "\n".join(out + ["", "# What is recorded as not run", ""] + detail) + "\n"


# ---------------------------------------------------------------------- summary and assembly

def summary():
    s = ["# Summary", "", "[Overview](site/overview.md)", "",
         "# Get started", "",
         "- [Quickstart](site/quickstart.md)", "- [Writes, visibility and durability](site/concepts.md)", "- [FAQ](site/faq.md)", "- [Known gaps](site/known-gaps.md)", "",
         "# Design", "",
         "- [From requirements to design](site/design/requirements.md)",
         "- [Cost and durability](site/design/cost-and-durability.md)",
         "- [The write path](site/design/write-path.md)",
         "- [The read path](site/design/read-path.md)",
         "- [Growth and failure](site/design/growth-and-failure.md)",
         "- [Crate map](design/crate-map.md)",
         "- [k-NN measurements](knn-measurements.md)", "",
         "# EBS mode", "",
         "- [EBS mode at a glance](site/ebs/index.md)",
         "- [EBS mode design](site/ebs/design.md)",
         "- [Run EBS mode](site/ebs/guide.md)",
         "- [EBS settings](site/ebs/settings.md)",
         "- [Failures and limits](site/ebs/failures.md)",
         "- [What an EBS-mode node costs](ebs-cost.md)", "",
         "# Compatibility", "",
         "- [OpenSearch compatibility](compatibility.md)", "- [Plugin status](generated/plugins.md)",
         "- [Spec evidence index](generated/specs.md)", "",
         "# Operations", "",
         "- [Deployment: roles and ingress](deployment.md)", "- [Settings reference](generated/settings.md)",
         "- [Environment variables](generated/environment.md)", "- [Request budgets](request-budgets.md)",
         "- [Cloud setup](cloud-setup.md)", "",
         "# Contributing", "",
         "- [Orientation for people and agents](agents.md)", "- [Principles](principles.md)", "- [Invariants](invariants.md)",
         "- [How-to guides](how-to/README.md)"]
    names = {"add-a-crate": "Add a crate", "add-an-s3-call": "Add an S3 call", "add-a-setting": "Add a setting",
             "add-a-rest-endpoint": "Add a REST endpoint", "add-an-extension-point": "Add an extension point"}
    s += [f"  - [{names[n]}](how-to/{n}.md)" for n in HOWTO if n in names]
    s += ["- [CI](ci.md)", "- [Mechanical gates](mechanical-gates.md)", "- [Unsafe code](unsafe.md)",
          "- [Building this site](site/building.md)", "- [Skills](skills/index.md)"]
    s += [f"  - [{n}](skills/{n}.md)" for n in SKILLS]
    return "\n".join(s) + "\n"


def check_links(out_src):
    """Every relative link in the book source resolves to a file in it."""
    bad = []
    for f in sorted(out_src.rglob("*.md")):
        text = "".join(FENCE.split(read(f))[::2])
        for m in re.finditer(r"\]\((?!https?:|mailto:|#)([^)\s]+)\)", text):
            target = m.group(1).split("#")[0]
            if target and not (f.parent / target).resolve().exists():
                bad.append(f"{f.relative_to(out_src).as_posix()} -> {target}")
    if bad:
        raise SystemExit("gen-docs-site: broken links in the book source:\n  " + "\n  ".join(bad[:20]))


def check_java(out_src):
    """No published page describes the Java implementation."""
    for f in sorted(out_src.rglob("*.md")):
        for n, line in enumerate(read(f).splitlines(), 1):
            if unwanted(line):
                raise SystemExit(f"gen-docs-site: {f.relative_to(out_src).as_posix()}:{n} still names the previous implementation or a decision record: {line[:100]}")


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def build(out):
    out_src = out / "src"
    if out_src.exists():
        shutil.rmtree(out_src)
    out_src.mkdir(parents=True)
    for repo_rel, site in sorted(PAGES.items()):
        if not (ROOT / repo_rel).exists():
            raise SystemExit(f"gen-docs-site: page {repo_rel} is listed and missing")
        text = rewrite(read(ROOT / repo_rel), repo_rel, site)
        # the curated pages are written for the site and must pass the content check as written
        write(out_src / site, text if repo_rel.startswith("docs/site/") else scrub(text))
    write(out_src / "skills" / "index.md",
          "# Skills\n\nProcedures the repository's contributors and agents follow, one per page. "
          "Each says when to use it. The rules they carry are checked by the gates in "
          "[Mechanical gates](../mechanical-gates.md).\n")
    specs, found = [s for s in all_specs() if not JAVA.search(s["dir"])], settings()
    blocks, defaults, others = env_blocks()
    gen = out_src / "generated"
    write(gen / "specs.md", spec_page(specs))
    write(gen / "settings.md", scrub(settings_page(found)))
    write(gen / "environment.md", scrub(env_page(blocks, defaults, others)))
    write(gen / "plugins.md", plugin_page(specs, found))
    write(out_src / "SUMMARY.md", summary())
    for line in (out_src / "SUMMARY.md").read_text().splitlines():
        m = re.search(r"\]\(([^)]+\.md)\)", line)
        if m and not (out_src / m.group(1)).exists():
            raise SystemExit(f"gen-docs-site: SUMMARY names {m.group(1)}, which was not written")
    listed = set(re.findall(r"\]\(([^)]+\.md)\)", (out_src / "SUMMARY.md").read_text()))
    unlisted = [u for u in sorted(p.relative_to(out_src).as_posix() for p in out_src.rglob("*.md"))
                if u not in listed and u != "SUMMARY.md"]
    if unlisted:
        raise SystemExit("gen-docs-site: pages the sidebar does not list (a link to one would break): " + ", ".join(unlisted))
    check_links(out_src)
    check_java(out_src)
    write(out / "theme-custom.css", THEME_CSS + VIEWER_CSS)
    write(out / "diagram-viewer.js", VIEWER_JS)
    write(out / "book.toml",
          '[book]\ntitle = "opensearch-serverless"\n'
          'description = "A Rust serverless OpenSearch over object storage"\n'
          'language = "en"\nsrc = "src"\n\n'
          f'[output.html]\ngit-repository-url = "{REPO}"\ndefault-theme = "light"\npreferred-dark-theme = "coal"\nadditional-css = ["theme-custom.css"]\n'
          'additional-js = ["mermaid.min.js", "mermaid-init.js", "diagram-viewer.js"]\n\n'
          "[output.html.fold]\nenable = true\nlevel = 1\n\n"
          "[output.html.search]\nlimit-results = 20\nheading-split-level = 1\n\n"
          '[preprocessor.mermaid]\ncommand = "mdbook-mermaid"\n')
    print(f"gen-docs-site: {len(PAGES)} pages, {len(specs)} specs, {len(found)} settings, {len(blocks)} env docs -> {out}")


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
