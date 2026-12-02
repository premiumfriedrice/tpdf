//! tpdf - a minimal PDF viewer for WezTerm, inside or outside tmux.
//!
//! Each frame is the visible part of the document, cut into horizontal strips
//! that are JPEG-encoded in parallel and sent with the iTerm2 inline-image
//! protocol (which WezTerm decodes natively). Inside tmux every strip is
//! wrapped in a passthrough sequence carrying an absolute cursor position, so
//! tmux never has to parse or store the image.

use std::collections::HashMap;
use std::process::Command;
use std::rc::Rc;
use std::time::Instant;

use base64::Engine;
use mupdf::{Colorspace, Document, Matrix};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const HELP: &str = "\
 tpdf keys (they follow nvim where nvim has an equivalent)

   j / k, arrows, wheel     scroll down / up        5j scrolls five steps
   ctrl+e / ctrl+y          scroll down / up
   ctrl+d / ctrl+u, d / u   half screen down / up
   ctrl+f / ctrl+b, space   full screen down / up
   gg / G                   first / last page
   12G or 12gg              go to page 12
   J / K                    next / previous page
   h / l, left / right      pan when zoomed in, otherwise previous / next page
   0 / $                    pan to the left / right edge
   /text  ?text             search forward / backward
   n / N                    next / previous match
   Esc or :noh              stop searching (clear the highlights)
   ctrl+o, backspace        jump back after a search, link or goto
   + / -, ctrl+wheel        zoom in / out
   w / z                    fit width (default) / fit whole page
   t                        trim the PDF's own white margins
   i                        invert colours (dark mode)
   click / drag             follow a link / pan
   r, ctrl+l                reload file / redraw
   q, ZZ, :q                quit
   F1, :help                this help

 command line: press : and type, Enter runs it, Esc cancels

   :12  :$                  go to page 12 / the last page
   :next  :prev  :first  :last
   :/text  :?text  :noh     search forward / backward, stop searching
   :zoom 150                zoom to 150% of the fitted size
   :width  :fit             fit width / fit whole page
   :set dark  :set nodark   also trim / notrim
   :e  :e other.pdf         reload / open another PDF
   :q  :q!  :wq  :x         quit
";

const GAP: i64 = 12; // pixels between pages
const STRIP_LIMIT: usize = 850_000; // tmux drops escape strings over 1 MB
const MAX_PIXELS: f32 = 30_000_000.0;
const CACHE_PAGES: usize = 6;
const SETTLE_MS: i32 = 90; // pause after the last input before the sharp frame
const FRAME_MS: i32 = 16; // minimum time between moving frames
const TMUX_FMT: &str = "#{pane_left} #{pane_top} #{status} #{status-position} \
                        #{window_active} #{window_zoomed_flag} #{pane_in_mode} #{pane_active}\
                        |#{client_termname}|#{client_termtype}";

/// How pictures get to the screen. WezTerm and iTerm2 take inline JPEGs;
/// Ghostty and kitty take the kitty graphics protocol.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Proto {
    Iterm,
    Kitty,
    None,
}

fn proto_from_name(name: &str) -> Option<Proto> {
    let n = name.to_ascii_lowercase();
    if n.contains("ghostty") || n.contains("kitty") {
        Some(Proto::Kitty)
    } else if n.contains("wezterm") || n.contains("iterm") {
        Some(Proto::Iterm)
    } else if n.contains("apple_terminal") {
        Some(Proto::None)
    } else {
        None
    }
}

/// The kitty protocol's row/column marks for Unicode placeholders (the first
/// 160 of its table, which is more rows than any pane has).
const DIACRITICS: [char; 160] = [
    '\u{305}', '\u{30D}', '\u{30E}', '\u{310}', '\u{312}', '\u{33D}', '\u{33E}', '\u{33F}',
    '\u{346}', '\u{34A}', '\u{34B}', '\u{34C}', '\u{350}', '\u{351}', '\u{352}', '\u{357}',
    '\u{35B}', '\u{363}', '\u{364}', '\u{365}', '\u{366}', '\u{367}', '\u{368}', '\u{369}',
    '\u{36A}', '\u{36B}', '\u{36C}', '\u{36D}', '\u{36E}', '\u{36F}', '\u{483}', '\u{484}',
    '\u{485}', '\u{486}', '\u{487}', '\u{592}', '\u{593}', '\u{594}', '\u{595}', '\u{597}',
    '\u{598}', '\u{599}', '\u{59C}', '\u{59D}', '\u{59E}', '\u{59F}', '\u{5A0}', '\u{5A1}',
    '\u{5A8}', '\u{5A9}', '\u{5AB}', '\u{5AC}', '\u{5AF}', '\u{5C4}', '\u{610}', '\u{611}',
    '\u{612}', '\u{613}', '\u{614}', '\u{615}', '\u{616}', '\u{617}', '\u{657}', '\u{658}',
    '\u{659}', '\u{65A}', '\u{65B}', '\u{65D}', '\u{65E}', '\u{6D6}', '\u{6D7}', '\u{6D8}',
    '\u{6D9}', '\u{6DA}', '\u{6DB}', '\u{6DC}', '\u{6DF}', '\u{6E0}', '\u{6E1}', '\u{6E2}',
    '\u{6E4}', '\u{6E7}', '\u{6E8}', '\u{6EB}', '\u{6EC}', '\u{730}', '\u{732}', '\u{733}',
    '\u{735}', '\u{736}', '\u{73A}', '\u{73D}', '\u{73F}', '\u{740}', '\u{741}', '\u{743}',
    '\u{745}', '\u{747}', '\u{749}', '\u{74A}', '\u{7EB}', '\u{7EC}', '\u{7ED}', '\u{7EE}',
    '\u{7EF}', '\u{7F0}', '\u{7F1}', '\u{7F3}', '\u{816}', '\u{817}', '\u{818}', '\u{819}',
    '\u{81B}', '\u{81C}', '\u{81D}', '\u{81E}', '\u{81F}', '\u{820}', '\u{821}', '\u{822}',
    '\u{823}', '\u{825}', '\u{826}', '\u{827}', '\u{829}', '\u{82A}', '\u{82B}', '\u{82C}',
    '\u{82D}', '\u{951}', '\u{953}', '\u{954}', '\u{F82}', '\u{F83}', '\u{F86}', '\u{F87}',
    '\u{135D}', '\u{135E}', '\u{135F}', '\u{17DD}', '\u{193A}', '\u{1A17}', '\u{1A75}', '\u{1A76}',
    '\u{1A77}', '\u{1A78}', '\u{1A79}', '\u{1A7A}', '\u{1A7B}', '\u{1A7C}', '\u{1B6B}', '\u{1B6D}',
    '\u{1B6E}', '\u{1B6F}', '\u{1B70}', '\u{1B71}', '\u{1B72}', '\u{1B73}', '\u{1CD0}', '\u{1CD1}',
];
const PLACEHOLDER: char = '\u{10EEEE}';

/// Average `f` x `f` blocks of an RGB buffer. Returns the buffer and its size.
fn shrink_rgb(px: &[u8], w: usize, h: usize, f: usize) -> (Vec<u8>, usize, usize) {
    let (sw, sh) = (w / f, h / f);
    let mut out = vec![0u8; sw * sh * 3];
    let area = (f * f) as u32;
    for y in 0..sh {
        for x in 0..sw {
            let mut sum = [0u32; 3];
            for dy in 0..f {
                let at = ((y * f + dy) * w + x * f) * 3;
                for p in px[at..at + f * 3].chunks_exact(3) {
                    sum[0] += p[0] as u32;
                    sum[1] += p[1] as u32;
                    sum[2] += p[2] as u32;
                }
            }
            let o = (y * sw + x) * 3;
            out[o] = (sum[0] / area) as u8;
            out[o + 1] = (sum[1] / area) as u8;
            out[o + 2] = (sum[2] / area) as u8;
        }
    }
    (out, sw, sh)
}

