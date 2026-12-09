# Verification

Live OpenSearch 3.10.0 probes checked numeric duration failures, the conflicting manager parameters, and the batch route's validation order before parsing its body.

- AC-1: `alias_mutation_timeouts_are_validated_before_storage` checks that each named method reads the acknowledgement timeout before the manager parameter. `alias_batch_checks_manager_timeout_before_ack_timeout_and_body` checks the batch ordering.
- AC-2: `alias_mutation_timeouts_are_validated_before_storage` verifies the stock error type, root reason, nested numeric cause, and deprecated manager parameter conflict.
- AC-3: `alias_mutation_timeouts_are_validated_before_storage` verifies unchanged object-store counters. `alias_batch_checks_manager_timeout_before_ack_timeout_and_body` verifies the unchanged acknowledgement and zero LISTs for valid timeouts.
