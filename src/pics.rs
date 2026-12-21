//! Pictures in the conversation: what a tool read or a screenshot returned, and what was attached
//! to a prompt. The conversation keeps a band of rows for a block's pictures (so laying it out
//! never waits on one) and they're drawn over those rows, small; a click shows one whole.
//!
//! A block holds where its pictures are, not their pixels. A transcript's stay in the transcript
//! (a long one holds hundreds of megabytes of them) and are read from it when one comes into
//! view. Those that come from the engine or are sent from here wait on disk, in a folder of this
//! run's that goes when it ends (small ones stay in memory). Decoding and shrinking happen on
//! worker threads; the window uploads what they made and draws it, and lets go of what isn't
//! drawn for a while.
//!
//! PNG, JPEG, GIF (its first frame) and WebP: what Claude itself takes.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};

use std::time::{Duration, Instant};

use crate::desk::{self, Btn, Desk, Rect};
use crate::engine::Waker;
use crate::keys::{Key, Mods};
use crate::render::Renderer;
use crate::session::Block;
use crate::ui::{Mouse, Pointer};

/// Rows of the conversation a block's pictures take.
pub const ROWS: u8 = 9;

/// Where a picture is.
#[derive(Clone)]
pub enum Src {
    /// Its file's bytes (a tool's result as it came, a prompt sent from this tab), small.
    Bytes(Arc<[u8]>),
    /// The same, waiting in this run's folder (`spill_dir`).
    File(Arc<Path>),
    /// The `n`th picture on the transcript line at byte `at` of `path`.
    InFile { path: Arc<Path>, at: u64, n: u32 },
    /// A preview of this file (thumbs.rs): a PDF read, an SVG written.
    Thumb(Arc<Path>),
    /// The same of a file on another computer, made there.
    Away(Arc<AwayFile>),
}

/// A folder's listing from another computer: the folder, its folders and its files.
pub type Listing = (PathBuf, Vec<Arc<Path>>, Vec<Pic>);

/// Files on another computer (a tab running there): its host lists its folders and makes their
/// previews, asked for as they're wanted.
pub struct Away {
    ask: crate::place::Ask,
    wake: Waker,
    /// A folder's listing that's come, for its browser to show.
    arrived: Mutex<Option<Listing>>,
}

impl std::fmt::Debug for Away {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Away")
    }
}

/// A file there: what it is and how big, as that computer said; `whole`: the picture itself, not
/// its preview.
#[derive(Clone)]
pub struct AwayFile {
    pub path: Arc<Path>,
    pub what: String,
    pub size: String,
    pub whole: bool,
    pub away: Arc<Away>,
}

impl Away {
    /// `ask`: a question to that computer's host, and its answer.
    pub fn new(ask: crate::place::Ask, wake: Waker) -> Arc<Away> {
        Arc::new(Away { ask, wake, arrived: Mutex::new(None) })
    }

    /// Files as its host lists them (`[path, what, size]` each).
    pub fn files(self: &Arc<Self>, v: &serde_json::Value) -> Vec<Pic> {
        let s = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| {
                let path = f[0].as_str()?;
                let mut h = std::collections::hash_map::DefaultHasher::new();
                ("away", path, f[2].as_str()).hash(&mut h);
                Some(Pic { key: h.finish(), src: Src::Away(Arc::new(AwayFile { path: Arc::from(Path::new(path)), what: s(&f[1]), size: s(&f[2]), whole: false, away: self.clone() })) })
            })
            .collect()
    }

    /// A file's preview `px` big (0: the picture itself), made there.
    pub fn picture(&self, path: &Path, px: u32) -> Result<Vec<u8>, String> {
        let v = (self.ask)(serde_json::json!({"op": "picture", "path": path, "px": px}))?;
        v["data"].as_str().and_then(|d| from_base64(d.as_bytes())).ok_or_else(|| "it didn't come".to_string())
    }

    /// Go to folder `dir` there: its listing shows once it's come.
    pub fn list(self: &Arc<Self>, dir: &Path) {
        let (me, dir) = (self.clone(), dir.to_path_buf());
        std::thread::spawn(move || {
            let Ok(v) = (me.ask)(serde_json::json!({"op": "files", "path": dir})) else { return };
            let folders = v["folders"].as_array().into_iter().flatten().filter_map(serde_json::Value::as_str).map(|p| Arc::from(Path::new(p))).collect();
            let files = me.files(&v["files"]);
            *me.arrived.lock().unwrap_or_else(|p| p.into_inner()) = Some((dir, folders, files));
            (me.wake)();
        });
    }

    /// A folder's listing, if one has come since.
    pub fn take(&self) -> Option<Listing> {
        self.arrived.lock().unwrap_or_else(|p| p.into_inner()).take()
    }
}

/// The answers `Away`'s questions get, from this computer's files (a host answers its windows on
/// other computers with these). None: not one of them.
pub fn serve(v: &serde_json::Value) -> Option<serde_json::Value> {
    use serde_json::json;
    Some(match v["op"].as_str()? {
        // A file's preview `px` big (0: a picture itself).
        "picture" => {
            let (path, px) = (PathBuf::from(v["path"].as_str().unwrap_or("")), v["px"].as_u64().unwrap_or(0) as u32);
            let got = if px > 0 {
                crate::thumbs::thumbnail(&path, px)
            } else if crate::thumbs::whole(&crate::thumbs::pic(&path)).is_some() {
                crate::thumbs::read_picture(&path)
            } else {
                Err("it isn't a picture".into())
            };
            match got {
                Ok(b) => json!({"ev": "picture", "data": crate::ui::base64_of(&b)}),
                Err(e) => json!({"ev": "error", "error": e}),
            }
        }
        // A folder's folders and files (a file browser going into it), each file `[path, what, size]`.
        "files" => {
            let (folders, files) = crate::browse::list(&crate::config::expand(v["path"].as_str().unwrap_or("")));
            let files: Vec<serde_json::Value> = files
                .iter()
                .filter_map(|p| match &p.src {
                    Src::Thumb(path) => {
                        let (what, size) = crate::thumbs::card(path);
                        Some(json!([path.to_string_lossy(), what, size]))
                    }
                    _ => None,
                })
                .collect();
            json!({"ev": "files", "folders": folders.iter().map(|f| f.to_string_lossy()).collect::<Vec<_>>(), "files": files})
        }
        _ => return None,
    })
}

