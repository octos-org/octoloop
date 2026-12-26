/// Compare the fields shared by the Markdown and event-log formats.
/// Activity fields are asserted separately in olp_activity.rs.
pub fn omit_log_metadata(report: &mut serde_json::Value) {
    // Only the event log can attest dates, sequence numbers and the
    // destination. Compare all original fields including phase labels.
    fn strip_log_facts(item: &mut serde_json::Value) {
        if let Some(row) = item.as_object_mut() {
            for field in [
                "phase",
                "phase_since",
                "attempt_seq",
                "claimed",
                "claimed_at",
                "review_round",
                "dispatch_pane",
                "checkpoint_seq",
                "action_seq",
                "action_ts",
                "action_kind",
            ] {
                row.remove(field);
            }
        }
    }
    if let Some(items) = report.get_mut("items").and_then(|v| v.as_array_mut()) {
        items.iter_mut().for_each(strip_log_facts);
    }
    if let Some(units) = report.get_mut("units").and_then(|v| v.as_array_mut()) {
        for unit in units {
            if let Some(items) = unit["open"].as_array_mut() {
                items.iter_mut().for_each(strip_log_facts);
            }
        }
    }
}
