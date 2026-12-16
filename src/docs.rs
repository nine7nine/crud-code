//! local_docs: Claude looks things up in this computer's own documentation before going online,
//! so what it reads is for the versions installed here: a man page (only the part asked for), a C
//! or C++ declaration from the installed headers (or the running kernel's) with the comment that
//! documents it, and a PowerShell command's syntax and help. Read where the tab runs (inside its
//! sandbox), never from the network. Crud-Code knows none of it itself: groff formats the pages,
//! the headers are read as they are, pwsh answers for its modules.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

pub const TOOL: &str = "mcp__crud__local_docs";
/// At most this much goes back to Claude.
const MOST: usize = 9_000;
const MAN_ROOTS: [&str; 2] = ["/usr/share/man", "/usr/local/share/man"];
/// Which section a name without one comes from first, as man looks.
const ORDER: [&str; 13] = ["1", "8", "2", "3", "3p", "5", "7", "4", "6", "9", "n", "0p", "1p"];

pub fn definition() -> Value {
    json!({
        "name": "local_docs",
        "description": "Look it up in this computer's own documentation before searching online: it's for the versions installed here (pages online are often for another kernel or library version). man: a man page, only the part asked for. c: a C or C++ function, macro, type or constant from the installed headers: its declaration, the comment documenting it, and the package and version it's from. ps: a PowerShell command's syntax and help, from the modules installed here. Read where the tab runs; nothing goes online.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "kind": {"type": "string", "enum": ["man", "c", "ps"]},
                "name": {"type": "string", "description": "man: the page (printf, printf(3), systemd.unit); c: the identifier, or a prefix and * for every one, a line each (FUTEX2_*); ps: the command."},
                "find": {"type": "string", "description": "man: sections, options or words, comma-separated, for those parts only (ERRORS, RETURN VALUE, O_NONBLOCK); ps: a parameter."},
                "path": {"type": "string", "description": "c: a header or folder to look in instead of /usr/include; kernel: the running kernel's headers."}
            },
            "required": ["kind", "name"]
        }
    })
}

pub fn summary(input: &Value) -> String {
    let s = |k: &str| input[k].as_str().unwrap_or("").trim().to_string();
    let mut t = format!("{} {}", s("kind"), s("name"));
    if !s("find").is_empty() {
        t.push_str(&format!(" · {}", s("find")));
    }
    t
}

/// Its answer, and whether it's an error. `sees`: whether the tab may read a path (its sandbox).
pub fn run(input: &Value, cwd: &Path, sandbox: Option<&[String]>, sees: &dyn Fn(&Path) -> bool) -> (String, bool) {
    let s = |k: &str| input[k].as_str().map(str::trim).unwrap_or("");
    let r = match s("kind") {
        "man" => man(s("name"), s("find"), sandbox),
        "c" => c_decl(s("name"), s("path"), cwd, sandbox, sees),
        "ps" => ps(s("name"), s("find"), sandbox),
        _ => Err("`kind` is man, c or ps.".into()),
    };
    match r {
        Ok(t) => (cap(t), false),
        Err(e) => (e, true),
    }
}

fn cap(mut t: String) -> String {
    if t.len() > MOST {
        let mut at = MOST;
        while !t.is_char_boundary(at) {
            at -= 1;
        }
        let cut = t[..at].rfind('\n').unwrap_or(at);
        t.truncate(cut);
        t.push_str("\n… (cut: ask for less with find)");
    }
    t
}

fn word_ok(s: &str, extra: &str) -> bool {
    !s.is_empty() && s.len() <= 120 && s.chars().all(|c| c.is_ascii_alphanumeric() || "_".contains(c) || extra.contains(c))
}

/// The package that has `path`, and its version (pacman's), if it's a package's.
pub(crate) fn owner(path: &Path, sandbox: Option<&[String]>) -> Option<String> {
    let (out, _, ok) = crate::packages::command("pacman", &["-Qo", &path.to_string_lossy()], sandbox, None, 20, &[], false).ok()?;
    let rest = out.lines().next().filter(|_| ok)?.split_once(" is owned by ")?.1;
    Some(rest.trim().to_string())
}

// ----------------------------------------------------------------------------------- man ---

/// "printf(3)" or "printf.3" → ("printf", Some("3")); "systemd.unit" stays a name.
fn split_name(name: &str) -> (String, Option<String>) {
    if let Some((n, s)) = name.strip_suffix(')').and_then(|x| x.split_once('(')) {
        return (n.to_string(), Some(s.to_string()));
    }
    if let Some((n, s)) = name.rsplit_once('.')
        && s.chars().next().is_some_and(|c| c.is_ascii_digit())
        && s.len() <= 5
    {
        return (n.to_string(), Some(s.to_string()));
    }
    (name.to_string(), None)
}