/// A picture, and what it's known by (the same picture read twice is known the same).
#[derive(Clone)]
pub struct Pic {
    pub key: u64,
    pub src: Src,
}

impl Pic {
    /// Another computer's file.
    pub fn away(f: AwayFile) -> Pic {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        ("away", &f.path, &f.size).hash(&mut h);
        Pic { key: h.finish(), src: Src::Away(Arc::new(f)) }
    }
}

impl std::fmt::Debug for Pic {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match &self.src {
            Src::Bytes(b) => write!(f, "Pic({} bytes)", b.len()),
            Src::File(p) => write!(f, "Pic({})", p.display()),
            Src::InFile { at, n, .. } => write!(f, "Pic(line at {at}, #{n})"),
            Src::Thumb(p) => write!(f, "Pic(preview of {})", p.display()),
            Src::Away(a) => write!(f, "Pic(preview of {}, there)", a.path.display()),
        }
    }
}

static NEXT: AtomicU64 = AtomicU64::new(1);

impl Pic {
    pub fn bytes(b: Vec<u8>) -> Pic {
        // Its own number (high bit set: never a transcript picture's).
        let key = NEXT.fetch_add(1, Ordering::Relaxed) | 1 << 63;
        let spilled = (b.len() >= SPILL_FROM).then(spill_dir).flatten().and_then(|d| {
            let path = d.join(format!("{key:016x}"));
            std::fs::write(&path, &b).ok().map(|_| path)
        });
        let src = match spilled {
            Some(path) => Src::File(path.into()),
            None => Src::Bytes(b.into()),
        };
        Pic { key, src }
    }

    /// From base64 (as the engine and the API carry pictures).
    pub fn base64(s: &str) -> Option<Pic> {
        from_base64(s.as_bytes()).filter(|b| !b.is_empty()).map(Pic::bytes)
    }

    pub fn in_file(path: Arc<Path>, at: u64, n: u32) -> Pic {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&*path, at, n).hash(&mut h);
        Pic { key: h.finish() & !(1 << 63), src: Src::InFile { path, at, n } }
    }
}

/// Pictures this big that come in while Crud-Code runs wait on disk, not in memory (a long session
/// takes hundreds of screenshots).
const SPILL_FROM: usize = 64 << 10;

static SPILL: OnceLock<Option<PathBuf>> = OnceLock::new();

/// This run's folder for pictures waiting on disk (only you can open it), made when first
/// needed; folders left by runs that ended without tidying up are deleted then.
fn spill_dir() -> Option<&'static Path> {
    SPILL
        .get_or_init(|| {
            let base = if cfg!(test) { std::env::temp_dir().join("crud-code-test-pictures") } else { crate::config::cache_dir().join("pictures") };
            std::fs::create_dir_all(&base).ok()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).ok()?;
            }
            for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
                if let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok())
                    && pid != std::process::id()
                    && !crate::scratch::alive(pid)
                {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
            let d = base.join(std::process::id().to_string());
            std::fs::create_dir_all(&d).ok()?;
            Some(d)
        })
        .as_deref()
}

/// Delete this run's pictures (it's ending).
pub fn forget_spilled() {
    if let Some(Some(d)) = SPILL.get() {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Standard or URL-safe base64; whitespace is skipped, decoding stops at padding.
pub fn from_base64(s: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in s {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------------- decoding ---

/// A picture made ready to draw: premultiplied RGBA, `w`×`h`; `full` is the picture's own size.
pub struct Decoded {
    pub w: u32,
    pub h: u32,
    pub full: (u32, u32),
    pub px: Vec<u8>,
}

/// Bigger than this isn't decoded (a picture that would take gigabytes is a mistake or a trap).
const MOST_SIDE: u32 = 20_000;
const MOST_PIXELS: u64 = 100_000_000;
/// What a decoder may allocate.
const MOST_BYTES: usize = 512 << 20;

fn size_ok(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err("an empty picture".into());
    }
    if w > MOST_SIDE || h > MOST_SIDE || w as u64 * h as u64 > MOST_PIXELS {
        return Err(format!("too big to show ({w}×{h})"));
    }
    Ok(())
}

/// (w, h) fitted into `max`, its shape kept, never made bigger.
pub fn fit(w: u32, h: u32, max: (u32, u32)) -> (u32, u32) {
    let s = (max.0 as f64 / w.max(1) as f64).min(max.1 as f64 / h.max(1) as f64).min(1.0);
    (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1))
}

/// The picture in `bytes`, fitted into `max`.
pub fn decode(bytes: &[u8], max: (u32, u32)) -> Result<Decoded, String> {
    let (w, h, px) = rgba(bytes)?;
    let (tw, th) = fit(w, h, max);
    Ok(Decoded { w: tw, h: th, full: (w, h), px: shrink(w as usize, h as usize, &px, tw as usize, th as usize) })
}

/// Straight RGBA, by what the bytes say they are.
fn rgba(b: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    match b {
        [0x89, b'P', b'N', b'G', ..] => png_rgba(b),
        [0xff, 0xd8, 0xff, ..] => jpeg_rgba(b),
        [b'G', b'I', b'F', b'8', ..] => gif_rgba(b),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => webp_rgba(b),
        _ => Err("not a picture Crud-Code can show".into()),
    }
}

fn to_rgba(buf: &[u8], n: usize, f: impl Fn(&[u8]) -> [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.len() / n * 4);
    for p in buf.chunks_exact(n) {
        out.extend_from_slice(&f(p));
    }
    out
}

pub(crate) fn png_rgba(b: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut d = png::Decoder::new_with_limits(std::io::Cursor::new(b), png::Limits { bytes: MOST_BYTES });
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = d.read_info().map_err(|e| e.to_string())?;
    let (w, h) = (r.info().width, r.info().height);
    size_ok(w, h)?;
    let mut buf = vec![0; r.output_buffer_size()];
    let f = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    buf.truncate(f.buffer_size());
    let px = match f.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => to_rgba(&buf, 3, |p| [p[0], p[1], p[2], 255]),
        png::ColorType::GrayscaleAlpha => to_rgba(&buf, 2, |p| [p[0], p[0], p[0], p[1]]),
        png::ColorType::Grayscale => to_rgba(&buf, 1, |p| [p[0], p[0], p[0], 255]),
        png::ColorType::Indexed => return Err("a PNG with a palette it didn't expand".into()),
    };
    Ok((f.width, f.height, px))
}

fn jpeg_rgba(b: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    let o = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA).set_max_width(MOST_SIDE as usize).set_max_height(MOST_SIDE as usize);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(b), o);
    d.decode_headers().map_err(|e| format!("{e:?}"))?;
    let i = d.info().ok_or("no JPEG header")?;
    let (w, h) = (i.width as u32, i.height as u32);
    size_ok(w, h)?;
    let px = d.decode().map_err(|e| format!("{e:?}"))?;
    if px.len() != (w * h * 4) as usize {
        return Err("a JPEG that decoded to the wrong size".into());
    }
    Ok((w, h, px))
}

