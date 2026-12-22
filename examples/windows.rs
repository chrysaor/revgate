#[path = "windows/decision.rs"]
mod decision;
use decision::evaluate;
use std::{
    io::{self, Read},
    process::ExitCode,
};

fn main() -> ExitCode {
    let mut input = String::new();
    let limit = 4 * 1024 * 1024;
    if io::stdin()
        .take(limit + 1)
        .read_to_string(&mut input)
        .is_ok()
        && input.len() <= limit as usize
        && let Some(report) = evaluate(&input)
    {
        println!("{report}");
        return match report.get("status").and_then(serde_json::Value::as_str) {
            Some("pass") => ExitCode::SUCCESS,
            Some("regression") => ExitCode::from(1),
            _ => ExitCode::from(3),
        };
    }
    eprintln!("invalid window input");
    ExitCode::from(2)
}

#[cfg(test)]
#[path = "windows/tests.rs"]
mod tests;
