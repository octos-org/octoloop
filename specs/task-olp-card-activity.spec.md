# Current-attempt activity and the full population

- `all_readers_use_current_attempt_and_disposition` compares the dashboard, both log inbox views and stall alerts. A return starts a fresh attempt. Stale or malformed progress cannot revive an earlier claim or silence an alert. A checkpoint during review updates activity without changing phase. Snooze, blocked receipts, acceptance and voiding keep their inbox meanings.
- `count_full_population_and_keep_inner_rework_separate` checks the 50-card settled window. Counts use all cards before truncation. Claims, reviews and rework are counted independently of external first-pass acceptance. A reported zero cost is distinct from missing usage.
- `slow_refresh_never_overwrites_a_newer_log_or_a_later_heartbeat` prevents competing GET and stream refreshes from publishing a lower sequence. Clock-only updates are available on the next read without SSE churn.
- `samples_keep_the_facts_and_both_decisions_once_per_change` excludes age ticks from recording identity while the current facts retain heartbeat age and the last checkpoint.
- `imported_log_classifies_every_card_as_the_board_did` preserves the Markdown disposition and reasons. Only log views expose sequence-based activity metadata.
