# oss-plugin-echo

A native plugin library the loader's tests load: it exports the C ABI of `oss_ext::c_abi` by hand and does what its input says, so a test can drive every path through the boundary. It is a test fixture and is never linked into the node.

Spec: [docs/specs/plugin-system](../../docs/specs/plugin-system/SPEC.md).
