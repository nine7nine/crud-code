//! Plan usage for every account, for the Sessions page, without a tab: each account's own Claude
//! Code engine, started just long enough to ask (`initialize`, then `get_usage`; no prompt, so
//! none of the plan is used), with its hooks and MCP servers off so nothing else runs. It runs as
//! that account's tabs do: its config folder, and a work account's sandbox.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::{Account, Config};
use crate::engine::{Engine, Ev, SpawnOpts};
use crate::protocol::Window;

/// One account's plan, as its engine said.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// Index into the config's accounts.
    pub account: usize,
    /// "Claude Max", "Claude Team", … (the engine's own words); and the organization, for a team.
    pub plan: String,
    pub org: String,
    /// ("Session (5 hours)", its window), …: the limits this plan has.
    pub windows: Vec<(&'static str, Window)>,
    /// Why it couldn't be read.
    pub error: Option<String>,
}

/// The limits worth showing, in order, and what to call them.
const WINDOWS: &[(&str, &str)] = &[("five_hour", "Session (5 hours)"), ("seven_day", "Week"), ("seven_day_opus", "Week, Opus"), ("seven_day_sonnet", "Week, Sonnet")];

/// The windows in a get_usage reply's `rate_limits` (those the plan has).
pub fn windows(rl: &Value) -> Vec<(&'static str, Window)> {
    WINDOWS
        .iter()
        .filter_map(|(k, label)| {
            let w = rl.get(*k).filter(|w| w.is_object())?;
            let pct = w.get("utilization_precise").and_then(Value::as_f64).or_else(|| w.get("utilization").and_then(Value::as_f64))?;
            let resets_at = w.get("resets_at").and_then(Value::as_str).and_then(crate::protocol::parse_iso).unwrap_or(0);
            Some((*label, Window { used: pct / 100.0, resets_at }))
        })
        .collect()
}

/// The engine that asks for `account`, run as its tabs run. Err: why it can't run.
pub fn opts_for(cfg: &Config, bin: &str, account: &Account) -> Result<SpawnOpts, String> {
    // From the account's own folder (as `claude agents` is run): not home, whose .claude a work
    // account would otherwise read as project settings.
    let cwd = account.dir();
    if !cwd.is_dir() {
        return Err(format!("{} isn't set up yet (no {}).", account.name, crate::config::tilde(&cwd)));
    }
    let policy = crate::sandbox::policy(cfg, account, &cwd, &[]);
    if policy.is_some() && !crate::sandbox::available() {
        return Err("it runs sandboxed, and bubblewrap (bwrap) isn't installed.".into());
    }
    Ok(SpawnOpts {
        bin: bin.to_string(),
        config_dir: account.config_dir.clone(),
        cwd,
        sandbox: policy.map(|p| crate::sandbox::bwrap_args(&p, &crate::config::home(), crate::sandbox::uid())),
        // Nothing but the answer: no hooks (SessionStart's would run), no MCP servers.
        extra_args: vec!["--settings".into(), json!({"disableAllHooks": true}).to_string(), "--strict-mcp-config".into()],
        ..SpawnOpts::default()
    })
}

