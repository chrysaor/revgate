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
