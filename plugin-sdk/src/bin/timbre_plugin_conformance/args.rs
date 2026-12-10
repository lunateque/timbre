//! CLI argument parsing, fixture/config loading, and human/JSON report
//! formatting for `timbre-plugin-conformance`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use timbre_provider_sdk::AccountContext;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputFormat {
    Human,
    Json,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct FixturesFile {
    #[serde(default)]
    pub(crate) queries: Vec<String>,
    #[serde(default)]
    pub(crate) track_ids: Vec<String>,
    #[serde(default)]
    pub(crate) collection_ids: Vec<String>,
    #[serde(default)]
    pub(crate) slow_query: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ConfigFile {
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub(crate) struct CliOptions {
    pub(crate) binary: PathBuf,
    pub(crate) args: Vec<String>,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) fixtures: FixturesFile,
    pub(crate) account: Option<AccountContext>,
    pub(crate) mock_network: bool,
    pub(crate) format: OutputFormat,
    pub(crate) timeout: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckStatus {
    Pass,
    Fail,
    Skip,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct CheckResult {
    pub(crate) id: &'static str,
    pub(crate) status: CheckStatus,
    pub(crate) detail: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct ConformanceReport {
    pub(crate) passed: usize,
    pub(crate) failed: usize,
    pub(crate) skipped: usize,
    pub(crate) checks: Vec<CheckResult>,
}

impl ConformanceReport {
    pub(crate) fn from_checks(checks: Vec<CheckResult>) -> Self {
        let passed = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Pass)
            .count();
        let failed = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Fail)
            .count();
        let skipped = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Skip)
            .count();
        Self {
            passed,
            failed,
            skipped,
            checks,
        }
    }

    pub(crate) fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Json => {
                serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_owned())
            }
            OutputFormat::Human => {
                let mut out = String::new();
                for check in &self.checks {
                    let tag = match check.status {
                        CheckStatus::Pass => "PASS",
                        CheckStatus::Fail => "FAIL",
                        CheckStatus::Skip => "SKIP",
                    };
                    let _ = writeln!(out, "[{tag}] {}: {}", check.id, check.detail);
                }
                let _ = write!(
                    out,
                    "\nSummary: {} passed, {} failed, {} skipped",
                    self.passed, self.failed, self.skipped
                );
                out
            }
        }
    }
}

pub(crate) fn usage() -> &'static str {
    "Usage: timbre-plugin-conformance [OPTIONS] <plugin-binary>\n\
     Options:\n\
       --arg <value>           Forward an argument to the plugin (repeatable)\n\
       --env <KEY=VALUE>       Forward a non-secret env var (repeatable)\n\
       --config <file.json>    JSON file with {\"args\":[], \"env\":{}}\n\
       --fixtures <file.json>  JSON file with {\"queries\":[], \"track_ids\":[], \"collection_ids\":[], \"slow_query\":null}\n\
       --account-file <file>   JSON file containing AccountContext (or set TIMBRE_CONFORMANCE_ACCOUNT)\n\
       --mock-network          Permit http:// and loopback locator URLs for local mock tests\n\
       --format <human|json>   Output format (default: human)\n\
       --timeout-ms <ms>       Per-RPC timeout in milliseconds (default: 5000)\n"
}

pub(crate) fn parse_args() -> Result<CliOptions, String> {
    let mut raw = env::args().skip(1);
    let mut binary: Option<PathBuf> = None;
    let mut args = Vec::new();
    let mut env_pairs = Vec::new();
    let mut fixtures = FixturesFile::default();
    let mut account_file: Option<PathBuf> = None;
    let mut mock_network = false;
    let mut format = OutputFormat::Human;
    let mut timeout = Duration::from_millis(5_000);

    while let Some(arg) = raw.next() {
        match arg.as_str() {
            "-h" | "--help" => return Err(usage().to_owned()),
            "--arg" => args.push(next_val(&mut raw, "--arg")?),
            "--env" => {
                let pair = next_val(&mut raw, "--env")?;
                let Some((k, v)) = pair.split_once('=') else {
                    return Err(format!("--env expects KEY=VALUE, got `{pair}`"));
                };
                env_pairs.push((k.to_owned(), v.to_owned()));
            }
            "--config" => {
                let path = next_val(&mut raw, "--config")?;
                let text = fs::read_to_string(&path)
                    .map_err(|e| format!("failed reading --config `{path}`: {e}"))?;
                let parsed: ConfigFile = serde_json::from_str(&text)
                    .map_err(|e| format!("invalid JSON in --config `{path}`: {e}"))?;
                args.extend(parsed.args);
                env_pairs.extend(parsed.env);
            }
            "--fixtures" => {
                let path = next_val(&mut raw, "--fixtures")?;
                let text = fs::read_to_string(&path)
                    .map_err(|e| format!("failed reading --fixtures `{path}`: {e}"))?;
                fixtures = serde_json::from_str(&text)
                    .map_err(|e| format!("invalid JSON in --fixtures `{path}`: {e}"))?;
            }
            "--account-file" => {
                account_file = Some(PathBuf::from(next_val(&mut raw, "--account-file")?));
            }
            "--mock-network" => mock_network = true,
            "--format" => {
                format = match next_val(&mut raw, "--format")?.as_str() {
                    "human" => OutputFormat::Human,
                    "json" => OutputFormat::Json,
                    other => return Err(format!("unsupported --format `{other}`")),
                };
            }
            "--timeout-ms" => {
                let ms_str = next_val(&mut raw, "--timeout-ms")?;
                let ms = ms_str
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --timeout-ms `{ms_str}`"))?;
                timeout = Duration::from_millis(ms.max(100));
            }
            flag if flag.starts_with('-') => return Err(format!("unknown flag `{flag}`")),
            pos => {
                if binary.is_some() {
                    return Err(format!("unexpected positional argument `{pos}`"));
                }
                binary = Some(PathBuf::from(pos));
            }
        }
    }

    let Some(binary) = binary else {
        return Err(usage().to_owned());
    };
    let account = load_account(account_file)?;

    Ok(CliOptions {
        binary,
        args,
        env: env_pairs,
        fixtures,
        account,
        mock_network,
        format,
        timeout,
    })
}

fn next_val(iter: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    iter.next()
        .ok_or_else(|| format!("{flag} requires a value"))
}

fn load_account(file: Option<PathBuf>) -> Result<Option<AccountContext>, String> {
    if let Some(path) = file {
        let text =
            fs::read_to_string(&path).map_err(|e| format!("failed reading --account-file: {e}"))?;
        let acct: AccountContext = serde_json::from_str(&text)
            .map_err(|e| format!("invalid AccountContext JSON in --account-file: {e}"))?;
        return Ok(Some(acct));
    }
    if let Ok(raw) = env::var("TIMBRE_CONFORMANCE_ACCOUNT")
        && !raw.trim().is_empty()
    {
        let acct: AccountContext = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid JSON in TIMBRE_CONFORMANCE_ACCOUNT: {e}"))?;
        return Ok(Some(acct));
    }
    Ok(None)
}
