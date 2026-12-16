//! show_bench: a benchmark run's results read here and shown as a report (each benchmark's time
//! and spread, and against an earlier run what got faster or slower beyond the noise) instead of
//! Claude reading the output and working the changes out: the Build and test area's second
//! engine. Read: criterion (its output, or its folder of saved runs), cargo bench (libtest), Go's
//! -bench, hyperfine (its output or --export-json) and Google Benchmark (console or JSON).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

pub const TOOL: &str = "mcp__crud__show_bench";
/// Bigger outputs aren't read.
const MOST_BYTES: u64 = 64 << 20;
/// Benchmarks in one run, at most.
const MOST_BENCHES: usize = 2000;
/// Benchmarks told to Claude one by one, at most.
const MOST_TOLD: usize = 40;
/// A change (percent) within this is noise when a run says nothing of its spread…
const FLOOR: f64 = 2.0;
/// …and within this always.
const LEAST: f64 = 1.0;
/// hyperfine's runs drawn as a sparkline, at most.
const SPARK: usize = 40;

pub fn definition() -> Value {
    json!({
        "name": "show_bench",
        "description": "Show benchmark results in a panel, instead of reading the output: criterion, cargo bench, Go's -bench, hyperfine (output or --export-json) or Google Benchmark (console or JSON); or criterion's folder (target/criterion), its last run against the one before. Send the output to a file first (cargo bench > /tmp/bench.log 2>&1). With baseline, an earlier run's output (or a criterion baseline's name), you get what got faster or slower beyond the noise.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "The run's output, or criterion's folder."},
                "baseline": {"type": "string", "description": "An earlier run's output to compare with, or a criterion baseline (--save-baseline)."},
                "title": {"type": "string"}
            },
            "required": ["path"]
        }
    })
}

pub fn summary(input: &Value) -> String {
    let s = |k: &str| input.get(k).and_then(Value::as_str).map(|p| crate::config::tilde(&crate::config::expand(p)));
    match (s("path"), s("baseline")) {
        (Some(p), Some(b)) => format!("{p} against {b}"),
        (p, _) => p.unwrap_or_default(),
    }
}

