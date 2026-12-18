//! Each account's plan usage as its own Claude Code last saw it: the copy it keeps in its state
//! file (`.claude.json`, `cachedUsageUtilization`), refreshed whenever it checks its usage. Read
//! here, never asked of claude.ai; Settings › Plan usage shows it, a card per account.

use serde_json::Value;
use std::path::Path;

/// One account's usage, as of `at` (epoch milliseconds).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub at: i64,
    pub five_hour: Option<Win>,
    pub week: Option<Win>,
    pub extra: Option<Extra>,
}

/// A usage window: how much is used (0..1) and when it resets (epoch seconds).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Win {
    pub used: f64,
    pub resets_at: i64,
}

/// Extra usage (usage credits past the plan's limits): on or off, why it's off, and its cap and
/// what's been used this period (as money, written out: "$50.00").
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Extra {
    pub on: bool,
    pub why_off: Vec<&'static str>,
    pub cap: Option<String>,
    pub used: Option<String>,
}

/// Account `a`'s state file: in its config folder, or (Claude Code's default) `~/.claude.json`.
pub fn state_file(config_dir: Option<&Path>, home: &Path) -> std::path::PathBuf {
    match config_dir {
        Some(d) => d.join(".claude.json"),
        None => home.join(".claude.json"),
    }
}

/// What the state file at `path` says (None: none kept yet, or unreadable).
pub fn read(path: &Path) -> Option<Seen> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    parse(&v)
}

fn parse(v: &Value) -> Option<Seen> {
    let c = v.get("cachedUsageUtilization")?;
    let u = c.get("utilization")?;
    let win = |k: &str| -> Option<Win> {
        let w = u.get(k)?;
        let pct = w.get("utilization_precise").and_then(Value::as_f64).or_else(|| w.get("utilization").and_then(Value::as_f64))?;
        Some(Win { used: pct / 100.0, resets_at: w.get("resets_at").and_then(Value::as_str).and_then(crate::protocol::parse_iso).unwrap_or(0) })
    };
    let extra = u.get("extra_usage").filter(|e| e.is_object()).map(|e| {
        let spend = u.get("spend").filter(|s| s.is_object());
        let on = e.get("is_enabled").and_then(Value::as_bool).unwrap_or(false);
        let mut why_off = Vec::new();
        if !on {
            if e.get("user_disabled").and_then(Value::as_bool) == Some(true) {
                why_off.push("switched off");
            }
            let reason = e.get("disabled_reason").and_then(Value::as_str).or_else(|| v.get("cachedExtraUsageDisabledReason").and_then(Value::as_str)).unwrap_or("");
            if reason.contains("org") {
                why_off.push("off for the organization");
            }
        }
        // (Minor units with their exponent: 5000 and 2 is 50.00.)
        let minor = |m: Option<i64>, exp: i64, cur: &str| m.map(|m| money(m, exp, cur));
        let cur = e.get("currency").and_then(Value::as_str).unwrap_or("USD");
        let places = e.get("decimal_places").and_then(Value::as_i64).unwrap_or(2);
        let amount = |x: Option<&Value>| {
            x.and_then(|x| Some(money(x.get("amount_minor")?.as_i64()?, x.get("exponent").and_then(Value::as_i64).unwrap_or(2), x.get("currency").and_then(Value::as_str).unwrap_or(cur))))
        };
        let cap = spend.and_then(|s| amount(s.get("limit")).or_else(|| amount(s.pointer("/cap/credits")))).or_else(|| minor(e.get("monthly_limit").and_then(Value::as_i64), places, cur));
        let used = spend.and_then(|s| amount(s.get("used"))).or_else(|| minor(e.get("used_credits").and_then(Value::as_i64), places, cur));
        Extra { on, why_off, cap, used }
    });
    Some(Seen { at: c.get("fetchedAtMs").and_then(Value::as_i64).unwrap_or(0), five_hour: win("five_hour"), week: win("seven_day"), extra })
}

/// `minor` hundredths (or whatever `exp` says) as money: "$50.00", "12.50 EUR".
fn money(minor: i64, exp: i64, cur: &str) -> String {
    let exp = exp.clamp(0, 6) as u32;
    let div = 10i64.pow(exp);
    let n = if exp == 0 { minor.to_string() } else { format!("{}{}.{:0w$}", if minor < 0 { "-" } else { "" }, minor.abs() / div, minor.abs() % div, w = exp as usize) };
    match cur {
        "USD" => format!("${n}"),
        c => format!("{n} {c}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_accounts_cached_usage_reads_with_its_extra_usage() {
        let on = json!({"cachedUsageUtilization": {"fetchedAtMs": 1797623552267_i64, "utilization": {
            "five_hour": {"utilization": 13, "utilization_precise": 12.6, "resets_at": "2026-12-18T23:10:00+00:00"},
            "seven_day": {"utilization": 20, "resets_at": "2026-12-23T14:00:00+00:00"},
            "extra_usage": {"is_enabled": true, "monthly_limit": 5000, "used_credits": 0, "currency": "USD", "decimal_places": 2, "user_disabled": false},
            "spend": {"used": {"amount_minor": 0, "currency": "USD", "exponent": 2}, "limit": {"amount_minor": 5000, "currency": "USD", "exponent": 2}, "enabled": true}
        }}});
        let s = parse(&on).unwrap();
        assert_eq!(s.at, 1797623552267);
        assert_eq!(s.five_hour.map(|w| (w.used * 1000.0).round()), Some(126.0));
        assert!(s.five_hour.unwrap().resets_at > 0);
        assert_eq!(s.week.map(|w| w.used), Some(0.2));
        assert_eq!(s.extra, Some(Extra { on: true, why_off: vec![], cap: Some("$50.00".into()), used: Some("$0.00".into()) }));

        let off = json!({"cachedExtraUsageDisabledReason": "org_level_disabled", "cachedUsageUtilization": {"fetchedAtMs": 1, "utilization": {
            "five_hour": null, "seven_day": null,
            "extra_usage": {"is_enabled": false, "monthly_limit": null, "used_credits": null, "user_disabled": true},
            "spend": {"used": {"amount_minor": 0, "currency": "USD", "exponent": 2}, "limit": null, "enabled": false}
        }}});
        let s = parse(&off).unwrap();
        assert_eq!((s.five_hour, s.week), (None, None));
        assert_eq!(s.extra, Some(Extra { on: false, why_off: vec!["switched off", "off for the organization"], cap: None, used: Some("$0.00".into()) }));
        // None kept yet.
        assert_eq!(parse(&json!({"numStartups": 3})), None);
    }

    #[test]
    fn money_is_written_out() {
        assert_eq!(money(5000, 2, "USD"), "$50.00");
        assert_eq!(money(1250, 2, "EUR"), "12.50 EUR");
        assert_eq!(money(7, 0, "JPY"), "7 JPY");
        assert_eq!(money(-5, 2, "USD"), "$-0.05");
    }
}
