//! Milestone 1: a bare terminal window, to test drawing before the rest is built.
//!
//!   cargo run --release --example bare                 a local PowerShell to type into
//!   cargo run --release --example bare -- --bench      times full redraws, then closes
//!   cargo run --release --example bare -- --bench 200x50
//!
//! Add --cpu to draw with the CPU.
//!
//! The local shell exists only for this test. It is not part of the app.

use std::{
    cell::RefCell,
    io::{Read, Write},
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, Bounds, Context, FocusHandle, IntoElement, KeyDownEvent, Render, ScrollDelta,
    ScrollEvent, Window, WindowBounds, WindowOptions, canvas, div, prelude::*, px, size,
};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use shellhero::terminal_view::Painter;
use shellhero_core::term::Term;

const WARMUP: usize = 60;
const FRAMES: usize = 1200;

struct Shell {
    master: Box<dyn MasterPty + Send>,
    input: Box<dyn Write + Send>,
}

#[derive(Default)]
struct Bench {
    n: usize,
    last: Option<Instant>,
    feed: Vec<f64>,
    build: Vec<f64>,
    paint: Vec<f64>,
    gap: Vec<f64>,
}

struct State {
    term: Term,
    painter: Option<Painter>,
    grid: (u16, u16),
    fixed: Option<(u16, u16)>,
    shell: Option<Shell>,
    bench: Option<Bench>,
}

struct Bare {
    state: Rc<RefCell<State>>,
    focus: FocusHandle,
}

/// A full screen where every cell changes each frame, with frequent colour changes.
fn busy_screen(cols: u16, rows: u16, n: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(usize::from(cols) * usize::from(rows) * 4);
    let mut seed = n as u32 * 7919 + 1;
    for y in 0..rows {
        let _ = write!(out, "\x1b[{};1H", y + 1);
        for x in 0..cols {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            if x % 6 == 0 {
                let _ = write!(out, "\x1b[0;38;5;{}m", 17 + (seed >> 16) % 200);
                if x % 24 == 0 {
                    let _ = write!(out, "\x1b[48;5;{}m", 232 + (seed >> 9) % 8);
                }
            }
            out.push(b'!' + ((seed >> 16) % 94) as u8);
        }
    }
    out
}

/// A still page for checking how text looks.
const SAMPLE: &str = concat!(
    "\x1b[1mBold\x1b[0m \x1b[3mitalic\x1b[0m \x1b[4munderline\x1b[0m \x1b[9mstrike\x1b[0m \x1b[7minverse\x1b[0m \x1b[2mfaint\x1b[0m plain 0O 1lI {}[]() => != ~^\r\n\r\n",
    "┌──────────┬──────────┐  ╔══════╦══════╗  ╭─────╮\r\n",
    "│ single   │ lines    │  ║ dbl  ║ line ║  │ arc │\r\n",
    "├──────────┼──────────┤  ╠══════╬══════╣  ╰─────╯\r\n",
    "│ joined   │ cleanly? │  ║      ║      ║  ░░▒▒▓▓██\r\n",
    "└──────────┴──────────┘  ╚══════╩══════╝  ▁▂▃▄▅▆▇█\r\n\r\n",
    "|1234567890|1234567890|\r\n",
    "|你好世界ab|日本語한글|  wide\r\n",
    "|👍🎉🚀❤️👩‍💻|cafe\u{301} naïve|  emoji and accents\r\n",
    "|   |  powerline symbols (depends on font)\r\n\r\n",
    "\x1b[30;47m 0 \x1b[31;40m 1 \x1b[32m 2 \x1b[33m 3 \x1b[34m 4 \x1b[35m 5 \x1b[36m 6 \x1b[37m 7 \x1b[0m",
    "\x1b[90m 8 \x1b[91m 9 \x1b[92m a \x1b[93m b \x1b[94m c \x1b[95m d \x1b[96m e \x1b[97m f \x1b[0m\r\n",
    "\x1b[41m   \x1b[42m   \x1b[43m   \x1b[44m   \x1b[45m   \x1b[46m   \x1b[0m \x1b[38;2;255;120;0m24-bit orange\x1b[0m\r\n\r\n",
    "user@web-1:~$ "
);