pub fn run(input: &Value, cwd: &Path, sandbox: Option<&[String]>) -> (String, bool, Option<crate::report::Report>) {
    crate::system::done(answer(input, cwd, sandbox))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Verdict {
    Faster,
    Slower,
    Same,
}

#[derive(Debug, Default)]
struct Bench {
    /// Its family (a Go package, criterion's group, a module) and its name in it.
    group: String,
    name: String,
    /// Each measurement, in nanoseconds (Go's -count gives several).
    samples: Vec<f64>,
    /// The spread the tool said, ± in nanoseconds.
    said: Option<f64>,
    /// Throughput, memory per op, runs, as said.
    also: Vec<String>,
    /// The tool's own change against its last run (criterion): percent, and its verdict.
    change: Option<(f64, Verdict)>,
    /// Each run's time (hyperfine), for a sparkline.
    runs: Vec<f64>,
}

impl Bench {
    fn time(&self) -> f64 {
        self.samples.iter().sum::<f64>() / self.samples.len().max(1) as f64
    }
    fn spread(&self) -> Option<f64> {
        self.said.or_else(|| {
            let n = self.samples.len();
            (n > 1).then(|| {
                let m = self.time();
                (self.samples.iter().map(|s| (s - m) * (s - m)).sum::<f64>() / (n - 1) as f64).sqrt()
            })
        })
    }
    fn key(&self) -> String {
        key(&self.group, &self.name)
    }
}

fn key(group: &str, name: &str) -> String {
    if group.is_empty() { name.to_string() } else { format!("{group}/{name}") }
}

#[derive(Debug, Default)]
struct Run {
    tool: &'static str,
    benches: Vec<Bench>,
    /// What `also` holds: "Throughput", "Memory"….
    also: &'static str,
}

/// A run read line by line (or from JSON), its benchmarks kept in order.
#[derive(Default)]
struct Builder {
    run: Run,
    at: HashMap<String, usize>,
    /// Google Benchmark's aggregates: a name's mean and standard deviation.
    means: Vec<(String, f64)>,
    stddevs: Vec<(String, f64)>,
}

impl Builder {
    fn index(&mut self, tool: &'static str, group: &str, name: &str) -> Option<usize> {
        if self.run.tool.is_empty() {
            self.run.tool = tool;
        }
        let k = key(group, name);
        if let Some(&i) = self.at.get(&k) {
            return Some(i);
        }
        if self.run.benches.len() >= MOST_BENCHES {
            return None;
        }
        self.run.benches.push(Bench { group: group.to_string(), name: name.to_string(), ..Bench::default() });
        self.at.insert(k, self.run.benches.len() - 1);
        Some(self.run.benches.len() - 1)
    }
    fn bench(&mut self, tool: &'static str, group: &str, name: &str) -> Option<&mut Bench> {
        let i = self.index(tool, group, name)?;
        Some(&mut self.run.benches[i])
    }
    fn finish(mut self) -> Option<Run> {
        let tool = self.run.tool;
        // Aggregates only (--benchmark_report_aggregates_only): the mean stands for the runs.
        for (name, m) in std::mem::take(&mut self.means) {
            let (g, n) = family(&name);
            if let Some(b) = self.bench(tool, &g, &n).filter(|b| b.samples.is_empty()) {
                b.samples.push(m);
            }
        }
        for (name, s) in std::mem::take(&mut self.stddevs) {
            let (g, n) = family(&name);
            if let Some(&i) = self.at.get(&key(&g, &n)) {
                self.run.benches[i].said = Some(s);
            }
        }
        self.run.benches.retain(|b| !b.samples.is_empty());
        (!self.run.benches.is_empty()).then_some(self.run)
    }
}

/// "group/rest" → ("group", "rest"); a name without a family keeps it all.
fn family(name: &str) -> (String, String) {
    match name.split_once('/') {
        Some((g, n)) if !g.is_empty() && !n.is_empty() => (g.to_string(), n.to_string()),
        _ => (String::new(), name.to_string()),
    }
}

/// A unit's nanoseconds.
fn unit_ns(u: &str) -> Option<f64> {
    Some(match u {
        "ps" => 1e-3,
        "ns" => 1.0,
        "µs" | "μs" | "us" => 1e3,
        "ms" => 1e6,
        "s" => 1e9,
        _ => return None,
    })
}

/// "1,234.5" → 1234.5.
fn number(s: &str) -> Option<f64> {
    s.replace(',', "").parse().ok().filter(|v: &f64| v.is_finite())
}

/// A whole number without its ".0".
fn whole(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 { format!("{}", v as i64) } else { format!("{v}") }
}

/// Go: "BenchmarkJoin-8   20000   45.12 ns/op   8 B/op   1 allocs/op" → its name (without the
/// GOMAXPROCS suffix), ns/op, the rest, and whether the rest is only memory.
fn go_line(t: &str) -> Option<(String, f64, Vec<String>, bool)> {
    if !t.starts_with("Benchmark") {
        return None;
    }
    let f: Vec<&str> = t.split_whitespace().collect();
    if f.len() < 4 || f[1].parse::<u64>().is_err() {
        return None;
    }
    let (mut ns, mut also, mut memory) = (None, Vec::new(), true);
    for p in f[2..].chunks(2) {
        let [v, unit] = p else { break };
        let v = number(v)?;
        match *unit {
            "ns/op" => ns = Some(v),
            "B/op" => also.push(format!("{} B", whole(v))),
            "allocs/op" => also.push(format!("{} alloc{}", whole(v), if v == 1.0 { "" } else { "s" })),
            u => {
                memory = false;
                also.push(format!("{} {u}", whole(v)));
            }
        }
    }
    let name = match f[0].rsplit_once('-') {
        Some((n, procs)) if !procs.is_empty() && procs.bytes().all(|b| b.is_ascii_digit()) => n,
        _ => f[0],
    };
    Some((name.to_string(), ns?, also, memory))
}

/// libtest (and criterion's bencher format): "test parse::small ... bench:   0.29 ns/iter (+/- 0.01)".
fn libtest_line(t: &str) -> Option<(String, f64, Option<f64>)> {
    let (name, after) = t.strip_prefix("test ")?.split_once(" ... bench:")?;
    let mut w = after.split_whitespace();
    let v = number(w.next()?)?;
    let scale = unit_ns(w.next()?.strip_suffix("/iter")?)?;
    let spread = after.split_once("(+/-").and_then(|(_, s)| number(s.trim().trim_end_matches(')').trim()));
    Some((name.trim().to_string(), v * scale, spread.map(|s| s * scale)))
}

/// What criterion says in brackets: times, a change, or a throughput.
#[derive(Debug, PartialEq)]
enum Est {
    Times(f64, f64, f64),
    Change(f64),
    Rate(String),
}

fn bracket(s: &str) -> Option<Est> {
    let inner = s.split_once('[')?.1.split_once(']')?.0;
    let w: Vec<&str> = inner.split_whitespace().collect();
    if w.len() == 3 && w.iter().all(|x| x.ends_with('%')) {
        return Some(Est::Change(number(w[1].trim_end_matches('%').trim_start_matches('+'))?));
    }
    if w.len() != 6 {
        return None;
    }
    match (unit_ns(w[1]), unit_ns(w[3]), unit_ns(w[5])) {
        (Some(a), Some(b), Some(c)) => Some(Est::Times(number(w[0])? * a, number(w[2])? * b, number(w[4])? * c)),
        _ => Some(Est::Rate(format!("{} {}", w[2], w[3]))),
    }
}

/// hyperfine: "102.3 ms ±   0.5 ms    [User: …]" (or one run's "1.234 s   [User: …]") → time, spread.
fn hyperfine_time(s: &str) -> Option<(f64, Option<f64>)> {
    let w: Vec<&str> = s.split('[').next()?.split_whitespace().collect();
    let t = number(w.first()?)? * unit_ns(w.get(1)?)?;
    let spread = match (w.get(2), w.get(3), w.get(4)) {
        (Some(&"±"), Some(v), Some(u)) => Some(number(v)? * unit_ns(u)?),
        _ => None,
    };
    Some((t, spread))
}

/// A run's output read: whichever tool's lines it has.
fn parse_text(text: &str) -> Option<Run> {
    let text = crate::problems::strip_escapes(text);
    let mut b = Builder::default();
    let (mut pkg, mut google, mut go_memory) = (String::new(), false, true);
    // criterion: the line that may name the next benchmark, the one being read, its change.
    let (mut last, mut crit, mut change) = (String::new(), None::<usize>, None::<f64>);
    let mut hyper = None::<usize>;
    for raw in text.lines() {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(p) = t.strip_prefix("pkg: ") {
            pkg = p.trim().to_string();
            continue;
        }
        if let Some((name, ns, also, memory)) = go_line(t) {
            go_memory &= memory;
            if let Some(x) = b.bench("Go", &pkg, &name) {
                x.samples.push(ns);
                x.also = also;
            }
            continue;
        }
        if let Some((name, ns, spread)) = libtest_line(t) {
            let (g, n) = name.rsplit_once("::").map_or((String::new(), name.clone()), |(g, n)| (g.to_string(), n.to_string()));
            if let Some(x) = b.bench("cargo bench", &g, &n) {
                x.samples.push(ns);
                x.said = spread;
            }
            continue;
        }
        // Google Benchmark's header, then its rows.
        if t.starts_with("Benchmark") && t.contains("Time") && t.contains("CPU") && t.contains("Iterations") {
            google = true;
            continue;
        }
        if google {
            let f: Vec<&str> = t.split_whitespace().collect();
            let row = f.len() >= 6 && f[5].parse::<u64>().is_ok();
            if let (true, Some(v), Some(u)) = (row, f.get(1).and_then(|v| number(v)), f.get(2).and_then(|u| unit_ns(u))) {
                let name = f[0];
                let agg = ["_mean", "_median", "_stddev", "_cv", "_BigO", "_RMS"].iter().find_map(|s| name.strip_suffix(s).map(|n| (*s, n)));
                match agg {
                    Some(("_mean", n)) => b.means.push((n.to_string(), v * u)),
                    Some(("_stddev", n)) => b.stddevs.push((n.to_string(), v * u)),
                    Some(_) => {}
                    None => {
                        let (g, n) = family(name);
                        if let Some(x) = b.bench("Google Benchmark", &g, &n) {
                            x.samples.push(v * u);
                            x.also = f[6..].iter().map(|s| s.to_string()).collect();
                        }
                    }
                }
                continue;
            }
        }
        // hyperfine: "Benchmark 1: cmd" (older: "Benchmark #1: cmd"), then its time and range.
        if let Some((n, cmd)) = t.strip_prefix("Benchmark ").and_then(|r| r.trim_start_matches('#').split_once(": "))
            && !n.is_empty()
            && n.bytes().all(|c| c.is_ascii_digit())
        {
            hyper = b.index("hyperfine", "", cmd.trim());
            continue;
        }
        if let (Some(i), Some(rest)) = (hyper, t.strip_prefix("Time (").and_then(|r| r.split_once("):")).map(|(_, r)| r)) {
            if let Some((time, spread)) = hyperfine_time(rest) {
                let x = &mut b.run.benches[i];
                x.samples = vec![time];
                x.said = spread;
            }
            continue;
        }
        if let (Some(i), true) = (hyper, t.starts_with("Range (")) {
            if let Some(runs) = t.strip_suffix(" runs").and_then(|r| r.rsplit(' ').next()) {
                b.run.benches[i].also = vec![format!("{runs} runs")];
            }
            continue;
        }
        // criterion.
        if let Some((before, after)) = t.split_once("time:") {
            match bracket(after) {
                Some(Est::Times(lo, mid, hi)) => {
                    let name = if before.trim().is_empty() { last.clone() } else { before.trim().to_string() };
                    let (g, n) = family(&name);
                    crit = b.index("criterion", &g, &n);
                    change = None;
                    if let Some(i) = crit {
                        let x = &mut b.run.benches[i];
                        x.samples = vec![mid];
                        x.said = Some((hi - lo) / 2.0);
                    }
                }
                // In a change block (when there's throughput too).
                Some(Est::Change(p)) => change = Some(p),
                _ => {}
            }
            continue;
        }
        if let (Some(i), Some(after)) = (crit, t.strip_prefix("thrpt:")) {
            if let Some(Est::Rate(r)) = bracket(after) {
                b.run.benches[i].also = vec![r];
            }
            continue;
        }
        if let (true, Some(after)) = (crit.is_some(), t.strip_prefix("change:")) {
            if let Some(Est::Change(p)) = bracket(after) {
                change = Some(p);
            }
            continue;
        }
        let verdict = match t {
            "Performance has regressed." => Some(Verdict::Slower),
            "Performance has improved." => Some(Verdict::Faster),
            "No change in performance detected." | "Change within noise threshold." => Some(Verdict::Same),
            _ => None,
        };
        if let (Some(i), Some(v), Some(p)) = (crit, verdict, change) {
            b.run.benches[i].change = Some((p, v));
            continue;
        }
        if !raw.starts_with(char::is_whitespace) && !t.starts_with("Benchmarking") && !t.starts_with("Found ") {
            last = t.to_string();
        }
    }
    b.run.also = match b.run.tool {
        "Go" if go_memory => "Memory",
        "criterion" => "Throughput",
        "hyperfine" => "Runs",
        "Google Benchmark" => "Counters",
        _ => "Also",
    };
    b.finish()
}

/// hyperfine's --export-json, or Google Benchmark's JSON.
fn parse_json(v: &Value) -> Option<Run> {
    let mut b = Builder::default();
    if let Some(results) = v.get("results").and_then(Value::as_array) {
        for r in results {
            let (Some(name), Some(mean)) = (r.get("command").and_then(Value::as_str), r.get("mean").and_then(Value::as_f64)) else { continue };
            let times: Vec<f64> = r.get("times").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_f64).map(|t| t * 1e9).collect();
            if let Some(x) = b.bench("hyperfine", "", name) {
                x.samples = vec![mean * 1e9];
                x.said = r.get("stddev").and_then(Value::as_f64).map(|s| s * 1e9);
                let step = times.len().div_ceil(SPARK).max(1);
                x.runs = times.iter().step_by(step).copied().collect();
                if !times.is_empty() {
                    x.also = vec![format!("{} runs", times.len())];
                }
            }
        }
        b.run.also = "Runs";
        return b.finish();
    }
    for r in v.get("benchmarks").and_then(Value::as_array)? {
        let s = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("");
        if r.get("error_occurred").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let (Some(t), Some(u)) = (r.get("real_time").and_then(Value::as_f64), unit_ns(s("time_unit"))) else { continue };
        let base = if s("run_name").is_empty() { s("name") } else { s("run_name") };
        match (s("run_type"), s("aggregate_name")) {
            ("aggregate", "mean") => b.means.push((base.to_string(), t * u)),
            ("aggregate", "stddev") => b.stddevs.push((base.to_string(), t * u)),
            ("aggregate", _) => {}
            _ => {
                let (g, n) = family(base);
                if let Some(x) = b.bench("Google Benchmark", &g, &n) {
                    x.samples.push(t * u);
                }
            }
        }
    }
    b.run.also = "Counters";
    b.finish()
}