/// Each man page called `name` here: its section and file.
fn pages(name: &str) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    for root in MAN_ROOTS {
        for d in std::fs::read_dir(root).into_iter().flatten().flatten() {
            if !d.file_name().to_string_lossy().starts_with("man") {
                continue;
            }
            for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
                let file = f.file_name().to_string_lossy().into_owned();
                let base = [".gz", ".zst", ".xz", ".bz2"].iter().find_map(|x| file.strip_suffix(x)).unwrap_or(&file);
                if let Some(sec) = base.strip_prefix(name).and_then(|r| r.strip_prefix('.'))
                    && sec.chars().next().is_some_and(|c| c.is_ascii_digit() || c == 'n')
                {
                    found.push((sec.to_string(), f.path()));
                }
            }
        }
    }
    found
}

/// Pages whose names start with `name`, for when there's none of it.
fn near(name: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for root in MAN_ROOTS {
        for d in std::fs::read_dir(root).into_iter().flatten().flatten().filter(|d| d.file_name().to_string_lossy().starts_with("man")) {
            for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
                let file = f.file_name().to_string_lossy().into_owned();
                let base = [".gz", ".zst", ".xz", ".bz2"].iter().find_map(|x| file.strip_suffix(x)).unwrap_or(&file);
                if base.starts_with(name)
                    && let Some((n, s)) = base.rsplit_once('.')
                {
                    let p = format!("{n}({s})");
                    if !v.contains(&p) {
                        v.push(p);
                    }
                }
            }
        }
    }
    v.sort_by_key(|p| p.len());
    v.truncate(15);
    v
}

fn decompress(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()? {
        "gz" => Some("gzip"),
        "zst" => Some("zstd"),
        "xz" => Some("xz"),
        "bz2" => Some("bzip2"),
        _ => None,
    }
}

/// A page formatted by groff `cols` wide (following .so pages): the file it's in, and its text;
/// `styled` keeps its bold and italic as overstrikes (x\u{8}x, _\u{8}x).
pub(crate) fn render(mut path: PathBuf, sandbox: Option<&[String]>, cols: u16, styled: bool) -> Result<(PathBuf, String), String> {
    for _ in 0..3 {
        let src = match decompress(&path) {
            Some(z) => crate::packages::command(z, &["-dc", &path.to_string_lossy()], sandbox, None, 20, &[], false)?.0,
            None => std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?,
        };
        let so = src.lines().find(|l| !l.starts_with(".\\\"") && !l.starts_with("'\\\"") && !l.trim().is_empty()).and_then(|l| l.strip_prefix(".so ")).map(str::trim);
        match so {
            // Relative to the man root (man3/stdin.3), as man reads it.
            Some(to) => {
                let root = path.parent().and_then(Path::parent).ok_or("a .so page with nowhere to go")?;
                let base = root.join(to);
                path = [".gz", ".zst", ".xz", ".bz2", ""]
                    .iter()
                    .map(|x| PathBuf::from(format!("{}{x}", base.display())))
                    .find(|p| p.is_file())
                    .ok_or(format!("{} points at {to}, which isn't here", path.display()))?;
            }
            None => break,
        }
    }
    let cat = decompress(&path).map_or("cat".to_string(), |z| format!("{z} -dc"));
    let plain = if styled { "" } else { "bou" };
    let script = format!("{cat} \"$1\" | groff -mandoc -t -Tutf8 -rLL={cols}n -rHY=0 -dAD=l -P -c{plain}");
    let (out, err, ok) = crate::packages::command("sh", &["-c", &script, "sh", &path.to_string_lossy()], sandbox, None, 30, &[], false)?;
    if !ok && out.trim().is_empty() {
        let why = err.lines().next().unwrap_or("").to_string();
        return Err(if why.contains("groff") && why.contains("not found") {
            "groff isn't installed here, so man pages can't be formatted.".into()
        } else {
            format!("groff couldn't format {}: {why}", path.display())
        });
    }
    Ok((path, out))
}

