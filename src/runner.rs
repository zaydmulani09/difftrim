use crate::ddmin::Outcome;
use crate::diff::{ChangeSet, Entry, MODE_LINK};
use crate::git::{git, git_quiet};
use crate::tui::{Ui, WorkerStatus};
use regex::Regex;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Sig {
    pub code: i32,
    pub regex: Option<Regex>,
}

#[derive(Clone, Debug)]
pub struct Raw {
    pub locs: Vec<(String, usize)>,
    pub code: i32,
    pub matched: bool,
    pub timed_out: bool,
    pub secs: f64,
    pub tail: String,
}

impl Raw {
    pub fn classify(&self, sig: &Sig) -> Outcome {
        if self.timed_out {
            return Outcome::Unresolved;
        }
        if self.code == 0 {
            return Outcome::Pass;
        }
        if self.code == sig.code && (sig.regex.is_none() || self.matched) {
            return Outcome::Fail;
        }
        Outcome::Unresolved
    }
}

pub struct Job {
    pub id: u64,
    pub atoms: Vec<usize>,
    pub retries: u32,
}

pub struct JobResult {
    pub id: u64,
    pub worker: usize,
    pub raw: Raw,
    pub outcome: Option<Outcome>,
    pub runs: u32,
}

pub struct Settings {
    pub cmd: Vec<String>,
    pub regex: Option<Regex>,
    pub timeout: RwLock<Duration>,
    pub sig: RwLock<Option<Sig>>,
}

pub struct Pool {
    job_tx: Option<Sender<Job>>,
    pub results: Receiver<JobResult>,
    handles: Vec<thread::JoinHandle<()>>,
}

pub fn worktree_root(common: &Path) -> PathBuf {
    common.join("difftrim")
}

pub fn prepare_worktree(repo: &Path, dir: &Path, base: &str) -> Result<(), String> {
    let ok = dir.join(".git").exists() && git_quiet(dir, &["rev-parse", "--git-dir"]);
    if ok {
        git(dir, &["checkout", "-q", "-f", "--detach", base])?;
        git(dir, &["clean", "-fdq"])?;
        return Ok(());
    }
    if dir.exists() {
        let _ = fs::remove_dir_all(dir);
    }
    let _ = git(repo, &["worktree", "prune"]);
    if let Some(p) = dir.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    git(repo, &["worktree", "add", "-q", "-f", "--detach", &dir.to_string_lossy(), base])?;
    Ok(())
}

pub fn write_state(root: &Path, path: &str, e: &Option<Entry>) -> Result<(), String> {
    let full = root.join(path);
    if let Ok(m) = fs::symlink_metadata(&full) {
        if m.is_dir() && e.is_some() {
            fs::remove_dir_all(&full).map_err(|x| x.to_string())?;
        } else if !m.is_dir() {
            fs::remove_file(&full).map_err(|x| format!("{path}: {x}"))?;
        }
    }
    match e {
        None => {
            let mut p = full.parent().map(|p| p.to_path_buf());
            while let Some(d) = p {
                if d == root || fs::remove_dir(&d).is_err() {
                    break;
                }
                p = d.parent().map(|p| p.to_path_buf());
            }
        }
        Some(en) => {
            if let Some(par) = full.parent() {
                fs::create_dir_all(par).map_err(|x| x.to_string())?;
            }
            if en.mode == MODE_LINK {
                let target = String::from_utf8_lossy(&en.data).to_string();
                std::os::unix::fs::symlink(target, &full).map_err(|x| x.to_string())?;
            } else {
                fs::write(&full, &en.data).map_err(|x| format!("{path}: {x}"))?;
                let perm = if en.mode & 0o111 != 0 { 0o755 } else { 0o644 };
                fs::set_permissions(&full, fs::Permissions::from_mode(perm)).map_err(|x| x.to_string())?;
            }
        }
    }
    Ok(())
}

fn kill_group(pid: u32) {
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

pub fn run_command(dir: &Path, worker: usize, s: &Settings) -> Raw {
    let start = Instant::now();
    let timeout = *s.timeout.read().unwrap();
    let mut cmd = if s.cmd.len() == 1 {
        let mut c = Command::new("sh");
        c.arg("-c").arg(&s.cmd[0]);
        c
    } else {
        let mut c = Command::new(&s.cmd[0]);
        c.args(&s.cmd[1..]);
        c
    };
    cmd.current_dir(dir)
        .env("DIFFTRIM_WORKER", worker.to_string())
        .env("DIFFTRIM_WORKTREE", dir)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Raw { locs: Vec::new(), code: 127, matched: false, timed_out: false, secs: 0.0, tail: format!("cannot start command: {e}") }
        }
    };
    let pid = child.id();
    let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let mut readers = Vec::new();
    let pipes: Vec<Box<dyn Read + Send>> = vec![
        Box::new(child.stdout.take().unwrap()),
        Box::new(child.stderr.take().unwrap()),
    ];
    for mut p in pipes {
        let b = buf.clone();
        readers.push(thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            loop {
                match p.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut g = b.lock().unwrap();
                        if g.len() < 16 << 20 {
                            g.extend_from_slice(&chunk[..n]);
                        }
                    }
                }
            }
        }));
    }
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if start.elapsed() > timeout {
                    timed_out = true;
                    kill_group(pid);
                    break child.wait().ok();
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break None,
        }
    };
    kill_group(pid);
    for r in readers {
        let _ = r.join();
    }
    let code = status.and_then(|s| s.code()).unwrap_or(-1);
    let out = buf.lock().unwrap();
    let text = String::from_utf8_lossy(&out);
    let matched = s.regex.as_ref().map(|r| r.is_match(&text)).unwrap_or(false);
    let tail: String = {
        let t = text.trim_end();
        let cut = t.len().saturating_sub(4000);
        let mut c = cut;
        while c < t.len() && !t.is_char_boundary(c) {
            c += 1;
        }
        t[c..].to_string()
    };
    let locs = if code != 0 && !timed_out { error_locations(&text, dir) } else { Vec::new() };
    Raw { locs, code, matched, timed_out, secs: start.elapsed().as_secs_f64(), tail }
}

