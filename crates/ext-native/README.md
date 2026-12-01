# oss-ext-native

Loads native plugin libraries (`.so`, `.dylib`) that speak the C ABI of `oss_ext::c_abi`. No code of a library runs before its bytes are checked against the policy.

## Owns
`trust` (the SHA-256 allow-list decision), `private` (the private verified copy that is loaded, re-hashed at every load), `guard` (the crash-loop guard: node-local marker files, no store request).

## Depends on
`oss-ext` (the contract and the ABI types), `sha2`, `ring` (the Ed25/519 check).

## Entry points
`trust::verified_hash` and `private::PrivateCopy::write`. Spec: [docs/specs/plugin-system](../../docs/specs/plugin-system/SPEC.md); decision: [ADR 0080](../../docs/adr/0080-one-plugin-system-three-tiers.md), section 1a.