/// A formatted page's sections: heading, lines (without the running header and footer).
fn sections(text: &str) -> Vec<(String, Vec<String>)> {
    let mut lines: Vec<&str> = text.lines().collect();
    // groff's first and last lines: "LS(1)   User Commands   LS(1)" and the footer.
    if lines.first().is_some_and(|l| l.contains('(') && !l.starts_with(' ')) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.last().is_some_and(|l| !l.starts_with(' ') && l.contains('(')) {
        lines.pop();
    }
    let mut v: Vec<(String, Vec<String>)> = Vec::new();
    for l in lines {
        if !l.is_empty() && !l.starts_with(' ') {
            v.push((l.trim().to_string(), Vec::new()));
        } else if let Some(s) = v.last_mut() {
            s.1.push(l.to_string());
        }
    }
    for s in &mut v {
        while s.1.first().is_some_and(|l| l.trim().is_empty()) {
            s.1.remove(0);
        }
        while s.1.last().is_some_and(|l| l.trim().is_empty()) {
            s.1.pop();
        }
    }
    v
}

/// The page `name` names (printf, printf(3)), the best of those here: its name, section and file,
/// and the other sections it's in (printf(1)).
pub(crate) fn find_page(name: &str) -> Result<(String, String, PathBuf, Vec<String>), String> {
    if !word_ok(name, ".:+-@()") {
        return Err("`name` is a man page's name, like printf or printf(3).".into());
    }
    let (n, sec) = split_name(name);
    let mut found = pages(&n);
    let rank = |s: &str| match &sec {
        Some(want) if s == want => 0,
        Some(want) if s.starts_with(want.as_str()) => 1,
        Some(_) => 100,
        None => ORDER.iter().position(|o| *o == s).or_else(|| ORDER.iter().position(|o| s.starts_with(o))).map_or(60, |i| i + 2),
    };
    found.sort_by_key(|(s, p)| (rank(s), p.to_string_lossy().len()));
    let Some((s, path)) = found.first().filter(|(s, _)| rank(s) < 100).cloned() else {
        let close = near(&n);
        let other = found.iter().map(|(s, _)| format!("{n}({s})")).collect::<Vec<_>>();
        return Err(match (other.is_empty(), close.is_empty()) {
            (false, _) => format!("No {name} here; there's {}.", other.join(", ")),
            (true, false) => format!("No man page {name} here. Close: {}.", close.join(", ")),
            (true, true) => format!("No man page {name} here."),
        });
    };
    let also = found.iter().skip(1).filter(|(x, _)| *x != s).map(|(x, _)| format!("{n}({x})")).collect();
    Ok((n, s, path, also))
}

fn man(name: &str, find: &str, sandbox: Option<&[String]>) -> Result<String, String> {
    let (n, s, path, also) = find_page(name)?;
    let (path, text) = render(path, sandbox, 100, false)?;
    let secs = sections(&text);
    let mut out = format!("{n}({s})");
    if let Some(o) = owner(&path, sandbox) {
        out.push_str(&format!(" · {o}"));
    }
    out.push('\n');
    // A section's lines, without the page's indent.
    let whole = |out: &mut String, (h, body): &(String, Vec<String>), most: usize| {
        let cut = body.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
        out.push_str(&format!("\n{h}\n"));
        for l in body.iter().take(most) {
            out.push_str(l.get(cut..).unwrap_or(l.trim_start()));
            out.push('\n');
        }
        if body.len() > most {
            out.push_str(&format!("… {} more lines\n", body.len() - most));
        }
    };
    let heads: Vec<String> = secs.iter().filter(|(h, _)| h != "NAME" && h != "SYNOPSIS").map(|(h, b)| format!("{h} ({})", b.len())).collect();
    if find.is_empty() {
        if !also.is_empty() {
            out.push_str(&format!("Also: {}.\n", also.join(", ")));
        }
        for x in secs.iter().filter(|(h, _)| h == "NAME" || h == "SYNOPSIS") {
            whole(&mut out, x, 40);
        }
        // The description's first paragraph.
        if let Some((h, body)) = secs.iter().find(|(h, _)| h == "DESCRIPTION") {
            let first: Vec<String> = body.iter().take_while(|l| !l.trim().is_empty()).cloned().collect();
            whole(&mut out, &(h.clone(), first), 15);
        }
        out.push_str(&format!("\nSections (lines): {}. find: sections, options or words, comma-separated, for those parts.\n", heads.join(", ")));
        return Ok(out);
    }
    let paras: Vec<(&str, Vec<String>)> = secs
        .iter()
        .filter(|(h, _)| h != "NAME" && h != "SYNOPSIS")
        .flat_map(|(h, body)| body.split(|l| l.trim().is_empty()).filter(|p| !p.is_empty()).map(move |p| (h.as_str(), p.to_vec())))
        .collect();
    let mut missing = Vec::new();
    for f in find.split([',', '|']).map(str::trim).filter(|f| !f.is_empty()).take(8) {
        // A section by name, whole.
        if let Some(x) = secs.iter().find(|(h, _)| h.eq_ignore_ascii_case(f)) {
            whole(&mut out, x, 200);
            continue;
        }
        // Paragraphs that say it: as written, else in any case.
        let mut hits: Vec<&(&str, Vec<String>)> = paras.iter().filter(|(_, p)| p.iter().any(|l| l.contains(f))).collect();
        if hits.is_empty() {
            let low = f.to_lowercase();
            hits = paras.iter().filter(|(_, p)| p.iter().any(|l| l.to_lowercase().contains(&low))).collect();
        }
        if hits.is_empty() {
            missing.push(format!("“{f}”"));
            continue;
        }
        out.push_str(&format!("\n— {f}:"));
        let mut last = "";
        for (h, p) in hits.iter().take(8) {
            let lines: Vec<String> = p.to_vec();
            if *h != last {
                whole(&mut out, &(h.to_string(), lines), 60);
                last = h;
            } else {
                let cut = lines.iter().map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
                out.push('\n');
                for l in &lines {
                    out.push_str(l.get(cut..).unwrap_or(l));
                    out.push('\n');
                }
            }
        }
        if hits.len() > 8 {
            out.push_str(&format!("… {} more paragraphs say it.\n", hits.len() - 8));
        }
    }
    if !missing.is_empty() {
        out.push_str(&format!("\nNot in this page: {}. Sections (lines): {}.\n", missing.join(", "), heads.join(", ")));
    }
    Ok(out)
}

