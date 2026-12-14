//! show_json: a JSON file (or JSON given inline) read here and shown as its shape: a tree of its
//! keys with their types and sizes, and for lists of objects which keys they have and how often,
//! instead of Claude reading the whole of it: the Data area's engine.

use std::path::Path;

use serde_json::{Value, json};

pub const TOOL: &str = "mcp__crud__show_json";
/// Bigger files aren't read.
const MOST_BYTES: u64 = 256 << 20;

pub fn definition() -> Value {
    json!({
        "name": "show_json",
        "description": "Show the user a JSON file's (or JSON's) shape in Crud-Code, the app this conversation runs in, instead of reading it yourself or running jq: one call reads it here and shows its keys as a tree with their types, sizes and values, and for lists of objects which keys they have and how often; you get its shape back in short, not the file. at picks a part (.items[0].name); depth sets how deep the tree goes (3 if left out). The user sees the panel, so don't repeat it.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "The file: absolute or ~/... (or relative to this conversation's folder). A .jsonl file is read as a list."},
                "json": {"description": "Or the JSON itself."},
                "at": {"type": "string", "description": "A part of it: .key.other[0]."},
                "depth": {"type": "integer", "description": "How deep the tree goes (3 if left out, at most 8)."}
            }
        }
    })
}

pub fn summary(input: &Value) -> String {
    let at = input.get("at").and_then(Value::as_str).unwrap_or("");
    match input.get("path").and_then(Value::as_str) {
        Some(p) => format!("{}{at}", crate::config::tilde(&crate::config::expand(p))),
        None => format!("JSON{at}"),
    }
}

pub fn run(input: &Value, cwd: &Path, sandbox: Option<&[String]>) -> (String, bool, Option<crate::report::Report>) {
    let depth = input.get("depth").and_then(Value::as_u64).map_or(3, |d| d.clamp(1, 8) as usize);
    let at = input.get("at").and_then(Value::as_str).unwrap_or("").trim().to_string();
    crate::system::done(load(input, cwd, sandbox).and_then(|(v, name)| {
        let part = pick(&v, &at)?;
        Ok(shape(part, &format!("{name}{at}"), depth))
    }))
}

/// The JSON and what to call it.
fn load(input: &Value, cwd: &Path, sandbox: Option<&[String]>) -> Result<(Value, String), String> {
    if let Some(p) = input.get("path").and_then(Value::as_str).map(str::trim).filter(|p| !p.is_empty()) {
        let p = crate::config::expand(p);
        let p = if p.is_absolute() { p } else { cwd.join(p) };
        let name = crate::config::tilde(&p);
        let text = match sandbox {
            // A work tab's files are read inside its sandbox.
            Some(_) => {
                let s = p.to_string_lossy().to_string();
                let (out, err, ok) = crate::packages::command("head", &["-c", &MOST_BYTES.to_string(), &s], sandbox, None, 60, &[], false)?;
                if !ok {
                    return Err(format!("{name}: {}", err.trim()));
                }
                out
            }
            None => {
                let m = std::fs::metadata(&p).map_err(|e| format!("{name}: {e}"))?;
                if m.len() > MOST_BYTES {
                    return Err(format!("{name} is {}: too big to read here.", crate::packages::size(m.len())));
                }
                std::fs::read_to_string(&p).map_err(|e| format!("{name}: {e}"))?
            }
        };
        let jsonl = p.extension().is_some_and(|e| e == "jsonl" || e == "ndjson");
        return parse(&text, jsonl).map(|v| (v, name.clone())).map_err(|e| format!("{name}: {e}"));
    }
    match input.get("json") {
        // JSON given as a string is read as JSON.
        Some(Value::String(s)) => parse(s, false).map(|v| (v, String::new())),
        Some(v) if !v.is_null() => Ok((v.clone(), String::new())),
        _ => Err("Give a path or the json.".into()),
    }
}

fn parse(text: &str, jsonl: bool) -> Result<Value, String> {
    if !jsonl {
        match serde_json::from_str(text) {
            Ok(v) => return Ok(v),
            // One object a line, though it isn't called .jsonl.
            Err(e) if e.line() < 2 || text.lines().filter(|l| !l.trim().is_empty()).count() < 2 => return Err(format!("not JSON ({e})")),
            Err(_) => {}
        }
    }
    text.lines().filter(|l| !l.trim().is_empty()).enumerate().map(|(i, l)| serde_json::from_str(l).map_err(|e| format!("line {}: {e}", i + 1))).collect::<Result<Vec<Value>, _>>().map(Value::Array)
}

/// `.a.b[0]["c d"]` within `v`.
fn pick<'a>(v: &'a Value, at: &str) -> Result<&'a Value, String> {
    let mut cur = v;
    let mut rest = at.trim();
    while !rest.is_empty() {
        let (next, after) = if let Some(r) = rest.strip_prefix('[') {
            let end = r.find(']').ok_or_else(|| format!("{at}: a [ without its ]"))?;
            let key = &r[..end];
            let next = match key.trim().parse::<usize>() {
                Ok(i) => cur.get(i),
                Err(_) => cur.get(key.trim().trim_matches('"')),
            };
            (next, &r[end + 1..])
        } else {
            let r = rest.strip_prefix('.').unwrap_or(rest);
            let end = r.find(['.', '[']).unwrap_or(r.len());
            if end == 0 {
                rest = r;
                continue;
            }
            (cur.get(&r[..end]), &r[end..])
        };
        cur = next.ok_or_else(|| format!("{at}: there's nothing at {}", &at[..at.len() - after.len()]))?;
        rest = after;
    }
    Ok(cur)
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "true or false",
        Value::Number(_) => "number",
        Value::String(_) => "text",
        Value::Array(_) => "list",
        Value::Object(_) => "object",
    }
}