fn parse(text: &str) -> Option<Run> {
    let t = text.trim_start();
    if t.starts_with('{')
        && let Ok(v) = serde_json::from_str::<Value>(t)
    {
        return parse_json(&v);
    }
    parse_text(text)
}

/// criterion's folder: each benchmark's latest run, and `baseline`'s ("base": the one before)
/// if there is one. criterion keeps `<id>/new/estimates.json` with `<id>/new/benchmark.json`.
fn criterion(files: &[(PathBuf, String)], root: &Path, baseline: &str) -> Option<(Run, Option<Run>)> {
    // Its time: the slope where criterion fitted one, the mean otherwise; ± half the interval.
    fn estimate(text: &str) -> Option<(f64, f64)> {
        let v: Value = serde_json::from_str(text).ok()?;
        let e = v.get("slope").filter(|s| !s.is_null()).or_else(|| v.get("mean"))?;
        let ci = e.get("confidence_interval")?;
        let (lo, hi) = (ci.get("lower_bound")?.as_f64()?, ci.get("upper_bound")?.as_f64()?);
        Some((e.get("point_estimate")?.as_f64()?, (hi - lo) / 2.0))
    }
    let by: HashMap<&Path, &str> = files.iter().map(|(p, t)| (p.as_path(), t.as_str())).collect();
    let mut ids: Vec<(String, &Path)> = files
        .iter()
        .filter(|(p, _)| p.ends_with("new/estimates.json"))
        .filter_map(|(p, _)| {
            let dir = p.parent()?.parent()?;
            let said = by.get(dir.join("new/benchmark.json").as_path()).and_then(|t| serde_json::from_str::<Value>(t).ok());
            let id = said.as_ref().and_then(|v| v.get("full_id")?.as_str().map(str::to_string)).unwrap_or_else(|| dir.strip_prefix(root).unwrap_or(dir).to_string_lossy().into_owned());
            Some((id, dir))
        })
        .collect();
    ids.sort();
    let (mut now, mut was) = (Builder::default(), Builder::default());
    for (id, dir) in &ids {
        let (g, n) = family(id);
        for (b, which) in [(&mut now, "new"), (&mut was, baseline)] {
            if let Some((t, s)) = by.get(dir.join(which).join("estimates.json").as_path()).and_then(|t| estimate(t))
                && let Some(x) = b.bench("criterion", &g, &n)
            {
                x.samples = vec![t];
                x.said = Some(s);
            }
        }
    }
    Some((now.finish()?, was.finish()))
}