/// The kitty-protocol command that loads a raw RGB file as image `id` and
/// creates the virtual placement that placeholder cells refer to.
fn kitty_transmit(path: &str, id: u32, w: usize, h: usize, cols: i64, rows: i64, tmux: bool) -> String {
    let (esc, open, close) = if tmux { ("\x1b\x1b", "\x1bPtmux;", "\x1b\\") } else { ("\x1b", "", "") };
    let b64 = base64::engine::general_purpose::STANDARD.encode(path);
    format!("{open}{esc}_Ga=T,U=1,q=2,f=24,t=f,i={id},s={w},v={h},c={cols},r={rows};{b64}{esc}\\{close}")
}

/// Ordinary text cells that tell the terminal where image `id` goes. Because
/// they are text, tmux keeps and repaints them like any other cell.
fn kitty_placeholders(id: u32, cols: i64, rows: i64) -> String {
    let mut s = String::new();
    for y in 0..rows.min(DIACRITICS.len() as i64) {
        s += &format!("\x1b[{};1H\x1b[38;5;{id}m{PLACEHOLDER}{}{}", y + 1, DIACRITICS[y as usize], DIACRITICS[0]);
        for _ in 1..cols {
            s.push(PLACEHOLDER);
        }
    }
    s + "\x1b[39m"
}

/// tmux repaints the whole window, wiping the picture, every time the active
/// pane changes. With tmux's `focus-events` option on it tells us the moment
/// that happens, so the picture can be put straight back. Returns true if the
/// option had to be switched on (and so should be switched off again on exit).
fn enable_focus_events(pane: &Option<String>) -> bool {
    if pane.is_none() {
        return false;
    }
    let current = Command::new("tmux").args(["show-options", "-gv", "focus-events"]).output();
    let is_off = current.map(|o| String::from_utf8_lossy(&o.stdout).trim() == "off").unwrap_or(false);
    is_off && Command::new("tmux").args(["set-option", "-g", "focus-events", "on"]).status().is_ok()
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Geom {
    rows: i64,
    cols: i64,
    cw: i64,
    ch: i64,
}

/// A page's visible rectangle (in PDF points) and the page's own origin.
#[derive(Clone, Copy)]
struct PageBox {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    ox: f32,
    oy: f32,
}

#[derive(Clone, Copy)]
struct PageGeom {
    b: PageBox,
    scale: f32,
    pw: i64,
    ph: i64,
}

#[derive(PartialEq, Clone)]
struct Key {
    pno: usize,
    scale: u32,
    trim: bool,
    invert: bool,
    query: String,
    cur: i64,
}

struct PageImg {
    w: i64,
    data: Vec<u8>,
}

/// Where a page landed in the last frame, for mapping clicks back to it.
struct Placed {
    pno: usize,
    top: i64,
    bottom: i64,
    left: i64,
    g: PageGeom,
}

struct Drag {
    cx: i64,
    cy: i64,
    x: i64,
    pno: usize,
    y: i64,
    moved: bool,
    last: Instant,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum K {
    Char(u8),
    Esc,
    Up,
    Down,
    Left,
    Right,
    PgUp,
    PgDn,
    Home,
    End,
    Focus,
    F1,
}

#[derive(Debug, PartialEq)]
enum Ev {
    Key(K),
    Mouse { b: i64, x: i64, y: i64, press: bool },
}

struct Viewer {
    path: String,
    doc: Document,
    n: usize,
    pno: usize,
    y: i64,
    x: i64,
    fit_page: bool,
    zoom: f32,
    trim: bool,
    invert: bool,
    query: String,
    hit: Option<(usize, usize)>,
    count: String,
    msg: String,
    back: Vec<(usize, i64)>,
    pages: Vec<(Key, Rc<PageImg>)>,
    boxes: HashMap<(usize, bool), PageBox>,
    hit_cache: HashMap<usize, Rc<Vec<[f32; 4]>>>,
    placed: Vec<Placed>,
    shown: usize,
    drag: Option<Drag>,
    geom: Geom,
    pane: Option<String>,
    tmux: String,
    prompt: Option<String>,
    cmd: bool, // the prompt is a `:` command line rather than a search
    search_dir: i64, // 1 after `/`, -1 after `?`
    pending: Option<u8>, // first key of a two-key command such as `gg`
    help: bool,
    clear: bool,
    debug: bool,
    threads: i64,
    inbuf: Vec<u8>,
    proto: Proto,
    need_cells: bool,
    image_id: u32,
    frame_no: u64,
    frame_files: Vec<std::path::PathBuf>,
    fast: bool,
    sharp: bool,
    fast_pixels: i64,
    last_draw: Instant,
}

// ---- terminal ---------------------------------------------------------

struct RawMode {
    saved: libc::termios,
}

impl RawMode {
    fn enter() -> RawMode {
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            libc::tcgetattr(0, &mut t);
            let saved = t;
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(0, libc::TCSANOW, &t);
            put(b"\x1b[?1049h\x1b[?25l\x1b[H\x1b[2J\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?1004h", &mut Vec::new());
            RawMode { saved }
        }
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        put(b"\x1b[?1004l\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[H\x1b[2J\x1b[?25h\x1b[?1049l", &mut Vec::new());
        unsafe {
            libc::tcsetattr(0, libc::TCSADRAIN, &self.saved);
        }
    }
}

/// A second, non-blocking handle on the terminal, used only for output.
fn out_fd() -> i32 {
    static FD: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
    *FD.get_or_init(|| unsafe {
        // Open the pty by its real name: macOS cannot poll() "/dev/tty".
        let name = libc::ttyname(1);
        if name.is_null() {
            return 1;
        }
        let fd = libc::open(name, libc::O_WRONLY | libc::O_NONBLOCK | libc::O_NOCTTY);
        if fd >= 0 { fd } else { 1 }
    })
}

/// Write to the terminal without ever blocking while input is waiting.
///
/// A frame is far bigger than the pty buffer. If we sat in a blocking write
/// while tmux was trying to hand us a key press, both sides would wait on each
/// other and the viewer would freeze, so input that arrives mid-frame is read
/// into `pending` as we go.
fn put(data: &[u8], pending: &mut Vec<u8>) {
    let fd = out_fd();
    let mut off = 0;
    while off < data.len() {
        let mut fds = [
            libc::pollfd { fd, events: libc::POLLOUT, revents: 0 },
            libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 },
        ];
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, 1000) } < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if fds[1].revents & libc::POLLIN != 0 && !read_stdin(pending) {
            return;
        }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return;
        }
        if fds[0].revents & libc::POLLOUT != 0 {
            let n = unsafe { libc::write(fd, data[off..].as_ptr().cast(), data.len() - off) };
            if n > 0 {
                off += n as usize;
            } else {
                match std::io::Error::last_os_error().kind() {
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted => {}
                    _ => return,
                }
            }
        }
    }
}

fn read_geom() -> Geom {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    unsafe {
        libc::ioctl(1, libc::TIOCGWINSZ, &mut ws);
    }
    let rows = (ws.ws_row as i64).max(2);
    let cols = (ws.ws_col as i64).max(1);
    let (cw, ch) = if ws.ws_xpixel > 0 && ws.ws_ypixel > 0 {
        (ws.ws_xpixel as i64 / cols, ws.ws_ypixel as i64 / rows)
    } else {
        (10, 20)
    };
    Geom { rows, cols, cw: cw.max(1), ch: ch.max(1) }
}

fn poll_stdin(ms: i32) -> bool {
    let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut fd, 1, ms) > 0 }
}

fn read_stdin(buf: &mut Vec<u8>) -> bool {
    let mut chunk = [0u8; 4096];
    let n = unsafe { libc::read(0, chunk.as_mut_ptr().cast(), chunk.len()) };
    if n <= 0 {
        return false;
    }
    buf.extend_from_slice(&chunk[..n as usize]);
    true
}