fn gif_rgba(b: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut o = gif::DecodeOptions::new();
    o.set_color_output(gif::ColorOutput::RGBA);
    o.set_memory_limit(gif::MemoryLimit::Bytes(std::num::NonZeroU64::new(MOST_BYTES as u64).unwrap_or(std::num::NonZeroU64::MIN)));
    let mut d = o.read_info(std::io::Cursor::new(b)).map_err(|e| e.to_string())?;
    let (w, h) = (d.width() as u32, d.height() as u32);
    size_ok(w, h)?;
    let f = d.read_next_frame().map_err(|e| e.to_string())?.ok_or("a GIF with no frames")?;
    // The first frame, where it goes on the GIF's canvas.
    let mut px = vec![0u8; (w * h * 4) as usize];
    let (fl, ft, fw, fh) = (f.left as usize, f.top as usize, f.width as usize, f.height as usize);
    let cols = fw.min((w as usize).saturating_sub(fl));
    for y in 0..fh.min((h as usize).saturating_sub(ft)) {
        let src = &f.buffer[y * fw * 4..][..cols * 4];
        px[((ft + y) * w as usize + fl) * 4..][..cols * 4].copy_from_slice(src);
    }
    Ok((w, h, px))
}

fn webp_rgba(b: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut d = image_webp::WebPDecoder::new(std::io::Cursor::new(b)).map_err(|e| e.to_string())?;
    d.set_memory_limit(MOST_BYTES);
    let (w, h) = d.dimensions();
    size_ok(w, h)?;
    let mut buf = vec![0; d.output_buffer_size().ok_or("too big to show")?];
    d.read_image(&mut buf).map_err(|e| e.to_string())?;
    let px = if d.has_alpha() { buf } else { to_rgba(&buf, 3, |p| [p[0], p[1], p[2], 255]) };
    Ok((w, h, px))
}

/// Straight RGBA `w`×`h` → premultiplied `tw`×`th` (each pixel the average of what it covers).
pub(crate) fn shrink(w: usize, h: usize, px: &[u8], tw: usize, th: usize) -> Vec<u8> {
    let mut out = vec![0u8; tw * th * 4];
    let spans: Vec<(usize, usize)> = (0..tw)
        .map(|x| {
            let a = x * w / tw;
            (a, ((x + 1) * w / tw).max(a + 1))
        })
        .collect();
    // Colour sums weighted by alpha (premultiplied ×255), and alpha's.
    let mut acc = vec![0u64; tw * 4];
    for ty in 0..th {
        let y0 = ty * h / th;
        let y1 = ((ty + 1) * h / th).max(y0 + 1);
        acc.fill(0);
        for row in px[y0 * w * 4..y1 * w * 4].chunks_exact(w * 4) {
            for (s, &(x0, x1)) in acc.as_chunks_mut::<4>().0.iter_mut().zip(&spans) {
                let (mut r, mut g, mut b, mut a) = (0u32, 0u32, 0u32, 0u32);
                for p in row[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                    let al = p[3] as u32;
                    r += p[0] as u32 * al;
                    g += p[1] as u32 * al;
                    b += p[2] as u32 * al;
                    a += al;
                }
                s[0] += r as u64;
                s[1] += g as u64;
                s[2] += b as u64;
                s[3] += a as u64;
            }
        }
        let o = &mut out[ty * tw * 4..(ty + 1) * tw * 4];
        for ((d, s), &(x0, x1)) in o.as_chunks_mut::<4>().0.iter_mut().zip(acc.as_chunks::<4>().0).zip(&spans) {
            let n = ((x1 - x0) * (y1 - y0)) as u64;
            for c in 0..3 {
                d[c] = ((s[c] + n * 255 / 2) / (n * 255)).min(255) as u8;
            }
            d[3] = ((s[3] + n / 2) / n).min(255) as u8;
        }
    }
    out
}

// ------------------------------------------------------------------------------- the workers ---

struct Want {
    key: u64,
    src: Src,
    max: (u32, u32),
}

struct Done {
    key: u64,
    max: (u32, u32),
    out: Result<Decoded, String>,
}

/// What `Pics::get` has for a picture.
pub enum Look {
    /// Being read: ask again when woken.
    Wait,
    Here(Decoded),
    Failed(String),
}

type Queue = Arc<(Mutex<Vec<Want>>, Condvar)>;