// ------------------------------------------------------------------------------- headers ---

fn is_header(p: &Path) -> bool {
    match p.extension().and_then(|e| e.to_str()) {
        Some(e) => matches!(e, "h" | "hh" | "hpp" | "hxx" | "h++" | "inl" | "tcc" | "ipp"),
        // C++'s own: <vector>, <string>.
        None => p.to_string_lossy().contains("/c++/"),
    }
}

/// Where `name` is a whole word in `line`: its start.
fn word_at(line: &str, name: &str) -> Option<usize> {
    let b = line.as_bytes();
    let id = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut from = 0;
    while let Some(i) = line[from..].find(name).map(|i| i + from) {
        let end = i + name.len();
        if (i == 0 || !id(b[i - 1])) && (end >= b.len() || !id(b[end])) {
            return Some(i);
        }
        from = i + 1;
    }
    None
}

/// What line `i` is for `name`: 10 a macro, 9 a type, 8 a function, 7 an enum's constant, 3 a
/// type declared ahead; 0 anything else.
fn score(lines: &[&str], i: usize, name: &str) -> u8 {
    let line = lines[i];
    let t = line.trim_start();
    if let Some(d) = t.strip_prefix('#') {
        let d = d.trim_start();
        return match d.strip_prefix("define") {
            Some(rest) if rest.starts_with([' ', '\t']) => {
                let r = rest.trim_start();
                let id_end = r.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(r.len());
                if &r[..id_end] == name { 10 } else { 0 }
            }
            _ => 0,
        };
    }
    if t.starts_with("//") || t.starts_with("/*") || t.starts_with('*') {
        return 0;
    }
    let Some(p) = word_at(line, name) else { return 0 };
    let before = line[..p].trim_end();
    let after = line[p + name.len()..].trim_start();
    let last = before.rsplit(|c: char| c.is_whitespace() || c == '(').next().unwrap_or("");
    if matches!(last, "struct" | "union" | "enum" | "class") {
        return if after.starts_with(';') {
            3
        } else if after.is_empty() || after.starts_with('{') || after.starts_with(':') || after.starts_with("final") {
            9
        } else {
            0
        };
    }
    if (t.starts_with("typedef") && (after.starts_with(';') || after.starts_with(')') || after.starts_with('[')))
        || (before.ends_with('}') && after.starts_with(';'))
        || (last == "using" && after.starts_with('='))
    {
        return 9;
    }
    if after.starts_with('(') {
        let typed = before.ends_with(|c: char| c.is_ascii_alphanumeric() || "_*&>".contains(c));
        let kw = matches!(last, "return" | "sizeof" | "if" | "while" | "for" | "switch" | "else" | "case" | "defined" | "do");
        // glibc's way: the type on the line above, the name at the start of its own.
        let above = before.is_empty() && i > 0 && !line.starts_with([' ', '\t']) && lines[i - 1].trim_end().ends_with(|c: char| c.is_ascii_alphanumeric() || "_*".contains(c));
        if (typed && !kw && !before.ends_with('=')) || above {
            return 8;
        }
        return 0;
    }
    if before.is_empty() && line.starts_with([' ', '\t']) && (after.is_empty() || after.starts_with('=') || after.starts_with(',') || after.starts_with("/*") || after.starts_with("//")) {
        return 7;
    }
    0
}

