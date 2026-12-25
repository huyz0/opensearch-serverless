# Verified: stock member over transport TLS

- AC-1: `both_sides_write_sixteen_mib_at_once_through_a_key_update` (each side writes 16 MiB while reading the other's, both asking for new keys halfway; caught a planted partial-read loss and a planted over-claimed write), `a_clean_close_reads_as_the_end`, `several_threads_send_sixteen_mib_frames_at_once` (four threads, 16 MiB frames, one client over the real transport), `calls_go_through_tls_plain_compressed_and_large`. The socket send buffer is the OS default: std sets none smaller, and the duplex test does not depend on it.
- AC-2: `a_peer_outside_the_trusted_cas_or_without_tls_is_refused_at_the_handshake`, `a_peer_with_no_client_certificate_is_refused`, `a_server_certificate_not_naming_the_address_is_refused_unless_hostnames_are_not_checked`, `a_peer_that_stalls_in_the_handshake_is_given_up`.
- AC-3: `the_principal_is_printed_as_the_security_plugin_prints_it` (61 rows recorded from the JDK bundled with OpenSearch 3.10.0, `fixtures/x500-names/principal.tsv`, all equal on the first run; planted unsorted RDNs, kept trailing space and a wrong keyword each fail), `a_certificate_gives_its_principal`, `java_drops_one_trailing_space_of_a_quoted_value`, `node_names_match_as_the_plugin_matches_them`, `the_node_oid_is_found_as_the_plugin_finds_it`, `a_peer_that_is_no_node_is_refused_for_every_request`, `a_peer_not_named_a_node_is_refused_for_every_request` (loopback; planted "every peer is a node" fails it).
- AC-4: `every_request_names_the_cluster` (the cluster header and no other plugin header; planted empty headers fails it). The member's own requests are covered once it is wired (AC-5).
- AC-5: NOT-RUN: not built yet.
- AC-6: NOT-RUN: not built yet.
- AC-7: NOT-RUN: not built yet.
- AC-8: NOT-RUN: not built yet.
