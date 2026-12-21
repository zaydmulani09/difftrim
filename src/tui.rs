use crate::ddmin::Outcome;
use std::collections::VecDeque;
use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub enum WorkerStatus {
    Idle,
    Busy { atoms: usize, since: Instant, attempt: u32 },
}

#[derive(Clone, Debug)]
pub struct Level {
    pub name: &'static str,
    pub start: usize,
    pub cur: usize,
    pub granularity: usize,
    pub state: LevelState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LevelState {
    Waiting,
    Active,
    Done,
    Skipped,
}

#[derive(Clone, Debug, Default)]
pub struct Best {
    pub hunks: usize,
    pub plus: usize,
    pub minus: usize,
    pub files: Vec<(String, usize, usize)>,
}

pub struct Ui {
    pub range: String,
    pub cmd: String,
    pub summary: String,
    pub phase: String,
    pub levels: Vec<Level>,
    pub tests: usize,
    pub fails: usize,
    pub passes: usize,
    pub unresolved: usize,
    pub cached: usize,
    pub closures: usize,
    pub workers: Vec<WorkerStatus>,
    pub best: Option<Best>,
    pub recent: VecDeque<(usize, Outcome, usize, f64)>,
    pub start: Instant,
    pub test_secs: f64,
}

impl Ui {
    pub fn new(range: String, cmd: String, summary: String, jobs: usize) -> Ui {
        Ui {
            range,
            cmd,
            summary,
            phase: "starting".into(),
            levels: Vec::new(),
            tests: 0,
            fails: 0,
            passes: 0,
            unresolved: 0,
            cached: 0,
            closures: 0,
            workers: vec![WorkerStatus::Idle; jobs],
            best: None,
            recent: VecDeque::new(),
            start: Instant::now(),
            test_secs: 0.0,
        }
    }

