# oss-plugin-sdk-echo

A native plugin library written with `oss-plugin-sdk`: `echo:<bytes>` answers the bytes, `host:<op>` asks the host and answers what it said, `fail` answers an invalid argument with a detail, and `panic` panics. A test fixture, never linked into the node. It depends on the SDK and nothing else in the workspace.

Spec: [docs/specs/plugin-system](../../docs/specs/plugin-system/SPEC.md).