/// Ask one engine (blocking: a few seconds), then stop it.
pub fn ask(account: usize, o: &SpawnOpts) -> Plan {
    let mut plan = Plan { account, ..Plan::default() };
    let mut e = match Engine::spawn(o, std::sync::Arc::new(|| {})) {
        Ok(e) => e,
        Err(err) => {
            plan.error = Some(format!("couldn't start {} ({err}).", o.bin));
            return plan;
        }
    };
    e.send(&crate::protocol::initialize_with("usage-init", &[], serde_json::json!({})));
    e.send(&json!({"type": "control_request", "request_id": "usage", "request": {"subtype": "get_usage"}}));
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        for ev in e.drain() {
            let Ev::Line(v) = ev else {
                if matches!(ev, Ev::Closed) {
                    let tail = e.stderr_tail().join(" ");
                    plan.error = Some(if tail.trim().is_empty() { "Claude Code stopped before it answered.".into() } else { tail.trim().to_string() });
                    return plan;
                }
                continue;
            };
            if v["type"] != "control_response" {
                continue;
            }
            let r = &v["response"];
            match (r["request_id"].as_str(), r["subtype"].as_str()) {
                (Some("usage-init"), Some("success")) => {
                    let acc = &r["response"]["account"];
                    plan.plan = acc["subscriptionType"].as_str().unwrap_or("").to_string();
                    plan.org = acc["organization"].as_str().unwrap_or("").to_string();
                }
                (Some("usage"), Some("success")) => {
                    let body = &r["response"];
                    plan.windows = windows(&body["rate_limits"]);
                    if plan.windows.is_empty() {
                        plan.error = Some(if body["rate_limits_available"] == false || plan.plan.is_empty() {
                            "no plan limits to show (not logged in to a Claude plan?)".into()
                        } else {
                            "the plan's limits didn't come back this time.".into()
                        });
                    }
                    return plan;
                }
                (Some(id), Some("error")) if id.starts_with("usage") => {
                    plan.error = Some(r["error"].as_str().unwrap_or("Claude Code said no").to_string());
                    return plan;
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    plan.error = Some("Claude Code didn't answer in 30 seconds.".into());
    plan
}

/// Every account's plan, asked at once (each on its own thread), in the accounts' order.
pub fn ask_all(cfg: &Config, bin: &str) -> Vec<Plan> {
    let jobs: Vec<_> = cfg
        .accounts
        .iter()
        .enumerate()
        .map(|(i, a)| match opts_for(cfg, bin, a) {
            Ok(o) => std::thread::spawn(move || ask(i, &o)),
            Err(e) => std::thread::spawn(move || Plan { account: i, error: Some(e), ..Plan::default() }),
        })
        .collect();
    jobs.into_iter().enumerate().map(|(i, j)| j.join().unwrap_or_else(|_| Plan { account: i, error: Some("the check failed.".into()), ..Plan::default() })).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_limits_a_plan_has_show() {
        let rl = json!({
            "five_hour": {"utilization": 71, "utilization_precise": 70.7, "resets_at": "2026-12-12T08:40:00.09+00:00"},
            "seven_day": {"utilization": 88, "resets_at": "2026-12-12T15:00:00+00:00"},
            "seven_day_opus": null,
            "tangelo": {"utilization": 5},
        });
        let w = windows(&rl);
        assert_eq!(w.iter().map(|(l, _)| *l).collect::<Vec<_>>(), ["Session (5 hours)", "Week"]);
        assert!((w[0].1.used - 0.707).abs() < 1e-9 && (w[1].1.used - 0.88).abs() < 1e-9);
        assert!(w[0].1.resets_at > 0);
    }

    #[test]
    fn the_check_runs_quietly_from_the_accounts_folder() {
        let d = std::env::temp_dir().join(format!("crud-usage-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let a = Account { name: "side".into(), config_dir: Some(d.clone()), work: false };
        let cfg = Config {
            claude_bin: None,
            accounts: vec![a.clone()],
            default_account: "side".into(),
            folders: Vec::new(),
            handoff: Default::default(),
            sandbox: Default::default(),
            theme: None,
            font_size: None,
            zoom: None,
            opacity: None,
            reverse_scroll: false,
            notifications: true,
            keep_awake: true,
            auto_continue: false,
            prompt_suggestions: false,
            short_skills: true,
            background_compacting: false,
            background_memory: false,
            keep_running: true,
            session_names: true,
            sessions_tab: false,
            opens_on_sessions: false,
            remotes: Vec::new(),
            computer_name: String::new(),
            tools_off: Vec::new(),
            custom_theme: None,
            text_custom_dark: Vec::new(),
            text_custom_light: Vec::new(),
            window_size: None,
            graphics: crate::config::Graphics::Auto,
            text_colours_dark: None,
            text_colours_light: None,
            contrast: None,
            terminal_colours: None,
        };
        let o = opts_for(&cfg, "claude", &a).unwrap();
        assert_eq!((o.cwd.as_path(), o.config_dir.as_deref()), (d.as_path(), Some(d.as_path())));
        let args = o.args().join(" ");
        assert!(args.contains(r#"--settings {"disableAllHooks":true} --strict-mcp-config"#), "{args}");
        assert!(!args.contains("--resume"));
        let gone = Account { name: "gone".into(), config_dir: Some(d.join("nope")), work: false };
        assert!(opts_for(&cfg, "claude", &gone).unwrap_err().contains("isn't set up"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The fake engine answers like a logged-in Max plan.
    #[test]
    fn an_engine_is_asked_and_stopped() {
        let bin = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/fake-engine.py");
        let o = SpawnOpts { bin: bin.into(), cwd: std::env::temp_dir(), ..SpawnOpts::default() };
        let p = ask(3, &o);
        assert_eq!(p.error, None);
        assert_eq!((p.account, p.plan.as_str()), (3, "Claude Max"));
        assert_eq!(p.windows.iter().map(|(l, _)| *l).collect::<Vec<_>>(), ["Session (5 hours)", "Week"]);
    }
}