fn loc_res() -> &'static [Regex; 3] {
    static R: std::sync::OnceLock<[Regex; 3]> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        [
            Regex::new(r"([A-Za-z0-9_./@+-]+\.[A-Za-z0-9]+):(\d+)(?::\d+)?").unwrap(),
            Regex::new(r#"File "([^"]+)", line (\d+)"#).unwrap(),
            Regex::new(r"([A-Za-z0-9_./@+-]+\.[A-Za-z0-9]+)\((\d+),\d+\)").unwrap(),
        ]
    })
}

pub fn error_locations(text: &str, dir: &Path) -> Vec<(String, usize)> {
    let prefix = format!("{}/", dir.display());
    let mut out: Vec<(String, usize)> = Vec::new();
    for re in loc_res() {
        for c in re.captures_iter(text) {
            let mut p = c[1].to_string();
            if let Some(rest) = p.strip_prefix(&prefix) {
                p = rest.to_string();
            }
            let p = p.trim_start_matches("./").to_string();
            let Ok(line) = c[2].parse::<usize>() else { continue };
            if line == 0 || p.starts_with('/') {
                continue;
            }
            if !out.contains(&(p.clone(), line)) {
                out.push((p, line));
            }
            if out.len() >= 40 {
                return out;
            }
        }
    }
    out
}

impl Pool {
    pub fn start(
        repo: &Path,
        root: &Path,
        base: &str,
        cs: Arc<ChangeSet>,
        jobs: usize,
        settings: Arc<Settings>,
        ui: Arc<Mutex<Ui>>,
    ) -> Result<Pool, String> {
        let mut dirs = Vec::new();
        for i in 0..jobs {
            let d = root.join(format!("w{i}"));
            prepare_worktree(repo, &d, base)?;
            dirs.push(d);
        }
        let (job_tx, job_rx) = channel::<Job>();
        let job_rx = Arc::new(Mutex::new(job_rx));
        let (res_tx, results) = channel::<JobResult>();
        let base_state = Arc::new(cs.materialize(&vec![false; cs.atoms.len()]));
        let mut handles = Vec::new();
        for (i, d) in dirs.iter().enumerate() {
            let rx = job_rx.clone();
            let tx = res_tx.clone();
            let cs = cs.clone();
            let d = d.clone();
            let st = settings.clone();
            let ui = ui.clone();
            let base_state = base_state.clone();
            handles.push(thread::spawn(move || {
                let mut current: HashMap<String, Option<u64>> = base_state
                    .iter()
                    .map(|(p, e)| (p.clone(), e.as_ref().map(|x| x.digest())))
                    .collect();
                loop {
                    let job = { rx.lock().unwrap().recv() };
                    let Ok(job) = job else { break };
                    let mut sel = vec![false; cs.atoms.len()];
                    for &a in &job.atoms {
                        sel[a] = true;
                    }
                    ui.lock().unwrap().workers[i] = WorkerStatus::Busy {
                        atoms: job.atoms.len(),
                        since: Instant::now(),
                        attempt: 1,
                    };
                    let want = cs.materialize(&sel);
                    let mut err = None;
                    for (p, e) in &want {
                        let dg = e.as_ref().map(|x| x.digest());
                        if current.get(p) != Some(&dg) {
                            if let Err(x) = write_state(&d, p, e) {
                                err = Some(x);
                                current.remove(p);
                                break;
                            }
                            current.insert(p.clone(), dg);
                        }
                    }
                    let (raw, outcome, runs) = if let Some(x) = err {
                        (
                            Raw { locs: Vec::new(), code: -2, matched: false, timed_out: false, secs: 0.0, tail: x },
                            Some(Outcome::Unresolved),
                            0,
                        )
                    } else {
                        let mut runs = 1;
                        let mut raw = run_command(&d, i, &st);
                        let sig = st.sig.read().unwrap().clone();
                        let mut outcome = sig.as_ref().map(|s| raw.classify(s));
                        if let Some(s) = &sig {
                            while outcome != Some(Outcome::Fail) && runs <= job.retries {
                                runs += 1;
                                if let WorkerStatus::Busy { attempt, .. } = &mut ui.lock().unwrap().workers[i] {
                                    *attempt = runs;
                                }
                                let r2 = run_command(&d, i, &st);
                                let o2 = r2.classify(s);
                                if o2 == Outcome::Fail || (o2 == Outcome::Pass && outcome == Some(Outcome::Unresolved)) {
                                    raw = r2;
                                    outcome = Some(o2);
                                }
                            }
                        }
                        (raw, outcome, runs)
                    };
                    ui.lock().unwrap().workers[i] = WorkerStatus::Idle;
                    if tx.send(JobResult { id: job.id, worker: i, raw, outcome, runs }).is_err() {
                        break;
                    }
                }
            }));
        }
        Ok(Pool { job_tx: Some(job_tx), results, handles })
    }

    pub fn submit(&self, job: Job) {
        if let Some(tx) = &self.job_tx {
            let _ = tx.send(job);
        }
    }

    pub fn shutdown(&mut self) {
        self.job_tx = None;
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}
