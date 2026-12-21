use serde_json::{Value, json};
fn label(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    if s.is_empty()
        || s.len() > 512
        || !s
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b" _./-".contains(&c))
        || ["token", "secret", "password", "bearer", "credential"]
            .iter()
            .any(|k| lower.contains(k))
    {
        return "redacted".into();
    }
    s.to_owned()
}
fn show(v: &Value) -> String {
    match v {
        Value::Null => "missing".into(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(show).collect::<Vec<_>>().join(" to "),
        _ => v.to_string(),
    }
}

type Fields = Vec<(String, String)>;
pub struct Report {
    status: String,
    sections: Vec<(String, Fields)>,
}

fn population(side: &Value) -> String {
    format!(
        "{} · {} observed · {} HTTP 5xx",
        label(side["revision"].as_str().unwrap_or("")),
        show(&side["observed"]),
        show(&side["http_5xx"])
    )
}
fn interval(v: &Value) -> String {
    if v.is_null() {
        return "missing".into();
    }
    let unit = if v["start"].is_number() {
        "Unix s"
    } else {
        "UTC"
    };
    format!("[{}, {}) {unit}", show(&v["start"]), show(&v["end"]))
}
fn details(fields: &mut Fields, title: &str, v: &Value) {
    if let Some(map) = v.as_object() {
        for (k, val) in map {
            let key = format!("{title} {}", k.replace('_', " "));
            if val.is_object() {
                details(fields, &key, val);
            } else if k != "percentiles" {
                fields.push((key, show(val)));
            }
        }
    }
}
impl Report {
    pub fn parse(text: &str) -> Option<Self> {
        let (v, pipeline) = crate::contract::read(text)?;
        let status = v["status"].as_str()?.to_owned();
        let mut summary = vec![
            (
                "Policy schema".into(),
                if pipeline {
                    "pipeline v2"
                } else {
                    "compare v1"
                }
                .into(),
            ),
            (
                "Window".into(),
                interval(if pipeline { &v["window"] } else { &v["live"] }),
            ),
        ];
        if pipeline {
            for key in ["run", "profile"] {
                summary.push((
                    key.into(),
                    v[key]
                        .as_str()
                        .map(label)
                        .unwrap_or_else(|| "missing".into()),
                ));
            }
            summary.push(("History".into(), interval(&v["history"])));
            summary.push(("Max age (s)".into(), show(&v["max_age_s"])));
        }
        if v.get("error").is_some() {
            summary.push(("Reason".into(), "Backend error · details redacted".into()));
        }
        details(&mut summary, "Gate", &v["gate"]);
        let mut sections = vec![("Evaluation".into(), summary)];
        let routes = v["routes"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(&v));
        for (i, r) in routes.iter().enumerate() {
            if r.get("baseline").is_none() {
                continue;
            }
            let source = if pipeline {
                "pipeline"
            } else {
                r["coverage"]["source"]
                    .as_str()
                    .or(v["rate_from"].as_str())
                    .unwrap_or("spans")
            };
            let route = r["route"]
                .as_str()
                .map(label)
                .unwrap_or_else(|| "missing".into());
            let mut fields = vec![
                ("Status".into(), show(&r["status"])),
                ("Source".into(), source.into()),
                ("Reason".into(), show(&r["reason"])),
                ("Baseline".into(), population(&r["baseline"])),
                ("Candidate".into(), population(&r["candidate"])),
                (
                    "Minimum per revision".into(),
                    show(if pipeline {
                        &v["floor"]
                    } else {
                        &v["expected_per_revision"]
                    }),
                ),
                (
                    "HTTP 5xx · required · max delta (pp)".into(),
                    show(&v["max_delta_pp"]),
                ),
                ("Observed delta (pp)".into(), show(&r["delta_pp"])),
            ];
            if !r["interval_pp"].is_null() {
                details(&mut fields, "Estimated interval (pp)", &r["interval_pp"]);
            }
            for key in ["warnings", "regressions", "metrics_settled"] {
                if let Some(val) = r.get(key) {
                    fields.push((key.replace('_', " "), show(val)));
                }
            }
            if let Some(limit) = v.get("max_p95_increase_pct") {
                fields.push(("p95 · required · max increase (%)".into(), show(limit)));
                details(&mut fields, "p95", &r["latency"]);
            }
            details(&mut fields, "Deadline · required", &r["deadline"]);
            details(&mut fields, "Coverage", &r["coverage"]);
            details(&mut fields, "Policy", &r["policy"]);
            let checks = if pipeline {
                &r["percentiles"]
            } else {
                &r["policy"]["percentiles"]
            };
            if let Some(items) = checks.as_array() {
                for c in items {
                    let mode = if c["required"] == true {
                        "required"
                    } else {
                        "advisory"
                    };
                    let name = format!("p{} · {mode}", c["percentile"]);
                    for (k, val) in c.as_object()? {
                        if matches!(k.as_str(), "required" | "percentile") {
                            continue;
                        }
                        let estimate = if k.contains("bounds") {
                            "estimated "
                        } else {
                            ""
                        };
                        fields.push((
                            format!(
                                "{name} · {estimate}{}",
                                k.replace('_', " ").replace(" pct", " (%)")
                            ),
                            show(val),
                        ));
                    }
                }
            }
            sections.push((format!("Route {} · {route}", i + 1), fields));
        }
        Some(Self { status, sections })
    }
    pub fn json(&self) -> String {
        format!(
            "{}\n",
            json!({"report_version":1,"status":self.status,"sections":self.sections})
        )
    }
    pub fn markdown(&self) -> String {
        let mut out = format!("# revgate · {}\n", self.status);
        for (title, fields) in &self.sections {
            out.push_str(&format!("\n## {title}\n\n"));
            for (key, val) in fields {
                out.push_str(&format!("- **{key}** `{val}`\n"));
            }
        }
        out
    }
    pub fn html(&self) -> String {
        let mut out = format!(
            r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"><title>revgate · {}</title><style>{}</style><main><header>{}<span>Rollout report</span></header><h1 class="{}">{}</h1>"#,
            self.status,
            include_str!("report.css"),
            include_str!("logo.svg"),
            self.status,
            self.status
        );
        for (title, fields) in &self.sections {
            out.push_str(&format!("<section><h2>{}</h2><dl>", escape(title)));
            for (k, v) in fields {
                out.push_str(&format!(
                    "<div><dt>{}</dt><dd>{}</dd></div>",
                    escape(k),
                    escape(v)
                ));
            }
            out.push_str("</dl></section>");
        }
        out.push_str("</main></html>\n");
        out
    }
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