/// Pictures being read and decoded, for the window. Newest asked first (what's on screen now);
/// what waits too long is dropped, and asked for again if it's still wanted.
pub struct Pics {
    queue: Queue,
    tx: mpsc::Sender<Done>,
    rx: mpsc::Receiver<Done>,
    wake: Waker,
    workers: usize,
    asked: HashSet<(u64, (u32, u32))>,
    /// Made, waiting to be drawn (and let go if it isn't soon: it scrolled away).
    ready: HashMap<(u64, (u32, u32)), (Decoded, Instant)>,
    failed: HashMap<u64, String>,
    /// Pictures' own sizes, once known.
    sizes: HashMap<u64, (u32, u32)>,
    /// What a file's card says (looked up once).
    pub cards: HashMap<u64, (String, String)>,
}

/// Workers making pictures: half the computer's cores, 2 to 4 (a thumbnailer mostly waits on its
/// sandbox; a photo is a moment's decoding). Started as they're needed.
fn workers() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(2, 4)))
}
const MOST_WAITING: usize = 24;

impl Pics {
    pub fn new(wake: Waker) -> Pics {
        let (tx, rx) = mpsc::channel();
        Pics {
            queue: Arc::new((Mutex::new(Vec::new()), Condvar::new())),
            tx,
            rx,
            wake,
            workers: 0,
            asked: HashSet::new(),
            ready: HashMap::new(),
            failed: HashMap::new(),
            sizes: HashMap::new(),
            cards: HashMap::new(),
        }
    }

    /// The picture fitted into `max`: here, being made, or why it can't be.
    pub fn get(&mut self, pic: &Pic, max: (u32, u32)) -> Look {
        if let Some(why) = self.failed.get(&pic.key) {
            return Look::Failed(why.clone());
        }
        if let Some((d, _)) = self.ready.remove(&(pic.key, max)) {
            return Look::Here(d);
        }
        if self.asked.insert((pic.key, max)) {
            let (lock, cv) = &*self.queue;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            if q.len() >= MOST_WAITING {
                let old = q.remove(0);
                self.asked.remove(&(old.key, old.max));
            }
            q.push(Want { key: pic.key, src: pic.src.clone(), max });
            cv.notify_one();
            drop(q);
            if self.workers < workers() {
                self.workers += 1;
                let (queue, tx, wake) = (self.queue.clone(), self.tx.clone(), self.wake.clone());
                let _ = std::thread::Builder::new().name("pictures".into()).spawn(move || work(queue, tx, wake));
            }
        }
        Look::Wait
    }

    /// Take in what the workers made; true if anything came.
    pub fn pump(&mut self) -> bool {
        let mut any = false;
        while let Ok(d) = self.rx.try_recv() {
            any = true;
            if !self.asked.remove(&(d.key, d.max)) {
                continue;
            }
            match d.out {
                Ok(p) => {
                    self.sizes.insert(d.key, p.full);
                    self.ready.insert((d.key, d.max), (p, Instant::now()));
                }
                Err(why) => {
                    self.failed.insert(d.key, why);
                }
            }
        }
        self.ready.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(10));
        any
    }

    /// A picture's own size, once it's been read.
    pub fn size(&self, key: u64) -> Option<(u32, u32)> {
        self.sizes.get(&key).copied()
    }

    /// Nothing being made, nothing made and not taken.
    pub fn idle(&self) -> bool {
        self.asked.is_empty() && self.ready.is_empty()
    }
}

fn work(queue: Queue, tx: mpsc::Sender<Done>, wake: Waker) {
    loop {
        let w = {
            let (lock, cv) = &*queue;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(w) = q.pop() {
                    break w;
                }
                q = cv.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let out = match &w.src {
            Src::Bytes(b) => decode(b, w.max),
            Src::File(p) => crate::thumbs::read_picture(p).and_then(|b| decode(&b, w.max)),
            Src::InFile { path, at, n } => crate::history::picture(path, *at, *n).and_then(|b| decode(&b, w.max)),
            Src::Thumb(p) => crate::thumbs::thumbnail(p, w.max.0.max(w.max.1)).and_then(|b| decode(&b, w.max)),
            Src::Away(a) => a.away.picture(&a.path, if a.whole { 0 } else { w.max.0.max(w.max.1) }).and_then(|b| decode(&b, w.max)),
        };
        if tx.send(Done { key: w.key, max: w.max, out }).is_err() {
            return;
        }
        wake();
    }
}

/// The texture a picture fitted into `max` is kept as.
pub fn tex_key(key: u64, max: (u32, u32)) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (key, max).hash(&mut h);
    h.finish()
}

// ------------------------------------------------------------------- in the conversation ---

/// A block's pictures on screen: the band's top row (it may start above what's shown), its first
/// column and width in cells, and the runs of its rows nothing is drawn over (top, bottom: parts
/// of a row, while the conversation is between two).
#[derive(Clone, Debug, PartialEq)]
pub struct Band {
    pub block: usize,
    /// The block's pictures it shows: from the `first`, `count` of them.
    pub first: usize,
    pub count: usize,
    pub row: i32,
    pub rows: i32,
    /// Files shown to browse (browse.rs draws it), not pictures.
    pub browse: bool,
    /// A display tool's panel (panel.rs draws it).
    pub panel: bool,
    pub col: i32,
    pub cols: i32,
    pub open: Vec<(f32, f32)>,
}

/// A picture drawn in the conversation, to click.
#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub r: Rect,
    pub block: usize,
    pub n: usize,
    /// The "+N" over the last one: `n` is the first that didn't fit.
    pub more: bool,
}

