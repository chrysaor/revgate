mod contract;
mod view;
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    process::ExitCode,
};

fn save(path: &Path, data: &str) -> io::Result<()> {
    let tmp = path.with_file_name(format!(".revgate-report-{}.tmp", std::process::id()));
    if tmp == path {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut file = File::create_new(&tmp)?;
    let result = (|| {
        file.write_all(data.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::hard_link(&tmp, path)
    })();
    let _ = fs::remove_file(tmp);
    result
}

fn run() -> Result<(), u8> {
    let mut args = env::args_os().skip(1);
    let input = args.next().ok_or(2u8)?;
    if input == "--help" {
        println!("revgate-report RESULT.json|- [--html FILE] [--markdown FILE] [--json FILE]");
        return Ok(());
    }
    let mut outputs = std::collections::BTreeMap::new();
    while let Some(arg) = args.next() {
        let format = arg.to_str().ok_or(2u8)?.to_owned();
        let path = std::path::PathBuf::from(args.next().ok_or(2u8)?);
        if !matches!(format.as_str(), "--html" | "--markdown" | "--json")
            || outputs.values().any(|p| p == &path)
            || outputs.insert(format, path).is_some()
        {
            return Err(2);
        }
    }
    if outputs.is_empty() {
        return Err(2);
    }
    let reader: Box<dyn Read> = if input == "-" {
        Box::new(io::stdin().lock())
    } else {
        Box::new(File::open(input).map_err(|_| 2u8)?)
    };
    const LIMIT: u64 = 8 * 1024 * 1024;
    let mut text = String::new();
    if reader
        .take(LIMIT + 1)
        .read_to_string(&mut text)
        .map_err(|_| 2u8)? as u64
        > LIMIT
    {
        return Err(2);
    }
    let report = view::Report::parse(&text).ok_or(2u8)?;
    for (format, path) in outputs {
        let body = match format.as_str() {
            "--html" => report.html(),
            "--markdown" => report.markdown(),
            _ => report.json(),
        };
        save(&path, &body).map_err(|_| 5u8)?;
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => {
            eprintln!(
                "{}",
                if code == 5 {
                    "Could not publish report. Check output paths and existing files."
                } else {
                    "Invalid arguments or saved result. See revgate-report --help."
                }
            );
            ExitCode::from(code)
        }
    }
}
