# Project members and external jobs on JSONL Hubs

Run `cargo test --locked --test olp_governance project_cases`. Fixtures use isolated projects, local Git remotes, temporary signing keys, synthetic member identities and an external controller with no device access.

## Access and admission

- `members_share_request_numbers_without_sharing_authority` scopes duplicate detection to the project and member. It rejects changed input, another person's lookup, cross-log credentials and privileged fields.
- `member_wire_rejects_mixed_commands_role_spoofing_and_stale_leases` accepts only the fixed original command and bounded, typed wire data. Stale duty leases cannot write.
- `request_send_uses_a_fixed_ssh_command_and_bounded_stdin` keeps user input off the SSH argument list. An offline HTML snapshot contains only the authorized data.
- `cancellation_and_revocation_fence_planning_dispatch_and_wake` blocks new work and reactivation after cancellation or revocation. Re-enrollment cannot restore access to the old request.
- `ordinary_requests_need_no_external_scheduler_and_legacy_plans_remain_valid` leaves existing plans unchanged and refuses to add an exclusive resource to an ordinary request.
- `external_resource_approval_is_checked_again_after_queueing` requires a valid signature for a declared external resource under the resources policy. Revocation stops launch but preserves cleanup.
- `member_balancing_is_opt_in_and_charges_only_selected_work` preserves default ordering, balances eligible peers during preview and apply, and enforces project limits.
- `member_balancing_keeps_priority_and_uses_live_and_archived_turns` checks priority, unfinished work and prior turns, including compacted decisions.
- `project_inbox_and_resume_separate_rejection_from_task_cancellation` makes unresolved work visible at handover and limits rejection to unplanned requests.
- `project_watch_notifies_once_without_forwarding_member_content` checks a fixed notification, a durable cursor, and suppression of requests already withdrawn.

## Job ownership and execution

- `concurrent_submission_and_start_each_have_one_winner` allows exactly one new request, submission intent and start acknowledgment under competing writers.
- `stop_intents_pin_the_instance_and_never_reissue_after_lost_confirmation` reserves one stop for the exact instance, preserves it across compaction and blocks replay while awaiting independent termination evidence.
- `grant_withdrawal_can_stop_running_work_without_inventing_its_outcome` preserves the real exit and costs even if a revoked member's job completed while cancellation was pending.
- `independent_members_cannot_bind_the_same_scheduler_instance` rejects a second owner of a live ID and a replay of the old complete instance identity.
- `job_schema_and_cas_reject_unknown_fields_and_stale_observations` checks the JSON contract, version and attempt fences, observation digest and conflicting retries.
- `unconfirmed_submission_never_reissues_or_invents_an_instance` fences lost submission responses and requires explicit reconciliation before declaring that no job was created.
- `unknown_settlement_requires_clearance_and_fences_reissue` keeps historical uncertainty explicit. Only an unbound unknown attempt without usage or artifacts may be archived. Two independent clearance references must follow, and the original request cannot be reissued.
- `cancellation_is_not_release_and_uncertainty_requires_reconciliation` keeps the job held after a cancellation request or a terminal receipt and requires manual reconciliation of uncertainty or quarantine.
- `one_shot_handoff_requires_the_running_instance_and_the_exact_plan` prevents handoff before launch, after cancellation or against changed execution bytes.
- `queued_jobs_pin_the_delivery_and_cancelled_members_cannot_push` blocks stale launches after a newer push and refuses new pushes once the request is withdrawn.

## External scheduler unit

- `scheduler_unit_balances_bounded_requests_without_panes_or_model` verifies explicit routing, dry-run parity, member balance, project capacity through cleanup and acceptance, and independent job creation.
- `scheduler_unit_rejects_direct_cards_ordinary_requests_and_unhealthy_worker` rejects direct dispatch, stale or invalid health capabilities, unbound plans and non-resource or withdrawn requests.

## Acceptance and reporting

- `external_job_retries_and_cleanup_do_not_grant_early_acceptance` requires same-instance evidence, distinct cleanup witnesses and a fresh delivery receipt. Return fences the previous attempt.
- `archived_external_job_binds_publication_and_revoked_grants_stop_new_promotions` revalidates an archived decision and prevents publication after membership withdrawal.
- `altered_decision_or_governance_history_blocks_result_replay` rejects changed job references, receipt order, manual reconciliation flags and application content.
- `project_archive_preserves_receipts_balances_and_personal_results` preserves idempotence, accounting, result identity and the unit feed boundary across compaction.
- `scoped_snapshots_hide_labels_and_account_for_failure_and_missing_cost` isolates personal pages, redacts resource labels from observers and accounts for failed jobs separately from unknown charges.