/// What a path holds: a file's text, or a folder's criterion files.
enum Got {
    Text(String),
    Files(Vec<(PathBuf, String)>),
}

fn get(p: &Path, sandbox: Option<&[String]>) -> Result<Got, String> {
    let name = crate::config::tilde(p);
    let s = p.to_string_lossy().to_string();
    match sandbox {
        // A work tab's files are read inside its sandbox.
        Some(_) => {
            let (out, err, ok) = crate::packages::command("head", &["-c", &MOST_BYTES.to_string(), &s], sandbox, None, 60, &[], false)?;
            if ok {
                return Ok(Got::Text(out));
            }
            if !err.contains("Is a directory") {
                return Err(format!("{name}: {}", err.trim()));
            }
            let args = [s.as_str(), "-maxdepth", "8", "-type", "f", "(", "-name", "estimates.json", "-o", "-name", "benchmark.json", ")", "-printf", "\\001%p\\n", "-exec", "cat", "{}", ";"];
            let (out, err, _) = crate::packages::command("find", &args, sandbox, None, 60, &[], false)?;
            if out.is_empty() && !err.trim().is_empty() {
                return Err(format!("{name}: {}", err.trim()));
            }
            let files = out.split('\x01').filter_map(|c| c.split_once('\n')).map(|(p, t)| (PathBuf::from(p), t.to_string())).collect();
            Ok(Got::Files(files))
        }
        None => {
            let m = std::fs::metadata(p).map_err(|e| format!("{name}: {e}"))?;
            if m.is_dir() {
                let mut files = Vec::new();
                walk(p, 8, &mut files);
                return Ok(Got::Files(files));
            }
            if m.len() > MOST_BYTES {
                return Err(format!("{name} is {}: too big to read here.", crate::packages::size(m.len())));
            }
            let bytes = std::fs::read(p).map_err(|e| format!("{name}: {e}"))?;
            Ok(Got::Text(String::from_utf8_lossy(&bytes).into_owned()))
        }
    }
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, String)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let (p, Ok(t)) = (e.path(), e.file_type()) else { continue };
        let name = e.file_name();
        if t.is_dir() && depth > 0 && name != "report" {
            walk(&p, depth - 1, out);
        } else if t.is_file()
            && (name == "estimates.json" || name == "benchmark.json")
            && out.len() < MOST_BENCHES * 8
            && let Ok(s) = std::fs::read_to_string(&p)
        {
            out.push((p, s));
        }
    }
}

/// Why nothing was read: the tools read, and how the output ends.
fn unread(name: &str, text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail: Vec<String> = lines[lines.len().saturating_sub(3)..].iter().map(|l| l.chars().take(200).collect()).collect();
    let ends = if tail.is_empty() { " It's empty.".to_string() } else { format!(" It ends:\n{}", tail.join("\n")) };
    format!("No benchmark results in {name}: criterion, cargo bench, Go's -bench, hyperfine and Google Benchmark are read.{ends}")
}

