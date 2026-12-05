//! `moonlight-bench`: repeatable local performance numbers.
//!
//! ```text
//! moonlight-bench micro [--label NAME]             transport stages on synthetic frames
//! moonlight-bench e2e   [--label NAME] [options]   in-process host → loopback → client
//! moonlight-bench compare BASE NEW                 diff two saved runs
//! ```
//!
//! Every run is saved as `target/bench/<kind>-<label>.json`, so the usual loop is:
//! `micro --label base`, change something, `micro --label try`, `compare micro-base micro-try`.

mod cputime;
mod e2e;
mod micro;

use std::collections::BTreeMap;
use std::path::PathBuf;

/// Metric name → value. Names ending in `_mbps`, `_fps` or `_gbps` are "higher is
/// better"; everything else is "lower is better".
pub type Report = BTreeMap<String, f64>;

const USAGE: &str = "usage: moonlight-bench micro [--label NAME] [--quick]
       moonlight-bench e2e [--label NAME] [--width W] [--height H] [--fps N] [--bitrate KBPS]
                           [--codec h264|hevc|av1] [--secs N] [--loss PERCENT]
                           [--decoder null|hw] [--capture noise|test] [--encrypt]
       moonlight-bench compare BASE NEW      (names as saved, e.g. micro-base)";

fn main() -> anyhow::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        anyhow::bail!("{USAGE}");
    }
    let cmd = args.remove(0);
    let mut opts = Args(args);
    match cmd.as_str() {
        "micro" => {
            let label = opts.value("--label").unwrap_or_else(|| "run".into());
            let quick = opts.flag("--quick");
            opts.done()?;
            let report = micro::run(quick);
            print(&report);
            save(&format!("micro-{label}"), &report)?;
        }
        "e2e" => {
            let label = opts.value("--label").unwrap_or_else(|| "run".into());
            let cfg = e2e::Config::parse(&mut opts)?;
            opts.done()?;
            let report = e2e::run(&cfg)?;
            print(&report);
            save(&format!("e2e-{label}"), &report)?;
        }
        "compare" => {
            let (Some(base), Some(new)) = (opts.0.first(), opts.0.get(1)) else {
                anyhow::bail!("{USAGE}");
            };
            compare(&load(base)?, &load(new)?, base, new);
        }
        "-h" | "--help" => println!("{USAGE}"),
        _ => anyhow::bail!("unknown command {cmd}\n{USAGE}"),
    }
    Ok(())
}

/// Minimal `--name value` / `--flag` parsing.
pub struct Args(Vec<String>);

impl Args {
    /// The value after `name`. An option with no value (the end, or another option,
    /// follows) is left in place for [`Args::done`] to report.
    pub fn value(&mut self, name: &str) -> Option<String> {
        let i = self.0.iter().position(|a| a == name)?;
        if self.0.get(i + 1).is_none_or(|v| v.starts_with("--")) {
            return None;
        }
        self.0.remove(i);
        Some(self.0.remove(i))
    }
    pub fn parsed<T: std::str::FromStr>(&mut self, name: &str, default: T) -> anyhow::Result<T> {
        match self.value(name) {
            Some(v) => v.parse().map_err(|_| anyhow::anyhow!("bad value for {name}: {v}")),
            None => Ok(default),
        }
    }
    pub fn flag(&mut self, name: &str) -> bool {
        match self.0.iter().position(|a| a == name) {
            Some(i) => {
                self.0.remove(i);
                true
            }
            None => false,
        }
    }
    fn done(&self) -> anyhow::Result<()> {
        if self.0.is_empty() { Ok(()) } else { anyhow::bail!("unexpected arguments {:?}\n{USAGE}", self.0) }
    }
}

fn dir() -> PathBuf {
    // `target/` next to the workspace manifest, wherever we were started from.
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/bench")
}

fn save(name: &str, report: &Report) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir())?;
    let path = dir().join(format!("{name}.json"));
    std::fs::write(&path, serde_json::to_vec_pretty(report)?)?;
    println!("\nsaved {}", path.canonicalize().unwrap_or(path).display());
    Ok(())
}

fn load(name: &str) -> anyhow::Result<Report> {
    let path = if name.ends_with(".json") { PathBuf::from(name) } else { dir().join(format!("{name}.json")) };
    let bytes = std::fs::read(&path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn higher_is_better(name: &str) -> bool {
    ["_mbps", "_fps", "_gbps"].iter().any(|s| name.ends_with(s))
}

fn fmt(v: f64) -> String {
    if v == 0.0 {
        "0".into()
    } else if v.abs() >= 100.0 {
        format!("{v:.0}")
    } else if v.abs() >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

fn print(report: &Report) {
    let width = report.keys().map(String::len).max().unwrap_or(0);
    println!();
    for (name, v) in report {
        println!("{name:<width$}  {:>10}", fmt(*v));
    }
}

fn compare(base: &Report, new: &Report, base_name: &str, new_name: &str) {
    let width = base.keys().chain(new.keys()).map(String::len).max().unwrap_or(0);
    println!("{:<width$}  {:>12}  {:>12}  {:>9}", "", base_name, new_name, "change");
    for (name, b) in base {
        let Some(n) = new.get(name) else { continue };
        let change = if *b == 0.0 {
            if *n == 0.0 { "=".to_string() } else { "new".to_string() }
        } else {
            let pct = (n - b) / b * 100.0;
            let better = if higher_is_better(name) { pct > 0.0 } else { pct < 0.0 };
            // Speed-ups read better as a factor once they are large.
            let factor = if higher_is_better(name) { n / b } else { b / n };
            let mark = if pct.abs() < 3.0 { " " } else if better { "+" } else { "-" };
            if factor >= 1.5 && factor.is_finite() { format!("{mark} {factor:.1}x") } else { format!("{mark} {pct:+.0}%") }
        };
        println!("{name:<width$}  {:>12}  {:>12}  {:>9}", fmt(*b), fmt(*n), change);
    }
    println!("\n(+ better, - worse; changes under 3% are noise)");
}
