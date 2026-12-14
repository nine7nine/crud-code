//! Previews of files the conversation names but can't show as text: a PDF or an Office document
//! Claude read, an SVG or a video it wrote, and whatever files Claude shows the user with
//! Crud-Code's `show_files` tool (any kind: a card for what has no preview). Pictures Crud-Code
//! decodes itself (PNG, JPEG, GIF, WebP) are read straight from the file; the rest come from the
//! desktop's own thumbnailers, the ones its file manager uses, so Crud-Code carries no renderers
//! for them.
//!
//! - Linux: the freedesktop thumbnail cache first (`$XDG_CACHE_HOME/thumbnails`, which GNOME's
//!   Files and KDE's Dolphin both fill), else the `.thumbnailer` for the file's type (from
//!   `$XDG_DATA_DIRS/thumbnailers`), run in a bubblewrap sandbox: no network, nothing of home but
//!   the file, nothing written but its result. What it makes goes into the cache, as the file
//!   manager would put it, so either finds it made.
//! - Elsewhere: none yet (macOS has QuickLook, Windows the shell's thumbnails, to come).
//!
//! A file with none gets a card instead: what it is, its name and size. A click opens the file in
//! its usual app.

use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;

use crate::pics::{AwayFile, Pic, Src};

/// The kinds previewed: extension, MIME type (as shared-mime-info names it), what it's called.
const KINDS: &[(&str, &str, &str)] = &[
    ("png", "image/png", "PNG image"),
    ("jpg", "image/jpeg", "JPEG image"),
    ("jpeg", "image/jpeg", "JPEG image"),
    ("gif", "image/gif", "GIF image"),
    ("webp", "image/webp", "WebP image"),
    ("pdf", "application/pdf", "PDF document"),
    ("epub", "application/epub+zip", "E-book"),
    ("djvu", "image/vnd.djvu", "DjVu document"),
    ("odt", "application/vnd.oasis.opendocument.text", "Document"),
    ("ods", "application/vnd.oasis.opendocument.spreadsheet", "Spreadsheet"),
    ("odp", "application/vnd.oasis.opendocument.presentation", "Presentation"),
    ("odg", "application/vnd.oasis.opendocument.graphics", "Drawing"),
    ("docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document", "Word document"),
    ("xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "Excel spreadsheet"),
    ("pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation", "PowerPoint presentation"),
    ("doc", "application/msword", "Word document"),
    ("xls", "application/vnd.ms-excel", "Excel spreadsheet"),
    ("ppt", "application/vnd.ms-powerpoint", "PowerPoint presentation"),
    ("rtf", "application/rtf", "Rich text document"),
    ("svg", "image/svg+xml", "SVG image"),
    ("svgz", "image/svg+xml-compressed", "SVG image"),
    ("bmp", "image/bmp", "BMP image"),
    ("tif", "image/tiff", "TIFF image"),
    ("tiff", "image/tiff", "TIFF image"),
    ("heic", "image/heif", "HEIF image"),
    ("heif", "image/heif", "HEIF image"),
    ("avif", "image/avif", "AVIF image"),
    ("jxl", "image/jxl", "JPEG XL image"),
    ("ico", "image/vnd.microsoft.icon", "Icon"),
    ("tga", "image/x-tga", "TGA image"),
    ("psd", "image/vnd.adobe.photoshop", "Photoshop image"),
    ("xcf", "image/x-xcf", "GIMP image"),
    ("kra", "application/x-krita", "Krita image"),
    ("ora", "image/openraster", "OpenRaster image"),
    ("mp4", "video/mp4", "Video"),
    ("m4v", "video/mp4", "Video"),
    ("mkv", "video/x-matroska", "Video"),
    ("webm", "video/webm", "Video"),
    ("mov", "video/quicktime", "Video"),
    ("avi", "video/x-msvideo", "Video"),
    ("ogv", "video/ogg", "Video"),
    ("mpg", "video/mpeg", "Video"),
    ("mpeg", "video/mpeg", "Video"),
    ("ttf", "font/ttf", "Font"),
    ("otf", "font/otf", "Font"),
    ("woff", "font/woff", "Font"),
    ("woff2", "font/woff2", "Font"),
    ("html", "text/html", "Web page"),
    ("htm", "text/html", "Web page"),
];

/// What `path` is, if it gets a preview: its MIME type and what it's called. A web page only
/// when Claude wrote it (one read is its source, shown already; one written is worth opening).
pub fn kind(path: &Path, wrote: bool) -> Option<(&'static str, &'static str)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let &(_, mime, name) = KINDS.iter().find(|k| k.0 == ext)?;
    (wrote || mime != "text/html").then_some((mime, name))
}

