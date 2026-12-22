use revgate::domain::{Route, Routes};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    start: u64,
    warmup: u32,
    width: u32,
    count: u16,
    max_wait: u32,
    now: u64,
    routes: Vec<Rule>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    route: String,
    min: u32,
    candidate_bps: u16,
    tolerance_bps: u16,
    budget_ppm: u32,
    consecutive: u16,
    short: u16,
    short_limit: u16,
    long_limit: u16,
    windows: Vec<Window>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    start: u64,
    end: u64,
    ready: u64,
    quality: String,
    baseline: u32,
    candidate: u32,
    http_5xx: u32,
}

impl Rule {
    fn valid(&self, count: u16) -> bool {
        self.min > 0
            && self.candidate_bps > self.tolerance_bps
            && u32::from(self.candidate_bps) + u32::from(self.tolerance_bps) < 10000
            && (1..1_000_000).contains(&self.budget_ppm)
            && (1..count).contains(&self.short)
            && (1..=count).contains(&self.consecutive)
            && [self.short_limit, self.long_limit]
                .into_iter()
                .all(|l| l > 0 && u64::from(l) * u64::from(self.budget_ppm) <= 1_000_000)
    }

    fn quality(&self, w: &Window, start: u64, end: u64, now: u64) -> &'static str {
        if (w.start, w.end) != (start, end) {
            return "wrong_window";
        }
        if w.ready < end || w.ready > now {
            return "not_final";
        }
        if w.quality != "complete" || w.http_5xx > w.candidate {
            return "incomplete";
        }
        if w.baseline < self.min || w.candidate < self.min {
            return "sample_floor";
        }
        let c = u64::from(w.candidate);
        let total = c + u64::from(w.baseline);
        if (c * 10000).abs_diff(total * u64::from(self.candidate_bps))
            > total * u64::from(self.tolerance_bps)
        {
            return "traffic_split";
        }
        "complete"
    }

    fn burn(&self, windows: &[Window], limit: u16) -> (bool, Value) {
        let total: u64 = windows.iter().map(|w| u64::from(w.candidate)).sum();
        let failures: u64 = windows.iter().map(|w| u64::from(w.http_5xx)).sum();
        let denominator = total * u64::from(self.budget_ppm);
        let numerator = failures * 1_000_000;
        (
            u128::from(numerator) >= u128::from(denominator) * u128::from(limit),
            json!({"requests":total,"http_5xx":failures,"burn":numerator as f64/denominator as f64,"limit":limit}),
        )
    }

    fn assess(&self, plan: &Plan, first: u64) -> (&'static str, Value) {
        let mut details = Vec::new();
        let mut complete = self.windows.len() == usize::from(plan.count);
        let mut streak = 0;
        for i in 0..plan.count {
            let start = first + u64::from(i) * u64::from(plan.width);
            let end = start + u64::from(plan.width);
            let Some(w) = self.windows.get(usize::from(i)) else {
                details.push(json!({"start":start,"end":end,"reason":"missing"}));
                continue;
            };
            let reason = self.quality(w, start, end, plan.now);
            complete &= reason == "complete";
            let burn = if reason == "complete" {
                let (breach, summary) = self.burn(std::slice::from_ref(w), self.short_limit);
                streak = if breach { streak + 1 } else { 0 };
                summary
            } else {
                Value::Null
            };
            details.push(json!({"start":start,"end":end,"reason":reason,"baseline":w.baseline,"candidate":w.candidate,"burn":burn}));
        }
        let mut summary = Value::Null;
        let (status, reason) = if complete {
            let (short, s) = self.burn(
                self.windows
                    .get(usize::from(plan.count - self.short)..)
                    .unwrap_or_default(),
                self.short_limit,
            );
            let (long, l) = self.burn(&self.windows, self.long_limit);
            summary = json!({"short":s,"long":l,"streak":streak});
            if short && long && streak >= self.consecutive {
                ("regression", "sustained")
            } else if short || long || streak > 0 {
                ("hold", "mixed_signal")
            } else {
                ("pass", "within_limits")
            }
        } else {
            ("hold", "required_windows")
        };
        let report = json!({"route":self.route,"windows":details,"summary":summary,"status":status,"reason":reason});
        (status, report)
    }
}

pub fn evaluate(raw: &str) -> Option<Value> {
    let p: Plan = serde_json::from_str(raw).ok()?;
    if !(2..=256).contains(&p.count)
        || p.width == 0
        || p.routes.is_empty()
        || p.routes.len() > Routes::MAX
    {
        return None;
    }
    let first = p.start.checked_add(u64::from(p.warmup))?;
    let end = first.checked_add(u64::from(p.width) * u64::from(p.count))?;
    let deadline = p.start.checked_add(u64::from(p.max_wait))?;
    if deadline <= end {
        return None;
    }
    let mut names = BTreeSet::new();
    let mut results = Vec::new();
    let mut status = "pass";
    for rule in &p.routes {
        rule.route.parse::<Route>().ok()?;
        if !names.insert(&rule.route) || !rule.valid(p.count) {
            return None;
        }
        let (outcome, report) = rule.assess(&p, first);
        results.push(report);
        if status == "pass" || outcome == "hold" {
            status = outcome;
        }
    }
    let reason = if p.now >= deadline {
        "timeout"
    } else if p.now < end {
        "pending"
    } else {
        "routes"
    };
    if reason != "routes" {
        status = "hold";
    }
    Some(json!({"status":status,"reason":reason,"routes":results,"end":end,"deadline":deadline}))
}