/// Where a band's pictures go: each fitted to the band's height (its own size if known, else a
/// placeholder's), left to right until the band is full; how many didn't fit.
pub fn place(sizes: &[Option<(u32, u32)>], x: f32, y: f32, w: f32, h: f32, gap: f32) -> (Vec<Rect>, usize) {
    let mut out = Vec::new();
    let mut at = x;
    for (i, s) in sizes.iter().enumerate() {
        let (pw, ph) = match s {
            Some((sw, sh)) => {
                let (fw, fh) = fit(*sw, *sh, ((h * 3.0) as u32, h as u32));
                (fw as f32, fh as f32)
            }
            None => ((h * 4.0 / 3.0).round(), h),
        };
        // Never wider than the band; a picture that doesn't fit after others waits for a click.
        let (pw, ph) = if pw > w { (w, (ph * w / pw).round()) } else { (pw, ph) };
        if at + pw > x + w + 0.5 && i > 0 {
            return (out, sizes.len() - i);
        }
        out.push(Rect::new(at, y, pw, ph));
        at += pw + gap;
    }
    (out, 0)
}

/// The picture fitted into `max`, uploaded as `tex_key(key, max)`: its size there, or None
/// while it's being made (Some(why) if it can't be).
pub fn ready(r: &mut Renderer, pics: &mut Pics, p: &Pic, max: (u32, u32)) -> Result<(u32, u32), Option<String>> {
    let tk = tex_key(p.key, max);
    if let Some(s) = r.pic_size(tk) {
        return Ok(s);
    }
    match pics.get(p, max) {
        Look::Here(d) => {
            r.add_pic(tk, d.w, d.h, &d.px);
            Ok((d.w, d.h))
        }
        Look::Wait => Err(None),
        Look::Failed(why) => Err(Some(why)),
    }
}

/// A picture not drawn yet: a card, saying why if it can't be.
fn placeholder(d: &mut Desk, q: Rect, rad: f32, why: &Option<String>) {
    let l = d.look;
    d.frame(q, rad, l.card, l.card_line);
    let s = match why {
        None => "…".to_string(),
        Some(w) => format!("Can't show it: {w}"),
    };
    let s = d.fit(&s, desk::SMALL, false, q.w - d.u(12.0));
    let tw = d.width(&s, desk::SMALL, false);
    d.text(q.x + (q.w - tw) / 2.0, q.cy(), &s, desk::SMALL, false, l.dim);
}

/// A file with no preview: a page, tinted in its kind's colour, with a label of that colour
/// saying what it is (its extension), as file managers draw them.
pub fn file_icon(d: &mut Desk, q: Rect, rad: f32, path: &Path) {
    let l = d.look;
    let w = (q.h * 0.82).min(q.w).round();
    let page = Rect::new((q.x + (q.w - w) / 2.0).round(), q.y, w, q.h);
    let ext = path.extension().and_then(|e| e.to_str()).filter(|e| e.len() <= 5).map(str::to_uppercase).unwrap_or_default();
    let Some(c) = tint(path) else {
        d.frame(page, rad, l.card, l.card_line);
        return;
    };
    d.frame(page, rad, desk::mix(l.card, c, if l.light { 0.12 } else { 0.18 }), desk::mix(l.card_line, c, 0.45));
    // The label: across the page's lower part.
    let band = Rect::new(page.x, (page.y + page.h * 0.52).round(), page.w, (page.h * 0.3).round());
    d.fill(band, 0.0, c);
    let s = d.fit(&ext, desk::SMALL, true, page.w - d.u(4.0));
    let tw = d.width(&s, desk::SMALL, true);
    d.text(page.x + (page.w - tw) / 2.0, band.cy(), &s, desk::SMALL, true, 0xffffff);
}

/// A kind of file's colour, as icon themes give them (None: no extension, plain); kinds not
/// here get one of a few from their extension, so each looks the same every time.
fn tint(path: &Path) -> Option<u32> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "pdf" | "epub" | "mobi" | "djvu" | "xps" => 0xd2453d,
        "doc" | "docx" | "odt" | "rtf" | "pages" | "wpd" => 0x3e6fd0,
        "xls" | "xlsx" | "ods" | "csv" | "tsv" | "numbers" => 0x2e8f4e,
        "ppt" | "pptx" | "odp" | "key" => 0xd8652c,
        "txt" | "md" | "log" | "nfo" | "rst" => 0x6f7787,
        "eml" | "msg" | "mbox" | "ics" | "vcf" => 0xc18a12,
        "html" | "htm" | "xhtml" | "mht" | "url" | "webloc" | "css" => 0x2d84c8,
        "json" | "yaml" | "yml" | "toml" | "xml" | "ini" | "conf" | "cfg" | "reg" | "rdp" | "ovpn" | "desktop" => 0x1f9488,
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "psm1" | "bat" | "cmd" | "vbs" | "py" | "rb" | "pl" | "lua" | "js" | "ts" | "rs" | "go" | "c" | "h" | "cpp" | "java" | "php" => 0x3a9a5b,
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "xz" | "zst" | "bz2" | "lz" | "cab" | "iso" | "img" => 0xb7791f,
        "exe" | "msi" | "deb" | "rpm" | "appimage" | "apk" | "dmg" | "pkg" | "flatpak" | "run" | "bin" | "dll" | "so" => 0x5d6b88,
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" | "wma" | "mid" => 0x9b4fc2,
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "wmv" | "m4v" | "mpg" | "mpeg" => 0xc93d6a,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "tif" | "tiff" | "heic" | "ico" | "psd" | "xcf" | "raw" => 0x1d93a8,
        "ttf" | "otf" | "woff" | "woff2" => 0x7b5fd1,
        "pem" | "crt" | "cer" | "p12" | "pfx" | "asc" | "gpg" | "sig" | "kdbx" | "pub" => 0xa8871c,
        "db" | "sqlite" | "sqlite3" | "sql" | "mdb" | "accdb" => 0x4f7fa0,
        _ => {
            const OTHERS: [u32; 6] = [0x7a6aa8, 0x5f8a6e, 0xa86a5f, 0x5f7fa8, 0x8a7a4f, 0x8a5f86];
            OTHERS[ext.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize)) % OTHERS.len()]
        }
    })
}

