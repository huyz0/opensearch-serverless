# Kubernetes membership provider: verification

- AC-1: `only_ready_endpoints_are_candidates_with_the_named_port` and `the_pod_name_is_the_node_id_only_when_asked_and_a_missing_port_name_takes_the_first` (node, with the kubernetes feature).
- AC-2: `poll_answers_from_memory_once_per_change_and_the_request_names_the_service`: poll returns `None` until the set changes; it reads a mutex-held copy and makes no request by construction.
- AC-3: `a_watch_event_leads_to_a_new_list` and `after_a_watch_ends_the_gap_counts_from_the_last_list` (a two-event answer is one list; consecutive lists are at least the gap apart).
- AC-4: `failures_back_off_instead_of_looping` and `an_error_event_and_a_gone_watch_list_again_after_a_backoff` (the second failed first, on a backoff that reset after each successful list).
- AC-5: `a_refused_watch_lists_every_period_and_is_not_asked_again`.
- AC-6: `poll_answers_from_memory_once_per_change_and_the_request_names_the_service` (namespace, label selector, bearer token) and `the_token_is_read_again_for_each_request`.
- AC-7: `an_answer_that_is_not_a_list_is_refused` and `a_garbage_answer_changes_nothing_and_counts_as_a_failure`.
- AC-8: `the_kubernetes_provider_needs_its_service_and_reads_its_settings` (config) and `the_kubernetes_provider_is_refused_in_a_build_without_it` (boot, without the feature). The namespace file default is NOT-RUN: it reads the mounted file at boot, which the sandbox does not have.
- AC-9: `the_ca_files_certificates_are_the_roots_and_none_is_refused`. A TLS handshake against a real server signed by that CA: `the_provider_sees_slice_changes_on_a_real_api_server` (`scripts/k8s-membership.sh`, k3s v1.30.5 in Docker, a service-account token), run in the sandbox and nightly; it also covers the real list and watch.
- Provider latency (provisional, k3s in the sandbox): an EndpointSlice created, extended or reduced is listed 5 to 10 ms after the API call returns once the provider has been quiet for its 1 s gap; before the fix it was 1.007 s every time, because the thread slept the whole gap after each watch event instead of counting it from the last list.
