#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::collections::BTreeSet;
use std::process::{Command, Output};

use clap::CommandFactory;
use common::{on_terminal, run_with_env};
use revgate::cli::Cli;

const SHELLS: [&str; 3] = ["bash", "zsh", "fish"];

fn completions(args: &[&str], vars: &[(&str, &str)]) -> Output {
    let mut all = vec!["completions".to_owned()];
    all.extend(args.iter().map(|arg| (*arg).to_owned()));
    run_with_env(&all, vars)
}

fn script(shell: &str) -> String {
    let output = completions(&[shell], &[]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

struct Flag {
    long: String,
    values: BTreeSet<String>,
}

struct Subcommand {
    name: String,
    flags: Vec<Flag>,
    values: BTreeSet<String>,
}

fn possible_values(arg: &clap::Arg) -> BTreeSet<String> {
    arg.get_possible_values()
        .iter()
        .filter(|value| !value.is_hide_set())
        .map(|value| value.get_name().to_owned())
        .collect()
}

fn flags(command: &clap::Command) -> Vec<Flag> {
    command
        .get_arguments()
        .filter_map(|arg| {
            arg.get_long().map(|long| Flag {
                long: long.to_owned(),
                values: possible_values(arg),
            })
        })
        .collect()
}

fn the_cli() -> clap::Command {
    let mut cli = Cli::command();
    cli.build();
    cli
}

fn subcommands() -> Vec<Subcommand> {
    the_cli()
        .get_subcommands()
        .map(|command| Subcommand {
            name: command.get_name().to_owned(),
            flags: flags(command),
            values: command
                .get_positionals()
                .flat_map(possible_values)
                .collect(),
        })
        .collect()
}

fn words(script: &str) -> Vec<&str> {
    script
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .filter(|word| !word.is_empty())
        .collect()
}

fn names_flag(shell: &str, words: &[&str], long: &str) -> bool {
    match shell {
        "fish" => words.windows(2).any(|pair| pair == ["-l", long]),
        _ => words.contains(&format!("--{long}").as_str()),
    }
}

fn set(values: &[&str]) -> BTreeSet<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn the_cli_has_the_commands_flags_and_values_that_the_scripts_are_checked_against() {
    let names: BTreeSet<String> = subcommands().into_iter().map(|c| c.name).collect();
    for name in [
        "compare",
        "revisions",
        "doctor",
        "trace",
        "send",
        "schema",
        "completions",
        "help",
    ] {
        assert!(names.contains(name), "{names:?}");
    }
    let compare = subcommands()
        .into_iter()
        .find(|c| c.name == "compare")
        .unwrap();
    let longs: BTreeSet<String> = compare.flags.iter().map(|f| f.long.clone()).collect();
    assert!(longs.contains("route") && longs.contains("run-id-attribute"));
    assert!(longs.contains("poll-interval"), "{longs:?}");
    let output = compare.flags.iter().find(|f| f.long == "output").unwrap();
    assert_eq!(output.values, set(&["auto", "json", "markdown", "text"]));
    let completions = subcommands()
        .into_iter()
        .find(|c| c.name == "completions")
        .unwrap();
    assert_eq!(completions.values, set(&["bash", "fish", "zsh"]));
}

#[test]
fn each_script_names_every_command_flag_and_value_of_the_cli() {
    let top = flags(&the_cli());
    for shell in SHELLS {
        let script = script(shell);
        let words = words(&script);
        for flag in &top {
            assert!(
                names_flag(shell, &words, &flag.long),
                "{shell}: --{}",
                flag.long
            );
        }
        for command in subcommands() {
            assert!(
                words.contains(&command.name.as_str()),
                "{shell}: {}",
                command.name
            );
            for value in command.values.iter().filter(|_| shell != "fish") {
                assert!(words.contains(&value.as_str()), "{shell}: {value}");
            }
            for flag in &command.flags {
                assert!(
                    names_flag(shell, &words, &flag.long),
                    "{shell}: {} --{}",
                    command.name,
                    flag.long
                );
                for value in &flag.values {
                    assert!(words.contains(&value.as_str()), "{shell}: {value}");
                }
            }
        }
    }
}

#[test]
fn each_shell_gets_the_script_of_that_shell() {
    let bash = script("bash");
    let zsh = script("zsh");
    let fish = script("fish");
    assert!(bash.contains("complete -F _revgate"), "{bash}");
    assert!(zsh.starts_with("#compdef revgate\n"), "{zsh}");
    assert!(fish.contains("complete -c revgate "), "{fish}");
    for script in [&bash, &zsh, &fish] {
        assert!(script.ends_with('\n') && !script.ends_with("\n\n"));
    }
}

const BASH_COMPLETE: &str = r#"
eval "$1"
shift
COMP_WORDS=("$@")
COMP_CWORD=$(( $# - 1 ))
COMP_LINE="$*"
COMP_POINT=${#COMP_LINE}
_revgate revgate "${COMP_WORDS[COMP_CWORD]}" "${COMP_WORDS[COMP_CWORD-1]}"
printf '%s\n' "${COMPREPLY[@]}"
"#;

fn bash_candidates(script: &str, words: &[&str]) -> BTreeSet<String> {
    let output = Command::new("bash")
        .args([
            "--noprofile",
            "--norc",
            "-c",
            BASH_COMPLETE,
            "bash",
            script,
            "revgate",
        ])
        .args(words)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

#[test]
fn bash_offers_every_command_and_the_flags_and_values_of_each() {
    let script = script("bash");
    let names: BTreeSet<String> = subcommands().into_iter().map(|c| c.name).collect();
    let offered: BTreeSet<String> = bash_candidates(&script, &[""])
        .into_iter()
        .filter(|word| !word.starts_with('-'))
        .collect();
    assert_eq!(offered, names);

    for command in subcommands() {
        let longs: BTreeSet<String> = command
            .flags
            .iter()
            .map(|flag| format!("--{}", flag.long))
            .collect();
        assert_eq!(
            bash_candidates(&script, &[&command.name, "--"]),
            longs,
            "{}",
            command.name
        );
        if !command.values.is_empty() {
            assert_eq!(
                bash_candidates(&script, &[&command.name, ""])
                    .into_iter()
                    .filter(|word| !word.starts_with('-'))
                    .collect::<BTreeSet<_>>(),
                command.values,
                "{}",
                command.name
            );
        }
        for flag in command.flags.iter().filter(|flag| !flag.values.is_empty()) {
            let long = format!("--{}", flag.long);
            assert_eq!(
                bash_candidates(&script, &[&command.name, &long, ""]),
                flag.values,
                "{} {long}",
                command.name
            );
        }
    }
}

#[test]
fn the_script_is_the_same_whatever_the_output_variable_and_the_terminal() {
    for shell in SHELLS {
        let piped = script(shell);
        for format in ["json", "text", "markdown", "auto"] {
            let output = completions(&[shell], &[("REVGATE_OUTPUT", format)]);
            assert_eq!(output.status.code(), Some(0));
            assert_eq!(String::from_utf8(output.stdout).unwrap(), piped);
        }
        let (code, shown) = on_terminal(&["completions".to_owned(), shell.to_owned()], &[]);
        assert_eq!(code, Some(0));
        assert_eq!(shown, piped, "{shell}");
    }
}

#[test]
fn an_unknown_or_missing_shell_and_an_output_flag_are_argument_errors_with_exit_2() {
    for args in [
        &["powershell"][..],
        &["elvish"],
        &[],
        &["bash", "zsh"],
        &["bash", "--output", "json"],
    ] {
        let output = completions(args, &[]);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(!output.stderr.is_empty(), "{args:?}");
    }
}