/// A file with no preview: a card saying what it is, its name and size (a click opens it).
fn file_card(d: &mut Desk, q: Rect, rad: f32, path: &Path, what: &str, size: &str) {
    let l = d.look;
    d.frame(q, rad, l.card, l.card_line);
    let name = path.file_name().map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy());
    let (x, w) = (q.x + d.u(12.0), q.w - d.u(24.0));
    let line = d.u(20.0);
    let top = q.cy() - line;
    let s = d.fit(what, desk::SMALL, true, w);
    d.text(x, top, &s, desk::SMALL, true, l.accent);
    let s = d.fit(&name, desk::BODY, false, w);
    d.text(x, top + line, &s, desk::BODY, false, l.fg);
    let s = d.fit(size, desk::SMALL, false, w);
    d.text(x, top + 2.0 * line, &s, desk::SMALL, false, l.dim);
}

/// A tab's pictures over the rows kept for them (`at`: the grid's corner, `cell`: a cell's size),
/// drawn now; cards and counts go in `d`, to play after. Where each went, to click (the last
/// first: a "+N" over a picture is clicked before it).
pub fn draw_bands(r: &mut Renderer, d: &mut Desk, pics: &mut Pics, bands: &[Band], blocks: &[Block], at: (f32, f32), cell: (f32, f32)) -> Vec<Hit> {
    let (cw, ch) = cell;
    let mut hits = Vec::new();
    for b in bands.iter().filter(|b| !b.browse && !b.panel) {
        let Some(block) = blocks.get(b.block) else { continue };
        let pad = (ch * 0.35).round();
        let (x, top) = (at.0 + b.col as f32 * cw, at.1 + b.row as f32 * ch + pad);
        let (w, h) = (b.cols as f32 * cw, (b.rows as f32 * ch - 2.0 * pad).max(8.0).round());
        let max = ((h * 3.0) as u32, h as u32);
        // This band's pictures; only those that fit are asked for (the rest come into view later,
        // or never).
        let list = block.pics.get(b.first..(b.first.saturating_add(b.count)).min(block.pics.len())).unwrap_or_default();
        let known: Vec<_> = list.iter().map(|p| r.pic_size(tex_key(p.key, max)).or_else(|| pics.size(p.key))).collect();
        let (rects, more) = place(&known, x, top, w, h, cw.round());
        let got: Vec<_> = list[..rects.len()].iter().map(|p| ready(r, pics, p, max)).collect();
        let rad = (ch * 0.3).round();
        for &(y0, y1) in &b.open {
            let clip = Rect::new(x - 1.0, at.1 + y0 * ch, w + 2.0, (y1 - y0) * ch);
            r.clip(Some([clip.x, clip.y, clip.r(), clip.b()]));
            d.clip(Some(clip));
            for (n, (q, (g, p))) in rects.iter().zip(got.iter().zip(list)).enumerate() {
                match (g, &p.src) {
                    // A file's preview on a light tile, as file managers show them (a font's
                    // letters, an SVG's shapes are drawn on nothing).
                    (Ok(_), Src::Thumb(_) | Src::Away(_)) => {
                        r.rounded(q.x, q.y, q.r(), q.b(), rad, [0.94, 0.94, 0.94, 1.0]);
                        r.pic(tex_key(p.key, max), q.x, q.y, q.r(), q.b(), rad);
                    }
                    (Ok(_), _) => r.pic(tex_key(p.key, max), q.x, q.y, q.r(), q.b(), rad),
                    (Err(Some(_)), Src::Thumb(path)) => {
                        let (what, size) = pics.cards.entry(p.key).or_insert_with(|| crate::thumbs::card(path)).clone();
                        file_card(d, *q, rad, path, &what, &size);
                    }
                    (Err(Some(_)), Src::Away(a)) => file_card(d, *q, rad, &a.path, &a.what, &a.size),
                    (Err(why), _) => placeholder(d, *q, rad, why),
                }
                let hit = q.and(&clip);
                if hit.w > 0.0 && hit.h > 0.0 {
                    hits.push(Hit { r: hit, block: b.block, n: b.first + n, more: false });
                }
            }
            // More than fit: how many, over the last one (a click shows the first of them).
            if more > 0
                && let Some(last) = rects.last()
            {
                let s = format!("+{more}");
                let tw = d.width(&s, desk::BODY, true);
                let pill = Rect::new(last.r() - tw - d.u(20.0), last.b() - d.u(28.0), tw + d.u(14.0), d.u(22.0));
                d.fill_a(pill, d.u(11.0), 0x000000, 0.66);
                d.text(pill.x + d.u(7.0), pill.cy(), &s, desk::BODY, true, 0xffffff);
                let hit = pill.and(&clip);
                if hit.w > 0.0 && hit.h > 0.0 {
                    hits.push(Hit { r: hit, block: b.block, n: b.first + rects.len(), more: true });
                }
            }
        }
        d.clip(None);
    }
    r.clip(None);
    hits.reverse();
    hits
}

// ---------------------------------------------------------------------------- the viewer ---

/// A picture shown whole, over the window; ← → go through the conversation's others.
pub struct Viewer {
    /// Every picture in the conversation, and what it is ("Read …", "attached").
    pub list: Vec<(Pic, String)>,
    pub at: usize,
    close: Rect,
    hot_close: bool,
    /// Where the picture goes (set as the page is drawn).
    pub frame: Rect,
}

pub enum Out {
    Stay,
    Close,
}

impl Viewer {
    pub fn new(list: Vec<(Pic, String)>, at: usize) -> Viewer {
        let at = at.min(list.len().saturating_sub(1));
        Viewer { list, at, close: Rect::default(), hot_close: false, frame: Rect::default() }
    }

    pub fn current(&self) -> Option<&Pic> {
        self.list.get(self.at).map(|p| &p.0)
    }

    pub fn key(&mut self, k: Key, m: Mods) -> Out {
        if m.ctrl || m.alt {
            return Out::Stay;
        }
        let last = self.list.len().saturating_sub(1);
        match k {
            Key::Esc | Key::Enter | Key::Char('q') => return Out::Close,
            Key::Left | Key::Up | Key::PgUp | Key::Backspace => self.at = self.at.saturating_sub(1),
            Key::Right | Key::Down | Key::PgDown | Key::Char(' ') => self.at = (self.at + 1).min(last),
            Key::Home => self.at = 0,
            Key::End => self.at = last,
            _ => {}
        }
        Out::Stay
    }