/// The comment just above line `start` (a /* */ block, or // lines).
fn comment_above(lines: &[&str], start: usize) -> Vec<String> {
    let mut k = start;
    let mut v = Vec::new();
    if k > 0 && lines[k - 1].trim_end().ends_with("*/") {
        while k > 0 && v.len() < 60 {
            k -= 1;
            v.push(lines[k].to_string());
            if lines[k].contains("/*") {
                break;
            }
        }
    } else {
        while k > 0 && lines[k - 1].trim_start().starts_with("//") && v.len() < 40 {
            k -= 1;
            v.push(lines[k].to_string());
        }
    }
    v.reverse();
    v
}

/// The declaration at line `i` (of kind `score`) with the comment documenting it.
fn extract(lines: &[&str], i: usize, score: u8) -> String {
    let (start, end) = span(lines, i, score);
    let mut out = comment_above(lines, start);
    // An enum's constant: which enum.
    if score == 7
        && let Some(e) = (i.saturating_sub(300)..i).rev().find(|&k| lines[k].contains("enum") && (lines[k].contains('{') || lines.get(k + 1).is_some_and(|n| n.trim_start().starts_with('{'))))
    {
        out.push(format!("{} …", lines[e].trim_end()));
    }
    out.extend(lines[start..=end].iter().map(|l| l.to_string()));
    out.join("\n")
}

/// The declaration at line `i` on one line (a type: its first), comments left out.
fn one_line(lines: &[&str], i: usize, score: u8) -> String {
    let (start, end) = span(lines, i, score);
    let end = if score == 9 { i.max(start) } else { end };
    let text = lines[start..=end].join(" ");
    let mut t = String::new();
    let mut rest = text.as_str();
    // Without its comments.
    while let Some(a) = rest.find("/*") {
        t.push_str(&rest[..a]);
        rest = rest[a..].find("*/").map_or("", |b| &rest[a + b + 2..]);
    }
    t.push_str(rest.split("//").next().unwrap_or(""));
    let t = t.replace('\\', " ").split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() > 240 { format!("{}…", t.chars().take(240).collect::<String>()) } else { t }
}

/// Where the declaration at line `i` (of kind `score`) starts and ends.
fn span(lines: &[&str], i: usize, score: u8) -> (usize, usize) {
    let mut start = i;
    let mut end = i;
    let opens = |l: &str| l.matches('{').count() as i32 - l.matches('}').count() as i32;
    match score {
        10 => {
            while lines[end].trim_end().ends_with('\\') && end + 1 < lines.len() && end - i < 30 {
                end += 1;
            }
        }
        8 => {
            // The type on lines above (not ending a statement or a comment).
            while start > 0 && i - start < 3 {
                let p = lines[start - 1].trim_end();
                if p.is_empty() || p.ends_with([';', '}', '{', '/']) || p.trim_start().starts_with('#') || p.trim_start().starts_with('*') {
                    break;
                }
                start -= 1;
            }
            while !lines[end].contains(';') && !lines[end].trim_end().ends_with('{') && end + 1 < lines.len() && end - i < 20 {
                end += 1;
            }
        }
        9 if lines[i].trim_start().starts_with('}') => {
            // The end of a typedef'd struct: back to where it opens.
            let mut depth = 0;
            while start > 0 && i - start < 120 {
                depth += opens(lines[start]);
                if depth >= 0 && lines[start].contains('{') {
                    break;
                }
                start -= 1;
            }
        }
        9 => {
            let mut depth = 0;
            let mut seen = false;
            loop {
                depth += opens(lines[end]);
                seen |= lines[end].contains('{');
                if (seen && depth <= 0) || (!seen && lines[end].contains(';')) || end + 1 >= lines.len() || end - i >= 120 {
                    break;
                }
                end += 1;
            }
        }
        _ => {}
    }
    (start, end)
}

fn kernel_headers() -> Result<Vec<PathBuf>, String> {
    let u = rustix::system::uname();
    let release = u.release().to_string_lossy().into_owned();
    let build = PathBuf::from(format!("/usr/lib/modules/{release}/build"));
    if !build.join("include").is_dir() {
        return Err(format!("The running kernel's headers ({release}) aren't installed here: there's no {}.", build.join("include").display()));
    }
    let arch = match u.machine().to_string_lossy().as_ref() {
        "x86_64" | "i686" => "x86",
        "aarch64" => "arm64",
        m => m,
    }
    .to_string();
    Ok([build.join("include"), build.join("arch").join(arch).join("include")].into_iter().filter(|p| p.is_dir()).collect())
}

