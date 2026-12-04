# Pinned Dashboards capability responses

## Contract

OpenSearch/Security 3.10.0 / 3.10.0.0 is pinned to Security commit
`45ba0787d56b0958c6ab39c984ed83f8ec064c8a`. Its `DashboardsInfoAction`
declares GET and POST, with fifteen response fields; `MultiTenancyConfigApiAction`
returns five tenancy fields. The matching Security Dashboards plugin is
3.10.0.0, commit `1fc47a4af335a57d5ac847296deed992ca371972`, for Dashboards
3.10.0. These are source contracts, not fresh stock HTTP recordings.

Both GET and read-only POST `/_plugins/_security/dashboardsinfo` serve any
signed-in identity. Preserve the existing fields, add `preferred_tenants: []`,
password validation message/regex, `resource_sharing_enabled: false`,
`api_tokens_enabled: false` and `max_duration_seconds: 0`. Multi-tenancy and
private tenancy stay false, no default/preferred tenant is advertised, and
sign-in options remain BASIC: this node has no browser OIDC/SAML redirect flow.
Tenancy/config GET stays administrator-only and adds `preferred_tenants: []`;
its PUT refusal remains 501. No policy or credential is changed by POST.

The password regex describes the implemented minimum of eight Unicode scalar
characters, including astral characters and line breaks. It must not copy the
stronger stock default rule that this node does not enforce. In ECMAScript
without flags it matches surrogate pairs as one character and disallows lone
surrogates, which cannot be Rust strings. API-token duration zero describes
unsupported token issuance, not the inactive maximum in the recorded
securityconfig template. These are explicit capability-value differences.

Nonempty bodies are refused with typed 400 on these information reads rather
than interpreted as policy updates. Query parameters remain checked by the
router. Stock body-error parity is not claimed.

## Acceptance criteria

- AC-1: GET and POST return the same exact fifteen-key JSON shape to admin and ordinary users; missing/wrong credentials remain 401. Identity escaping is correct and a token retains its own identity.
- AC-2: Tenancy/config has exactly five keys, agrees with the effective tenancy-off securityconfig values and stays administrator-only. Attempted information/config writes do not enable tenancy or persist policy.
- AC-3: Password message/regex reflect MIN_PASSWORD_CHARS and match actual server acceptance at the short/long and Unicode boundaries; an ECMAScript corpus verifies surrogate pairs and line breaks. Unsupported capabilities are false/zero and no unsupported sign-in flow is advertised.
- AC-4: Two HTTP nodes over one emulator measure exact zero warm S3 requests, read bytes and written bytes for metadata reads, refusals and idle time. Cold empty-policy loading remains five marker GETs; policy refresh, revocation and recovery are unchanged. No timer, cache, LIST or update fan-out is added.

## Verification limits

Attempt an actual isolated Dashboards login if a verified distribution is
available under the existing environment policy. API/source checks alone never
establish a real UI login or saved-object migration parity. Record the first
blocking prerequisite rather than fake backend startup responses or weaken
security. Test only temporary stores and local listeners.

[ADR 0122](../../adr/0122-dashboards-login-routes-report-tenancy-off.md) amendment
records these choices and the verification limit.