    pub fn mouse(&mut self, ev: Mouse, x: f32, y: f32) -> Out {
        match ev {
            Mouse::Hover | Mouse::Drag => self.hot_close = self.close.contains(x, y),
            Mouse::Press { .. } if self.close.contains(x, y) => return Out::Close,
            Mouse::Wheel(n) if n > 0 => self.at = self.at.saturating_sub(1),
            Mouse::Wheel(n) if n < 0 => self.at = (self.at + 1).min(self.list.len().saturating_sub(1)),
            _ => {}
        }
        Out::Stay
    }

    pub fn pointer(&self, x: f32, y: f32) -> Pointer {
        if self.close.contains(x, y) { Pointer::Hand } else { Pointer::Arrow }
    }

    /// The page, but for the picture (drawn into `frame` after it); `size`: the picture's own.
    pub fn draw(&mut self, d: &mut Desk, area: Rect, size: Option<(u32, u32)>) {
        let l = d.look;
        let m = (if area.w < d.u(640.0) { d.u(16.0) } else { d.u(32.0) }).round();
        let (x0, x1) = (area.x + m, area.r() - m);
        let y = area.y + d.u(26.0);
        let th = d.line_h(desk::TITLE);
        let bh = d.u(36.0);
        let bw = d.button_w("Close");
        self.close = Rect::new(x1 - bw, y + (th - bh) / 2.0 + d.u(4.0), bw, bh);
        d.button(self.close, "Close", Btn::Normal, self.hot_close);
        let what = self.list.get(self.at).map_or("", |p| p.1.as_str());
        let title = d.fit(what, desk::TITLE, true, x1 - x0 - bw - d.u(16.0));
        d.text(x0, y + th / 2.0, &title, desk::TITLE, true, l.fg);
        let mut sub = Vec::new();
        if self.list.len() > 1 {
            sub.push(format!("{} of {}", self.at + 1, self.list.len()));
        }
        if let Some((w, h)) = size {
            sub.push(format!("{w} × {h}"));
        }
        let sub_y = y + th + d.u(12.0);
        d.text(x0, sub_y, &sub.join("  ·  "), desk::BODY, false, l.dim);
        let top = sub_y + d.u(22.0);
        let hint_h = d.u(40.0);
        let hy = area.b() - hint_h / 2.0 - d.u(4.0);
        let mut hints = vec![("Esc", "close")];
        if self.list.len() > 1 {
            hints.insert(0, ("← →", "the conversation's other pictures"));
        }
        d.key_hints(x0, hy, &hints, x1);
        self.frame = Rect::new(x0, top, x1 - x0, (area.b() - hint_h - d.u(8.0) - top).max(0.0));
    }