/// Crud-Code's tool that shows files to the user (as Claude Code names it).
pub const SHOW_TOOL: &str = "mcp__crud__show_files";

/// Most files one `show_files` shows.
pub const MOST_SHOWN: usize = 200;

/// The preview for a Read's or a Write's call (`tool`, its `input`): the file it was of, if it
/// gets one (pictures a Read returns come with it). (show_files: browse::open.)
pub fn pics_for(tool: &str, input: Option<&Value>) -> Vec<Pic> {
    let Some(input) = input else { return Vec::new() };
    match tool {
        "Read" | "Write" => input.get("file_path").and_then(Value::as_str).map(Path::new).filter(|p| p.is_absolute() && kind(p, tool == "Write").is_some()).map(pic).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// What a `show_files` call names (files and folders), in order, as they are on disk: absolute
/// paths or ~/…, their names in any case (browse::on_disk).
pub fn shown(input: &Value) -> Vec<std::path::PathBuf> {
    let paths = input.get("paths").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    paths.iter().filter_map(Value::as_str).filter_map(crate::browse::on_disk).take(MOST_SHOWN).collect()
}

/// A `show_files` call, said short: where the files are, and how many.
pub fn summary(input: &Value) -> String {
    let files = shown(input);
    if let [one] = files.as_slice()
        && one.is_dir()
    {
        return crate::config::tilde(one);
    }
    let dir = files.first().and_then(|p| p.parent()).filter(|d| files.iter().all(|f| f.parent() == Some(*d)));
    let folders = files.iter().filter(|p| p.is_dir()).count();
    let n = |k: usize, one: &str| format!("{k} {one}{}", if k == 1 { "" } else { "s" });
    let count = match folders {
        0 => n(files.len(), "file"),
        f => format!("{}, {}", n(files.len() - f, "file"), n(f, "folder")),
    };
    match dir {
        Some(d) => format!("{} · {count}", crate::config::tilde(d)),
        None => count,
    }
}

/// A file's preview, known by the file as it is (written again, it's another picture).
pub fn pic(path: &Path) -> Pic {
    let mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ("file", path, mtime).hash(&mut h);
    Pic { key: h.finish(), src: Src::Thumb(Arc::from(path)) }
}

/// A file's picture shown whole (in the picture page), if it's one Crud-Code decodes itself: the
/// file, not its preview.
pub fn whole(p: &Pic) -> Option<Pic> {
    // (Another computer's: the picture made there, whole.)
    if let Src::Away(a) = &p.src {
        kind(&a.path, true).filter(|k| own_picture(k.0))?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (p.key, "whole").hash(&mut h);
        return Some(Pic { key: h.finish(), src: Src::Away(Arc::new(AwayFile { whole: true, ..(**a).clone() })) });
    }
    let Src::Thumb(path) = &p.src else { return None };
    kind(path, true).filter(|k| own_picture(k.0))?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (p.key, "whole").hash(&mut h);
    Some(Pic { key: h.finish(), src: Src::File(path.clone()) })
}

/// A picture's file, read whole (not one too big to).
pub fn read_picture(path: &Path) -> Result<Vec<u8>, String> {
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if len > MOST_READ {
        return Err("it's too big to show".into());
    }
    std::fs::read(path).map_err(|e| e.to_string())
}

/// What a file's card says: what it is, and its size (or that it's gone).
pub fn card(path: &Path) -> (String, String) {
    let what = match kind(path, true) {
        Some(k) => k.1.to_string(),
        None => match path.extension().and_then(|e| e.to_str()).filter(|e| e.len() <= 8) {
            Some(e) => format!("{} file", e.to_uppercase()),
            None => "File".to_string(),
        },
    };
    let size = match std::fs::metadata(path) {
        Ok(m) => human_size(m.len()),
        Err(_) => "not there any more".into(),
    };
    (what, size)
}

/// Pictures Crud-Code decodes itself: read straight from the file.
fn own_picture(mime: &str) -> bool {
    matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp")
}

/// Bigger than this, a picture's file isn't read whole for its preview; up to this, it's its
/// own preview.
const MOST_READ: u64 = 64 << 20;
const SMALL_FILE: u64 = 128 << 10;

/// The small copy a camera keeps in a JPEG's Exif data (about 160 pixels across), if there's one:
/// read from the file's start, not the whole of it.
fn exif_thumbnail_of(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut head = Vec::with_capacity(70_000);
    std::fs::File::open(path).ok()?.take(70_000).read_to_end(&mut head).ok()?;
    exif_thumbnail(&head).map(<[u8]>::to_vec)
}

/// The Exif thumbnail in a JPEG's start: its APP1 segment, then the TIFF data's second IFD,
/// which says where the small JPEG is.
fn exif_thumbnail(jpeg: &[u8]) -> Option<&[u8]> {
    if !jpeg.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    loop {
        let (&ff, &marker) = (jpeg.get(i)?, jpeg.get(i + 1)?);
        // The picture's data, or its end: no Exif before it.
        if ff != 0xFF || marker == 0xDA || marker == 0xD9 {
            return None;
        }
        let len = u16::from_be_bytes([*jpeg.get(i + 2)?, *jpeg.get(i + 3)?]) as usize;
        let seg = jpeg.get(i + 4..i + 2 + len)?;
        if marker == 0xE1 && seg.starts_with(b"Exif\0\0") {
            return thumb_in_tiff(&seg[6..]);
        }
        i += 2 + len;
    }
}

fn thumb_in_tiff(t: &[u8]) -> Option<&[u8]> {
    let le = match t.get(0..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |o: usize| t.get(o..o + 2).map(|b| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
    let u32_at = |o: usize| t.get(o..o + 4).map(|b| if le { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) });
    let ifd0 = u32_at(4)? as usize;
    let n0 = u16_at(ifd0)? as usize;
    let ifd1 = u32_at(ifd0 + 2 + n0 * 12)? as usize;
    if ifd1 == 0 {
        return None;
    }
    let (mut at, mut len) = (None, None);
    for k in 0..u16_at(ifd1)? as usize {
        let e = ifd1 + 2 + k * 12;
        match u16_at(e)? {
            0x0201 => at = u32_at(e + 8),
            0x0202 => len = u32_at(e + 8),
            _ => {}
        }
    }
    let (at, len) = (at? as usize, len? as usize);
    t.get(at..at.checked_add(len)?).filter(|b| b.starts_with(&[0xFF, 0xD8]))
}

fn human_size(n: u64) -> String {
    match n {
        0..1_000 => format!("{n} bytes"),
        1_000..1_000_000 => format!("{:.0} kB", n as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", n as f64 / 1e6),
        _ => format!("{:.1} GB", n as f64 / 1e9),
    }
}

/// A preview of `path` about `px` pixels on its longer side (the image's bytes): from the
/// desktop's cache, else made by its thumbnailer. Err says why there's none.
pub fn thumbnail(path: &Path, px: u32) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|_| "it isn't there any more".to_string())?;
    if !meta.is_file() {
        return Err("it isn't a file".into());
    }
    // A picture Crud-Code decodes itself. A small file: itself, quicker than anything else.
    if kind(path, true).is_some_and(|k| own_picture(k.0)) {
        if meta.len() <= SMALL_FILE {
            return std::fs::read(path).map_err(|e| e.to_string());
        }
        // A small preview of a photo: the camera's own small copy in it, if it made one.
        if px <= 160
            && let Some(t) = exif_thumbnail_of(path)
        {
            return Ok(t);
        }
        if meta.len() > MOST_READ {
            return Err("it's too big to preview".into());
        }
        #[cfg(target_os = "linux")]
        if let Some(root) = crate::config::cache_dir().parent().map(|p| p.join("thumbnails")) {
            if let Some(b) = fdo::cached(&root, path, &meta, px) {
                return Ok(b);
            }
            // Shrunk once, and kept in the cache (the file manager's too): quick next time.
            let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
            return Ok(fdo::store_picture(&root, path, &meta, px, &bytes).unwrap_or(bytes));
        }
        return std::fs::read(path).map_err(|e| e.to_string());
    }
    #[cfg(target_os = "linux")]
    {
        let root = crate::config::cache_dir().parent().map(|p| p.join("thumbnails")).ok_or("no cache folder")?;
        fdo::thumbnail(&root, path, &meta, px)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (meta, px);
        Err("no previews on this system yet".into())
    }
}

/// The freedesktop way: a shared cache, and thumbnailers named by `.thumbnailer` files.
#[cfg(target_os = "linux")]
mod fdo {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// The cache's sizes: its folders, and the longest side of what's in each.
    const SIZES: [(&str, u32); 4] = [("normal", 128), ("large", 256), ("x-large", 512), ("xx-large", 1024)];

    /// A thumbnailer gets this long.
    const TIMEOUT: Duration = Duration::from_secs(20);

    /// A thumbnail of `path` already in the cache, at its size or bigger.
    pub fn cached(root: &Path, path: &Path, meta: &std::fs::Metadata, px: u32) -> Option<Vec<u8>> {
        use std::os::unix::fs::MetadataExt;
        let uri = uri(&std::fs::canonicalize(path).ok()?);
        let name = format!("{}.png", hex(&super::md5(uri.as_bytes())));
        let at = SIZES.iter().position(|s| s.1 >= px).unwrap_or(SIZES.len() - 1);
        SIZES[at..].iter().find_map(|(dir, _)| std::fs::read(root.join(dir).join(&name)).ok().filter(|b| valid(b, &uri, meta.mtime())))
    }

    pub fn thumbnail(root: &Path, path: &Path, meta: &std::fs::Metadata, px: u32) -> Result<Vec<u8>, String> {
        use std::os::unix::fs::MetadataExt;
        let path = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
        let uri = uri(&path);
        let mtime = meta.mtime();
        let name = format!("{}.png", hex(&super::md5(uri.as_bytes())));
        // The cache's size that's big enough, or failing that the biggest there is.
        let at = SIZES.iter().position(|s| s.1 >= px).unwrap_or(SIZES.len() - 1);
        let order = SIZES[at..].iter().chain(SIZES[..at].iter().rev());
        let mut smaller = None;
        for (i, (dir, _)) in order.enumerate() {
            if let Ok(b) = std::fs::read(root.join(dir).join(&name))
                && valid(&b, &uri, mtime)
            {
                if i < SIZES.len() - at {
                    return Ok(b);
                }
                smaller.get_or_insert(b);
            }
        }
        let (mime, _) = super::kind(&path, true).ok_or("no preview for this kind")?;
        match make(&path, &uri, mime, SIZES[at].1) {
            Ok(img) => Ok(store(root, SIZES[at].0, &name, &uri, mtime, meta.len(), mime, &img).unwrap_or(img)),
            Err(e) => smaller.ok_or(e),
        }
    }

    /// `file://` and the path, escaped as GLib (and so the cache's other users) escape it.
    pub fn uri(path: &Path) -> String {
        use std::os::unix::ffi::OsStrExt;
        let mut s = String::from("file://");
        for &b in path.as_os_str().as_bytes() {
            if b.is_ascii_alphanumeric() || b"!$&'()*+,-./:=@_~".contains(&b) {
                s.push(b as char);
            } else {
                s.push_str(&format!("%{b:02X}"));
            }
        }
        s
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// A cached thumbnail is for this file as it is now: its address, and when it was changed.
    pub fn valid(png: &[u8], uri: &str, mtime: i64) -> bool {
        let Ok(r) = png::Decoder::new(std::io::Cursor::new(png)).read_info() else { return false };
        let info = r.info();
        let text =
            |k: &str| info.uncompressed_latin1_text.iter().find(|t| t.keyword == k).map(|t| t.text.clone()).or_else(|| info.utf8_text.iter().find(|t| t.keyword == k).and_then(|t| t.get_text().ok()));
        text("Thumb::URI").as_deref() == Some(uri) && text("Thumb::MTime").and_then(|t| t.trim().parse::<i64>().ok()) == Some(mtime)
    }

    /// The thumbnailer for `mime`, as its `.thumbnailer` file says to run it.
    fn thumbnailer(mime: &str) -> Option<Vec<String>> {
        let want = canon(mime);
        installed().iter().find(|t| t.1.contains(&want)).map(|t| t.0.clone())
    }

    /// The thumbnailers that can run here (read once): how to run each, and the types it takes
    /// (as shared-mime-info names them). The user's own first, then the system's in
    /// `$XDG_DATA_DIRS` order.
    fn installed() -> &'static [(Vec<String>, Vec<String>)] {
        static T: std::sync::OnceLock<Vec<(Vec<String>, Vec<String>)>> = std::sync::OnceLock::new();
        T.get_or_init(|| {
            let home = crate::config::home();
            let data_home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".local/share"));
            let mut out = Vec::new();
            for dir in std::iter::once(data_home).chain(data_dirs().into_iter().map(PathBuf::from)) {
                let Ok(rd) = std::fs::read_dir(dir.join("thumbnailers")) else { continue };
                let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "thumbnailer")).collect();
                files.sort();
                for f in files {
                    let Ok(t) = std::fs::read_to_string(&f) else { continue };
                    let (mut exec, mut try_exec, mut types, mut entry) = (None, None, Vec::new(), false);
                    for l in t.lines().map(str::trim) {
                        if l.starts_with('[') {
                            entry = l == "[Thumbnailer Entry]";
                        } else if entry && let Some((k, v)) = l.split_once('=') {
                            match k.trim() {
                                "Exec" => exec = Some(v.trim().to_string()),
                                "TryExec" => try_exec = Some(v.trim().to_string()),
                                "MimeType" => types = v.split(';').map(str::trim).filter(|s| !s.is_empty()).map(canon).collect(),
                                _ => {}
                            }
                        }
                    }
                    let Some(exec) = exec else { continue };
                    let argv: Vec<String> = exec.split_whitespace().map(|a| a.trim_matches('"').to_string()).collect();
                    let runs = |p: &str| if p.starts_with('/') { Path::new(p).is_file() } else { crate::platform::which(p).is_some() };
                    if argv.first().is_some_and(|p| runs(p)) && try_exec.as_deref().is_none_or(runs) {
                        out.push((argv, types));
                    }
                }
            }
            out
        })
    }

    fn data_dirs() -> Vec<String> {
        let dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        dirs.split(':').filter(|d| d.starts_with('/')).map(String::from).collect()
    }

    /// The name shared-mime-info gives a type (an alias's, the type it stands for).
    fn canon(m: &str) -> String {
        static A: std::sync::OnceLock<std::collections::HashMap<String, String>> = std::sync::OnceLock::new();
        let aliases = A.get_or_init(|| {
            data_dirs()
                .iter()
                .filter_map(|d| std::fs::read_to_string(Path::new(d).join("mime/aliases")).ok())
                .flat_map(|t| t.lines().filter_map(|l| l.split_once(' ').map(|(a, b)| (a.to_string(), b.trim().to_string()))).collect::<Vec<_>>())
                .collect()
        });
        aliases.get(m).cloned().unwrap_or_else(|| m.to_string())
    }

    /// Run the thumbnailer for `path` in a sandbox; what it made.
    fn make(path: &Path, uri: &str, mime: &str, size: u32) -> Result<Vec<u8>, String> {
        let argv = thumbnailer(mime).ok_or("no thumbnailer for it here")?;
        let bwrap = crate::platform::which("bwrap").ok_or("previews are made in a sandbox, and bubblewrap (bwrap) isn't installed")?;
        let dir = work_dir()?;
        let out = dir.join("out.png");
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let mut args: Vec<String> = [
            "--die-with-parent",
            "--unshare-all",
            "--new-session",
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind-try",
            "/etc",
            "/etc",
            "--ro-bind-try",
            "/var/cache/fontconfig",
            "/var/cache/fontconfig",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
        ]
        .map(String::from)
        .to_vec();
        // The old top-level folders: where they're links into /usr, the same links.
        for d in ["/bin", "/sbin", "/lib", "/lib64", "/lib32"] {
            match std::fs::read_link(d) {
                Ok(to) => args.extend(["--symlink".into(), s(&to), d.into()]),
                Err(_) if Path::new(d).is_dir() => args.extend(["--ro-bind".into(), d.into(), d.into()]),
                Err(_) => {}
            }
        }
        args.extend(["--ro-bind".into(), s(path), s(path), "--bind".into(), s(&dir), s(&dir), "--chdir".into(), "/".into()]);
        for (k, v) in [("PATH", "/usr/local/bin:/usr/bin:/bin"), ("HOME", "/tmp"), ("LANG", "C.UTF-8"), ("GIO_USE_VFS", "local")] {
            args.extend(["--setenv".into(), k.into(), v.into()]);
        }
        args.push("--".into());
        for a in &argv {
            let mut o = String::new();
            let mut it = a.chars();
            while let Some(c) = it.next() {
                if c != '%' {
                    o.push(c);
                    continue;
                }
                match it.next() {
                    Some('i') => o.push_str(&s(path)),
                    Some('u') => o.push_str(uri),
                    Some('o') => o.push_str(&s(&out)),
                    Some('s') => o.push_str(&size.to_string()),
                    Some('%') => o.push('%'),
                    _ => {}
                }
            }
            args.push(o);
        }
        let mut cmd = Command::new(bwrap);
        cmd.args(&args).env_clear().stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        crate::platform::die_with_parent(&mut cmd);
        let made = (|| {
            let mut child = cmd.spawn().map_err(|e| format!("couldn't start its thumbnailer ({e})"))?;
            let t0 = Instant::now();
            loop {
                match child.try_wait() {
                    Ok(Some(st)) if st.success() => break,
                    Ok(Some(_)) => return Err("its thumbnailer couldn't make one".to_string()),
                    Ok(None) if t0.elapsed() < TIMEOUT => std::thread::sleep(Duration::from_millis(25)),
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err("its thumbnailer took too long".to_string());
                    }
                }
            }
            std::fs::read(&out).map_err(|_| "its thumbnailer made nothing".to_string())
        })();
        let _ = std::fs::remove_dir_all(&dir);
        made
    }

    /// A private folder for one thumbnailer's result.
    fn work_dir() -> Result<PathBuf, String> {
        use std::os::unix::fs::DirBuilderExt;
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let base = if cfg!(test) { std::env::temp_dir().join("crud-code-test-thumbnailing") } else { crate::config::cache_dir().join("thumbnailing") };
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&base).map_err(|e| e.to_string())?;
        let dir = base.join(format!("{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| e.to_string())?;
        Ok(dir)
    }

    /// Put what a thumbnailer made into the cache, as the spec has it: a PNG saying which file
    /// it's of and when that was changed, written whole (then renamed), readable only by its
    /// owner. What was stored, or None if it couldn't be.
    #[allow(clippy::too_many_arguments)]
    fn store(root: &Path, size: &str, name: &str, uri: &str, mtime: i64, len: u64, mime: &str, img: &[u8]) -> Option<Vec<u8>> {
        store_rgba(root, size, name, uri, mtime, len, mime, &crate::pics::decode(img, (4096, 4096)).ok()?)
    }

    /// A picture's file, shrunk to the cache's size for `px` and kept there: the cached PNG.
    pub fn store_picture(root: &Path, path: &Path, meta: &std::fs::Metadata, px: u32, bytes: &[u8]) -> Option<Vec<u8>> {
        use std::os::unix::fs::MetadataExt;
        let path = std::fs::canonicalize(path).ok()?;
        let uri = uri(&path);
        let name = format!("{}.png", hex(&super::md5(uri.as_bytes())));
        let (dir, side) = SIZES[SIZES.iter().position(|s| s.1 >= px).unwrap_or(SIZES.len() - 1)];
        let d = crate::pics::decode(bytes, (side, side)).ok()?;
        store_rgba(root, dir, &name, &uri, meta.mtime(), meta.len(), super::kind(&path, true)?.0, &d)
    }

    #[allow(clippy::too_many_arguments)]
    fn store_rgba(root: &Path, size: &str, name: &str, uri: &str, mtime: i64, len: u64, mime: &str, d: &crate::pics::Decoded) -> Option<Vec<u8>> {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let mut png = Vec::new();
        {
            let mut e = png::Encoder::new(&mut png, d.w, d.h);
            e.set_color(png::ColorType::Rgba);
            e.set_depth(png::BitDepth::Eight);
            for (k, v) in
                [("Thumb::URI", uri.to_string()), ("Thumb::MTime", mtime.to_string()), ("Thumb::Size", len.to_string()), ("Thumb::Mimetype", mime.to_string()), ("Software", "Crud-Code".to_string())]
            {
                e.add_text_chunk(k.to_string(), v).ok()?;
            }
            let mut w = e.write_header().ok()?;
            w.write_image_data(&d.px).ok()?;
        }
        let dir = root.join(size);
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).ok()?;
        let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
        let wrote = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).and_then(|mut f| f.write_all(&png));
        if wrote.is_err() || std::fs::rename(&tmp, dir.join(name)).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        Some(png)
    }

    #[cfg(test)]
    pub fn store_for_test(root: &Path, name: &str, uri: &str, mtime: i64, img: &[u8]) -> Option<Vec<u8>> {
        store(root, "large", name, uri, mtime, 1, "image/png", img)
    }

    #[cfg(test)]
    pub fn thumbnailer_for_test(mime: &str) -> Option<Vec<String>> {
        thumbnailer(mime)
    }
}

