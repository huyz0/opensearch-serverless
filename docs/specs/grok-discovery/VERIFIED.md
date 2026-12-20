# Verification

The name-to-expression maps in all 20 local pattern files matched their
[OpenSearch 3.10 counterparts](https://github.com/opensearch-project/OpenSearch/tree/3.10/libs/grok/src/main/resources/patterns)
after excluding blank lines and comments. The HTTP test uses the in-process
emulator.

- AC-1: `grok_discovery_reads_only_builtins` passed for default, bare s, true and false. The sorted response is compared byte-for-byte with a sorted map.
- AC-2: `grok_discovery_reads_only_builtins` rejected invalid and unknown options. `grok_discovery_requires_the_stock_cluster_action` verified the GET rule and absence of a POST grant. `grok_discovery_requires_only_its_cluster_action` observed HTTP 403 with only the main action and 200 with only the Grok action.
- AC-3: `grok_discovery_reads_only_builtins` observed zero requests for every metered operation on the isolated emulator.