    /// The picture, fitted into the page's frame (centred; never made bigger than it is), or how
    /// it's coming along; the ones either side are made ready too.
    pub fn draw_pic(&self, r: &mut Renderer, d: &mut Desk, pics: &mut Pics) {
        let f = self.frame;
        let Some(p) = self.current() else { return };
        if f.w < 4.0 || f.h < 4.0 {
            return;
        }
        let max = (f.w as u32, f.h as u32);
        match ready(r, pics, p, max) {
            Ok((w, h)) => {
                let (w, h) = (w as f32, h as f32);
                let (x, y) = ((f.x + (f.w - w) / 2.0).round(), (f.y + (f.h - h) / 2.0).round());
                r.pic(tex_key(p.key, max), x, y, x + w, y + h, d.u(6.0));
            }
            Err(why) => {
                let l = d.look;
                let s = match why {
                    None => "Reading the picture…".to_string(),
                    Some(w) => format!("Can't show this picture: {w}"),
                };
                let s = d.fit(&s, desk::BODY, false, f.w);
                let tw = d.width(&s, desk::BODY, false);
                d.text(f.x + (f.w - tw) / 2.0, f.cy(), &s, desk::BODY, false, l.dim);
            }
        }
        for k in [self.at + 1, self.at.wrapping_sub(1)] {
            if let Some((q, _)) = self.list.get(k) {
                let _ = ready(r, pics, q, max);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_and_pictures_are_the_same_here_and_through_a_host() {
        let d = std::env::temp_dir().join(format!("crud-pics-place-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let png = d.join("dot.png");
        std::fs::write(&png, png_bytes(2, 2, &[200; 16])).unwrap();
        std::fs::write(d.join("notes.txt"), "notes").unwrap();
        // Asked as a window asks its host (numbered, as text), answered as the host answers.
        let n = AtomicU64::new(0);
        let ask: crate::place::Ask = Arc::new(move |mut q: serde_json::Value| {
            q["id"] = (1000 + n.fetch_add(1, Ordering::Relaxed)).into();
            let q: serde_json::Value = serde_json::from_str(&q.to_string()).unwrap();
            let a: serde_json::Value = serde_json::from_str(&serve(&q).expect("a question the host answers").to_string()).unwrap();
            if a["ev"] == "error" { Err(a["error"].as_str().unwrap_or("").to_string()) } else { Ok(a) }
        });
        let away = Away::new(ask, Arc::new(|| {}));
        let paths = |v: &[Pic]| -> Vec<PathBuf> {
            v.iter()
                .filter_map(|p| match &p.src {
                    Src::Thumb(p) => Some(p.to_path_buf()),
                    Src::Away(a) => Some(a.path.to_path_buf()),
                    _ => None,
                })
                .collect()
        };
        let (folders, files) = crate::browse::list(&d);
        away.list(&d);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let (dir, folders_there, files_there) = loop {
            if let Some(l) = away.take() {
                break l;
            }
            assert!(std::time::Instant::now() < until, "the listing never came");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!((dir, folders_there), (d.clone(), folders));
        assert_eq!(paths(&files_there), paths(&files));
        assert!(paths(&files).contains(&png));
        assert_eq!(away.picture(&png, 0), crate::thumbs::read_picture(&png));
        assert_eq!(away.picture(&png, 16), crate::thumbs::thumbnail(&png, 16));
        assert!(away.picture(&d.join("notes.txt"), 0).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn png_bytes(w: u32, h: u32, px: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().unwrap().write_image_data(px).unwrap();
        out
    }

    #[test]
    fn base64_both_alphabets_whitespace_and_padding() {
        assert_eq!(from_base64(b"TWFu").unwrap(), b"Man");
        assert_eq!(from_base64(b"TWE=").unwrap(), b"Ma");
        assert_eq!(from_base64(b"TQ==\n").unwrap(), b"M");
        assert_eq!(from_base64(b"-_8").unwrap(), from_base64(b"+/8").unwrap());
        assert!(from_base64(b"no*").is_none());
    }

    #[test]
    fn a_picture_is_shrunk_to_fit_never_grown_and_premultiplied() {
        // 4×2: the left half opaque red, the right half see-through.
        let mut px = Vec::new();
        for _ in 0..2 {
            for x in 0..4 {
                px.extend_from_slice(if x < 2 { &[255, 0, 0, 255] } else { &[0, 255, 0, 0] });
            }
        }
        let d = decode(&png_bytes(4, 2, &px), (2, 100)).unwrap();
        assert_eq!((d.w, d.h, d.full), (2, 1, (4, 2)));
        assert_eq!(d.px, [255, 0, 0, 255, 0, 0, 0, 0], "the see-through green adds no colour");
        let d = decode(&png_bytes(4, 2, &px), (400, 400)).unwrap();
        assert_eq!((d.w, d.h), (4, 2));
        assert!(decode(b"%PDF-1.4", (10, 10)).is_err());
        assert!(decode(&png_bytes(4, 2, &px)[..30], (10, 10)).is_err(), "a cut-off file is an error, not a crash");
    }

    #[test]
    fn a_band_fits_what_it_can_and_counts_the_rest() {
        // Two pictures in a band 100 high and 400 wide: the first is 300 (3:1 at most), the
        // second doesn't fit after it.
        let (r, more) = place(&[Some((1000, 200)), Some((800, 600)), None], 0.0, 0.0, 400.0, 100.0, 10.0);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].w, r[0].h), (300.0, 60.0));
        assert_eq!(more, 2);
        // Not read yet: a placeholder's shape; tall ones are narrow.
        let (r, more) = place(&[None, Some((100, 400))], 0.0, 0.0, 500.0, 100.0, 10.0);
        assert_eq!((r[0].w, r[1].x, r[1].w, more), (133.0, 143.0, 25.0, 0));
        // One wider than the band is shrunk into it.
        let (r, _) = place(&[Some((3000, 1000))], 0.0, 0.0, 150.0, 100.0, 10.0);
        assert_eq!((r[0].w, r[0].h), (150.0, 50.0));
    }

    #[test]
    fn a_big_picture_waits_on_disk_and_goes_when_the_run_ends() {
        // A PNG of noise doesn't compress: well over the size kept in memory.
        let px: Vec<u8> = (0..256 * 256 * 4).map(|i: u32| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let big = png_bytes(256, 256, &px);
        assert!(big.len() >= SPILL_FROM);
        let p = Pic::bytes(big.clone());
        let Src::File(path) = &p.src else { panic!("kept in memory: {p:?}") };
        assert_eq!(std::fs::read(path).unwrap(), big);
        assert!(matches!(Pic::bytes(vec![1, 2, 3]).src, Src::Bytes(_)), "a small one stays in memory");
        // This run's pictures go when it ends.
        forget_spilled();
        assert!(!path.exists());
    }

    #[test]
    fn the_viewer_goes_through_the_conversations_pictures() {
        let list: Vec<(Pic, String)> = (0..3).map(|i| (Pic::bytes(vec![i]), format!("p{i}"))).collect();
        let mut v = Viewer::new(list, 7);
        assert_eq!(v.at, 2, "past the end: the last");
        let none = Mods::default();
        v.key(Key::Left, none);
        v.key(Key::Left, none);
        v.key(Key::Left, none);
        assert_eq!(v.at, 0, "and no further");
        v.key(Key::End, none);
        assert_eq!(v.at, 2);
        v.key(Key::Right, none);
        assert_eq!(v.at, 2);
        assert!(matches!(v.key(Key::Char('c'), Mods { ctrl: true, ..none }), Out::Stay), "Ctrl+C isn't q");
        assert!(matches!(v.key(Key::Esc, none), Out::Close));
    }

    #[test]
    fn pictures_are_read_on_a_worker_and_a_bad_one_says_why() {
        let (tx, rx) = mpsc::channel::<()>();
        let tx = Mutex::new(tx);
        let mut p = Pics::new(Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }));
        let good = Pic::bytes(png_bytes(1, 1, &[1, 2, 3, 255]));
        let bad = Pic::bytes(b"nope".to_vec());
        assert!(matches!(p.get(&good, (8, 8)), Look::Wait));
        assert!(matches!(p.get(&bad, (8, 8)), Look::Wait));
        assert!(!p.idle());
        let mut got = 0;
        while got < 2 {
            rx.recv_timeout(std::time::Duration::from_secs(5)).expect("woken");
            p.pump();
            got = usize::from(p.ready.contains_key(&(good.key, (8, 8)))) + usize::from(p.failed.contains_key(&bad.key));
        }
        assert!(matches!(p.get(&good, (8, 8)), Look::Here(d) if d.px == [1, 2, 3, 255]), "premultiplied: opaque is as it was");
        assert!(matches!(p.get(&bad, (8, 8)), Look::Failed(_)));
        assert_eq!(p.size(good.key), Some((1, 1)));
        assert!(p.idle());
    }
}
