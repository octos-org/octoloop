//! Input contracts for automation. Cross-record rules (e.g. current grant,
//! expected version, admissible transition) are always checked by the Hub.
use serde_json::{Value, json};

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","additionalProperties":false,
        "properties":properties,"required":required})
}
fn nullable(v: Value) -> Value {
    json!({"oneOf":[v,{"type":"null"}]})
}
fn name() -> Value {
    json!({"type":"string","pattern":"^[A-Za-z0-9_][A-Za-z0-9_.-]{0,95}$"})
}
fn hash() -> Value {
    json!({"type":"string","pattern":"^[a-f0-9]{64}$"})
}
fn int(min: u64, max: u64) -> Value {
    json!({"type":"integer","minimum":min,"maximum":max})
}
fn demand() -> Value {
    object(
        json!({"kind":name(),"count":int(1,65535),"max_seconds":int(1,31_536_000)}),
        &["kind", "count", "max_seconds"],
    )
}

pub(super) fn request(ssh_command: &str) -> Value {
    let request = object(
        json!({"request_id":name(),"title":{"type":"string","minLength":1,"maxLength":256,
            "description":"Single line, at most 256 UTF-8 bytes, no leading or trailing whitespace or control characters."},
            "input_sha256":hash(),"resources":nullable(demand())}),
        &["request_id", "title", "input_sha256"],
    );
    let choices = vec![
        object(
            json!({"action":{"const":"submit"},"request":request}),
            &["action", "request"],
        ),
        object(
            json!({"action":{"enum":["get","cancel","result"]},"request_id":name()}),
            &["action", "request_id"],
        ),
        object(
            json!({"action":{"enum":["list","dashboard"]},"after":int(0,u64::MAX)}),
            &["action"],
        ),
        object(json!({"action":{"const":"summary"}}), &["action"]),
    ];
    let mut value = object(
        json!({"version":{"const":1},"project":name(),"command":{"oneOf":choices}}),
        &["version", "project", "command"],
    );
    value["$schema"] = "https://json-schema.org/draft/2020-12/schema".into();
    value["x-octoloop"] = json!({"max_bytes":super::MAX_INPUT, "ssh_command":ssh_command,
        "roles":{"member":["submit","get","list","cancel","result","summary","dashboard"],
            "observer":["summary","dashboard"]}});
    value
}

pub(super) fn job() -> Value {
    let instance = object(
        json!({"id":name(),"submitted_at":{"type":"string","format":"date-time"},
        "restart_count":{"const":0}}),
        &["id", "submitted_at", "restart_count"],
    );
    let witness = object(
        json!({"source":name(),"sha256":hash()}),
        &["source", "sha256"],
    );
    let seconds = int(0, u32::MAX.into());
    let usage = nullable(object(
        json!({"queue_seconds":seconds,"run_seconds":seconds,"cost_usd_micros":nullable(int(0,u64::MAX))}),
        &["queue_seconds", "run_seconds"],
    ));
    let choices = vec![
        object(
            json!({"state":{"enum":["queued","stop_reserved","unknown","quarantined"]}}),
            &["state"],
        ),
        object(
            json!({"state":{"const":"running"},"resources":demand(),
            "allocation_sha256":hash(),"execution_sha256":nullable(hash())}),
            &["state", "resources", "allocation_sha256"],
        ),
        object(
            json!({"state":{"const":"terminal"},"outcome":{"const":"succeeded"},
            "artifact_sha256":hash(),"usage":usage}),
            &["state", "outcome", "artifact_sha256"],
        ),
        object(
            json!({"state":{"const":"terminal"},"outcome":{"enum":["cancelled","failed"]},
            "artifact_sha256":{"type":"null"},"usage":usage}),
            &["state", "outcome"],
        ),
        object(
            json!({"state":{"const":"terminal"},"outcome":{"enum":["not_submitted","unknown_settled"]},
            "artifact_sha256":{"type":"null"},"usage":{"type":"null"}}),
            &["state", "outcome"],
        ),
        object(
            json!({"state":{"const":"cleared"},"controller":witness,"node":witness}),
            &["state", "controller", "node"],
        ),
    ];
    let mut value = object(
        json!({"job_ref":hash(),"attempt_seq":int(1,u64::MAX),
        "previous_seq":int(1,u64::MAX),"observation_sha256":hash(),
        "instance":nullable(instance),"observation":{"oneOf":choices}}),
        &[
            "job_ref",
            "attempt_seq",
            "previous_seq",
            "observation_sha256",
            "observation",
        ],
    );
    value["$schema"] = "https://json-schema.org/draft/2020-12/schema".into();
    value["x-octoloop"] = json!({"version":1,"max_bytes":super::MAX_INPUT,
        "input":["record","reconcile"],"requires_trusted_adapter":true,
        "reconcile_from":["unknown","quarantined"]});
    value
}