/// MD5 (RFC 1321): the cache names thumbnails by it.
fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: [u32; 64] = std::array::from_fn(|i| ((i as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_le_bytes());
    let (mut a0, mut b0, mut c0, mut d0) = (0x6745_2301u32, 0xefcd_ab89u32, 0x98ba_dcfeu32, 0x1032_5476u32);
    for chunk in msg.as_chunks::<64>().0 {
        let m: [u32; 16] = std::array::from_fn(|i| u32::from_le_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]));
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (i, w) in [a0, b0, c0, d0].iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_is_md5() {
        let hex = |b: [u8; 16]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(hex(md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(hex(md5(b"message digest")), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(hex(md5(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890")), "57edf4a22be3c955ac49da2e2107b67a");
    }

    #[test]
    fn a_cameras_own_small_copy_is_found_in_its_jpeg() {
        let small: &[u8] = &[0xFF, 0xD8, 1, 2, 3, 0xFF, 0xD9];
        // TIFF, little-endian: IFD0 with no entries, then IFD1 saying where the small copy is.
        let mut tiff = b"II*\0".to_vec();
        tiff.extend(8u32.to_le_bytes());
        tiff.extend(0u16.to_le_bytes());
        tiff.extend(14u32.to_le_bytes());
        tiff.extend(2u16.to_le_bytes());
        let at = 14 + 2 + 2 * 12 + 4;
        for (tag, v) in [(0x0201u16, at as u32), (0x0202, small.len() as u32)] {
            tiff.extend(tag.to_le_bytes());
            tiff.extend(4u16.to_le_bytes());
            tiff.extend(1u32.to_le_bytes());
            tiff.extend(v.to_le_bytes());
        }
        tiff.extend(0u32.to_le_bytes());
        tiff.extend(small);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(&tiff);
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend(((app1.len() + 2) as u16).to_be_bytes());
        jpeg.extend(&app1);
        jpeg.extend([0xFF, 0xDA, 0, 2]);
        assert_eq!(exif_thumbnail(&jpeg), Some(small));
        // None: no Exif, or not a JPEG.
        assert_eq!(exif_thumbnail(&[0xFF, 0xD8, 0xFF, 0xDA, 0, 2]), None);
        assert_eq!(exif_thumbnail(b"GIF89a"), None);
    }

    #[test]
    fn what_gets_a_preview() {
        assert_eq!(kind(Path::new("/w/Report.PDF"), false).map(|k| k.1), Some("PDF document"));
        assert!(kind(Path::new("/w/notes.md"), true).is_none());
        // A web page: only one Claude wrote.
        assert!(kind(Path::new("/w/index.html"), false).is_none());
        assert!(kind(Path::new("/w/index.html"), true).is_some());
        let input = serde_json::json!({"file_path": "/w/a.svg"});
        assert!(matches!(pics_for("Write", Some(&input)).as_slice(), [p] if matches!(p.src, Src::Thumb(_))));
        assert!(pics_for("Edit", Some(&input)).is_empty());
        assert!(pics_for("Read", Some(&serde_json::json!({"file_path": "a.svg"}))).is_empty(), "not an absolute path");
        // Shown: any kind of file, and folders; not relative paths.
        let show = serde_json::json!({"paths": ["/w/d/a.zip", "/w/d/b.pdf", "rel.png"]});
        let (b, files) = crate::browse::open(&show);
        assert_eq!((files.len(), b.folders.len(), b.dir.as_deref()), (2, 0, Some(Path::new("/w/d"))));
        assert_eq!(summary(&show), "/w/d · 2 files");
        let show = serde_json::json!({"paths": ["/w/d/a.zip", "/"]});
        let (b, files) = crate::browse::open(&show);
        assert_eq!((files.len(), b.folders.len(), b.dir), (1, 1, None));
        assert_eq!(summary(&show), "1 file, 1 folder");
        assert_eq!(summary(&serde_json::json!({"paths": ["/usr"]})), "/usr");
        assert_eq!(card(Path::new("/w/d/a.zip")).0, "ZIP file");
        assert_eq!(human_size(1_234_567), "1.2 MB");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_cache_is_shared_and_kept_to_the_file_as_it_is() {
        // As GLib escapes it (so GNOME's Files and KDE's Dolphin name it alike).
        assert_eq!(fdo::uri(Path::new("/home/a b/Ünï+(1).pdf")), "file:///home/a%20b/%C3%9Cn%C3%AF+(1).pdf");
        let dir = std::env::temp_dir().join(format!("crud-thumbs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("doc.pdf");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&file, b"%PDF").unwrap();
        let meta = std::fs::metadata(&file).unwrap();
        use std::os::unix::fs::MetadataExt;
        let uri = fdo::uri(&std::fs::canonicalize(&file).unwrap());
        let name = format!("{}.png", md5(uri.as_bytes()).iter().map(|x| format!("{x:02x}")).collect::<String>());
        // A 2×1 picture, stored as a thumbnailer's result would be.
        let mut img = Vec::new();
        {
            let mut e = png::Encoder::new(&mut img, 2, 1);
            e.set_color(png::ColorType::Rgba);
            e.write_header().unwrap().write_image_data(&[255, 0, 0, 255, 0, 0, 255, 255]).unwrap();
        }
        let root = dir.join("thumbnails");
        let stored = fdo::store_for_test(&root, &name, &uri, meta.mtime(), &img).unwrap();
        assert!(fdo::valid(&stored, &uri, meta.mtime()));
        assert!(!fdo::valid(&stored, &uri, meta.mtime() + 1), "the file changed since");
        assert!(!fdo::valid(&img, &uri, meta.mtime()), "not saying which file it's of");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(root.join("large").join(&name)).unwrap().permissions().mode() & 0o777, 0o600);
        // Found there, at its size or bigger.
        assert_eq!(fdo::thumbnail(&root, &file, &meta, 200).unwrap(), stored);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Files named in CRUD_THUMB_FILES (":"-separated), each through its thumbnailer.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn the_desktops_thumbnailers_make_previews_of_these() {
        let dir = std::env::temp_dir().join(format!("crud-thumbmany-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in std::env::var("CRUD_THUMB_FILES").unwrap_or_default().split(':').filter(|f| !f.is_empty()) {
            let f = Path::new(f);
            let mime = kind(f, true).map(|k| k.0).unwrap_or("?");
            let Ok(meta) = std::fs::metadata(f) else {
                println!("{}: not there", f.display());
                continue;
            };
            let t0 = std::time::Instant::now();
            let got = fdo::thumbnail(&dir.join("cache"), f, &meta, 256);
            let what = got.and_then(|b| crate::pics::decode(&b, (1024, 1024))).map(|d| (d.w, d.h));
            println!("{mime:70} {:?} in {:?} via {:?}", what, t0.elapsed(), fdo::thumbnailer_for_test(mime).map(|a| a[0].clone()));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A photo's preview, made and then found in the cache (CRUD_PHOTO: a big JPEG).
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn a_photos_preview_is_made_once_then_found() {
        let Some(f) = std::env::var_os("CRUD_PHOTO").map(std::path::PathBuf::from) else { return };
        let root = std::env::temp_dir().join(format!("crud-photo-{}", std::process::id()));
        let meta = std::fs::metadata(&f).unwrap();
        let bytes = std::fs::read(&f).unwrap();
        let t0 = std::time::Instant::now();
        let d = crate::pics::decode(&bytes, (60, 60)).unwrap();
        println!("decoded and shrunk to {}x{}: {:?}", d.w, d.h, t0.elapsed());
        let t0 = std::time::Instant::now();
        let png = fdo::store_picture(&root, &f, &meta, 60, &bytes).unwrap();
        println!("made and kept ({} bytes): {:?}", png.len(), t0.elapsed());
        let t0 = std::time::Instant::now();
        let again = fdo::cached(&root, &f, &meta, 60).unwrap();
        let d = crate::pics::decode(&again, (60, 60)).unwrap();
        println!("found in the cache and decoded ({}x{}): {:?}", d.w, d.h, t0.elapsed());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The desktop's thumbnailers, in their sandbox (on a computer that has them).
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn the_desktops_thumbnailers_make_previews() {
        let dir = std::env::temp_dir().join(format!("crud-thumbmake-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let svg = dir.join("shape.svg");
        std::fs::write(&svg, r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><rect width="200" height="100" fill="#3a7"/></svg>"##).unwrap();
        println!("svg thumbnailer: {:?}", fdo::thumbnailer_for_test("image/svg+xml"));
        let meta = std::fs::metadata(&svg).unwrap();
        let got = fdo::thumbnail(&dir.join("cache"), &svg, &meta, 256);
        let d = crate::pics::decode(&got.expect("made"), (512, 512)).unwrap();
        assert_eq!((d.w, d.h), (256, 128));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
