# Verification

- AC-1: `root_delete_requires_an_index_and_reuses_the_named_mutation` checks the successful acknowledgement, ignored missing index and full metered equality against the named route. The 3.10.0 reference accepted a root DELETE for a disposable index by query parameter.
- AC-2: `root_delete_requires_an_index_and_reuses_the_named_mutation` checks the stock missing and empty parameter errors before any S3 operation.
- AC-3: `root_delete_needs_all_access_before_resolving_the_query_index` checks the assembled node's refusal for an index-only caller, permits that caller on the named route and accepts the root request for an administrator.
- AC-4: `invalid_index_delete_options_refuse_before_the_mutation` checks stock timeout and index-option errors for both routes. The regression first reproduced the undesired deletion. After the fix all 21 index-delete tests and the assembled authorization test passed. It also covers leading and internal blank wildcard tokens and a nonbreaking-space boolean. `root_delete_requires_an_index_and_reuses_the_named_mutation` checks the distinct stock error when missing names may be ignored and a match is still required.