fn report(b: &Bench, grid: (u16, u16), window: &Window, cx: &App) {
    let line = |name: &str, v: &[f64]| {
        let mut s = v.to_vec();
        s.sort_by(f64::total_cmp);
        let p = |q: f64| s[((s.len() - 1) as f64 * q) as usize];
        println!(
            "{name:<34} avg {:6.2}  p50 {:6.2}  p95 {:6.2}  p99 {:6.2}  max {:6.2} ms",
            s.iter().sum::<f64>() / s.len() as f64,
            p(0.5),
            p(0.95),
            p(0.99),
            s[s.len() - 1]
        );
    };
    println!(
        "grid {}x{} = {} cells, scale {}, refresh {:?}, gpu {:?}",
        grid.0,
        grid.1,
        u32::from(grid.0) * u32::from(grid.1),
        window.scale_factor(),
        window.refresh_interval(cx),
        window.gpu_specs(),
    );
    line("terminal reads the output", &b.feed);
    line("build frame", &b.build);
    line("paint", &b.paint);
    let work: Vec<f64> =
        (0..b.paint.len()).map(|i| b.feed[i] + b.build[i] + b.paint[i]).collect();
    line("our work per frame, total", &work);
    line("time between frames on screen", &b.gap);
    let avg = b.gap.iter().sum::<f64>() / b.gap.len() as f64;
    println!("frames per second {:.1}", 1000. / avg);
    let slow: Vec<String> = (0..b.gap.len())
        .filter(|&i| b.gap[i] > 12.)
        .map(|i| format!("{i}:{:.0}(work {:.1})", b.gap[i], if i == 0 { 0. } else { work[i - 1] }))
        .collect();
    println!("frames over 12 ms: {} {}", slow.len(), slow.iter().take(60).cloned().collect::<Vec<_>>().join(" "));
}

impl State {
    fn fit(&mut self, area: Bounds<gpui_kit::Pixels>, window: &Window) {
        if self.painter.as_ref().is_none_or(|p| p.is_stale(window)) {
            self.painter = Some(Painter::new("Consolas", 11., window));
            self.grid = (0, 0);
        }
        let p = self.painter.as_ref().unwrap();
        let grid = self.fixed.unwrap_or_else(|| p.grid(area.size));
        if grid != self.grid {
            self.grid = grid;
            let (w, h) = p.cell_px();
            self.term.resize(grid.0, grid.1, w, h).expect("resize terminal");
            if let Some(shell) = &self.shell {
                let _ = shell.master.resize(PtySize {
                    cols: grid.0,
                    rows: grid.1,
                    pixel_width: 0,
                    pixel_height: 0,
                });
            }
        }
    }

    fn reply(&mut self) {
        let data = self.term.take_replies();
        if let Some(shell) = &mut self.shell
            && !data.is_empty()
        {
            let _ = shell.input.write_all(&data);
        }
    }
}

