#!/usr/bin/env python3
"""Offline checks of install.py's changes (docs/specs/stock-placement)."""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import install  # noqa: E402

A = install.AWARENESS
S = install.SENTINEL
EX = install.EXCLUDES


def check(what, got, want):
    if got != want:
        sys.exit(f"selftest: {what}: got {got!r}, want {want!r}")


def main():
    check("unset", install.awareness_changes({}, False), {"persistent": {A: S}})
    check("kept", install.awareness_changes({"persistent": {A: "zone"}}, False), {"persistent": {A: f"zone,{S}"}})
    check("list", install.awareness_changes({"persistent": {A: ["zone", S]}}, False), {})
    check("transient too", install.awareness_changes({"persistent": {A: S}, "transient": {A: "zone"}}, False),
          {"transient": {A: f"zone,{S}"}})
    check("remove keeps", install.awareness_changes({"persistent": {A: f"zone,{S}"}}, True), {"persistent": {A: "zone"}})
    check("remove last", install.awareness_changes({"persistent": {A: S}}, True), {"persistent": {A: None}})
    check("remove none", install.awareness_changes({}, True), {})
    check("from the yml", install.awareness_changes({"defaults": {A: "zone"}}, False), {"persistent": {A: f"zone,{S}"}})
    check("blocked", install.blocked({"a": {"settings": {"index.blocks.read_only_allow_delete": "true"}},
                                      "b": {"settings": {}}}, ["a", "b"]), ["a"])
    indices = {
        "all": {"settings": {"index.auto_expand_replicas": "0-all"}},
        "one-all": {"settings": {"index.auto_expand_replicas": "1-all"}},
        "bounded": {"settings": {"index.auto_expand_replicas": "0-1"}},
        "plain": {"settings": {}},
        "marked": {"settings": {"index.auto_expand_replicas": "0-all",
                                "index.routing.allocation.require.oss_storage_hybrid": "true"}},
        "done": {"settings": {"index.auto_expand_replicas": "0-all", EX[0]: "true", EX[1]: "true"}},
    }
    check("excludes", [n for n, _ in install.index_changes(indices, False)], ["all", "one-all"])
    check("remove excludes", [n for n, _ in install.index_changes(indices, True)], ["done"])
    print("selftest: ok")


if __name__ == "__main__":
    main()
