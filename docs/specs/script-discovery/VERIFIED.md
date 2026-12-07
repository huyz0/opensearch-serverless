# Script discovery verification

Stock OpenSearch 3.10.0 provided the language, context and method response shapes. The earlier Rust revision returned its missing-handler error for `GET /_script_language`. The same test passed after adding the routes.

- AC-1: `script_discovery_reports_the_enabled_languages_and_context_methods` checks the script types, deterministic language order and contexts for the installed engines.
- AC-2: `script_discovery_reports_the_enabled_languages_and_context_methods` checks the score method signature and verifies every language's context names occur in the separate context response.
- AC-3: `script_discovery_reports_the_enabled_languages_and_context_methods` tests the common response option and rejected parameters. Its object-store meter remains unchanged.
- AC-4: `script_discovery_has_distinct_stock_permissions` grants each action individually and checks that the other endpoint returns 403.
- AC-5: `script_discovery_filters_painless_contexts_with_the_compiler_switch` checks both encodings, including a Painless-only context and expression pipeline contexts following the native pipeline gate. `script_discovery_reports_the_assembled_ingest_and_alerting_capabilities` checks ingest enabled and disabled with native Painless on and verifies the installed trigger signature.
