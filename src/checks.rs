//! `/check`: each folder's command for its checks (a build, tests, a linter, a script), kept for
//! the next time, by the computer it's on ("": this one) and the folder.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn file() -> PathBuf {
    crate::config::state_dir().join("checks.json")
}

fn key(computer: &str, folder: &Path) -> String {
    format!("{computer}\t{}", folder.display())
}

/// The command kept for `folder` on `computer`.
pub fn get(computer: &str, folder: &Path) -> Option<String> {
    read(&file()).get(key(computer, folder)).and_then(Value::as_str).map(String::from)
}

/// Kept as `folder`'s command on `computer`.
pub fn set(computer: &str, folder: &Path, cmd: &str) {
    let path = file();
    let mut all = read(&path);
    all[key(computer, folder)] = json!(cmd);
    write(&path, &all);
}

fn read(path: &Path) -> Value {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}))
}

/// Written aside, then moved over (never half a file).
fn write(path: &Path, v: &Value) {
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_folder_on_each_computer_keeps_its_own() {
        let dir = std::env::temp_dir().join(format!("crud-checks-{}", std::process::id()));
        let path = dir.join("checks.json");
        let mut all = read(&path);
        assert_eq!(all, json!({}), "none yet");
        all[key("", Path::new("/p/a"))] = json!("cargo test");
        all[key("laptop", Path::new("/p/a"))] = json!("make check");
        write(&path, &all);
        let back = read(&path);
        assert_eq!(back[key("", Path::new("/p/a"))], "cargo test");
        assert_eq!(back[key("laptop", Path::new("/p/a"))], "make check");
        assert!(back.get(key("", Path::new("/p/b"))).is_none());
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(read(&path), json!({}), "a broken file: none");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