/// Turn raw terminal input into events. Bytes of an escape sequence that has
/// not fully arrived stay in `buf`; `flush` says no more input is coming.
fn parse(buf: &mut Vec<u8>, flush: bool) -> Vec<Ev> {
    let mut evs = Vec::new();
    let b = &buf[..];
    let mut i = 0;
    while i < b.len() {
        if b[i] != 0x1b {
            evs.push(Ev::Key(K::Char(b[i])));
            i += 1;
            continue;
        }
        if i + 1 >= b.len() {
            if flush {
                evs.push(Ev::Key(K::Esc));
                i += 1;
            }
            break;
        }
        match b[i + 1] {
            b'[' => {
                let mut j = i + 2;
                while j < b.len() && (0x20..=0x3f).contains(&b[j]) {
                    j += 1;
                }
                if j >= b.len() {
                    break;
                }
                let params = &b[i + 2..j];
                let last = b[j];
                if params.first() == Some(&b'<') && (last == b'M' || last == b'm') {
                    let nums: Vec<i64> = std::str::from_utf8(&params[1..])
                        .unwrap_or("")
                        .split(';')
                        .filter_map(|s| s.parse().ok())
                        .collect();
                    if nums.len() == 3 {
                        evs.push(Ev::Mouse { b: nums[0], x: nums[1], y: nums[2], press: last == b'M' });
                    }
                } else {
                    let key = match (params, last) {
                        (_, b'A') => Some(K::Up),
                        (_, b'B') => Some(K::Down),
                        (_, b'C') => Some(K::Right),
                        (_, b'D') => Some(K::Left),
                        (_, b'H') | (b"1", b'~') => Some(K::Home),
                        (_, b'F') | (b"4", b'~') => Some(K::End),
                        (b"5", b'~') => Some(K::PgUp),
                        (b"6", b'~') => Some(K::PgDn),
                        (b"11", b'~') => Some(K::F1),
                        (_, b'I') | (_, b'O') => Some(K::Focus),
                        _ => None,
                    };
                    if let Some(k) = key {
                        evs.push(Ev::Key(k));
                    }
                }
                i = j + 1;
            }
            b'O' => {
                if i + 2 >= b.len() {
                    break;
                }
                let key = match b[i + 2] {
                    b'A' => Some(K::Up),
                    b'B' => Some(K::Down),
                    b'C' => Some(K::Right),
                    b'D' => Some(K::Left),
                    b'P' => Some(K::F1),
                    _ => None,
                };
                if let Some(k) = key {
                    evs.push(Ev::Key(k));
                }
                i += 3;
            }
            _ => {
                evs.push(Ev::Key(K::Esc));
                i += 1;
            }
        }
    }
    buf.drain(..i);
    if flush {
        buf.clear();
    }
    evs
}

// ---- frame encoding ---------------------------------------------------

/// Encode `nr` cell rows of the canvas as one positioned inline image.
fn encode_strip(
    canvas: &[u8],
    width: i64,
    g: Geom,
    r0: i64,
    nr: i64,
    origin: (i64, i64),
    tmux: bool,
    shrink: i64,
) -> Vec<u8> {
    let line = (width * 3) as usize;
    let px = &canvas[(r0 * g.ch) as usize * line..((r0 + nr) * g.ch) as usize * line];
    let (mut w, mut h) = (width as usize, (nr * g.ch) as usize);
    // While scrolling, send a smaller image and let the terminal stretch it
    // over the same cells: far less for the terminal to decode per frame.
    let small;
    let px = if shrink > 1 && w >= shrink as usize && h >= shrink as usize {
        let f = shrink as usize;
        let (sw, sh) = (w / f, h / f);
        let mut buf = vec![0u8; sw * sh * 3];
        let area = (f * f) as u32;
        for y in 0..sh {
            for x in 0..sw {
                let mut sum = [0u32; 3];
                for dy in 0..f {
                    let at = (y * f + dy) * line + x * f * 3;
                    for p in px[at..at + f * 3].chunks_exact(3) {
                        sum[0] += p[0] as u32;
                        sum[1] += p[1] as u32;
                        sum[2] += p[2] as u32;
                    }
                }
                let o = (y * sw + x) * 3;
                buf[o] = (sum[0] / area) as u8;
                buf[o + 1] = (sum[1] / area) as u8;
                buf[o + 2] = (sum[2] / area) as u8;
            }
        }
        (w, h) = (sw, sh);
        small = buf;
        &small[..]
    } else {
        px
    };
    let mut jpeg = Vec::with_capacity(px.len() / 8);
    let mut enc = jpeg_encoder::Encoder::new(&mut jpeg, if shrink > 1 { 80 } else { 90 });
    enc.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_4_4);
    enc.encode(px, w as u16, h as u16, jpeg_encoder::ColorType::Rgb).expect("jpeg encode");
    let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg);
    // Inside tmux the cursor move must travel in the passthrough too, with
    // every ESC doubled: tmux does not position the real cursor for us.
    let (esc, open, close) = if tmux { ("\x1b\x1b", "\x1bPtmux;", "\x1b\\") } else { ("\x1b", "", "") };
    format!(
        "{open}{esc}[{};{}H{esc}]1337;File=inline=1;size={};width={};height={};\
         preserveAspectRatio=0;doNotMoveCursor=1:{b64}\x07{close}",
        origin.0 + r0 + 1,
        origin.1 + 1,
        jpeg.len(),
        g.cols,
        nr,
    )
    .into_bytes()
}

fn encode_frame(
    canvas: &[u8],
    width: i64,
    g: Geom,
    origin: (i64, i64),
    tmux: bool,
    threads: i64,
    shrink: i64,
) -> Vec<Vec<u8>> {
    let vrows = g.rows - 1;
    let mut n = threads.clamp(1, vrows);
    loop {
        let per = (vrows + n - 1) / n;
        let ranges: Vec<(i64, i64)> =
            (0..vrows).step_by(per as usize).map(|r0| (r0, per.min(vrows - r0))).collect();
        let strips: Vec<Vec<u8>> = std::thread::scope(|s| {
            let handles: Vec<_> = ranges
                .iter()
                .map(|&(r0, nr)| s.spawn(move || encode_strip(canvas, width, g, r0, nr, origin, tmux, shrink)))
                .collect();
            handles.into_iter().map(|h| h.join().expect("encoder thread")).collect()
        });
        if strips.iter().any(|s| s.len() > STRIP_LIMIT) && n < vrows {
            n = (n * 2).min(vrows);
            continue;
        }
        return strips;
    }
}

// ---- viewer -----------------------------------------------------------

impl Viewer {
    fn open(path: &str, page: usize) -> Res<Viewer> {
        let doc = Document::open(path)?;
        let n = doc.page_count()? as usize;
        if n == 0 {
            return Err("document has no pages".into());
        }
        let pane = match (std::env::var("TMUX"), std::env::var("TMUX_PANE")) {
            (Ok(t), Ok(p)) if !t.is_empty() => Some(p),
            _ => None,
        };
        Ok(Viewer {
            path: path.to_string(),
            doc,
            n,
            pno: page.saturating_sub(1).min(n - 1),
            y: 0,
            x: 0,
            fit_page: false,
            zoom: 1.0,
            trim: false,
            invert: false,
            query: String::new(),
            hit: None,
            count: String::new(),
            msg: String::new(),
            back: Vec::new(),
            pages: Vec::new(),
            boxes: HashMap::new(),
            hit_cache: HashMap::new(),
            placed: Vec::new(),
            shown: 0,
            drag: None,
            geom: read_geom(),
            pane,
            tmux: String::new(),
            prompt: None,
            cmd: false,
            search_dir: 1,
            pending: None,
            help: false,
            clear: false,
            debug: std::env::var("TPDF_DEBUG").is_ok(),
            threads: std::thread::available_parallelism().map(|n| n.get() as i64).unwrap_or(4).min(8),
            inbuf: Vec::new(),
            proto: Proto::Iterm,
            need_cells: true,
            // also a 256-colour index, which is how placeholder cells name the image
            image_id: 20 + std::process::id() % 200,
            frame_no: 0,
            frame_files: Vec::new(),
            fast: false,
            sharp: true,
            // TPDF_FAST_PIXELS=0 turns the low-resolution scrolling frames off.
            fast_pixels: std::env::var("TPDF_FAST_PIXELS").ok().and_then(|v| v.parse().ok()).unwrap_or(1_500_000),
            last_draw: Instant::now(),
        })
    }

    /// Where tmux has put this pane and whether it is on screen.
    fn read_tmux(&self) -> String {
        let Some(pane) = &self.pane else { return String::new() };
        Command::new("tmux")
            .args(["display-message", "-p", "-t", pane, TMUX_FMT])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_else(|_| self.tmux.clone())
    }

