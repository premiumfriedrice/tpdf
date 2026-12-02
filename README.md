# tpdf

A minimal, fast PDF viewer for the terminal. The page fills the whole pane, it
scrolls continuously, and it works inside tmux.

![Course notes open in tpdf on the right, next to a tutoring session on the left, in one tmux window](docs/demo-light.png)

Reading course notes in the right-hand tmux pane while working through them
with a tutor in the left one. `i` switches to dark mode:

![The same layout with tpdf in dark mode](docs/demo-dark.png)

## Why

Terminal PDF viewers tend to fall over inside tmux, or put the page in a small
box with wide margins around it. tpdf does one thing: show the page as large
as the pane allows and let you move around it quickly, with the keyboard or
the mouse.

## Terminal support

| Terminal | Works? | Why / notes |
|---|---|---|
| **WezTerm** | Yes, standalone and in tmux (tested) | Uses the iTerm2 inline-image protocol, which WezTerm supports. |
| **Ghostty** | Yes, standalone and in tmux (tested) | Uses the kitty graphics protocol with Unicode placeholders. |
| **kitty** | Should work (untested) | Same kitty graphics path as Ghostty. |
| **iTerm2** | Should work (untested) | Same inline-image path as WezTerm. |
| **Apple Terminal** (macOS default) | No | It has no image protocol of any kind, so there is no way to draw a page. tpdf shows a message saying so. |
| **Alacritty** | No | No image protocol support. |
| **foot, xterm and other sixel-only terminals** | No | tpdf does not emit sixel: it was too slow through tmux at high resolutions. |
| **Anything else** | Unknown | tpdf only recognises the terminals above. If yours supports one of the two protocols, try `TPDF_PROTOCOL=iterm` or `TPDF_PROTOCOL=kitty`. |

"Tested" means on macOS with tmux 3.7. Linux should work but has not been
tried.

Inside tmux you need passthrough enabled:

```tmux
set -g allow-passthrough on
```

tpdf also uses tmux's `focus-events` option to redraw the moment you switch
panes. If it is off, tpdf turns it on while it runs and off again when it
exits. To leave it on permanently:

```tmux
set -g focus-events on
```

## Install

You need a Rust toolchain and a C compiler (MuPDF is built from source, so the
first build takes a few minutes).

```sh
cargo install --git https://github.com/premiumfriedrice/tpdf
```

Or from a checkout:

```sh
cargo build --release
cp target/release/tpdf ~/.local/bin/
```

## Usage

```sh
tpdf notes.pdf        # open a file
tpdf notes.pdf 12     # open at page 12
```

File names with spaces work with or without quotes.

### Keys

The keys follow nvim wherever nvim has an equivalent, and counts work the same
way (`5j`, `12G`).

| Key | Action |
|---|---|
| `j` / `k`, arrows, wheel | scroll down / up (continuous through the document) |
| `ctrl+e` / `ctrl+y` | scroll down / up |
| `ctrl+d` / `ctrl+u`, `d` / `u` | half screen down / up |
| `ctrl+f` / `ctrl+b`, `space` / `b` | full screen down / up |
| `gg` / `G` | first / last page |
| `12G` or `12gg` | go to page 12 |
| `J` / `K` | next / previous page |
| `h` / `l`, left / right | pan when zoomed in, otherwise previous / next page |
| `0` / `$` | pan to the left / right edge |
| `/text` / `?text` | search forward / backward |
| `n` / `N` | next / previous match |
| `Esc` or `:noh` | stop searching (clear the highlights) |
| `ctrl+o`, backspace | jump back after a search, link or goto |
| `+` / `-`, ctrl+wheel | zoom in / out |
| `w` / `z` | fit width (default) / fit whole page |
| `t` | trim the PDF's own white margins |
| `i` | invert colours (dark mode) |
| click / drag | follow a link / pan |
| `r`, `ctrl+l` | reload file / redraw |
| `q`, `ZZ`, `:q` | quit |
| `F1`, `:help` | help |

### Command line

Press `:` and type; what you type shows on the bottom row. Enter runs it, Esc
cancels.

| Command | Action |
|---|---|
| `:12` `:$` | go to page 12 / the last page |
| `:next` `:prev` `:first` `:last` | move by page |
| `:/text` `:?text` | search forward / backward |
| `:noh` | stop searching (clear the highlights) |
| `:zoom 150` | zoom to 150% of the fitted size |
| `:width` `:fit` | fit width / fit whole page |
| `:set dark` `:set nodark` | dark mode on / off (also `trim` / `notrim`) |
| `:e` | re-read the file |
| `:e other.pdf` | switch to another PDF |
| `:help` | help |
| `:q` `:q!` `:wq` `:x` | quit |

### Environment variables

| Variable | Effect |
|---|---|
| `TPDF_PROTOCOL` | force `iterm` (WezTerm, iTerm2) or `kitty` (Ghostty, kitty) if detection guesses wrong |
| `TPDF_FAST_PIXELS` | size of the reduced frames sent while scrolling (default `1500000`); lower is faster and blurrier, `0` always sends full resolution |
| `TPDF_DEBUG` | show timings on the status row and log each frame to stderr |

## How it works

Pages are rendered with [MuPDF](https://mupdf.com) and the visible part of the
document is composed into one frame.

- **WezTerm / iTerm2:** the frame is cut into strips, JPEG-encoded in
  parallel, and sent with the iTerm2 inline-image protocol. Inside tmux each
  strip travels in a passthrough sequence that carries its own absolute cursor
  position, so tmux never parses or stores the image.
- **Ghostty / kitty:** the frame is written to a temporary file as raw RGB and
  loaded with the kitty graphics protocol. It is placed with Unicode
  placeholder cells, which are ordinary text, so tmux keeps and repaints them
  like anything else.

While you are scrolling, tpdf sends smaller frames and lets the terminal
stretch them, then sends one full-resolution frame as soon as you stop. Output
is non-blocking and input is read while a frame is being written, so key
presses that arrive mid-frame are never lost and cannot stall the viewer.

Inside tmux the terminal is detected from the client that is currently
attached, so one tmux session works from either terminal.

## Limitations

- In WezTerm under tmux, tmux repaints the window when you switch panes, which
  wipes the picture; tpdf puts it back within a few tens of milliseconds, so
  you may see a brief flicker. Ghostty does not have this.
- If the picture is ever wiped by something tpdf cannot detect (a tmux popup,
  for example), press ctrl+l.
- No text selection or copying.
- The kitty-protocol path hands frames to the terminal as local files, so it
  does not work over ssh.

## License

AGPL-3.0-or-later, the same terms as MuPDF, which tpdf links against. See
[LICENSE](LICENSE).
