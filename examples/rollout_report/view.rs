use serde::Serialize;

#[derive(Serialize)]
pub struct Row {
    pub route: String,
    pub check: String,
    pub mode: &'static str,
    pub baseline: String,
    pub candidate: String,
    pub outcome: String,
    pub reason: String,
    pub coverage: String,
}

#[derive(Serialize)]
pub struct Report {
    pub code: u8,
    pub status: &'static str,
    pub service: String,
    pub baseline: String,
    pub candidate: String,
    pub source: &'static str,
    pub window: String,
    pub floor: u64,
    pub margin: f64,
    pub ceiling: Option<String>,
    pub objectives: Vec<String>,
    pub rows: Vec<Row>,
}
impl Report {
    pub fn markdown(&self) -> String {
        let mut body = format!(
            "# Rollout · {}\n\n{} · {} → {}\n\n{} · {} · minimum {} requests per revision and route · 5xx delta ≤ {} pp\n\n",
            self.status,
            self.service,
            self.baseline,
            self.candidate,
            self.source,
            self.window,
            self.floor,
            self.margin
        );
        if let Some(c) = &self.ceiling {
            body.push_str(&format!("5xx ceiling {c}\n\n"));
        }
        if self.code == 4 {
            body.push_str("Hold promotion. No validated snapshot.\n");
            return body;
        }
        body.push_str("| Route | Check | Mode | Baseline | Candidate | Outcome | Evidence |\n|---|---|---|---:|---:|---|---|\n");
        for r in &self.rows {
            body.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {} |\n",
                super::label(&r.route),
                r.check,
                r.mode,
                r.baseline,
                r.candidate,
                r.outcome,
                r.reason
            ));
        }
        body
    }
    pub fn html(&self) -> String {
        let accent = match self.code {
            0 => "#00634b",
            1 => "#a22a44",
            _ => "#855000",
        };
        let mut page = format!(
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"><title>RevGate · {}</title><style>{}</style></head><body style="--accent:{}"><main><header>{}<span>Rollout verification</span></header><div class="hero"><small>{}</small><h1>{}</h1>"#,
            self.status,
            include_str!("report.css"),
            accent,
            include_str!("../../assets/logo.svg"),
            escape(&self.service),
            self.status
        );
        let message = match self.code {
            0 => "All required checks passed. Review advisory results separately.",
            1 => "Block promotion. A required check regressed.",
            3 => "Hold promotion. Required evidence is incomplete.",
            _ => "Hold promotion. No validated snapshot.",
        };
        page.push_str(&format!("<p>{message}</p>"));
        if self.code != 0 && self.code != 4 {
            page.push_str("<ul>");
            for r in self
                .rows
                .iter()
                .filter(|r| r.mode == "required" && r.outcome != "Pass")
            {
                page.push_str(&format!(
                    "<li><code>{}</code> · {} · Candidate {} · {}</li>",
                    escape(&r.route),
                    escape(&r.check),
                    escape(&r.candidate),
                    escape(&r.reason.replace('_', " "))
                ));
            }
            page.push_str("</ul>");
        }
        page.push_str("<dl>");
        for (key, value) in [
            ("Baseline", &self.baseline),
            ("Candidate", &self.candidate),
            ("Source", &self.source.to_owned()),
            ("Window · UTC", &self.window.replace(".000000000Z", "Z")),
            (
                "Floor per revision",
                &format!("{} requests per route", self.floor),
            ),
            (
                "5xx policy",
                &format!(
                    "Δ ≤ {} pp · ceiling {}",
                    self.margin,
                    self.ceiling.as_deref().unwrap_or("off")
                ),
            ),
        ] {
            page.push_str(&format!(
                "<div><dt>{key}</dt><dd>{}</dd></div>",
                escape(value)
            ));
        }
        page.push_str("</dl></div><section><h2>Latency objectives</h2>");
        for name in ["p95", "p99"] {
            let option = self
                .objectives
                .iter()
                .find(|o| o.starts_with(name))
                .cloned()
                .unwrap_or_else(|| format!("{name} · omitted"));
            page.push_str(&format!("<p>{}</p>", escape(&option)));
        }
        page.push_str("</section>");
        if !self.rows.is_empty() {
            page.push_str(r#"<section><h2>Route evidence</h2><table><caption>Observed fractions. Counts show errors or responses within the deadline over all requests. Latency rows test bucket counts directly. No quantile estimation.</caption><thead><tr><th scope="col">Route</th><th scope="col">Check</th><th scope="col">Baseline</th><th scope="col">Candidate</th><th scope="col">Outcome</th></tr></thead><tbody>"#);
            for row in &self.rows {
                page.push_str(&format!(r#"<tr><td data-label="Route"><code>{}</code></td><td data-label="Check">{}<small class="{}">{}</small></td><td data-label="Baseline">{}</td><td data-label="Candidate">{}</td><td data-label="Outcome"><b class="{}">{}</b><span data-reason="{}">{}</span><span>{}</span></td></tr>"#,escape(&row.route),escape(&row.check),row.mode,row.mode,escape(&row.baseline),escape(&row.candidate),row.outcome,row.outcome,escape(&row.reason),escape(&row.reason.replace('_'," ")),escape(&row.coverage)));
            }
            page.push_str("</tbody></table></section>");
        }
        page.push_str("<footer>Reasons and Pod counts follow baseline / candidate order. Unknown means unavailable. Report-only checks cannot block promotion.</footer></main></body></html>");
        page
    }
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escapes_labels_and_prints_missing_and_advisory_evidence() {
        let mut report = Report {
            code: 4,
            status: "Query failed",
            service: "demo / checkout".into(),
            baseline: "blue".into(),
            candidate: "green".into(),
            source: "Prometheus",
            window: "UTC".into(),
            floor: 1000,
            margin: 0.02,
            ceiling: None,
            objectives: vec!["p95 ≤ 250 ms · report".into()],
            rows: vec![],
        };
        let failed = report.html();
        assert!(failed.contains("Hold promotion. No validated snapshot."));
        assert!(failed.contains("p99 · omitted"));
        report.code = 0;
        report.status = "Pass";
        report.rows.push(Row {
            route: format!("GET /{}<script>alert(1)</script>&", "a".repeat(450)),
            check: "p95 ≤ 250 ms".into(),
            mode: "report",
            baseline: "990/1000".into(),
            candidate: "unknown".into(),
            outcome: "Inconclusive".into(),
            reason: "missing_deadline_bucket".into(),
            coverage: "complete".into(),
        });
        let html = report.html();
        assert!(!html.contains("<script"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;&amp;"));
        assert!(html.contains("<h1>Pass</h1>"));
        assert!(html.contains("<small class=\"report\">report</small>"));
        assert!(html.contains("Inconclusive"));
    }
}
