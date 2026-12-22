#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
use super::*;
use serde_json::Value;
use serde_json::json;
fn input(errors: [u32; 4]) -> Value {
    let windows: Vec<_> = errors
        .into_iter()
        .enumerate()
        .map(|(i, e)| {
            json!({
                "start":110+i*10,"end":120+i*10,"ready":121+i*10,"quality":"complete",
                "baseline":1000,"candidate":1000,"http_5xx":e
            })
        })
        .collect();
    json!({"start":100,"warmup":10,"width":10,"count":4,"max_wait":60,"now":151,
        "routes":[{"route":"GET /checkout","min":500,"candidate_bps":5000,"tolerance_bps":100,
        "budget_ppm":1000,"consecutive":2,"short":2,"short_limit":4,"long_limit":3,"windows":windows}]})
}
fn status(v: &Value) -> String {
    evaluate(&v.to_string())
        .map(|v| v["status"].to_string())
        .unwrap_or_default()
}
#[test]
fn frozen_support_and_stop_rules() {
    let good = input([1; 4]);
    assert_eq!(status(&good), r#""pass""#);
    for (key, value) in [
        ("quality", json!("reset")),
        ("quality", json!("partial")),
        ("baseline", json!(10)),
        ("candidate", json!(1400)),
        ("ready", json!(152)),
        ("end", json!(121)),
    ] {
        let mut v = good.clone();
        v["routes"][0]["windows"][0][key] = value;
        assert_eq!(status(&v), r#""hold""#);
    }
    for now in [130, 160, 161] {
        let mut v = good.clone();
        v["now"] = json!(now);
        assert_eq!(status(&v), r#""hold""#);
    }
    let mut retry = good.clone();
    retry["routes"][0]["windows"][1] = retry["routes"][0]["windows"][0].clone();
    assert_eq!(status(&retry), r#""hold""#);
    retry["routes"][0]["windows"].as_array_mut().unwrap().pop();
    assert_eq!(status(&retry), r#""hold""#);
}
#[test]
fn sustained_spike_recovery_and_required_routes() {
    for (errors, expected) in [
        ([1, 1, 1, 13], "hold"),
        ([1, 1, 6, 6], "regression"),
        ([6, 1, 1, 1], "pass"),
    ] {
        let mut data = input([1; 4]);
        let mut second = input(errors)["routes"][0].clone();
        second["route"] = json!("POST /cart");
        data["routes"].as_array_mut().unwrap().push(second);
        assert_eq!(evaluate(&data.to_string()).unwrap()["status"], expected);
    }
}

#[test]
fn seeded_frozen_trials() {
    let mut seed = 134u64;
    for rate in [1, 6] {
        let mut counts = [0usize; 3];
        for _ in 0..1000 {
            let errors = std::array::from_fn(|_| {
                (0..1000)
                    .filter(|_| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                        (seed >> 32) % 1000 < rate
                    })
                    .count() as u32
            });
            let report = evaluate(&input(errors).to_string()).unwrap();
            match report["status"].as_str() {
                Some("pass") => counts[0] += 1,
                Some("hold") => counts[1] += 1,
                Some("regression") => counts[2] += 1,
                _ => assert_eq!(report, Value::Null),
            }
        }
        println!("{rate} per thousand: {counts:?}");
        assert_eq!(
            counts,
            if rate == 1 {
                [975, 25, 0]
            } else {
                [0, 284, 716]
            }
        );
    }
}

#[test]
fn compare_bursts_and_collection_faults() {
    let mut counts = [[0usize; 3]; 6];
    let mut record = |case: usize, errors| {
        for ready in 151..160 {
            let mut trial = input(errors);
            trial["routes"][0]["windows"][3]["ready"] = json!(ready);
            let (aggregate, sustained, elapsed) = compare_trial(trial.clone());
            assert_eq!(elapsed, ready - 100);
            trial["routes"][0]["short_limit"] = json!(3);
            let (_, sensitive, _) = compare_trial(trial);
            counts[case * 3][aggregate] += 1;
            counts[case * 3 + 1][sustained] += 1;
            counts[case * 3 + 2][sensitive] += 1;
        }
    };
    for i in 0..4 {
        for errors in 4..=7 {
            let mut spike = [0; 4];
            spike[i] = errors;
            record(0, spike);
        }
    }
    for burst in 3..=8 {
        record(1, [0, 0, burst, burst]);
    }
    println!("healthy then incident, each aggregate, sustained 4x and sustained 3x {counts:?}");
    assert_eq!(
        counts,
        [
            [144, 0, 0],
            [108, 36, 0],
            [90, 54, 0],
            [27, 0, 27],
            [9, 18, 27],
            [0, 27, 27]
        ]
    );
    for fault in 0..6 {
        let mut trial = input([0; 4]);
        let w = &mut trial["routes"][0]["windows"];
        match fault {
            0 => w[3]["ready"] = json!(160),
            1 => w[3]["ready"] = json!(161),
            2 => {
                w.as_array_mut().unwrap().pop();
            }
            3 => {
                w[1]["baseline"] = json!(100);
                w[1]["candidate"] = json!(100);
            }
            4 => w[2]["candidate"] = json!(800),
            _ => w[0]["quality"] = json!("partial"),
        }
        let (single, sustained, elapsed) = compare_trial(trial.clone());
        trial["routes"][0]["short_limit"] = json!(3);
        assert_eq!(compare_trial(trial), (1, 1, elapsed));
        assert_eq!((single, sustained), (1, 1));
        assert_eq!(elapsed, if fault < 3 { 60 } else { 51 });
    }
}

fn compare_trial(mut trial: Value) -> (usize, usize, u64) {
    let windows = trial["routes"][0]["windows"].as_array().unwrap();
    let ready = if windows.len() == 4 {
        windows
            .iter()
            .map(|w| w["ready"].as_u64().unwrap())
            .max()
            .unwrap()
            .min(160)
    } else {
        160
    };
    let mut total = 0;
    let mut failed = 0;
    let mut eligible = ready < 160;
    for w in windows {
        let a = w["baseline"].as_u64().unwrap();
        let b = w["candidate"].as_u64().unwrap();
        eligible &= a.min(b) >= 500 && w["quality"] == "complete" && 50 * a.abs_diff(b) <= a + b;
        total += b;
        failed += w["http_5xx"].as_u64().unwrap();
    }
    let aggregate = if !eligible {
        1
    } else if failed * 1000 >= 3 * total {
        2
    } else {
        0
    };
    trial["now"] = json!(ready);
    let report = evaluate(&trial.to_string()).unwrap();
    let sustained = ["pass", "hold", "regression"]
        .iter()
        .position(|status| report["status"] == *status)
        .unwrap();
    (aggregate, sustained, ready - 100)
}

#[test]
fn high_initial_volume_does_not_hide_a_late_incident() {
    let mut trial = input([0, 0, 6, 6]);
    assert_eq!(compare_trial(trial.clone()), (2, 2, 51));
    let first = &mut trial["routes"][0]["windows"][0];
    first["candidate"] = json!(10000);
    first["baseline"] = json!(10000);
    assert_eq!(compare_trial(trial), (0, 1, 51));
}
