//! Render the authorized snapshot locally. Do not start a listener or fetch
//! the Hub dashboard. This file contains no scripts and makes no requests.
use crate::olp::ops::{Result, fail};
use serde_json::Value;
use std::fmt::Write;

const START: &str = r#"<!doctype html><html lang="zh-CN"><head>
<meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<title>OctoLoop · 项目快照</title>
<style>
*{box-sizing:border-box}body{margin:0;background:#f5f6f8;color:#172438;font:15px/1.6 system-ui,sans-serif}
main{width:min(1060px,92%);margin:2.4rem auto}header{display:flex;flex-wrap:wrap;justify-content:space-between;gap:.5rem}
header{align-items:center;padding-bottom:12px;border-bottom:1px solid #b4c1cf}
header strong{font-size:18px;letter-spacing:.04em}h1{margin:32px 0 4px;font-size:clamp(1.5rem,4vw,2.25rem);overflow-wrap:anywhere}
h2{font-size:1rem;margin:28px 0 12px}p{margin:0 0 12px}p,time,dt,small{color:#485c70}
time,code,b,td,dd{font-variant-numeric:tabular-nums}b{color:#006b60}
dl{display:grid;grid-template-columns:repeat(6,minmax(0,1fr));margin:0;gap:10px}
.counts-4{grid-template-columns:repeat(4,minmax(0,1fr))}
dl div,.table{background:#fff;border:1px solid #d7dfe7;border-radius:12px;padding:16px}
dd{margin:4px 0 0;font-size:1.35rem;font-weight:650;overflow-wrap:anywhere}
.table{padding:0;overflow:auto}table{width:100%;border-collapse:collapse;text-align:left}
td,th{padding:12px 16px;border-bottom:1px solid #e2e7ed;overflow-wrap:anywhere}th{background:#eaf0f5}
tr:last-child td{border:0}footer{border-top:1px solid #cbd4df;margin-top:2rem;padding-top:12px}
@media(max-width:1070px){dl{grid-template-columns:repeat(3,minmax(0,1fr))}}
@media(max-width:680px){
dl,.counts-4{grid-template-columns:repeat(2,minmax(0,1fr))}
main{margin-top:20px}time{font-size:.84rem}h1{margin-top:18px}
thead{position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%)}
table,tbody,tr{display:block}tr{padding:8px 14px;border-top:1px solid #d7dfe7}tr:first-child{border:0}
td{display:grid;grid-template-columns:5em minmax(0,1fr);border:0;padding:5px 0}
td::before{content:attr(data-label);color:#52667a}
}
@media(max-width:350px){dl,.counts-4{grid-template-columns:1fr}}
</style></head><body><main>"#;

fn text(v: &Value) -> String {
    v.as_str()
        .unwrap_or("—")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn phase(v: &Value) -> &'static str {
    match v.as_str().unwrap_or_default() {
        "submitted" => "已申请",
        "declined" => "未受理",
        "expired" => "授权已失效",
        "planned" => "待派发",
        "dispatched" => "已派发",
        "working" => "处理中",
        "awaiting_review" => "待采认",
        "blocked" => "受阻",
        "wontdo" => "不执行",
        "returned" => "返工",
        "accepted" => "已采认",
        "voided" => "已作废",
        "prepared" => "待确认提交",
        "queued" => "排队中",
        "running" => "运行中",
        "stopping" => "撤单待确认",
        "unknown" => "结果未知",
        "terminal" => "已结束",
        "quarantined" => "已隔离",
        "cleared" => "已清场",
        "succeeded" => "成功",
        "failed" => "失败",
        "cancelled" => "已取消",
        "not_submitted" => "确认未提交",
        "unknown_settled" => "已封存，历史未知",
        _ => "—",
    }
}

fn counts(out: &mut String, title: &str, items: &[(&str, &Value)]) {
    write!(out, "<h2>{title}</h2><dl class=counts-{}>", items.len()).unwrap();
    for (key, v) in items {
        let n = v
            .as_number()
            .map_or_else(|| "未上报".to_owned(), ToString::to_string);
        write!(out, "<div><dt>{key}</dt><dd>{n}</dd></div>").unwrap();
    }
    out.push_str("</dl>");
}

pub(super) fn render(snapshot: &Value) -> Result<String> {
    let data = &snapshot["data"];
    let s = &data["summary"];
    let member = match data["role"].as_str() {
        Some("member") => true,
        Some("observer") => false,
        _ => return fail(75, "无法确定看板授权范围"),
    };
    if !s["requests"].is_u64() || member != data["page"]["items"].is_array() {
        return fail(75, "项目快照数据不完整");
    }
    let mut out = START.to_owned();
    let scope = if member {
        "我的申请"
    } else {
        "项目汇总"
    };
    let as_of = data["as_of"]
        .as_str()
        .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
        .map(|time| {
            time.with_timezone(&chrono::Utc)
                .format("%Y-%m-%d %H:%M UTC")
                .to_string()
        })
        .unwrap_or_else(|| "时间未知".to_owned());
    write!(out, "<header><strong>OctoLoop</strong><time>{}</time></header><h1>{}</h1><p>{scope} · 只读快照</p>",as_of,text(&snapshot["project"])).unwrap();
    let n = |name: &str| s["jobs"][name].as_u64().unwrap_or(0);
    counts(
        &mut out,
        "当前进度",
        &[
            ("累计申请", &s["requests"]),
            ("已申请取消", &s["cancel_requests"]),
            ("排队中", &n("queued").into()),
            ("运行中", &n("running").into()),
            ("尚未清场", &s["unreleased_jobs"]),
            (
                "待人工核销",
                &n("unknown").saturating_add(n("quarantined")).into(),
            ),
        ],
    );
    if member {
        out.push_str("<h2>我的申请</h2><div class=table><table><thead><tr><th>申请号</th><th>任务</th><th>作业</th><th>清场</th><th>结果</th></tr></thead><tbody>");
        for row in data["page"]["items"].as_array().unwrap() {
            let job = &row["job"];
            let cleared = match job["released"].as_bool() {
                Some(true) => "已核对",
                Some(false) => "待确认",
                None => "—",
            };
            let cancelled = if matches!(
                row["task_state"].as_str(),
                Some("cancelled" | "declined" | "expired")
            ) {
                ""
            } else if row["cancel_requested"] == true {
                " · 已申请取消"
            } else if row["request_active"] == false {
                " · 授权失效"
            } else {
                ""
            };
            let result = if row["result_ready"] == true {
                "可查询"
            } else {
                "—"
            };
            let status = if job["phase"] == "quarantined" || !job["outcome"].is_string() {
                phase(&job["phase"])
            } else {
                phase(&job["outcome"])
            };
            write!(out,"<tr><td data-label=申请号><code>{}</code></td><td data-label=任务><span>{}{cancelled}</span></td><td data-label=作业>{status}</td><td data-label=清场>{cleared}</td><td data-label=结果><b>{result}</b></td></tr>",text(&row["request_id"]),phase(&row["task_state"])).unwrap();
        }
        out.push_str("</tbody></table></div>");
        if data["page"]["items"].as_array().is_some_and(Vec::is_empty) {
            out.push_str("<p>本页没有申请。</p>");
        }
        if data["page"]["more"] == true {
            write!(
                out,
                "<p>下一页使用 <code>--after {}</code></p>",
                data["page"]["next"].as_u64().unwrap_or_default()
            )
            .unwrap();
        }
    }
    let u = &s["usage"];
    counts(
        &mut out,
        "外部作业 · 所有轮次",
        &[
            ("已报用量的作业", &u["measured_jobs"]),
            ("已报价的作业", &u["priced_jobs"]),
            ("排队秒数", &u["queue_seconds"]),
            ("运行秒数", &u["run_seconds"]),
            ("费用（微美元）", &u["cost_usd_micros"]),
            ("其中失败费用", &u["failed_cost_usd_micros"]),
        ],
    );
    if u["overflow"] == true {
        out.push_str("<p>累计值超过可表示范围，请核对原始记录。</p>");
    }
    if let Some(kinds) = u["resource_seconds"].as_object().filter(|_| member) {
        for (kind, seconds) in kinds {
            if let Some(seconds) = seconds.as_u64() {
                write!(
                    out,
                    "<p>资源用量 · <code>{}</code> 合计 {seconds} 资源秒（{:.2} 资源小时）</p>",
                    text(&Value::String(kind.clone())),
                    seconds as f64 / 3600.0
                )
                .unwrap();
            }
        }
    }
    let m = &s["unit_usage"];
    counts(
        &mut out,
        "单元自报 · 单独统计",
        &[
            ("用量报告", &m["reports"]),
            ("输入 Token", &m["input_tokens"]),
            ("输出 Token", &m["output_tokens"]),
            ("模型费用（美元）", &m["cost_usd"]),
        ],
    );
    out.push_str("<footer><small>只统计已报用量。取消申请仍需核对清场。快照不会自动更新，重新运行命令可获取最新进度。</small></footer></main></body></html>");
    Ok(out)
}
