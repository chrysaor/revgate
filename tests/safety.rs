#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
use revgate::{domain::*, report::*, verdict::*};
use std::num::NonZeroU64;

fn floor() -> NonZeroU64 {
    NonZeroU64::new(100).unwrap()
}
fn sample() -> RouteObservation {
    let tally = |r: &str| RevisionTally {
        revision: r.parse().unwrap(),
        observed: 100,
        http_5xx: 0,
    };
    RouteObservation {
        route: "GET /cart".parse().unwrap(),
        observation: Observation {
            baseline: tally("a"),
            candidate: tally("b"),
            candidate_failures: vec![],
            baseline_durations: vec![100; 100].into(),
            candidate_durations: vec![200; 100].into(),
        },
    }
}
fn check(samples: Vec<RouteObservation>) -> Report {
    compare_observations(
        samples,
        floor(),
        "1".parse().unwrap(),
        None,
        Policy::default(),
        None,
    )
}
fn must_hold(r: Report) {
    assert!(
        matches!(r.gate_action(), GateAction::Nothing),
        "Unexpected action {:?} for {}",
        r.gate_action(),
        r.json().unwrap()
    );
    assert!(!matches!(r.status, Status::Pass));
    let schema = serde_json::from_str(COMPARE_SCHEMA).unwrap();
    assert!(
        jsonschema::validator_for(&schema)
            .unwrap()
            .is_valid(&serde_json::from_str(&r.json().unwrap()).unwrap())
    );
}
#[test]
fn empty_judgments_hold() {
    must_hold(compare(&[], floor(), "1".parse().unwrap(), None));
}
#[test]
fn empty_observations_hold() {
    must_hold(check(vec![]));
}
#[test]
fn same_revision_holds() {
    let mut s = sample();
    s.observation.candidate.revision = s.observation.baseline.revision.clone();
    must_hold(check(vec![s]));
}
#[test]
fn impossible_tally_holds() {
    let mut s = sample();
    s.observation.baseline.http_5xx = 101;
    must_hold(check(vec![s]));
}
#[test]
fn malformed_live_tally_holds_without_panicking() {
    let mut s = sample();
    s.observation.candidate.http_5xx = 101;
    let checks = Percentiles {
        p95: Some(("10".parse().unwrap(), true)),
        p99: None,
    }
    .live(&s.observation, floor(), &Err("missing_series"));
    assert!(matches!(checks[0].kind, Kind::Inconclusive));
    assert!(checks[0].candidate_count <= s.observation.candidate.observed);
}
#[test]
fn advisory_p99_does_not_erase_required_p95() {
    let run = |p| {
        compare_observations(
            vec![sample()],
            floor(),
            "1".parse().unwrap(),
            Some("10".parse().unwrap()),
            Policy::default(),
            p,
        )
    };
    assert!(matches!(run(None).status, Status::Regression));
    let with = run(Some(Percentiles {
        p95: None,
        p99: Some(("10".parse().unwrap(), false)),
    }));
    assert!(
        matches!(with.status, Status::Regression),
        "{}",
        with.json().unwrap()
    );
}
#[test]
fn both_sides_and_prejudged_inputs_are_checked() {
    let good = sample();
    let margin = "1".parse().unwrap();
    let judged = judge_routes(vec![good.clone()], floor(), margin, None);
    assert!(matches!(
        compare(&judged, floor(), margin, None).gate_action(),
        GateAction::Resume
    ));
    for side in [0, 1, 2] {
        let mut bad = good.clone();
        match side {
            0 => bad.observation.baseline.http_5xx = 101,
            1 => bad.observation.candidate.http_5xx = 101,
            _ => bad.observation.candidate.revision = bad.observation.baseline.revision.clone(),
        }
        let obs = &bad.observation;
        assert_eq!(
            judge(&obs.baseline, &obs.candidate, floor(), margin).kind(),
            Kind::Inconclusive
        );
        let mut fake = judged[0].clone();
        fake.route = "POST /cart".parse().unwrap();
        fake.baseline = obs.baseline.clone();
        fake.candidate = obs.candidate.clone();
        must_hold(verdict(
            &fake.verdict,
            &fake.baseline,
            &fake.candidate,
            &[],
            floor(),
            margin,
        ));
        must_hold(compare(&[judged[0].clone(), fake], floor(), margin, None));
        let p = Percentiles {
            p95: Some(("10".parse().unwrap(), true)),
            p99: None,
        };
        assert_eq!(p.evaluate(obs, floor())[0].kind, Kind::Inconclusive);
        let live = p.live(obs, floor(), &Err("missing_series"));
        assert_eq!(live[0].reason, "incomplete_population");
        assert_eq!((live[0].baseline_count, live[0].candidate_count), (0, 0));
    }
    let mut all = good.observation;
    all.baseline.http_5xx = 100;
    all.candidate.http_5xx = 100;
    assert_eq!(
        judge(&all.baseline, &all.candidate, floor(), margin).kind(),
        Kind::Pass
    );
}
#[test]
fn ambiguous_p95_configuration_is_rejected() {
    let p = Percentiles {
        p95: Some(("500".parse().unwrap(), false)),
        p99: None,
    };
    must_hold(compare_observations(
        vec![sample()],
        floor(),
        "1".parse().unwrap(),
        Some("10".parse().unwrap()),
        Policy::default(),
        Some(p),
    ));
}
#[test]
fn invalid_selected_observations_and_empty_checks_fail_closed() {
    let mut obs = sample();
    obs.observation.baseline.http_5xx = 101;
    let selected = Some(Percentiles {
        p95: None,
        p99: Some(("10".parse().unwrap(), false)),
    });
    for input in [vec![], vec![obs]] {
        let r = compare_observations(
            input,
            floor(),
            "1".parse().unwrap(),
            None,
            Policy::default(),
            selected,
        );
        assert!(matches!(r.status, Status::QueryFailed));
        must_hold(r);
    }
    let good = sample();
    let report = compare_observations(
        vec![good],
        floor(),
        "1".parse().unwrap(),
        None,
        Policy::default(),
        selected,
    );
    assert!(matches!(report.status, Status::Pass));
}
#[test]
fn cli_legacy_and_advisory_reach_the_same_required_check() {
    use clap::Parser;
    use revgate::cli::{Cli, Command};
    let Command::Compare(args) = Cli::try_parse_from([
        "revgate",
        "compare",
        "--deployment",
        "cart",
        "--namespace",
        "demo",
        "--route",
        "GET /cart",
        "--baseline",
        "a",
        "--candidate",
        "b",
        "--expected-per-revision",
        "100",
        "--run-id",
        "test",
        "--max-delta-pp",
        "1",
        "--max-p95-increase-pct",
        "10",
        "--report-p99-increase-pct",
        "10",
    ])
    .unwrap()
    .command
    else {
        unreachable!()
    };
    let report = compare_observations(
        vec![sample()],
        floor(),
        args.max_delta_pp,
        args.max_p95_increase_pct,
        Policy::default(),
        args.percentiles(),
    );
    assert!(matches!(report.status, Status::Regression));
    let json: serde_json::Value = serde_json::from_str(&report.json().unwrap()).unwrap();
    assert_eq!(json["policy"]["percentiles"][0]["required"], true);
    assert_eq!(json["policy"]["percentiles"][1]["required"], false);
}
