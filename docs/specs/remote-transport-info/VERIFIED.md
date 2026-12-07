# Verification

- AC-1: `a_remote_under_a_listed_root_is_accepted_and_read_back` checks that a configured object-store remote leaves the remote transport response empty.
- AC-2: `remote_transport_info_has_no_store_cost_and_refuses_unknown_parameters` checks the stock header and error shape, including the metered read and write counts.
- AC-3: `remote_transport_info_requires_the_remote_info_cluster_action` checks an allowed caller and a caller with a different cluster monitor action.