fn c_decl(name: &str, path: &str, cwd: &Path, sandbox: Option<&[String]>, sees: &dyn Fn(&Path) -> bool) -> Result<String, String> {
    // (A C++ name with its namespace: the name.)
    let name = name.rsplit("::").next().unwrap_or(name);
    // FUTEX2_*: every one, a line each.
    let prefix = name.strip_suffix('*');
    let name = prefix.unwrap_or(name);
    if prefix.is_some() && name.len() < 3 {
        return Err("A prefix (FUTEX2_*) needs at least 3 characters before the *.".into());
    }
    if !word_ok(name, "") || name.starts_with(|c: char| c.is_ascii_digit()) {
        return Err("`name` is a C or C++ identifier (a function, macro, type or constant).".into());
    }
    let roots: Vec<PathBuf> = match path {
        "" => ["/usr/include", "/usr/local/include"].iter().map(PathBuf::from).filter(|p| p.is_dir()).collect(),
        "kernel" => kernel_headers()?,
        p => {
            let at = crate::config::expand(p);
            let at = if at.is_absolute() { at } else { cwd.join(at) };
            if !at.exists() {
                return Err(format!("{} isn't here.", at.display()));
            }
            if !sees(&std::fs::canonicalize(&at).unwrap_or(at.clone())) {
                return Err(format!("{} is out of this tab's sandbox.", at.display()));
            }
            vec![at]
        }
    };
    let finder = memchr::memmem::Finder::new(name.as_bytes());
    // The headers first (a quick walk), then read on several cores at once.
    let mut files: Vec<PathBuf> = Vec::new();
    let mut stack: Vec<PathBuf> = roots.clone();
    while let Some(p) = stack.pop() {
        let meta = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.is_dir() {
            stack.extend(std::fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()));
            continue;
        }
        // (A link to a file counts; to a folder, it's walked where it is.)
        if (meta.is_file() || (meta.file_type().is_symlink() && p.is_file())) && (is_header(&p) || roots.contains(&p)) {
            files.push(p);
        }
    }
    let searched = files.len();
    let scan = |p: &PathBuf, hits: &mut Vec<(u8, PathBuf, usize, String)>, mentions: &mut Vec<String>| {
        let Ok(bytes) = std::fs::read(p) else { return };
        if bytes.len() > 16 << 20 || finder.find(&bytes).is_none() {
            return;
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        for (i, l) in lines.iter().enumerate() {
            if finder.find(l.as_bytes()).is_none() {
                continue;
            }
            if prefix.is_some() {
                let b = l.as_bytes();
                let id = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
                let mut from = 0;
                while let Some(k) = l[from..].find(name).map(|k| k + from) {
                    let end = k + l[k..].bytes().take_while(|c| id(*c)).count();
                    from = end.max(k + 1);
                    if k > 0 && id(b[k - 1]) {
                        continue;
                    }
                    let sc = score(&lines, i, &l[k..end]);
                    if sc >= 7 {
                        hits.push((sc, p.clone(), i, one_line(&lines, i, sc)));
                    }
                }
                continue;
            }
            match score(&lines, i, name) {
                0 => {
                    if mentions.len() < 8 && word_at(l, name).is_some() {
                        mentions.push(format!("{}:{}: {}", p.display(), i + 1, l.trim()));
                    }
                }
                s => hits.push((s, p.clone(), i, extract(&lines, i, s))),
            }
        }
    };
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    let scan = &scan;
    let (mut hits, mut mentions) = std::thread::scope(|sc| {
        let jobs: Vec<_> = files
            .chunks(files.len().div_ceil(threads).max(1))
            .map(|part| {
                sc.spawn(move || {
                    let (mut h, mut m) = (Vec::new(), Vec::new());
                    for p in part {
                        scan(p, &mut h, &mut m);
                    }
                    (h, m)
                })
            })
            .collect();
        let (mut h, mut m) = (Vec::new(), Vec::new());
        for j in jobs {
            if let Ok((a, b)) = j.join() {
                h.extend(a);
                m.extend(b);
            }
        }
        (h, m)
    });
    mentions.sort();
    mentions.truncate(8);
    let wher = roots.iter().map(|r| r.display().to_string()).collect::<Vec<_>>().join(", ");
    if prefix.is_some() {
        hits.sort_by(|a, b| a.1.cmp(&b.1).then(a.2.cmp(&b.2)));
        hits.dedup_by(|a, b| a.1 == b.1 && a.2 == b.2 && a.3 == b.3);
        if hits.is_empty() {
            return Ok(format!("Nothing starting {name} is declared in {wher} ({searched} headers)."));
        }
        let mut out = format!("{name}*: {} in {wher}\n", hits.len());
        let mut file: Option<&Path> = None;
        for (_, p, i, text) in hits.iter().take(80) {
            if file != Some(p.as_path()) {
                out.push_str(&format!("\n{}", p.display()));
                if let Some(o) = owner(p, sandbox) {
                    out.push_str(&format!(" · {o}"));
                }
                out.push('\n');
                file = Some(p.as_path());
            }
            out.push_str(&format!("{}: {text}\n", i + 1));
        }
        if hits.len() > 80 {
            out.push_str(&format!("… {} more: a longer prefix narrows it.\n", hits.len() - 80));
        }
        return Ok(out);
    }
    // The best first; a type declared ahead only if there's nothing better.
    let best = hits.iter().map(|h| h.0).max().unwrap_or(0);
    hits.retain(|h| h.0 >= 7 || best < 7);
    hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.to_string_lossy().len().cmp(&b.1.to_string_lossy().len())));
    hits.dedup_by(|a, b| a.3 == b.3);
    if hits.is_empty() {
        return Ok(if mentions.is_empty() {
            format!("{name} isn't in any of the {searched} headers in {wher}.")
        } else {
            format!("No declaration of {name} in {wher} ({searched} headers); it's mentioned at:\n{}", mentions.join("\n"))
        });
    }
    let n = hits.len();
    let mut out = format!("{name}: {} in {wher}\n", if n == 1 { "1 declaration".to_string() } else { format!("{n} declarations") });
    for (_, p, i, text) in hits.iter().take(4) {
        out.push_str(&format!("\n{}:{}", p.display(), i + 1));
        if let Some(o) = owner(p, sandbox) {
            out.push_str(&format!(" · {o}"));
        }
        out.push_str(&format!("\n```c\n{text}\n```\n"));
    }
    if n > 4 {
        out.push_str(&format!("\n… {} more: {}\n", n - 4, hits[4..].iter().take(8).map(|h| format!("{}:{}", h.1.display(), h.2 + 1)).collect::<Vec<_>>().join(", ")));
    }
    Ok(out)
}