impl Render for Bare {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (before, state) = (self.state.clone(), self.state.clone());
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                let k = &e.keystroke;
                let bytes: Vec<u8> = match k.key.as_str() {
                    "enter" => b"\r".to_vec(),
                    "backspace" => b"\x7f".to_vec(),
                    "tab" => b"\t".to_vec(),
                    "escape" => b"\x1b".to_vec(),
                    "up" => b"\x1b[A".to_vec(),
                    "down" => b"\x1b[B".to_vec(),
                    "right" => b"\x1b[C".to_vec(),
                    "left" => b"\x1b[D".to_vec(),
                    "space" => b" ".to_vec(),
                    key if k.modifiers.control && key.len() == 1 => {
                        vec![key.as_bytes()[0] & 0x1f]
                    }
                    _ => k.key_char.clone().unwrap_or_default().into_bytes(),
                };
                if let Some(shell) = &mut this.state.borrow_mut().shell {
                    let _ = shell.input.write_all(&bytes);
                }
                cx.stop_propagation();
            }))
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                let lines = match e.delta {
                    ScrollDelta::Lines(p) => p.y,
                    ScrollDelta::Pixels(p) => f32::from(p.y) / 20.,
                };
                let _ = this.state.borrow_mut().term.scroll(-lines.round() as isize);
                cx.notify();
            }))
            .child(
                canvas(
                    move |area, window, _| before.borrow_mut().fit(area, window),
                    move |area, (), window, cx| {
                        let s = &mut *state.borrow_mut();
                        let start = Instant::now();
                        if let Some(b) = &s.bench {
                            let data = busy_screen(s.grid.0, s.grid.1, b.n);
                            let t = Instant::now();
                            s.term.write(&data);
                            let fed = t.elapsed();
                            let b = s.bench.as_mut().unwrap();
                            if b.n >= WARMUP {
                                b.feed.push(fed.as_secs_f64() * 1e3);
                                b.gap.push((start - b.last.unwrap()).as_secs_f64() * 1e3);
                            }
                            b.last = Some(start);
                        }
                        let t = Instant::now();
                        let frame = s.term.frame().expect("build frame");
                        let built = t.elapsed();
                        let t = Instant::now();
                        s.painter.as_mut().unwrap().paint(&frame, area, true, None, window, cx);
                        let painted = t.elapsed();
                        if let Some(b) = &mut s.bench {
                            if b.n >= WARMUP {
                                b.build.push(built.as_secs_f64() * 1e3);
                                b.paint.push(painted.as_secs_f64() * 1e3);
                            }
                            b.n += 1;
                            if b.n == WARMUP + FRAMES {
                                report(b, s.grid, window, cx);
                                cx.quit();
                            } else {
                                window.request_animation_frame();
                            }
                        }
                    },
                )
                .size_full(),
            )
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let bench = args.iter().any(|a| a == "--bench");
    if args.iter().any(|a| a == "--cpu") {
        gpui_renderer_d3d11::force_software_rendering();
    }
    let sample = args.iter().any(|a| a == "--sample");
    let fixed = args.iter().find_map(|a| {
        let (c, r) = a.split_once('x')?;
        Some((c.parse().ok()?, r.parse().ok()?))
    });

    gpui_kit::application().run(move |cx: &mut App| {
        gpui_kit::init(cx);
        let (output, received) = async_channel::bounded::<Vec<u8>>(16);
        let shell = (!bench && !sample).then(|| {
            let pty = native_pty_system()
                .openpty(PtySize { cols: 100, rows: 30, pixel_width: 0, pixel_height: 0 })
                .expect("open local shell");
            pty.slave.spawn_command(CommandBuilder::new("powershell.exe")).expect("start PowerShell");
            let mut reader = pty.master.try_clone_reader().expect("read local shell");
            let input = pty.master.take_writer().expect("write to local shell");
            std::thread::spawn(move || {
                let mut buf = vec![0; 64 * 1024];
                // The channel is small on purpose: a flood waits here instead of piling up.
                while let Ok(n @ 1..) = reader.read(&mut buf) {
                    if output.send_blocking(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            });
            Shell { master: pty.master, input }
        });
        let mut term = Term::new(100, 30, 10_000).expect("create terminal");
        if sample {
            term.write(SAMPLE.as_bytes());
        }
        let state = Rc::new(RefCell::new(State {
            term,
            painter: None,
            grid: (0, 0),
            fixed,
            shell,
            bench: bench.then(Bench::default),
        }));
        let bounds = Bounds::centered(None, size(px(1000.), px(640.)), cx);
        let options = WindowOptions {
            window_bounds: Some(if bench {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            }),
            // GPUI would otherwise drop to 30 frames per second behind other windows.
            inactive_frame_interval: None,
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            let view = cx.new(|cx| Bare { state: state.clone(), focus: cx.focus_handle() });
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
            let weak = view.downgrade();
            if bench || sample {
                return view;
            }
            cx.spawn(async move |cx| {
                while let Ok(first) = received.recv().await {
                    let start = Instant::now();
                    let alive = weak.update(cx, |_, cx| {
                        let s = &mut *state.borrow_mut();
                        s.term.write(&first);
                        // Take what is waiting, but leave time to draw and handle keys.
                        while start.elapsed() < Duration::from_millis(2)
                            && let Ok(more) = received.try_recv()
                        {
                            s.term.write(&more);
                        }
                        s.reply();
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
            view
        })
        .detach();
        cx.activate(true);
    });
}