    /// Which image protocol the terminal on the other end speaks. Inside tmux
    /// the environment describes whatever terminal started the server, so ask
    /// tmux about the client that is attached right now.
    fn detect_proto(&self) -> Proto {
        if let Ok(v) = std::env::var("TPDF_PROTOCOL") {
            return match v.as_str() {
                "kitty" => Proto::Kitty,
                "none" => Proto::None,
                _ => Proto::Iterm,
            };
        }
        if self.pane.is_some() {
            let client = self.tmux.split_once('|').map(|(_, c)| c).unwrap_or("");
            return proto_from_name(client).unwrap_or(Proto::None);
        }
        let env = ["TERM_PROGRAM", "TERM"].map(|k| std::env::var(k).unwrap_or_default()).join(" ");
        if std::env::var("KITTY_WINDOW_ID").is_ok() {
            return Proto::Kitty;
        }
        proto_from_name(&env).unwrap_or(Proto::None)
    }

    /// Hand a frame to a kitty-protocol terminal as a raw RGB file: nothing
    /// large goes through the pty, and there is nothing to decode.
    fn kitty_frame(&mut self, canvas: &[u8], w: i64, h: i64, shrink: i64) -> Res<Vec<u8>> {
        let (cols, rows) = (self.geom.cols, self.geom.rows - 1);
        let small;
        let (px, pw, ph) = if shrink > 1 {
            let (buf, sw, sh) = shrink_rgb(canvas, w as usize, h as usize, shrink as usize);
            small = buf;
            (&small[..], sw, sh)
        } else {
            (canvas, w as usize, h as usize)
        };
        self.frame_no += 1;
        let path = std::env::temp_dir().join(format!(
            "tty-graphics-protocol-tpdf-{}-{}.rgb",
            std::process::id(),
            self.frame_no
        ));
        std::fs::write(&path, px)?;
        self.frame_files.push(path.clone());
        // The terminal reads the file shortly after the command arrives; keep
        // the last few around and remove older ones.
        while self.frame_files.len() > 3 {
            let _ = std::fs::remove_file(self.frame_files.remove(0));
        }
        let mut out =
            kitty_transmit(&path.to_string_lossy(), self.image_id, pw, ph, cols, rows, self.pane.is_some()).into_bytes();
        if shrink == 1 || self.need_cells {
            out.extend_from_slice(kitty_placeholders(self.image_id, cols, rows).as_bytes());
            self.need_cells = false;
        }
        Ok(out)
    }

    /// Remove what the kitty path leaves behind: the image and its files.
    fn cleanup(&mut self) {
        if self.proto == Proto::Kitty {
            let (esc, open, close) =
                if self.pane.is_some() { ("\x1b\x1b", "\x1bPtmux;", "\x1b\\") } else { ("\x1b", "", "") };
            let del = format!("{open}{esc}_Ga=d,d=I,i={},q=2{esc}\\{close}", self.image_id);
            put(del.as_bytes(), &mut self.inbuf);
        }
        for f in self.frame_files.drain(..) {
            let _ = std::fs::remove_file(f);
        }
    }

    /// Top-left cell of this pane on the real terminal (0-based row, col).
    fn origin(&self) -> (i64, i64) {
        let f: Vec<&str> = self.tmux.split_whitespace().collect();
        if f.len() < 4 {
            return (0, 0);
        }
        let lines = if f[3] == "top" && f[2] != "off" { f[2].parse().unwrap_or(1) } else { 0 };
        (f[1].parse::<i64>().unwrap_or(0) + lines, f[0].parse().unwrap_or(0))
    }

    fn view(&self) -> (i64, i64) {
        (self.geom.cols * self.geom.cw, (self.geom.rows - 1) * self.geom.ch)
    }

    // ---- page rendering -------------------------------------------------

    fn page_box(&mut self, pno: usize) -> Res<PageBox> {
        if let Some(b) = self.boxes.get(&(pno, self.trim)) {
            return Ok(*b);
        }
        let page = self.doc.load_page(pno as i32)?;
        let r = page.bounds()?;
        let mut b = PageBox { x0: r.x0, y0: r.y0, x1: r.x1, y1: r.y1, ox: r.x0, oy: r.y0 };
        if self.trim {
            // Find the bounding box of everything that isn't white paper.
            let pix = page.to_pixmap(&Matrix::new_scale(0.5, 0.5), &Colorspace::device_gray(), false, true)?;
            let (w, h, stride) = (pix.width() as usize, pix.height() as usize, pix.stride() as usize);
            let s = pix.samples();
            let (mut minx, mut miny, mut maxx, mut maxy) = (w, h, 0usize, 0usize);
            for y in 0..h {
                let row = &s[y * stride..y * stride + w];
                if let Some(first) = row.iter().position(|&v| v < 245) {
                    let last = row.iter().rposition(|&v| v < 245).unwrap_or(first);
                    minx = minx.min(first);
                    maxx = maxx.max(last);
                    miny = miny.min(y);
                    maxy = y;
                }
            }
            if minx <= maxx && miny <= maxy {
                let pad = 6.0;
                b.x0 = (r.x0 + minx as f32 * 2.0 - pad).max(r.x0);
                b.y0 = (r.y0 + miny as f32 * 2.0 - pad).max(r.y0);
                b.x1 = (r.x0 + maxx as f32 * 2.0 + 2.0 + pad).min(r.x1);
                b.y1 = (r.y0 + maxy as f32 * 2.0 + 2.0 + pad).min(r.y1);
            }
        }
        self.boxes.insert((pno, self.trim), b);
        Ok(b)
    }

    fn page_geom(&mut self, pno: usize) -> Res<PageGeom> {
        let (w, h) = self.view();
        let b = self.page_box(pno)?;
        let (bw, bh) = ((b.x1 - b.x0).max(1.0), (b.y1 - b.y0).max(1.0));
        let mut scale = w as f32 / bw;
        if self.fit_page {
            scale = scale.min(h as f32 / bh);
        }
        scale = (scale * self.zoom).min((MAX_PIXELS / (bw * bh)).sqrt());
        Ok(PageGeom {
            b,
            scale,
            pw: ((bw * scale).round() as i64).max(1),
            ph: ((bh * scale).round() as i64).max(1),
        })
    }

    fn hits(&mut self, pno: usize) -> Res<Rc<Vec<[f32; 4]>>> {
        if self.query.is_empty() {
            return Ok(Rc::new(Vec::new()));
        }
        if let Some(h) = self.hit_cache.get(&pno) {
            return Ok(h.clone());
        }
        let page = self.doc.load_page(pno as i32)?;
        let rects: Vec<[f32; 4]> = page
            .search(&self.query, 500)?
            .iter()
            .map(|q| {
                [
                    q.ul.x.min(q.ll.x),
                    q.ul.y.min(q.ur.y),
                    q.ur.x.max(q.lr.x),
                    q.ll.y.max(q.lr.y),
                ]
            })
            .collect();
        let rects = Rc::new(rects);
        self.hit_cache.insert(pno, rects.clone());
        Ok(rects)
    }