// ------------------------------------------------------------------------------ powershell ---

const PS: &str = r#"$ProgressPreference = 'SilentlyContinue'
$c = Get-Command -Name $n -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $c) {
  "No command $n in the modules installed here."
  $near = @(Get-Command -Name "*$n*" -ErrorAction SilentlyContinue | Select-Object -First 15 -ExpandProperty Name)
  if ($near.Count) { 'Close: ' + ($near -join ', ') }
  exit 3
}
if ($c.CommandType -eq 'Alias') { "$n is an alias of $($c.Definition)."; $c = $c.ResolvedCommand }
$m = if ($c.Module) { " · module $($c.ModuleName) $($c.Module.Version)" } else { '' }
"$($c.CommandType) $($c.Name)$m"
if ($p) {
  $h = Get-Help $c.Name -Parameter $p -ErrorAction SilentlyContinue
  if ($h) { ($h | Out-String -Width 110).TrimEnd() } else { "No parameter $p. Its parameters: " + (($c.Parameters.Keys | Sort-Object) -join ', ') }
  exit 0
}
''
'SYNTAX'
(Get-Command $c.Name -Syntax | Out-String -Width 110).Trim()
$h = Get-Help $c.Name -ErrorAction SilentlyContinue
$d = @($h.description | ForEach-Object { $_.Text }) -join "`n"
if ($d.Trim()) {
  if ($h.Synopsis) { ''; 'SYNOPSIS'; $h.Synopsis.Trim() }
  ''; 'DESCRIPTION'; $d.Trim()
  foreach ($e in @($h.examples.example | Select-Object -First 2)) {
    ''; $e.title.Trim(' -'); $e.code
    (@($e.remarks | ForEach-Object { $_.Text }) -join "`n").Trim()
  }
} else {
  ''; '(Only its syntax: no help is installed for this module here; Update-Help installs it.)'
}
"#;