/// What a value is, in short: "12 items", "4 keys", or the value itself (cut).
fn said(v: &Value) -> String {
    match v {
        Value::Array(a) => format!("{} item{}", a.len(), if a.len() == 1 { "" } else { "s" }),
        Value::Object(o) => format!("{} key{}", o.len(), if o.len() == 1 { "" } else { "s" }),
        Value::String(s) => {
            let s = crate::report::clean(s);
            if s.chars().count() > 40 { format!("\u{201c}{}…\u{201d}", s.chars().take(39).collect::<String>()) } else { format!("\u{201c}{s}\u{201d}") }
        }
        v => v.to_string(),
    }
}

/// How many children a node shows before "N more".
const WIDE: usize = 30;

fn node(key: String, v: &Value, depth: usize) -> Value {
    let mut kids = Vec::new();
    if depth > 0 {
        match v {
            Value::Object(o) => {
                kids.extend(o.iter().take(WIDE).map(|(k, c)| node(k.clone(), c, depth - 1)));
                if o.len() > WIDE {
                    kids.push(json!(format!("{} more keys", o.len() - WIDE)));
                }
            }
            // A list shows its first few.
            Value::Array(a) => {
                kids.extend(a.iter().take(3).enumerate().map(|(i, c)| node(format!("[{i}]"), c, depth - 1)));
                if a.len() > 3 {
                    kids.push(json!(format!("{} more", a.len() - 3)));
                }
            }
            _ => {}
        }
    }
    json!({"text": key, "value": said(v), "children": kids})
}

/// For a list of objects: each key, its types, and how many of them have it.
fn keys(a: &[Value]) -> Vec<(String, Vec<&'static str>, usize)> {
    let mut out: Vec<(String, Vec<&'static str>, usize)> = Vec::new();
    for o in a.iter().filter_map(Value::as_object) {
        for (k, v) in o {
            let i = out.iter().position(|e| &e.0 == k).unwrap_or_else(|| {
                out.push((k.clone(), Vec::new(), 0));
                out.len() - 1
            });
            out[i].2 += 1;
            if !out[i].1.contains(&kind(v)) {
                out[i].1.push(kind(v));
            }
        }
    }
    out
}

fn shape(v: &Value, name: &str, depth: usize) -> (String, Value) {
    let mut sections = Vec::new();
    let mut text = vec![format!("{}: {} ({}).", if name.is_empty() { "It" } else { name }, kind(v), said(v))];
    if let Value::Array(a) = v {
        let objects = a.iter().filter(|x| x.is_object()).count();
        if objects > 0 {
            let ks = keys(a);
            let rows: Vec<Value> = ks
                .iter()
                .take(200)
                .map(|(k, t, c)| {
                    let f = *c as f64 / objects as f64;
                    json!([k, t.join(", "), {"text": if *c == objects { "all".to_string() } else { format!("{c} of {objects}") }, "bar": f}])
                })
                .collect();
            text.push(format!(
                "{objects} objects; their keys: {}.",
                ks.iter().take(60).map(|(k, t, c)| format!("{k} ({}{})", t.join("/"), if *c == objects { String::new() } else { format!(", {c} of {objects}") })).collect::<Vec<_>>().join(", ")
            ));
            sections.push(json!({"title": "Keys", "columns": ["Key", "Type", "Has it"], "rows": rows, "open": true}));
        }
    }
    if let Value::Object(o) = v {
        text.push(format!("Keys: {}.", o.iter().take(80).map(|(k, c)| format!("{k} ({}: {})", kind(c), said(c))).collect::<Vec<_>>().join(", ")));
    }
    let tree: Vec<Value> = match v {
        Value::Object(o) => o.iter().take(WIDE * 2).map(|(k, c)| node(k.clone(), c, depth - 1)).collect(),
        Value::Array(a) => a.iter().take(5).enumerate().map(|(i, c)| node(format!("[{i}]"), c, depth - 1)).collect(),
        _ => Vec::new(),
    };
    if !tree.is_empty() {
        sections.push(json!({"title": "Tree", "tree": tree, "open": sections.is_empty()}));
    }
    let summary = format!("{} · {}", kind(v), said(v));
    (text.join("\n"), json!({"status": "info", "summary": summary, "sections": sections}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_is_picked_by_its_path() {
        let v = json!({"a": {"b": [10, {"c d": true}]}});
        assert_eq!(pick(&v, ".a.b[0]").unwrap(), &json!(10));
        assert_eq!(pick(&v, "a.b[1][\"c d\"]").unwrap(), &json!(true));
        assert_eq!(pick(&v, "").unwrap(), &v);
        assert!(pick(&v, ".a.x").unwrap_err().contains("nothing at .a.x"));
    }

    #[test]
    fn a_list_of_objects_says_which_keys_they_have() {
        let v = json!([{"id": 1, "name": "a"}, {"id": 2}, {"id": "3", "name": null}]);
        let k = keys(v.as_array().unwrap());
        assert_eq!(k[0], ("id".to_string(), vec!["number", "text"], 3));
        assert_eq!(k[1], ("name".to_string(), vec!["text", "null"], 2));
        let (text, r) = shape(&v, "x.json", 3);
        assert!(text.contains("3 objects; their keys: id (number/text), name (text/null, 2 of 3)"), "{text}");
        assert_eq!(r["sections"][0]["title"], "Keys");
    }

    #[test]
    fn lines_of_json_read_as_a_list() {
        assert_eq!(parse("{\"a\":1}\n{\"a\":2}\n", false).unwrap(), json!([{"a": 1}, {"a": 2}]));
        assert!(parse("{nope", false).is_err());
    }
}