    fn page_img(&mut self, pno: usize) -> Res<Rc<PageImg>> {
        let g = self.page_geom(pno)?;
        let cur = match self.hit {
            Some((p, i)) if p == pno => i as i64,
            _ => -1,
        };
        let key = Key {
            pno,
            scale: g.scale.to_bits(),
            trim: self.trim,
            invert: self.invert,
            query: self.query.clone(),
            cur,
        };
        if let Some(i) = self.pages.iter().position(|(k, _)| *k == key) {
            let entry = self.pages.remove(i);
            let img = entry.1.clone();
            self.pages.push(entry);
            return Ok(img);
        }

        let page = self.doc.load_page(pno as i32)?;
        let pix = page.to_pixmap(&Matrix::new_scale(g.scale, g.scale), &Colorspace::device_rgb(), false, true)?;
        let (sw, sh) = (pix.width() as i64, pix.height() as i64);
        let (stride, comps) = (pix.stride() as usize, pix.n() as usize);
        let src = pix.samples();
        let offx = (((g.b.x0 - g.b.ox) * g.scale).round() as i64).clamp(0, sw);
        let offy = (((g.b.y0 - g.b.oy) * g.scale).round() as i64).clamp(0, sh);
        let mut data = vec![255u8; (g.pw * g.ph * 3) as usize];
        let copy_w = g.pw.min(sw - offx).max(0) as usize;
        if comps == 3 {
            for row in 0..g.ph.min(sh - offy).max(0) {
                let s = (offy + row) as usize * stride + offx as usize * 3;
                let d = (row * g.pw * 3) as usize;
                data[d..d + copy_w * 3].copy_from_slice(&src[s..s + copy_w * 3]);
            }
        }
        if self.invert {
            data.iter_mut().for_each(|v| *v = 255 - *v);
        }
        for (n, r) in self.hits(pno)?.iter().enumerate() {
            let tint: [u16; 3] = if n as i64 == cur { [255, 140, 0] } else { [255, 230, 0] };
            let x0 = (((r[0] - g.b.x0) * g.scale) as i64).clamp(0, g.pw);
            let x1 = (((r[2] - g.b.x0) * g.scale) as i64 + 1).clamp(0, g.pw);
            let y0 = (((r[1] - g.b.y0) * g.scale) as i64).clamp(0, g.ph);
            let y1 = (((r[3] - g.b.y0) * g.scale) as i64 + 1).clamp(0, g.ph);
            for y in y0..y1 {
                let row = &mut data[((y * g.pw + x0) * 3) as usize..((y * g.pw + x1) * 3) as usize];
                for p in row.chunks_exact_mut(3) {
                    for c in 0..3 {
                        p[c] = ((p[c] as u16 + tint[c]) / 2) as u8;
                    }
                }
            }
        }
        let img = Rc::new(PageImg { w: g.pw, data });
        self.pages.push((key, img.clone()));
        if self.pages.len() > CACHE_PAGES {
            self.pages.remove(0);
        }
        Ok(img)
    }

    // ---- frame ----------------------------------------------------------

    /// Carry the scroll offset across page boundaries and clamp it.
    fn normalize(&mut self) -> Res<()> {
        let last = self.n - 1;
        let (w, h) = self.view();
        loop {
            let ph = self.page_geom(self.pno)?.ph;
            if self.y >= ph + GAP && self.pno < last {
                self.y -= ph + GAP;
                self.pno += 1;
            } else if self.y < 0 && self.pno > 0 {
                self.pno -= 1;
                self.y += self.page_geom(self.pno)?.ph + GAP;
            } else {
                break;
            }
        }
        let g = self.page_geom(self.pno)?;
        if self.pno == last {
            self.y = self.y.min((g.ph - h).max(0));
        }
        self.y = self.y.max(0);
        self.x = self.x.clamp(0, (g.pw - w).max(0));
        Ok(())
    }

    /// Build the visible part of the document as one RGB buffer.
    fn compose(&mut self) -> Res<Vec<u8>> {
        let (w, h) = self.view();
        self.normalize()?;
        let mut canvas = vec![if self.invert { 40u8 } else { 128u8 }; (w * h * 3) as usize];
        self.placed.clear();
        let (mut pno, mut src, mut cy) = (self.pno, self.y, 0i64);
        while cy < h && pno < self.n {
            let g = self.page_geom(pno)?;
            if src < g.ph {
                let img = self.page_img(pno)?;
                let rows = (g.ph - src).min(h - cy);
                let (dx, sx, cw) = if g.pw <= w {
                    ((w - g.pw) / 2, 0, g.pw)
                } else {
                    (0, self.x.min(g.pw - w), w)
                };
                for r in 0..rows {
                    let s = (((src + r) * img.w + sx) * 3) as usize;
                    let d = (((cy + r) * w + dx) * 3) as usize;
                    canvas[d..d + (cw * 3) as usize].copy_from_slice(&img.data[s..s + (cw * 3) as usize]);
                }
                self.placed.push(Placed { pno, top: cy - src, bottom: cy + rows, left: dx - sx, g });
                cy += rows + GAP;
            } else {
                cy += g.ph + GAP - src;
            }
            pno += 1;
            src = 0;
        }
        self.shown = self.pno;
        for p in &self.placed {
            self.shown = p.pno;
            if p.bottom >= h / 2 {
                break;
            }
        }
        Ok(canvas)
    }

    fn status(&self, timing: &str) -> Vec<u8> {
        let name = self.path.rsplit('/').next().unwrap_or(&self.path);
        let mut s = match &self.prompt {
            Some(text) => {
                let lead = if self.cmd {
                    ':'
                } else if self.search_dir < 0 {
                    '?'
                } else {
                    '/'
                };
                format!("{lead}{text}\u{2588}")
            }
            None => {
                let mut s = format!(" {name}  {}/{}", self.shown + 1, self.n);
                if self.fit_page || self.zoom != 1.0 {
                    s += &format!("  {} x{:.2}", if self.fit_page { "page" } else { "width" }, self.zoom);
                }
                if !self.query.is_empty() {
                    s += &format!("  {}{}", if self.search_dir < 0 { '?' } else { '/' }, self.query);
                }
                // Like nvim's showcmd: the count and prefix typed so far.
                if !self.count.is_empty() || self.pending.is_some() {
                    s += &format!("  {}{}", self.count, self.pending.map(|c| c as char).unwrap_or(' '));
                }
                s += timing;
                s + "  " + if self.msg.is_empty() { ":help" } else { &self.msg }
            }
        };
        if s.chars().count() as i64 > self.geom.cols - 1 {
            s = s.chars().take((self.geom.cols - 1).max(0) as usize).collect();
        }
        let style = if self.prompt.is_some() { "0" } else { "0;2" };
        format!("\x1b[{};1H\x1b[{style}m{s}\x1b[0m\x1b[K", self.geom.rows).into_bytes()
    }

    fn draw_status(&mut self) {
        let status = self.status("");
        put(&status, &mut self.inbuf);
    }