    pub fn record(&mut self, outcome: Outcome, atoms: usize, secs: f64) {
        self.tests += 1;
        self.test_secs += secs;
        match outcome {
            Outcome::Fail => self.fails += 1,
            Outcome::Pass => self.passes += 1,
            Outcome::Unresolved => self.unresolved += 1,
        }
        self.recent.push_front((self.tests, outcome, atoms, secs));
        self.recent.truncate(4);
    }
}

const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn clock(d: Duration) -> String {
    let s = d.as_secs_f64();
    format!("{:02}:{:04.1}", (s / 60.0) as u64, s % 60.0)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn unit_word(level: &str, n: usize) -> String {
    match level {
        "files" => plural(n, "file", "files"),
        "hunks" => plural(n, "hunk", "hunks"),
        _ => plural(n, "piece", "pieces"),
    }
}

fn outcome_tag(o: Outcome) -> &'static str {
    match o {
        Outcome::Fail => "\x1b[1;31mFAIL\x1b[0m",
        Outcome::Pass => "\x1b[32mpass\x1b[0m",
        Outcome::Unresolved => "\x1b[33munres\x1b[0m",
    }
}

fn trunc(s: &str, w: usize) -> String {
    if s.chars().count() <= w {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(w.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

pub fn render(ui: &Ui, frame: usize, width: usize) -> Vec<String> {
    let w = width.clamp(60, 120);
    let mut out = Vec::new();
    let el = clock(ui.start.elapsed());
    let head = format!(" \x1b[1;36mdifftrim\x1b[0m  {}  \x1b[2m{}\x1b[0m", ui.range, trunc(&ui.cmd, w.saturating_sub(40)));
    let vis = 12 + ui.range.chars().count() + trunc(&ui.cmd, w.saturating_sub(40)).chars().count();
    let pad = w.saturating_sub(vis + el.len() + 1);
    out.push(format!("{head}{}{el}", " ".repeat(pad)));
    out.push(format!(" \x1b[2mchange\x1b[0m  {}", ui.summary));
    out.push(String::new());
    let bar_w = 34usize;
    let maxs = ui.levels.iter().map(|l| l.start).max().unwrap_or(1).max(1);
    for (i, l) in ui.levels.iter().enumerate() {
        let indent = if i == 0 { " ".to_string() } else { format!(" {}└─", "   ".repeat(i - 1)) };
        let icon = match l.state {
            LevelState::Done => "\x1b[32m✔\x1b[0m".to_string(),
            LevelState::Active => format!("\x1b[36m{}\x1b[0m", SPIN[frame % SPIN.len()]),
            LevelState::Skipped => "\x1b[2m–\x1b[0m".to_string(),
            LevelState::Waiting => "\x1b[2m○\x1b[0m".to_string(),
        };
        let (full, cur) = if l.state == LevelState::Waiting { (0, 0) } else {
            let full = ((l.start as f64 / maxs as f64) * bar_w as f64).ceil() as usize;
            let cur = ((l.cur as f64 / maxs as f64) * bar_w as f64).ceil() as usize;
            (full.max(1), cur.max(1).min(full.max(1)))
        };
        let bar = format!(
            "\x1b[36m{}\x1b[0m\x1b[2m{}\x1b[0m{}",
            "━".repeat(cur),
            "╌".repeat(full - cur),
            " ".repeat(bar_w - full)
        );
        let right = match l.state {
            LevelState::Waiting => "\x1b[2mwaiting\x1b[0m".to_string(),
            LevelState::Skipped => "\x1b[2mskipped\x1b[0m".to_string(),
            LevelState::Done => format!("{:>4} → \x1b[1m{}\x1b[0m", l.start, unit_word(l.name, l.cur)),
            LevelState::Active => format!("{:>4} → \x1b[1m{}\x1b[0m  \x1b[2msplit into {}\x1b[0m", l.start, unit_word(l.name, l.cur), l.granularity),
        };
        out.push(format!("{indent}{icon} {:<6} {bar} {right}", l.name));
    }
    out.push(String::new());
    out.push(format!(
        " \x1b[2mtests\x1b[0m  \x1b[1m{}\x1b[0m run   \x1b[31m{}\x1b[0m fail   \x1b[32m{}\x1b[0m pass   \x1b[33m{}\x1b[0m unresolved   {} cached   {} widened",
        ui.tests, ui.fails, ui.passes, ui.unresolved, ui.cached, ui.closures
    ));
    match &ui.best {
        Some(b) => {
            let lines = b.plus.max(b.minus);
            out.push(format!(
                " \x1b[2mbest\x1b[0m   \x1b[1m{}\x1b[0m changed in {}, {}",
                plural(lines, "line", "lines"),
                plural(b.files.len(), "file", "files"),
                plural(b.hunks, "hunk", "hunks")
            ));
            for (k, (p, pl, mi)) in b.files.iter().take(3).enumerate() {
                let tee = if k + 1 == b.files.len().min(3) { "└─" } else { "├─" };
                out.push(format!("        {tee} {}  \x1b[32m+{pl}\x1b[0m \x1b[31m-{mi}\x1b[0m", trunc(p, w - 30)));
            }
            if b.files.len() > 3 {
                out.push(format!("           \x1b[2m… {} more files\x1b[0m", b.files.len() - 3));
            }
        }
        None => out.push(" \x1b[2mbest\x1b[0m   \x1b[2m(baseline)\x1b[0m".into()),
    }
    out.push(String::new());
    out.push(format!(" \x1b[2mworkers\x1b[0m  \x1b[2m{}\x1b[0m", ui.phase));
    for (i, ws) in ui.workers.iter().enumerate() {
        let line = match ws {
            WorkerStatus::Idle => format!("   w{i}  \x1b[2m· idle\x1b[0m"),
            WorkerStatus::Busy { atoms, since, attempt } => {
                let retry = if *attempt > 1 { format!("  \x1b[33mretry {}\x1b[0m", attempt - 1) } else { String::new() };
                format!(
                    "   w{i}  \x1b[36m{}\x1b[0m testing {:<14} {:>5.1}s{retry}",
                    SPIN[(frame + i * 3) % SPIN.len()],
                    plural(*atoms, "piece", "pieces"),
                    since.elapsed().as_secs_f64()
                )
            }
        };
        out.push(line);
    }
    if !ui.recent.is_empty() {
        let items: Vec<String> = ui
            .recent
            .iter()
            .map(|(n, o, a, s)| format!("#{n} {} {}p {:.1}s", outcome_tag(*o), a, s))
            .collect();
        out.push(String::new());
        out.push(format!(" \x1b[2mrecent\x1b[0m   {}", items.join("   ")));
    }
    out
}

pub struct Screen {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

pub fn term_width() -> usize {
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(2, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0 {
            return ws.ws_col as usize;
        }
    }
    100
}

pub fn is_tty() -> bool {
    std::io::stderr().is_terminal()
}

impl Screen {
    pub fn start(ui: Arc<Mutex<Ui>>) -> Screen {
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let handle = thread::spawn(move || {
            let mut frame = 0usize;
            let mut prev = 0usize;
            let mut err = std::io::stderr();
            let _ = write!(err, "\x1b[?25l");
            loop {
                let done = s2.load(Ordering::SeqCst);
                let lines = { render(&ui.lock().unwrap(), frame, term_width().saturating_sub(1)) };
                let mut buf = String::new();
                if prev > 0 {
                    buf.push_str(&format!("\x1b[{prev}A"));
                }
                for l in &lines {
                    buf.push_str("\r\x1b[2K");
                    buf.push_str(l);
                    buf.push('\n');
                }
                for _ in lines.len()..prev {
                    buf.push_str("\r\x1b[2K\n");
                }
                let extra = prev.saturating_sub(lines.len());
                if extra > 0 {
                    buf.push_str(&format!("\x1b[{extra}A"));
                }
                prev = lines.len();
                let _ = err.write_all(buf.as_bytes());
                let _ = err.flush();
                if done {
                    break;
                }
                frame += 1;
                thread::sleep(Duration::from_millis(90));
            }
            let _ = write!(err, "\x1b[?25h");
            let _ = err.flush();
        });
        Screen { stop, handle: Some(handle) }
    }

    pub fn finish(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.finish();
    }
}