fn answer(input: &Value, cwd: &Path, sandbox: Option<&[String]>) -> Result<(String, Value), String> {
    let s = |k: &str| input.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let at = |p: &str| {
        let p = crate::config::expand(p);
        if p.is_absolute() { p } else { cwd.join(p) }
    };
    let path = at(s("path").ok_or("Give the path of a run's output, or of criterion's folder.")?);
    let name = crate::config::tilde(&path);
    let (now, was, against) = match get(&path, sandbox)? {
        Got::Text(text) => {
            let now = parse(&text).ok_or_else(|| unread(&name, &text))?;
            match s("baseline") {
                None => (now, None, None),
                Some(b) => {
                    let bp = at(b);
                    let bname = crate::config::tilde(&bp);
                    let Got::Text(text) = get(&bp, sandbox)? else { return Err(format!("{bname} is a folder: give an earlier run's output.")) };
                    let was = parse(&text).ok_or_else(|| unread(&bname, &text))?;
                    (now, Some(was), Some(bname))
                }
            }
        }
        Got::Files(files) => {
            let baseline = s("baseline").unwrap_or("base");
            let (now, was) = criterion(&files, &path, baseline).ok_or_else(|| format!("No criterion runs in {name} (it keeps them in target/criterion)."))?;
            let against = (baseline != "base").then(|| format!("baseline {baseline}"));
            match (was, against) {
                (Some(w), a) => (now, Some(w), Some(a.unwrap_or_else(|| "the run before".into()))),
                (None, Some(a)) => return Err(format!("criterion has no {a} in {name}.")),
                (None, None) => (now, None, None),
            }
        }
    };
    let file = path.file_name().map_or(name.clone(), |f| f.to_string_lossy().into_owned());
    let title = s("title").map_or_else(|| format!("Benchmarks · {file}"), str::to_string);
    Ok(report(&now, was.as_ref(), against.as_deref(), title))
}

/// One benchmark's row: now, then (against an earlier run), and the change.
struct Line<'a> {
    now: Option<&'a Bench>,
    was: Option<&'a Bench>,
    change: Option<(f64, Verdict)>,
}

impl Line<'_> {
    fn bench(&self) -> &Bench {
        self.now.or(self.was).expect("a line has a benchmark")
    }
}

fn verdict(now: &Bench, was: &Bench) -> Option<(f64, Verdict)> {
    let (a, b) = (now.time(), was.time());
    if b <= 0.0 {
        return None;
    }
    let pct = (a - b) / b * 100.0;
    let noise = match (now.spread(), was.spread()) {
        (Some(sa), Some(sb)) if a > 0.0 => ((sa / a + sb / b) * 100.0).max(LEAST),
        _ => FLOOR,
    };
    Some((
        pct,
        if pct.abs() <= noise {
            Verdict::Same
        } else if pct < 0.0 {
            Verdict::Faster
        } else {
            Verdict::Slower
        },
    ))
}

/// "296 ns", "24.9 µs", "1.23 ms".
fn time(ns: f64) -> String {
    let (v, u) = match ns {
        n if n >= 1e9 => (n / 1e9, "s"),
        n if n >= 1e6 => (n / 1e6, "ms"),
        n if n >= 1e3 => (n / 1e3, "µs"),
        n => (n, "ns"),
    };
    let s = match v {
        v if v >= 100.0 => format!("{v:.0}"),
        v if v >= 10.0 => format!("{v:.1}"),
        v => format!("{v:.2}"),
    };
    format!("{s} {u}")
}

fn pct(p: f64) -> String {
    if p.abs() < 1.0 { format!("{p:+.2}%") } else { format!("{p:+.1}%") }
}

