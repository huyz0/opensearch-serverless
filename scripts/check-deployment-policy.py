#!/usr/bin/env python3
"""Only a managed branch child replaces a router's authorizer.

`Router::set_deployment_policy` drops the route authorizer and puts the
branch gateway's own policy in its place (ADR 0213). On any other node that
would silently turn off the security plugin's authorization, so the one
caller outside `oss-rest` is the gateway's install path.

Any mention of the name counts, so a path call (`Router::set_deployment_policy`)
or a call split over lines is caught too.

Cannot catch: a call through a wrapper or macro that hides the method name.
"""
import re
import sys

from checklib import read, report, tracked

CALL = re.compile(r"\bset_deployment_policy\b")
ALLOWED = ("crates/node/src/boot/gateway.rs", "crates/rest/src/")


def main():
    hits = []
    for rel in tracked({".rs"}):
        if rel.startswith(ALLOWED):
            continue
        text = read(rel)
        for m in CALL.finditer(text):
            n = text.count("\n", 0, m.start()) + 1
            hits.append(
                f"{rel}:{n}: only the managed branch gateway may replace a router's authorizer"
            )
    return report("check-deployment-policy", hits)


if __name__ == "__main__":
    sys.exit(main())