fn ps(name: &str, find: &str, sandbox: Option<&[String]>) -> Result<String, String> {
    if !word_ok(name, "-.") {
        return Err("`name` is a PowerShell command, like Get-MgUser.".into());
    }
    if !find.is_empty() && !word_ok(find, "-") {
        return Err("`find` is one of its parameters, by name.".into());
    }
    let script = format!("$n = '{name}'; $p = '{}'\n{PS}", find.trim_start_matches('-'));
    let env = [("NO_COLOR", "1"), ("POWERSHELL_TELEMETRY_OPTOUT", "1"), ("POWERSHELL_UPDATECHECK", "Off")];
    let (out, err, ok) = crate::packages::command("pwsh", &["-NoProfile", "-NonInteractive", "-NoLogo", "-Command", &script], sandbox, None, 120, &env, false)
        .map_err(|e| if e.contains("isn't installed") { "PowerShell (pwsh) isn't installed here.".to_string() } else { e })?;
    let out = out.trim().to_string();
    if out.is_empty() {
        return Err(format!("pwsh said nothing{}", err.lines().next().map(|l| format!(": {l}")).unwrap_or_default()));
    }
    if !ok && out.starts_with("No command") {
        return Err(out);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_declaration_is_told_from_a_mention() {
        let h = "/* Copies n bytes. */\nextern void *memcpy (void *__restrict __dest, const void *__restrict __src,\n\t\t     size_t __n) __THROW;\n#define MAX_THINGS 4 \\\n  + 1\ntypedef struct thing {\n  int a;\n} thing_t;\nenum colour {\n  /** The red one. */\n  RED = 1,\n  GREEN,\n};\nstatic inline int f(void) { return memcpy (0, 0, 0) != 0; }\nstruct later;\nextern int\nlate_type (int);\n";
        let lines: Vec<&str> = h.lines().collect();
        assert_eq!(score(&lines, 1, "memcpy"), 8);
        assert_eq!(score(&lines, 13, "memcpy"), 0, "a call");
        assert_eq!(extract(&lines, 1, 8), "/* Copies n bytes. */\nextern void *memcpy (void *__restrict __dest, const void *__restrict __src,\n\t\t     size_t __n) __THROW;");
        assert_eq!(score(&lines, 3, "MAX_THINGS"), 10);
        assert!(extract(&lines, 3, 10).ends_with("+ 1"));
        assert_eq!(score(&lines, 5, "thing"), 9);
        assert_eq!(score(&lines, 7, "thing_t"), 9);
        assert!(extract(&lines, 7, 9).starts_with("typedef struct thing {"), "{}", extract(&lines, 7, 9));
        assert_eq!(score(&lines, 10, "RED"), 7);
        assert_eq!(extract(&lines, 10, 7), "  /** The red one. */\nenum colour { …\n  RED = 1,");
        assert_eq!(score(&lines, 14, "later"), 3);
        assert_eq!(score(&lines, 16, "late_type"), 8);
        assert_eq!(extract(&lines, 16, 8), "extern int\nlate_type (int);");
    }

    #[test]
    fn a_prefix_lists_one_line_each() {
        let h = "#define FUTEX2_SIZE_U8\t\t0x00 /* u8 */\n/* wake */\nextern long futex2_wake (void *uaddr,\n\t\tint nr);\nstruct futex2_thing {\n  int a;\n};\n";
        let lines: Vec<&str> = h.lines().collect();
        assert_eq!(one_line(&lines, 0, 10), "#define FUTEX2_SIZE_U8 0x00");
        assert_eq!(one_line(&lines, 2, 8), "extern long futex2_wake (void *uaddr, int nr);");
        assert_eq!(one_line(&lines, 4, 9), "struct futex2_thing {");
    }

    #[test]
    fn page_names_and_sections() {
        assert_eq!(split_name("printf(3)"), ("printf".into(), Some("3".into())));
        assert_eq!(split_name("printf.3p"), ("printf".into(), Some("3p".into())));
        assert_eq!(split_name("systemd.unit"), ("systemd.unit".into(), None));
        let page = "LS(1)        User Commands        LS(1)\n\nNAME\n     ls - list\n\nSYNOPSIS\n     ls [OPTION]...\n\nOPTIONS\n     -a, --all\n            do not ignore .\n\n     -r, --reverse\n            reverse order\n\nGNU coreutils 9.9      2025      LS(1)\n";
        let s = sections(page);
        assert_eq!(s.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["NAME", "SYNOPSIS", "OPTIONS"]);
        assert_eq!(s[2].1.len(), 5);
    }

    #[test]
    fn bad_names_go_nowhere() {
        let no = |_: &Path| true;
        for (kind, name) in [("man", "ls; rm -rf ~"), ("c", "a b"), ("ps", "Get-X'; Remove-Item")] {
            let (t, err) = run(&json!({"kind": kind, "name": name}), Path::new("/tmp"), None, &no);
            assert!(err, "{kind} {name}: {t}");
        }
        let (t, err) = run(&json!({"kind": "c", "name": "x", "path": "/home"}), Path::new("/tmp"), None, &|_: &Path| false);
        assert!(err && t.contains("sandbox"), "{t}");
    }
}