    fn draw(&mut self) -> Res<()> {
        let mut out: Vec<u8> = Vec::new();
        let proto = self.detect_proto();
        if proto != self.proto {
            self.cleanup();
            self.proto = proto;
            self.clear = true;
        }
        if self.clear {
            out.extend_from_slice(b"\x1b[H\x1b[2J");
            self.clear = false;
            self.need_cells = true;
        }
        if self.proto == Proto::None && !self.help {
            self.sharp = true;
            out.extend_from_slice(
                b"\x1b[H\x1b[2J\r\n tpdf: this terminal cannot display images.\r\n\r\n \
                  Open it in WezTerm or Ghostty (inside or outside tmux).\r\n \
                  If this is wrong, set TPDF_PROTOCOL=iterm or TPDF_PROTOCOL=kitty.\r\n",
            );
            out.extend_from_slice(&self.status(""));
            put(&out, &mut self.inbuf);
            return Ok(());
        }
        if self.help {
            self.need_cells = true;
            out.extend_from_slice(b"\x1b[H\x1b[2J");
            out.extend_from_slice(HELP.replace('\n', "\r\n").as_bytes());
            out.extend_from_slice(b"\r\n press any key");
            put(&out, &mut self.inbuf);
            return Ok(());
        }
        let t0 = Instant::now();
        let canvas = self.compose()?;
        let t1 = Instant::now();
        // A moving frame is shrunk to roughly FAST_PIXELS; a settled one is full size.
        let (w, h) = self.view();
        let shrink = if self.fast && self.fast_pixels > 0 {
            (((w * h) as f64 / self.fast_pixels as f64).sqrt().ceil() as i64).clamp(1, 4)
        } else {
            1
        };
        self.sharp = shrink == 1;
        self.last_draw = Instant::now();
        let strips = if self.proto == Proto::Kitty {
            vec![self.kitty_frame(&canvas, w, h, shrink)?]
        } else {
            encode_frame(
                &canvas,
                w,
                self.geom,
                self.origin(),
                self.pane.is_some(),
                if shrink > 1 { 2 } else { self.threads },
                shrink,
            )
        };
        let timing = if self.debug {
            format!(
                "  render {}ms jpeg {}ms {}KB/{}",
                (t1 - t0).as_millis(),
                t1.elapsed().as_millis(),
                strips.iter().map(Vec::len).sum::<usize>() / 1000,
                strips.len()
            )
        } else {
            String::new()
        };
        for s in &strips {
            out.extend_from_slice(s);
        }
        out.extend_from_slice(&self.status(&timing));
        let t2 = Instant::now();
        put(&out, &mut self.inbuf);
        if self.debug {
            eprintln!(
                "draw t={} page={} y={} x={} sharp={} compose={}ms encode={}ms write={}ms bytes={}",
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0),
                self.pno + 1, self.y, self.x, self.sharp,
                (t1 - t0).as_millis(), (t2 - t1).as_millis(), t2.elapsed().as_millis(), out.len()
            );
        }
        Ok(())
    }

    /// Use idle time to render the page that will scroll in next.
    fn prerender(&mut self) -> Res<()> {
        if let Some(last) = self.placed.last() {
            let next = last.pno + 1;
            if next < self.n {
                self.page_img(next)?;
            }
        }
        Ok(())
    }

    // ---- movement -------------------------------------------------------

    fn goto(&mut self, pno: i64, remember: bool) {
        let pno = pno.clamp(0, self.n as i64 - 1) as usize;
        if remember && pno != self.pno {
            self.back.push((self.pno, self.y));
        }
        self.pno = pno;
        self.y = 0;
    }

    fn scroll(&mut self, dy: i64) -> Res<()> {
        self.y += dy;
        self.normalize()
    }

    /// Apply a change that alters page scale, keeping the reading position.
    fn rescale(&mut self, change: impl FnOnce(&mut Viewer)) -> Res<()> {
        let ph = self.page_geom(self.pno)?.ph;
        let frac = self.y.min(ph) as f64 / ph as f64;
        change(self);
        self.y = (frac * self.page_geom(self.pno)?.ph as f64) as i64;
        Ok(())
    }

    fn search(&mut self, step: i64) -> Res<()> {
        if self.query.is_empty() {
            return Ok(());
        }
        let n = self.n as i64;
        let (start, idx) = match self.hit {
            Some((p, i)) => (p as i64, i as i64),
            None => (self.pno as i64, if step > 0 { -1 } else { 0 }),
        };
        let here = self.hits(start as usize)?;
        let next = idx + step;
        let mut found = None;
        if next >= 0 && (next as usize) < here.len() && (self.hit.is_some() || step > 0) {
            found = Some((start as usize, next as usize));
        } else {
            for i in 1..=n {
                let p = (start + step * i).rem_euclid(n) as usize;
                let h = self.hits(p)?;
                if !h.is_empty() {
                    found = Some((p, if step > 0 { 0 } else { h.len() - 1 }));
                    break;
                }
            }
        }
        match found {
            None => {
                self.hit = None;
                self.msg = format!("not found: {}", self.query);
            }
            Some((p, i)) => {
                self.hit = Some((p, i));
                if p != self.pno {
                    self.back.push((self.pno, self.y));
                }
                let g = self.page_geom(p)?;
                let top = ((self.hits(p)?[i][1] - g.b.y0) * g.scale) as i64;
                self.pno = p;
                self.y = (top - self.view().1 / 3).max(0);
            }
        }
        Ok(())
    }

    fn click(&mut self, cx: i64, cy: i64) -> Res<()> {
        let px = (cx as f32 - 0.5) * self.geom.cw as f32;
        let py = (cy as f32 - 0.5) * self.geom.ch as f32;
        let Some(p) = self.placed.iter().find(|p| (p.top as f32) <= py && py < p.bottom as f32) else {
            return Ok(());
        };
        let x = (px - p.left as f32) / p.g.scale + p.g.b.x0;
        let y = (py - p.top as f32) / p.g.scale + p.g.b.y0;
        let page = self.doc.load_page(p.pno as i32)?;
        for link in page.links()? {
            let r = link.bounds;
            if x >= r.x0 && x < r.x1 && y >= r.y0 && y < r.y1 {
                match link.dest {
                    Some(dest) => self.goto(dest.loc.page_number as i64, true),
                    None => self.msg = link.uri,
                }
                break;
            }
        }
        Ok(())
    }

    // ---- input ----------------------------------------------------------

    fn on_mouse(&mut self, b: i64, cx: i64, cy: i64, press: bool) -> Res<()> {
        let g = self.geom;
        if b & 64 != 0 {
            let down = b & 1 != 0;
            if b & 16 != 0 {
                let f = if down { 1.0 / 1.1 } else { 1.1 };
                self.rescale(|v| v.zoom = (v.zoom * f).clamp(0.2, 8.0))?;
            } else {
                self.scroll(if down { 2 * g.ch } else { -2 * g.ch })?;
            }
        } else if press && b & 32 != 0 {
            // tmux configs often swallow the button press itself (a
            // MouseDown1Pane binding without `send-keys -M`), so a drag may
            // begin with a motion event; a long pause means it is a new drag
            // whose release we never saw.
            let stale = self.drag.as_ref().map_or(true, |d| d.last.elapsed().as_millis() > 400);
            if stale {
                self.drag =
                    Some(Drag { cx, cy, x: self.x, pno: self.pno, y: self.y, moved: false, last: Instant::now() });
            }
            if let Some(d) = &mut self.drag {
                d.moved = d.moved || cx != d.cx || cy != d.cy;
                d.last = Instant::now();
                self.x = d.x - (cx - d.cx) * g.cw;
                self.pno = d.pno;
                self.y = d.y - (cy - d.cy) * g.ch;
            }
        } else if press && b & 3 == 0 {
            self.drag = Some(Drag { cx, cy, x: self.x, pno: self.pno, y: self.y, moved: false, last: Instant::now() });
        } else if !press {
            // A release with no drag in progress is a plain click.
            if !self.drag.take().is_some_and(|d| d.moved) {
                self.click(cx, cy)?;
            }
        }
        Ok(())
    }

    fn start_search(&mut self, text: &str) -> Res<()> {
        self.query = text.to_string();
        self.hit = None;
        self.hit_cache.clear();
        self.search(self.search_dir)
    }

    fn reload(&mut self) -> Res<()> {
        self.doc = Document::open(self.path.as_str())?;
        self.n = (self.doc.page_count()? as usize).max(1);
        self.pages.clear();
        self.boxes.clear();
        self.hit_cache.clear();
        self.hit = None;
        self.pno = self.pno.min(self.n - 1);
        Ok(())
    }

    /// Run a `:` command line. Returns false when the viewer should quit.
    fn command(&mut self, line: &str) -> Res<bool> {
        let line = line.trim();
        let (name, arg) = match line.split_once(char::is_whitespace) {
            Some((n, a)) => (n, a.trim()),
            None => (line, ""),
        };
        if let Some(text) = line.strip_prefix('/') {
            self.search_dir = 1;
            self.start_search(text)?;
        } else if let Some(text) = line.strip_prefix('?') {
            self.search_dir = -1;
            self.start_search(text)?;
        } else if let Ok(page) = name.parse::<i64>() {
            self.goto(page - 1, true);
        } else {
            match name {
                "" => return Ok(true),
                "q" | "q!" | "qa" | "qa!" | "quit" | "x" | "wq" | "exit" => return Ok(false),
                "$" => self.goto(self.n as i64 - 1, true),
                "h" | "help" => self.help = true,
                "next" | "n" => self.goto(self.pno as i64 + 1, false),
                "prev" | "p" => self.goto(self.pno as i64 - 1, false),
                "first" => self.goto(0, true),
                "last" => self.goto(self.n as i64 - 1, true),
                "page" | "goto" if arg.parse::<i64>().is_ok() => {
                    self.goto(arg.parse::<i64>().unwrap_or(1) - 1, true)
                }
                "search" | "find" => self.start_search(arg)?,
                "noh" | "nohlsearch" | "clear" => self.start_search("")?,
                "zoom" => match arg.trim_end_matches('%').parse::<f32>() {
                    // ":zoom 150" and ":zoom 1.5" both mean one and a half times
                    Ok(v) if v > 0.0 => {
                        let z = (if v > 8.0 { v / 100.0 } else { v }).clamp(0.2, 8.0);
                        self.rescale(|s| s.zoom = z)?
                    }
                    _ => {
                        self.msg = "usage: zoom 150".into();
                        return Ok(true);
                    }
                },
                "width" => self.rescale(|v| {
                    v.fit_page = false;
                    v.zoom = 1.0;
                    v.x = 0;
                })?,
                "fit" | "page" => {
                    self.fit_page = arg != "width";
                    self.zoom = 1.0;
                    self.x = 0;
                    if self.fit_page {
                        self.y = 0;
                    }
                }
                "trim" => self.rescale(|v| v.trim = !v.trim)?,
                "invert" | "dark" => self.invert = !self.invert,
                "reload" | "e" | "e!" | "edit" if arg.is_empty() => self.reload()?,
                "set" | "se" => match arg {
                    "dark" | "invert" => self.invert = true,
                    "nodark" | "noinvert" => self.invert = false,
                    "trim" => self.rescale(|v| v.trim = true)?,
                    "notrim" => self.rescale(|v| v.trim = false)?,
                    _ => {
                        self.msg = "usage: set dark | nodark | trim | notrim".into();
                        return Ok(true);
                    }
                },
                "open" | "e" | "edit" => {
                    if !std::path::Path::new(arg).is_file() {
                        self.msg = format!("no such file: {arg}");
                        return Ok(true);
                    }
                    let old = std::mem::replace(&mut self.path, arg.to_string());
                    if let Err(e) = self.reload() {
                        self.path = old;
                        self.reload()?;
                        self.msg = format!("cannot open {arg}: {e}");
                        return Ok(true);
                    }
                    self.pno = 0;
                    self.y = 0;
                    self.back.clear();
                }
                _ => {
                    self.msg = format!("unknown command: {name}  (:help lists them)");
                    return Ok(true);
                }
            }
        }
        if self.msg.is_empty() {
            self.msg = format!(":{line}");
        }
        Ok(true)
    }

    /// Returns false when the viewer should quit.
    fn on_prompt_key(&mut self, key: K) -> Res<bool> {
        let Some(text) = &mut self.prompt else { return Ok(true) };
        match key {
            K::Char(b'\r') | K::Char(b'\n') => {
                let line = self.prompt.take().unwrap_or_default();
                if self.cmd {
                    return self.command(&line);
                }
                self.start_search(&line)?;
            }
            K::Esc | K::Char(3) => self.prompt = None,
            K::Char(0x7f) | K::Char(8) => {
                text.pop();
            }
            K::Char(c) if (0x20..0x7f).contains(&c) => text.push(c as char),
            _ => {}
        }
        Ok(true)
    }

    /// Returns false when the viewer should quit.
    fn on_key(&mut self, key: K) -> Res<bool> {
        if self.help {
            self.help = false;
            self.clear = true;
            return Ok(true);
        }
        if self.prompt.is_some() {
            return self.on_prompt_key(key);
        }
        let g = self.geom;
        let screen = (g.rows - 1) * g.ch;
        if let K::Char(c @ b'0'..=b'9') = key {
            if (c != b'0' || !self.count.is_empty()) && self.pending.is_none() {
                self.count.push(c as char);
                return Ok(true);
            }
        }
        let count = std::mem::take(&mut self.count);
        let times = count.parse::<i64>().unwrap_or(1).clamp(1, 100_000);
        if let Some(prefix) = self.pending.take() {
            match (prefix, key) {
                (b'g', K::Char(b'g')) => self.goto(if count.is_empty() { 0 } else { times - 1 }, true),
                (b'Z', K::Char(b'Z')) | (b'Z', K::Char(b'Q')) => return Ok(false),
                _ => {}
            }
            return Ok(true);
        }
        let step = 3 * g.ch;
        let pan = (g.cols / 8).max(4) * g.cw;
        // With nothing off to the side, h and l turn pages instead of panning.
        let wide = self.page_geom(self.pno)?.pw > self.view().0;
        let page = self.pno as i64;
        match key {
            K::Char(b'q') | K::Char(3) => return Ok(false),
            K::Char(b'j') | K::Down | K::Char(5) => self.scroll(step * times)?,
            K::Char(b'k') | K::Up | K::Char(25) => self.scroll(-step * times)?,
            K::Char(b'd') | K::Char(4) => self.scroll(screen / 2 * times)?,
            K::Char(b'u') | K::Char(21) => self.scroll(-screen / 2 * times)?,
            K::Char(b' ') | K::PgDn | K::Char(6) => self.scroll((screen - 2 * g.ch) * times)?,
            K::Char(b'b') | K::PgUp | K::Char(2) => self.scroll(-(screen - 2 * g.ch) * times)?,
            K::Char(b'l') | K::Right if wide => self.x += pan * times,
            K::Char(b'h') | K::Left if wide => self.x -= pan * times,
            K::Char(b'J') | K::Char(b'l') | K::Right => self.goto(page + times, false),
            K::Char(b'K') | K::Char(b'h') | K::Left => {
                // First press returns to the top of the page being read.
                let to = if self.y > g.ch && times == 1 { page } else { page - times };
                self.goto(to, false)
            }
            K::Char(b'0') | K::Char(b'^') => self.x = 0,
            K::Char(b'$') => self.x = 1 << 40,
            K::Char(b'G') | K::Char(b'\r') | K::Char(b'\n') if !count.is_empty() => self.goto(times - 1, true),
            K::Char(b'g') | K::Char(b'Z') => {
                if let K::Char(c) = key {
                    self.pending = Some(c);
                }
                self.count = count;
            }
            K::Home => self.goto(0, true),
            K::Char(b'G') | K::End => self.goto(self.n as i64 - 1, true),
            K::Char(b'+') | K::Char(b'=') => self.rescale(|v| v.zoom = (v.zoom * 1.1).min(8.0))?,
            K::Char(b'-') | K::Char(b'_') => self.rescale(|v| v.zoom = (v.zoom / 1.1).max(0.2))?,
            K::Char(b'w') => self.rescale(|v| {
                v.fit_page = false;
                v.zoom = 1.0;
                v.x = 0;
            })?,
            K::Char(b'z') => {
                self.fit_page = true;
                self.zoom = 1.0;
                self.x = 0;
                self.y = 0;
            }
            K::Char(b't') => self.rescale(|v| v.trim = !v.trim)?,
            K::Char(b'i') => self.invert = !self.invert,
            K::Char(b'H') => self.x -= pan * times,
            K::Char(b'L') => self.x += pan * times,
            K::Char(c @ (b'/' | b'?' | b':')) => {
                self.cmd = c == b':';
                if !self.cmd {
                    self.search_dir = if c == b'?' { -1 } else { 1 };
                }
                self.prompt = Some(String::new());
            }
            K::Esc => self.start_search("")?,
            K::Char(b'n') => self.search(self.search_dir)?,
            K::Char(b'N') => self.search(-self.search_dir)?,
            K::Char(0x7f) | K::Char(8) | K::Char(15) => {
                if let Some((p, y)) = self.back.pop() {
                    self.pno = p.min(self.n - 1);
                    self.y = y;
                }
            }
            K::Char(b'r') | K::Char(b'R') => self.reload()?,
            K::F1 => self.help = true,
            K::Char(12) => self.clear = true,
            _ => {}
        }
        Ok(true)
    }

    fn run(&mut self) -> Res<()> {
        self.geom = read_geom();
        self.tmux = self.read_tmux();
        self.draw()?;
        let mut idle = 0u32;
        loop {
            // Input may already be waiting: it can arrive while a frame is
            // being written.
            let had = !self.inbuf.is_empty();
            let ready = poll_stdin(if had {
                0
            } else if self.sharp {
                250
            } else {
                SETTLE_MS
            });
            let mut redraw = false;
            let mut status_only = false;
            self.fast = false;
            let geom = read_geom();
            if geom != self.geom {
                self.geom = geom;
                self.tmux = self.read_tmux();
                self.clear = true;
                redraw = true;
            }
            if ready {
                if !read_stdin(&mut self.inbuf) {
                    return Ok(());
                }
                while poll_stdin(0) && read_stdin(&mut self.inbuf) {}
            }
            let mut events = parse(&mut self.inbuf, false);
            if events.is_empty() && !self.inbuf.is_empty() {
                // Half an escape sequence: give the rest a moment to arrive.
                if poll_stdin(30) {
                    continue;
                }
                events = parse(&mut self.inbuf, true);
            }
            let active = ready || had;
            if active {
                idle = 0;
            } else {
                idle += 1;
            }
            if !events.is_empty() {
                self.msg.clear();
            }
            if self.debug && !events.is_empty() {
                eprintln!("events {events:?}");
            }
            for ev in events {
                if ev == Ev::Key(K::Focus) {
                    // The pane gained or lost focus and tmux has just
                    // repainted over the picture: send it again, sharp.
                    self.tmux = self.read_tmux();
                    redraw = true;
                    continue;
                }
                // Typing in the search prompt only changes the status row.
                let typing = self.prompt.is_some() || matches!(ev, Ev::Key(K::Char(b'/' | b'?' | b':')));
                match ev {
                    Ev::Key(k) => {
                        if !self.on_key(k)? {
                            return Ok(());
                        }
                    }
                    Ev::Mouse { b, x, y, press } => {
                        if !self.help && self.prompt.is_none() {
                            self.on_mouse(b, x, y, press)?;
                        }
                    }
                }
                if typing && self.prompt.is_some() && !self.help {
                    status_only = true;
                } else {
                    redraw = true;
                    self.fast = true;
                }
            }
            if !active {
                if !self.sharp && !self.help {
                    redraw = true; // scrolling stopped: replace the soft frame
                }
                if idle == 2 && !self.help {
                    self.prerender()?;
                }
                // tmux repaints the pane without telling us (window switch,
                // layout change, copy mode): notice and put the image back.
                if idle % 2 == 0 {
                    let state = self.read_tmux();
                    if state != self.tmux {
                        // A focus change alone needs the picture put back but
                        // nothing erased; anything else may have moved the pane.
                        let layout = |s: &str| {
                            let head = s.split('|').next().unwrap_or("");
                            head.rsplit_once(' ').map(|(a, _)| a.to_string())
                        };
                        self.clear = layout(&state) != layout(&self.tmux);
                        self.tmux = state;
                        self.fast = false;
                        redraw = true;
                    }
                }
            }
            if redraw {
                if self.fast {
                    // Don't send frames faster than the terminal can show them.
                    let since = self.last_draw.elapsed().as_millis() as i32;
                    if since < FRAME_MS {
                        poll_stdin(FRAME_MS - since);
                    }
                }
                self.draw()?;
            } else if status_only {
                self.draw_status();
            }
        }
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        println!("usage: tpdf FILE.pdf [PAGE]\n\n{HELP}");
        std::process::exit(if args.is_empty() { 2 } else { 0 });
    }
    // Tolerate an unquoted file name with spaces, plus an optional page number.
    let mut page = 1;
    if args.len() > 1 && !std::path::Path::new(&args.join(" ")).is_file() {
        if let Ok(p) = args[args.len() - 1].parse::<usize>() {
            page = p;
            args.pop();
        }
    }
    let path = args.join(" ");
    if !std::path::Path::new(&path).is_file() {
        eprintln!("tpdf: no such file: {path}");
        std::process::exit(1);
    }
    if unsafe { libc::isatty(0) == 0 || libc::isatty(1) == 0 } {
        eprintln!("tpdf: needs a terminal");
        std::process::exit(1);
    }
    let result = Viewer::open(&path, page).and_then(|mut viewer| {
        let turned_on = enable_focus_events(&viewer.pane);
        let result = {
            let _raw = RawMode::enter();
            let result = viewer.run();
            viewer.cleanup();
            result
        };
        if turned_on {
            let _ = Command::new("tmux").args(["set-option", "-g", "focus-events", "off"]).status();
        }
        result
    });
    if let Err(e) = result {
        eprintln!("tpdf: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_keys_and_mouse() {
        let mut buf = b"j\x1b[B\x1b[<65;10;12M\x1b[6~\x1bOA".to_vec();
        assert_eq!(
            parse(&mut buf, false),
            vec![
                Ev::Key(K::Char(b'j')),
                Ev::Key(K::Down),
                Ev::Mouse { b: 65, x: 10, y: 12, press: true },
                Ev::Key(K::PgDn),
                Ev::Key(K::Up),
            ]
        );
        assert!(buf.is_empty());
    }

    #[test]
    fn keeps_a_split_escape_sequence_until_the_rest_arrives() {
        let mut buf = b"k\x1b[<64;3".to_vec();
        assert_eq!(parse(&mut buf, false), vec![Ev::Key(K::Char(b'k'))]);
        buf.extend_from_slice(b";4M");
        assert_eq!(parse(&mut buf, false), vec![Ev::Mouse { b: 64, x: 3, y: 4, press: true }]);
    }

    #[test]
    fn lone_escape_only_counts_once_input_stops() {
        let mut buf = b"\x1b".to_vec();
        assert!(parse(&mut buf, false).is_empty());
        assert_eq!(parse(&mut buf, true), vec![Ev::Key(K::Esc)]);
        assert!(buf.is_empty());
    }

    #[test]
    fn picks_the_protocol_from_the_terminal_name() {
        assert_eq!(proto_from_name("xterm-256color|WezTerm 20240203-110809"), Some(Proto::Iterm));
        assert_eq!(proto_from_name("xterm-ghostty|ghostty 1.2.0"), Some(Proto::Kitty));
        assert_eq!(proto_from_name("Apple_Terminal xterm-256color"), Some(Proto::None));
        assert_eq!(proto_from_name("xterm-256color|"), None);
    }

    #[test]
    fn kitty_commands_follow_the_protocol() {
        let direct = kitty_transmit("/tmp/a.rgb", 42, 300, 200, 80, 24, false);
        assert_eq!(direct, "\x1b_Ga=T,U=1,q=2,f=24,t=f,i=42,s=300,v=200,c=80,r=24;L3RtcC9hLnJnYg==\x1b\\");
        let wrapped = kitty_transmit("/tmp/a.rgb", 42, 300, 200, 80, 24, true);
        assert!(wrapped.starts_with("\x1bPtmux;\x1b\x1b_Ga=T,U=1,"));
        assert!(wrapped.ends_with("\x1b\x1b\\\x1b\\"));
        let cells = kitty_placeholders(42, 3, 2);
        assert_eq!(
            cells,
            "\x1b[1;1H\x1b[38;5;42m\u{10EEEE}\u{305}\u{305}\u{10EEEE}\u{10EEEE}\
             \x1b[2;1H\x1b[38;5;42m\u{10EEEE}\u{30D}\u{305}\u{10EEEE}\u{10EEEE}\x1b[39m"
        );
    }

    #[test]
    fn shrinking_averages_blocks() {
        let px = [0u8, 0, 0, 100, 100, 100, 200, 200, 200, 100, 100, 100];
        assert_eq!(shrink_rgb(&px, 2, 2, 2), (vec![100, 100, 100], 1, 1));
    }

    #[test]
    fn strips_are_positioned_inside_tmux_passthrough() {
        let g = Geom { rows: 5, cols: 4, cw: 8, ch: 16 };
        let canvas = vec![200u8; (4 * 8 * 4 * 16 * 3) as usize];
        let strips = encode_frame(&canvas, 32, g, (2, 10), true, 2, 1);
        assert_eq!(strips.len(), 2);
        let s = String::from_utf8_lossy(&strips[1]);
        assert!(s.starts_with("\x1bPtmux;\x1b\x1b[5;11H\x1b\x1b]1337;File=inline=1;"));
        assert!(s.contains(";width=4;height=2;"));
        assert!(s.ends_with("\x07\x1b\\"));
        let plain = String::from_utf8_lossy(&encode_frame(&canvas, 32, g, (0, 0), false, 1, 1)[0]).to_string();
        assert!(plain.starts_with("\x1b[1;1H\x1b]1337;File=inline=1;"));
        assert!(plain.contains(";width=4;height=4;"));
    }
}
