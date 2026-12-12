//! Standalone CLI conformance test runner for `timbre-provider-v1` plugins.

#![forbid(unsafe_code)]

mod args;
mod checks;
mod checks_discovery;
mod checks_ops;
mod checks_setup;
mod session;

use args::{ConformanceReport, parse_args};
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let opts = match parse_args() {
        Ok(opts) => opts,
        Err(msg) => {
            let _ = writeln!(io::stderr(), "{msg}");
            return ExitCode::FAILURE;
        }
    };

    let results = checks::run_suite(&opts);
    let report = ConformanceReport::from_checks(results);
    let rendered = report.render(opts.format);
    let _ = writeln!(io::stdout(), "{rendered}");

    if report.failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
