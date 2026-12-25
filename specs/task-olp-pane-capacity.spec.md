# Opt-in pane capacity on JSONL hubs

- `capacity_is_exclusive_under_competing_writers_and_key_retries` reserves a pane under the dispatch lock. One free pane admits one concurrent writer. Retry preserves the reservation. An ACK does not release it.
- `inner_review_backlog_and_pane_generation_are_hard_gates` separates internal review from outer decisions and rejects missing configuration, generation drift and contradictory holder evidence.
- `role_capacity_requires_matching_live_idle_panes` requires separate authorized idle role slots. Duplicated names are invalid.
- `idle_expiry_and_missing_panes_never_free_slots` freezes expired or unconfirmed reservations, including when the same state file is reported again.
- `pull_reserves_distinct_panes_but_retains_project_and_dag_gates` checks preview and apply for tool filters, prerequisites, priorities and project limits.
- `a_policy_result_cannot_outlive_the_offer` changes a candidate between selection and the locked write. The mismatched offer cannot reserve another pane.
