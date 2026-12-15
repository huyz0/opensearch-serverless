#!/usr/bin/env python3
"""Only a managed branch child replaces a router's authorizer.

`Router::set_deployment_policy` drops the route authorizer and puts the
branch gateway's own policy in its place (ADR 0213). On any other node that
would silently turn off the security plugin's authorization, so the one
caller outside `oss-rest` is the gateway's install path.

Cannot catch: a call through a wrapper or macro that hides the method name.
"""
import re
import sys

from checklib import read, report, tracked

CALL = re.compile(r"\.set_deployment_policy\s*\(")
ALLOWED = ("crates/node/src/boot/gateway.rs", "crates/rest/src/")


def main():
    hits = []
    for rel in tracked({".rs"}):
        if rel.startswith(ALLOWED):
            continue
        for n, line in enumerate(read(rel).splitlines(), 1):
            if CALL.search(line):
                hits.append(
                    f"{rel}:{n}: only the managed branch gateway may replace a router's authorizer"
                )
    return report("check-deployment-policy", hits)


if __name__ == "__main__":
    sys.exit(main())
