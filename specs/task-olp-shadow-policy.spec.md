# Advisory policy evaluation

- `dispatch_outbox_is_redacted_nonblocking_and_never_controls_placement` keeps titles and bodies out of live capture. A busy writer or an invalid path cannot block a dispatch. There is no candidate on this path.
- `shadow_outbox_only_appends_to_its_own_complete_rows` refuses unrelated and truncated files without altering them.
- `stall_shadow_is_separate_from_live_alerts_and_ledger` skips capture on peek and keeps replay out of decision status, notifications and the Hub log.
- `shadow_batches_validate_ids_and_retry_only_unconfirmed_rows` checks missing, duplicate, extra, swapped and invalid rows. Each retry uses the corresponding single input, with a bounded retry count.
- `shadow_distinguishes_deferral_invalid_selection_and_runtime_failures` distinguishes explicit deferral, unknown or unauthorized targets, crashes and timeouts. Do not print free-form candidate output or pass sensitive parent variables.
- `invalid_inputs_are_rejected_before_any_candidate_runs` preflights the whole input even when a later line is malformed.