fn spread(b: &Bench) -> String {
    match b.spread() {
        Some(s) if b.time() > 0.0 => format!("±{:.1}%", s / b.time() * 100.0),
        _ => String::new(),
    }
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// The report, and what Claude is told.
fn report(now: &Run, was: Option<&Run>, against: Option<&str>, title: String) -> (String, Value) {
    let lines: Vec<Line> = match was {
        Some(was) => {
            let then: HashMap<String, &Bench> = was.benches.iter().map(|b| (b.key(), b)).collect();
            let here: std::collections::HashSet<String> = now.benches.iter().map(Bench::key).collect();
            let mut v: Vec<Line> = now
                .benches
                .iter()
                .map(|b| {
                    let w = then.get(&b.key()).copied();
                    Line { now: Some(b), was: w, change: w.and_then(|w| verdict(b, w)) }
                })
                .collect();
            v.extend(was.benches.iter().filter(|b| !here.contains(&b.key())).map(|b| Line { now: None, was: Some(b), change: None }));
            v
        }
        None => now.benches.iter().map(|b| Line { now: Some(b), was: None, change: b.change }).collect(),
    };
    // Names as said: without the package when there's only one (it names the section); other
    // tools' families are part of the names.
    let one = now.tool == "Go" && lines.iter().all(|l| l.bench().group == lines[0].bench().group);
    let said = |b: &Bench| if one { b.name.clone() } else { b.key() };
    let count = |v: Verdict| lines.iter().filter(|l| l.change.is_some_and(|(_, x)| x == v)).count();
    let (faster, slower, same) = (count(Verdict::Faster), count(Verdict::Slower), count(Verdict::Same));
    let fresh: Vec<String> = lines.iter().filter(|l| was.is_some() && l.was.is_none()).map(|l| said(l.bench())).collect();
    let gone: Vec<String> = lines.iter().filter(|l| l.now.is_none()).map(|l| said(l.bench())).collect();
    let worst = lines.iter().filter_map(|l| Some((l.change?, l))).filter(|((_, v), _)| *v == Verdict::Slower).max_by(|a, b| a.0.0.total_cmp(&b.0.0));

    let n = now.benches.len();
    let mut summary = match (against, was.is_some() || lines.iter().any(|l| l.change.is_some())) {
        (_, true) => {
            let against = against.map_or("criterion's last run".to_string(), str::to_string);
            let mut parts = vec![format!("{faster} faster"), format!("{slower} slower"), format!("{same} within noise")];
            if !fresh.is_empty() {
                parts.push(format!("{} new", fresh.len()));
            }
            if !gone.is_empty() {
                parts.push(format!("{} gone", gone.len()));
            }
            format!("{} ({}) against {against}: {}.", plural(n, "benchmark"), now.tool, parts.join(", "))
        }
        (_, false) => {
            let (lo, hi) = now.benches.iter().map(Bench::time).fold((f64::MAX, 0.0f64), |(lo, hi), t| (lo.min(t), hi.max(t)));
            if n == 1 { format!("1 benchmark ({}): {}.", now.tool, time(lo)) } else { format!("{} ({}), from {} to {}.", plural(n, "benchmark"), now.tool, time(lo), time(hi)) }
        }
    };
    if let Some(((p, _), l)) = worst {
        summary.push_str(&format!(" The biggest slowdown: {}, {}.", said(l.bench()), pct(p)));
    }
    let status = if slower > 0 { "warning" } else { "done" };

    // Sections by family when there are several with a few each; one family names the section.
    let mut groups: Vec<(&str, Vec<&Line>)> = Vec::new();
    for l in &lines {
        let g = l.bench().group.as_str();
        match groups.iter_mut().find(|(k, _)| *k == g) {
            Some((_, v)) => v.push(l),
            None => groups.push((g, vec![l])),
        }
    }
    let by_family = groups.len() == 1 || (groups.len() > 1 && lines.len() >= groups.len() * 2);
    let sections: Vec<(String, Vec<&Line>)> = if by_family {
        groups.into_iter().map(|(g, v)| (if g.is_empty() { "Benchmarks".to_string() } else { g.to_string() }, v)).collect()
    } else {
        vec![("Benchmarks".to_string(), lines.iter().collect())]
    };
    let comparing = was.is_some();
    let change_cell = |l: &Line| match (l.change, l.now, l.was) {
        (Some((p, Verdict::Faster)), ..) => json!({"text": pct(p), "status": "done"}),
        (Some((p, Verdict::Slower)), ..) => json!({"text": pct(p), "status": "failed"}),
        // (An object, as the marked ones are: the column stays set left.)
        (Some((p, Verdict::Same)), ..) => json!({"text": pct(p)}),
        (None, Some(_), None) if comparing => json!({"text": "new", "status": "info"}),
        (None, None, Some(_)) => json!({"text": "gone", "status": "skipped"}),
        _ => json!(""),
    };
    let sections: Vec<Value> = sections
        .iter()
        .map(|(t, ls)| {
            // A section's columns: what its benchmarks have.
            let changes = !comparing && ls.iter().any(|l| l.change.is_some());
            let also = !comparing && ls.iter().any(|l| !l.bench().also.is_empty());
            let mut columns = vec!["Benchmark"];
            if comparing {
                columns.extend(["Before", "After", "Change"]);
            } else {
                columns.extend(["Time", "±"]);
                if changes {
                    columns.push("Change");
                }
                if also {
                    columns.push(now.also);
                }
            }
            let most = ls.iter().filter_map(|l| l.now).map(Bench::time).fold(0.0f64, f64::max);
            let rows: Vec<Value> = ls
                .iter()
                .map(|l| {
                    let b = l.bench();
                    let name = if by_family { b.name.clone() } else { b.key() };
                    let now_cell = match l.now {
                        Some(x) if !x.runs.is_empty() => json!({"text": time(x.time()), "spark": x.runs}),
                        Some(x) => json!({"text": time(x.time()), "bar": if most > 0.0 { x.time() / most } else { 0.0 }}),
                        None => json!("—"),
                    };
                    // (An object: a name like "20" stays a name, not a figure set right.)
                    let mut row = vec![json!({"text": name})];
                    if comparing {
                        row.extend([json!(l.was.map_or("—".to_string(), |w| time(w.time()))), now_cell, change_cell(l)]);
                    } else {
                        row.extend([now_cell, json!(spread(b))]);
                        if changes {
                            row.push(change_cell(l));
                        }
                        if also {
                            row.push(json!(b.also.join(", ")));
                        }
                    }
                    Value::Array(row)
                })
                .collect();
            json!({"title": t, "columns": columns, "rows": rows})
        })
        .collect();

    // Claude: the changes (or every time), not the rows' look.
    let mut told = vec![summary.clone()];
    if comparing || lines.iter().any(|l| l.change.is_some()) {
        let mut moved: Vec<&Line> = lines.iter().filter(|l| l.change.is_some_and(|(_, v)| v != Verdict::Same)).collect();
        moved.sort_by(|a, b| b.change.map_or(0.0, |c| c.0).total_cmp(&a.change.map_or(0.0, |c| c.0)));
        for l in moved.iter().take(MOST_TOLD) {
            let (p, _) = l.change.unwrap_or((0.0, Verdict::Same));
            let from = l.was.map(|w| format!("{} → ", time(w.time()))).unwrap_or_default();
            told.push(format!("  {}: {from}{} ({})", said(l.bench()), l.now.map_or(String::new(), |x| time(x.time())), pct(p)));
        }
        if moved.len() > MOST_TOLD {
            told.push(format!("  …and {} more changes in the panel.", moved.len() - MOST_TOLD));
        }
        for (what, names) in [("new", &fresh), ("gone", &gone)] {
            if !names.is_empty() {
                told.push(format!("  {what}: {}", names.iter().take(MOST_TOLD).cloned().collect::<Vec<_>>().join(", ")));
            }
        }
    } else {
        for b in now.benches.iter().take(MOST_TOLD) {
            let also = if b.also.is_empty() { String::new() } else { format!(", {}", b.also.join(", ")) };
            told.push(format!("  {}: {} {}{also}", said(b), time(b.time()), spread(b)).trim_end().to_string());
        }
        if n > MOST_TOLD {
            told.push(format!("  …and {} more in the panel.", n - MOST_TOLD));
        }
    }
    (told.join("\n"), json!({"title": title, "status": status, "summary": summary, "sections": sections}))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Real output: `go test -bench . -benchtime 20000x -count 2` (Go 1.25).
    const GO: &str = "goos: linux
goarch: amd64
pkg: example.com/fib
cpu: Intel(R) Core(TM) i7-1065G7 CPU @ 1.30GHz
BenchmarkFib10-8   \t   20000\t       296.4 ns/op
BenchmarkFib10-8   \t   20000\t       295.0 ns/op
BenchmarkJoin-8    \t   20000\t        45.12 ns/op\t       8 B/op\t       1 allocs/op
BenchmarkJoin-8    \t   20000\t        38.88 ns/op\t       8 B/op\t       1 allocs/op
BenchmarkSizes/n=8-8         \t   20000\t         0.4422 ns/op
BenchmarkSizes/n=8-8         \t   20000\t         0.4415 ns/op
BenchmarkSizes/n=4-8         \t   20000\t        24.94 ns/op
BenchmarkSizes/n=4-8         \t   20000\t        26.17 ns/op
PASS
ok  \texample.com/fib\t0.021s
";

    // Real output: `cargo +nightly bench` with #[bench].
    const LIBTEST: &str = "
running 2 tests
test fib_10       ... bench:         143.75 ns/iter (+/- 12.17)
test parse::small ... bench:           0.29 ns/iter (+/- 0.01)

test result: ok. 0 passed; 0 failed; 0 ignored; 2 measured; 0 filtered out; finished in 8.31s
";

    const CRITERION: &str = "Benchmarking fib 20
Benchmarking fib 20: Warming up for 3.0000 s
Benchmarking fib 20: Collecting 100 samples in estimated 5.0763 s (202k iterations)
Benchmarking fib 20: Analyzing
fib 20                  time:   [24.770 µs 24.886 µs 25.016 µs]
                        change: [+7.2795% +8.0420% +8.4206%] (p = 0.00 < 0.05)
                        Performance has regressed.
Found 6 outliers among 100 measurements (6.00%)
  4 (4.00%) high mild
  2 (2.00%) high severe
Benchmarking parse/a_rather_long_benchmark_name
Benchmarking parse/a_rather_long_benchmark_name: Analyzing
parse/a_rather_long_benchmark_name
                        time:   [1.2010 ms 1.2100 ms 1.2200 ms]
                        thrpt:  [100.00 MiB/s 110.00 MiB/s 120.00 MiB/s]
                 change:
                        time:   [-1.0000% +0.2000% +1.3000%] (p = 0.71 > 0.05)
                        thrpt:  [-1.3000% -0.2000% +1.0000%]
                        No change in performance detected.
";

    const HYPERFINE: &str = "Benchmark 1: sleep 0.1
  Time (mean ± σ):     102.3 ms ±   0.5 ms    [User: 0.9 ms, System: 1.2 ms]
  Range (min … max):   101.5 ms … 103.1 ms    10 runs

Benchmark 2: sleep 0.2
  Time (mean ± σ):     202.1 ms ±   0.4 ms    [User: 0.9 ms, System: 1.1 ms]
  Range (min … max):   201.4 ms … 202.8 ms    10 runs

Summary
  sleep 0.1 ran
    1.98 ± 0.01 times faster than sleep 0.2
";

    const GOOGLE: &str = "2026-12-16T10:00:00+00:00
Running ./bench
Run on (8 X 3900 MHz CPU s)
-----------------------------------------------------------------
Benchmark                       Time             CPU   Iterations
-----------------------------------------------------------------
BM_StringCreation            5.24 ns         5.24 ns    133477867
BM_StringCopy/8              8.10 ns         8.09 ns     86327143
BM_StringCopy/64             9.95 ns         9.94 ns     70399181 bytes_per_second=6.0G/s
";

    fn names(r: &Run) -> Vec<String> {
        r.benches.iter().map(Bench::key).collect()
    }

    #[test]
    fn each_tool_s_output_is_read() {
        let go = parse(GO).unwrap();
        assert_eq!(go.tool, "Go");
        assert_eq!(names(&go), ["example.com/fib/BenchmarkFib10", "example.com/fib/BenchmarkJoin", "example.com/fib/BenchmarkSizes/n=8", "example.com/fib/BenchmarkSizes/n=4"]);
        assert!((go.benches[0].time() - 295.7).abs() < 1e-9 && go.benches[0].spread().is_some());
        assert_eq!((go.benches[1].also.clone(), go.also), (vec!["8 B".to_string(), "1 alloc".to_string()], "Memory"));

        let lt = parse(LIBTEST).unwrap();
        assert_eq!((lt.tool, names(&lt)), ("cargo bench", vec!["fib_10".to_string(), "parse/small".to_string()]));
        assert_eq!((lt.benches[0].time(), lt.benches[0].said), (143.75, Some(12.17)));

        let c = parse(CRITERION).unwrap();
        assert_eq!((c.tool, names(&c)), ("criterion", vec!["fib 20".to_string(), "parse/a_rather_long_benchmark_name".to_string()]));
        assert!((c.benches[0].time() - 24_886.0).abs() < 1e-6);
        assert_eq!(c.benches[0].change, Some((8.042, Verdict::Slower)));
        assert_eq!((c.benches[1].change, c.benches[1].also.clone()), (Some((0.2, Verdict::Same)), vec!["110.00 MiB/s".to_string()]));

        let h = parse(HYPERFINE).unwrap();
        assert_eq!((h.tool, names(&h)), ("hyperfine", vec!["sleep 0.1".to_string(), "sleep 0.2".to_string()]));
        assert_eq!((h.benches[0].time(), h.benches[0].said, h.benches[0].also.clone()), (102.3e6, Some(0.5e6), vec!["10 runs".to_string()]));

        let g = parse(GOOGLE).unwrap();
        assert_eq!((g.tool, names(&g)), ("Google Benchmark", vec!["BM_StringCreation".to_string(), "BM_StringCopy/8".to_string(), "BM_StringCopy/64".to_string()]));
        assert_eq!(g.benches[2].also, ["bytes_per_second=6.0G/s"]);
    }

    #[test]
    fn json_from_hyperfine_and_google_benchmark_is_read() {
        let h = parse(r#"{"results": [{"command": "sleep 0.1", "mean": 0.1023, "stddev": 0.0005, "times": [0.102, 0.1025, 0.1024]}]}"#).unwrap();
        assert_eq!((names(&h), h.benches[0].runs.len(), h.benches[0].also.clone()), (vec!["sleep 0.1".to_string()], 3, vec!["3 runs".to_string()]));
        let g = parse(
            r#"{"context": {}, "benchmarks": [
                {"name": "BM_A/8_mean", "run_name": "BM_A/8", "run_type": "aggregate", "aggregate_name": "mean", "real_time": 2.0, "time_unit": "us"},
                {"name": "BM_A/8_stddev", "run_name": "BM_A/8", "run_type": "aggregate", "aggregate_name": "stddev", "real_time": 0.1, "time_unit": "us"},
                {"name": "BM_B", "run_name": "BM_B", "run_type": "iteration", "real_time": 7.5, "time_unit": "ns"}]}"#,
        )
        .unwrap();
        assert_eq!(names(&g), ["BM_B", "BM_A/8"]);
        assert_eq!((g.benches[1].time(), g.benches[1].said), (2000.0, Some(100.0)));
    }

    #[test]
    fn two_runs_compared_say_what_moved_beyond_the_noise() {
        let after = GO.replace("296.4 ns/op", "340.0 ns/op").replace("295.0 ns/op", "341.0 ns/op").replace("BenchmarkJoin", "BenchmarkSplit");
        let (now, was) = (parse(&after).unwrap(), parse(GO).unwrap());
        let (told, r) = report(&now, Some(&was), Some("~/old.log"), "Benchmarks".into());
        assert_eq!(r["status"], "warning");
        let s = r["summary"].as_str().unwrap();
        assert!(s.starts_with("4 benchmarks (Go) against ~/old.log: 0 faster, 1 slower, 2 within noise, 1 new, 1 gone."), "{s}");
        assert!(s.contains("The biggest slowdown: BenchmarkFib10, +15.2%."), "{s}");
        assert!(told.contains("  BenchmarkFib10: 296 ns → 340 ns (+15.2%)"), "{told}");
        assert!(told.contains("  new: BenchmarkSplit") && told.contains("  gone: BenchmarkJoin"), "{told}");
        // One package: one section named for it, the rows by name.
        let sec = &r["sections"][0];
        assert_eq!((sec["title"].as_str(), sec["columns"].clone()), (Some("example.com/fib"), json!(["Benchmark", "Before", "After", "Change"])));
        assert_eq!(sec["rows"][0], json!([{"text": "BenchmarkFib10"}, "296 ns", {"text": "340 ns", "bar": 1.0}, {"text": "+15.2%", "status": "failed"}]));
        assert_eq!(sec["rows"][4][3], json!({"text": "gone", "status": "skipped"}));
    }

    #[test]
    fn one_run_tells_each_time_and_criterion_s_own_verdicts() {
        let (told, r) = report(&parse(CRITERION).unwrap(), None, None, "Benchmarks".into());
        assert_eq!(r["status"], "warning");
        assert!(told.starts_with("2 benchmarks (criterion) against criterion's last run: 0 faster, 1 slower, 1 within noise. The biggest slowdown: fib 20, +8.0%."), "{told}");
        assert_eq!(r["sections"][0]["columns"], json!(["Benchmark", "Time", "±", "Change", "Throughput"]));
        // Sections have the columns their benchmarks have.
        let two = format!("{}fib/10  time:   [201.10 ns 202.45 ns 203.90 ns]\nparse/b  time:   [1.0 µs 1.1 µs 1.2 µs]\n", CRITERION.replace("fib 20", "fib/20"));
        let (_, r) = report(&parse(&two).unwrap(), None, None, "Benchmarks".into());
        assert_eq!((r["sections"][0]["title"].as_str(), r["sections"][0]["columns"].clone()), (Some("fib"), json!(["Benchmark", "Time", "±", "Change"])));
        let (told, r) = report(&parse(LIBTEST).unwrap(), None, None, "Benchmarks".into());
        assert_eq!(r["status"], "done");
        assert_eq!(told, "2 benchmarks (cargo bench), from 0.29 ns to 144 ns.\n  fib_10: 144 ns ±8.5%\n  parse/small: 0.29 ns ±3.4%");
    }

    #[test]
    fn criterion_s_folder_compares_its_last_run_with_the_one_before() {
        let dir = std::env::temp_dir().join(format!("crud-bench-{}", std::process::id()));
        let est = |t: f64| format!(r#"{{"mean": {{"confidence_interval": {{"lower_bound": {}, "upper_bound": {}}}, "point_estimate": {t}}}, "slope": null}}"#, t * 0.99, t * 1.01);
        for (id, new, base) in [("fib/20", 30_000.0, 25_000.0), ("fib/10", 250.0, 251.0)] {
            let d = dir.join("criterion").join(id);
            for (which, t) in [("new", new), ("base", base)] {
                std::fs::create_dir_all(d.join(which)).unwrap();
                std::fs::write(d.join(which).join("estimates.json"), est(t)).unwrap();
                std::fs::write(d.join(which).join("benchmark.json"), format!(r#"{{"full_id": "{id}"}}"#)).unwrap();
            }
        }
        std::fs::create_dir_all(dir.join("criterion/report")).unwrap();
        let (text, is_error, r) = run(&json!({"path": dir.join("criterion")}), &dir, None);
        assert!(!is_error, "{text}");
        assert!(text.starts_with("2 benchmarks (criterion) against the run before: 0 faster, 1 slower, 1 within noise."), "{text}");
        assert!(text.contains("  fib/20: 25.0 µs → 30.0 µs (+20.0%)"), "{text}");
        assert!(r.is_some());
        let (text, is_error, _) = run(&json!({"path": dir.join("criterion"), "baseline": "main"}), &dir, None);
        assert!(is_error && text.contains("criterion has no baseline main in"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn output_with_no_results_says_how_it_ends() {
        let dir = std::env::temp_dir().join(format!("crud-bench-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b.log"), "   Compiling x v0.1.0\nerror[E0425]: cannot find value `y`\n").unwrap();
        let (text, is_error, r) = run(&json!({"path": "b.log"}), &dir, None);
        assert!(is_error && r.is_none());
        assert!(text.contains("No benchmark results in") && text.ends_with("It ends:\nCompiling x v0.1.0\nerror[E0425]: cannot find value `y`"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
