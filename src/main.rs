mod ddmin;
mod diff;
mod git;
mod runner;
mod syntax;
mod tui;

use clap::{Parser, ValueEnum};
use ddmin::{ddmin, Deps, Oracle, Outcome, Unit};
use diff::{AtomKind, ChangeSet};
use git::{common_dir, git, git_quiet, rev_parse, toplevel};
use regex::Regex;
use runner::{prepare_worktree, worktree_root, write_state, Job, Pool, Raw, Settings, Sig};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use syntax::DepGraph;
use tui::{Best, Level, LevelState, Screen, Ui};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
enum Gran {
    File,
    Hunk,
    Line,
}

#[derive(Parser, Debug)]
#[command(
    name = "difftrim",
    version,
    about = "Find the smallest part of a change that still makes a test fail",
    after_help = "Example:\n  difftrim --base main --head feature --match 'TestTotals' -- go test ./..."
)]
struct Cli {
    #[arg(long, help = "Revision without the change (where the test passes)")]
    base: Option<String>,
    #[arg(long, default_value = "HEAD", help = "Revision with the change (where the test fails)")]
    head: String,
    #[arg(short = 'j', long, help = "Parallel workers, each with its own git worktree [default: min(4, cpus)]")]
    jobs: Option<usize>,
    #[arg(long = "match", value_name = "REGEX", allow_hyphen_values = true, help = "Only count a run as the original failure if its output matches")]
    pattern: Option<String>,
    #[arg(long, default_value_t = 0, help = "Re-run a candidate that did not fail up to N more times (flaky tests)")]
    retries: u32,
    #[arg(long, value_name = "SECS", help = "Per-run timeout [default: max(60s, 10x the slowest baseline run)]")]
    timeout: Option<f64>,
    #[arg(long, value_enum, default_value = "line", help = "Finest level to reduce to")]
    level: Gran,
    #[arg(short = 'o', long, default_value = "difftrim.patch", help = "Where to write the minimal failing patch")]
    out: PathBuf,
    #[arg(long, value_name = "PREFIX", num_args = 0..=1, default_missing_value = "difftrim", help = "Create branches PREFIX/culprit and PREFIX/rest")]
    split: Option<String>,
    #[arg(long, help = "Plain log output instead of the live view")]
    plain: bool,
    #[arg(long, help = "Turn off dependency grouping (identifier links, manifest pairs, repairs from error locations)")]
    no_deps: bool,
    #[arg(long, help = "Baseline for comparison: test every hunk on its own on top of base, then exit")]
    naive: bool,
    #[arg(long, value_name = "PATH", help = "Write run statistics as JSON")]
    json: Option<PathBuf>,
    #[arg(long, help = "Remove difftrim's cached worktrees and exit")]
    clean: bool,
    #[arg(short = 'C', long, default_value = ".", help = "Run as if started in this directory")]
    dir: PathBuf,
    #[arg(last = true, help = "Test command; exit code 0 means pass")]
    cmd: Vec<String>,
}

struct Real<'a> {
    pool: &'a Pool,
    cs: &'a ChangeSet,
    deps: &'a DepGraph,
    jobs: usize,
    retries: u32,
    cache: HashMap<Vec<usize>, Outcome>,
    ui: Arc<Mutex<Ui>>,
    next_id: u64,
    plain: bool,
    level: usize,
    best: Vec<usize>,
    locs: HashMap<Vec<usize>, Vec<(String, usize)>>,
}

impl<'a> Real<'a> {
    fn set_best(&mut self, atoms: &[usize]) {
        if !self.best.is_empty() && atoms.len() >= self.best.len() {
            return;
        }
        self.best = atoms.to_vec();
        let (plus, minus) = self.cs.changed_lines(atoms);
        let b = Best {
            hunks: self.cs.hunks_of(atoms),
            plus,
            minus,
            files: self.cs.files_of(atoms),
        };
        self.ui.lock().unwrap().best = Some(b);
    }
}

impl<'a> Oracle for Real<'a> {
    fn jobs(&self) -> usize {
        self.jobs
    }

    fn cached(&self, atoms: &[usize]) -> Option<Outcome> {
        self.cache.get(atoms).copied()
    }

    fn note_cache_hit(&mut self) {
        self.ui.lock().unwrap().cached += 1;
    }

    fn run_batch(&mut self, sets: Vec<Vec<usize>>) -> Vec<Outcome> {
        let mut ids: HashMap<u64, usize> = HashMap::new();
        for (i, s) in sets.iter().enumerate() {
            self.next_id += 1;
            ids.insert(self.next_id, i);
            self.pool.submit(Job { id: self.next_id, atoms: s.clone(), retries: self.retries });
        }
        let mut out = vec![Outcome::Unresolved; sets.len()];
        for _ in 0..sets.len() {
            let r = self.pool.results.recv().expect("worker pool stopped");
            let i = ids[&r.id];
            let o = r.outcome.unwrap_or(Outcome::Unresolved);
            if o == Outcome::Unresolved && std::env::var_os("DIFFTRIM_DEBUG").is_some() {
                let mut per: BTreeMap<usize, usize> = BTreeMap::new();
                for &a in &sets[i] {
                    *per.entry(self.cs.atoms[a].file).or_default() += 1;
                }
                let desc: Vec<String> = per.iter().map(|(f, c)| format!("{}:{}/{}", self.cs.files[*f].name(), c, self.cs.files[*f].atoms.len())).collect();
                eprintln!("--- unresolved {} (exit {}) ---\n{}", desc.join(" "), r.raw.code, r.raw.tail.lines().take(4).collect::<Vec<_>>().join("\n"));
            }
            out[i] = o;
            if o == Outcome::Unresolved && !r.raw.locs.is_empty() {
                self.locs.insert(sets[i].clone(), r.raw.locs.clone());
            }
            self.cache.insert(sets[i].clone(), o);
            {
                let mut ui = self.ui.lock().unwrap();
                ui.record(o, sets[i].len(), r.raw.secs);
                if self.plain {
                    let n = ui.tests;
                    drop(ui);
                    let tag = match o {
                        Outcome::Fail => "FAIL",
                        Outcome::Pass => "pass",
                        Outcome::Unresolved => "unresolved",
                    };
                    let retry = if r.runs > 1 { format!(", {} runs", r.runs) } else { String::new() };
                    eprintln!(
                        "  test #{n:<4} w{} {tag:<10} {} pieces, exit {}, {:.1}s{retry}",
                        r.worker,
                        sets[i].len(),
                        r.raw.code,
                        r.raw.secs
                    );
                }
            }
            if o == Outcome::Fail {
                self.set_best(&sets[i].clone());
            }
        }
        out
    }

    fn closure(&self, atoms: &[usize], universe: &HashSet<usize>) -> Option<Vec<usize>> {
        let mut cur = self.deps.closure(atoms, universe);
        if self.level >= 2 {
            return Some(cur);
        }
        loop {
            let hunks: HashSet<usize> = cur.iter().map(|&a| self.cs.atoms[a].hunk).collect();
            let mut grown: Vec<usize> = universe.iter().copied().filter(|&a| hunks.contains(&self.cs.atoms[a].hunk)).collect();
            grown.sort_unstable();
            let next = self.deps.closure(&grown, universe);
            if next.len() == cur.len() {
                return Some(next);
            }
            cur = next;
        }
    }

    fn repair(&self, atoms: &[usize], universe: &HashSet<usize>) -> Option<Vec<usize>> {
        let locs = self.locs.get(atoms)?;
        let mut sel = vec![false; self.cs.atoms.len()];
        for &a in atoms {
            sel[a] = true;
        }
        let mut add: Vec<usize> = Vec::new();
        let mut remove: HashSet<usize> = HashSet::new();
        let mut origin_cache: HashMap<usize, Vec<Result<usize, usize>>> = HashMap::new();
        for (path, line) in locs {
            let Some(f) = self.cs.find_file(path) else { continue };
            let org = origin_cache.entry(f).or_insert_with(|| self.cs.origins(f, &sel));
            let Some(o) = org.get(line - 1).copied() else { continue };
            match o {
                Ok(b) => {
                    for &a in &self.cs.files[f].atoms {
                        if sel[a] || !universe.contains(&a) {
                            continue;
                        }
                        if let AtomKind::Lines { start, end, .. } = &self.cs.atoms[a].kind {
                            let covers = (*start <= b && b < *end) || (*start == *end && (*start == b || *start == b + 1));
                            if covers && !add.contains(&a) {
                                add.push(a);
                            }
                        }
                    }
                }
                Err(a) => {
                    let h = self.cs.atoms[a].hunk;
                    let mates: Vec<usize> = self.cs.files[f]
                        .atoms
                        .iter()
                        .copied()
                        .filter(|&m| !sel[m] && universe.contains(&m) && self.cs.atoms[m].hunk == h)
                        .collect();
                    if mates.is_empty() {
                        remove.insert(a);
                    } else {
                        for m in mates {
                            if !add.contains(&m) {
                                add.push(m);
                            }
                        }
                    }
                }
            }
        }
        if add.is_empty() && remove.is_empty() {
            return None;
        }
        let mut seed: Vec<usize> = atoms.iter().copied().filter(|a| !remove.contains(a)).collect();
        seed.extend(add.iter().copied());
        let grown = if add.is_empty() { seed } else { self.closure(&seed, universe).unwrap_or(seed) };
        let mut v: Vec<usize> = grown.into_iter().filter(|a| !remove.contains(a)).collect();
        v.sort_unstable();
        v.dedup();
        Some(v)
    }

    fn closure_tried(&mut self) {
        self.ui.lock().unwrap().closures += 1;
    }

    fn progress(&mut self, units: usize, granularity: usize) {
        let mut ui = self.ui.lock().unwrap();
        if let Some(l) = ui.levels.get_mut(self.level) {
            l.cur = units;
            l.granularity = granularity;
        }
        if self.plain {
            let name = ui.levels.get(self.level).map(|l| l.name).unwrap_or("");
            eprintln!("[{name}] {units} left, split into {granularity}");
        }
    }
}

fn group_units(cs: &ChangeSet, atoms: &[usize], gran: Gran) -> Vec<Unit> {
    let mut map: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &a in atoms {
        let key = match gran {
            Gran::File => cs.atoms[a].file,
            Gran::Hunk => cs.atoms[a].hunk,
            Gran::Line => a,
        };
        map.entry(key).or_default().push(a);
    }
    map.into_values().collect()
}

fn order_units(units: Vec<Unit>, deps: &DepGraph) -> Vec<Unit> {
    let mut owner: HashMap<usize, usize> = HashMap::new();
    for (u, atoms) in units.iter().enumerate() {
        for &a in atoms {
            owner.insert(a, u);
        }
    }
    let mut comp: Vec<usize> = (0..units.len()).collect();
    fn find(c: &mut Vec<usize>, x: usize) -> usize {
        let mut r = x;
        while c[r] != r {
            r = c[r];
        }
        let mut y = x;
        while c[y] != r {
            let n = c[y];
            c[y] = r;
            y = n;
        }
        r
    }
    for (u, atoms) in units.iter().enumerate() {
        for &a in atoms {
            for b in &deps.adj[a] {
                if let Some(&v) = owner.get(b) {
                    let (ru, rv) = (find(&mut comp, u), find(&mut comp, v));
                    if ru != rv {
                        comp[ru.max(rv)] = ru.min(rv);
                    }
                }
            }
        }
    }
    let mut idx: Vec<usize> = (0..units.len()).collect();
    let keys: Vec<usize> = (0..units.len()).map(|u| find(&mut comp, u)).collect();
    idx.sort_by_key(|&u| (keys[u], u));
    idx.into_iter().map(|u| units[u].clone()).collect()
}

fn describe(cs: &ChangeSet, atoms: &[usize]) -> String {
    let (plus, minus) = cs.changed_lines(atoms);
    let files = cs.files_of(atoms).len();
    format!(
        "{} {}, {} changed lines (+{plus} -{minus}) in {} {}",
        cs.hunks_of(atoms),
        if cs.hunks_of(atoms) == 1 { "hunk" } else { "hunks" },
        plus + minus,
        files,
        if files == 1 { "file" } else { "files" }
    )
}

fn use_color() -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

fn strip_ansi(s: &str) -> String {
    let re = Regex::new("\x1b\\[[0-9;]*m").unwrap();
    re.replace_all(s, "").into_owned()
}

fn color_patch(p: &str) -> String {
    let mut out = String::new();
    for l in p.lines() {
        let c = if l.starts_with("diff --git") || l.starts_with("index ") || l.starts_with("--- ") || l.starts_with("+++ ") {
            "\x1b[1m"
        } else if l.starts_with("@@") {
            "\x1b[36m"
        } else if l.starts_with('+') {
            "\x1b[32m"
        } else if l.starts_with('-') {
            "\x1b[31m"
        } else {
            ""
        };
        if c.is_empty() {
            out.push_str(&format!("  {l}\n"));
        } else {
            out.push_str(&format!("  {c}{l}\x1b[0m\n"));
        }
    }
    out
}

struct Final {
    patch: String,
    applies: bool,
    branches: Vec<(String, String)>,
}

fn ident_args(repo: &Path) -> Vec<String> {
    let has = git(repo, &["config", "user.name"]).map(|s| !s.trim().is_empty()).unwrap_or(false);
    if has {
        vec![]
    } else {
        vec!["-c".into(), "user.name=difftrim".into(), "-c".into(), "user.email=difftrim@localhost".into()]
    }
}

fn materialize_into(dir: &Path, cs: &ChangeSet, atoms: &[usize]) -> Result<(), String> {
    let mut sel = vec![false; cs.atoms.len()];
    for &a in atoms {
        sel[a] = true;
    }
    for (p, e) in cs.materialize(&sel) {
        write_state(dir, &p, &e)?;
    }
    Ok(())
}

fn commit_state(dir: &Path, repo: &Path, msg: &str) -> Result<String, String> {
    git(dir, &["add", "-A"])?;
    let mut args: Vec<String> = ident_args(repo);
    args.extend(["commit", "-q", "--no-verify", "--allow-empty", "-m", msg].iter().map(|s| s.to_string()));
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    git(dir, &refs)?;
    Ok(git(dir, &["rev-parse", "HEAD"])?.trim().to_string())
}

#[allow(clippy::too_many_arguments)]
fn finish(
    repo: &Path,
    root: &Path,
    base: &str,
    cs: &ChangeSet,
    culprit: &[usize],
    rest: &[usize],
    out: &Path,
    split: Option<&str>,
    range: &str,
) -> Result<Final, String> {
    let dir = root.join("final");
    prepare_worktree(repo, &dir, base)?;
    materialize_into(&dir, cs, culprit)?;
    git(&dir, &["add", "-A"])?;
    let patch = git(&dir, &["diff", "--cached", "-M", "--binary", "--no-color", "--no-ext-diff", base])?;
    std::fs::write(out, &patch).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    let abs = std::fs::canonicalize(out).map_err(|e| e.to_string())?;
    let mut branches = Vec::new();
    if let Some(prefix) = split {
        let c = commit_state(&dir, repo, &format!("difftrim: minimal failing part of {range}"))?;
        git(repo, &["branch", "-f", &format!("{prefix}/culprit"), &c])?;
        branches.push((format!("{prefix}/culprit"), c));
        git(&dir, &["checkout", "-q", "-f", "--detach", base])?;
        git(&dir, &["clean", "-fdq"])?;
        materialize_into(&dir, cs, rest)?;
        let r = commit_state(&dir, repo, &format!("difftrim: rest of {range} without the failing part"))?;
        git(repo, &["branch", "-f", &format!("{prefix}/rest"), &r])?;
        branches.push((format!("{prefix}/rest"), r));
    }
    git(&dir, &["checkout", "-q", "-f", "--detach", base])?;
    git(&dir, &["clean", "-fdq"])?;
    let applies = patch.is_empty() || git_quiet(&dir, &["apply", "--check", &abs.to_string_lossy()]);
    Ok(Final { patch, applies, branches })
}

fn short(s: &str) -> &str {
    &s[..s.len().min(9)]
}

fn run(cli: Cli) -> Result<i32, String> {
    let repo = toplevel(&cli.dir)?;
    let common = common_dir(&repo)?;
    let root = worktree_root(&common);
    if cli.clean {
        if root.exists() {
            std::fs::remove_dir_all(&root).map_err(|e| e.to_string())?;
        }
        git(&repo, &["worktree", "prune"])?;
        println!("removed {}", root.display());
        return Ok(0);
    }
    let base_rev = cli.base.clone().ok_or("--base is required")?;
    if cli.cmd.is_empty() {
        return Err("missing test command after --".into());
    }
    let base = rev_parse(&repo, &base_rev)?;
    let head = rev_parse(&repo, &cli.head)?;
    let regex = match &cli.pattern {
        Some(p) => Some(Regex::new(p).map_err(|e| format!("bad --match regex: {e}"))?),
        None => None,
    };
    let jobs = cli
        .jobs
        .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).min(4))
        .max(1);
    let t0 = Instant::now();
    let cs = Arc::new(ChangeSet::load(&repo, &base, &head)?);
    if cs.atoms.is_empty() {
        return Err(format!("no changes between {base_rev} and {}", cli.head));
    }
    let atom_lines: Vec<(syntax::Lang, usize, Vec<Vec<u8>>)> =
        (0..cs.atoms.len()).map(|a| (cs.files[cs.atoms[a].file].lang, cs.atoms[a].hunk, cs.atom_lines(a))).collect();
    let mut deps = DepGraph::build(&atom_lines);
    let manifests: &[&[&str]] = &[
        &["go.mod", "go.sum", "go.work", "go.work.sum"],
        &["Cargo.toml", "Cargo.lock"],
        &["package.json", "package-lock.json", "yarn.lock", "pnpm-lock.yaml", "npm-shrinkwrap.json", "bun.lockb"],
        &["pyproject.toml", "poetry.lock", "uv.lock", "Pipfile", "Pipfile.lock"],
    ];
    let mut groups: HashMap<(String, usize), Vec<usize>> = HashMap::new();
    for f in &cs.files {
        let name = f.name();
        let (dir, base) = match name.rsplit_once('/') {
            Some((d, b)) => (d.to_string(), b),
            None => (String::new(), name),
        };
        if let Some(g) = manifests.iter().position(|m| m.contains(&base)) {
            groups.entry((dir, g)).or_default().extend(f.atoms.iter().copied());
        }
    }
    for atoms in groups.values() {
        deps.link_all(atoms);
    }
    let all: Vec<usize> = (0..cs.atoms.len()).collect();
    let range = format!("{base_rev}..{}", cli.head);
    let summary = describe(&cs, &all);
    let cmd_text = cli.cmd.join(" ");
    let tty = tui::is_tty() && !cli.plain;
    let ui = Arc::new(Mutex::new(Ui::new(range.clone(), cmd_text.clone(), summary.clone(), jobs)));
    {
        let mut u = ui.lock().unwrap();
        let mut names: Vec<(&'static str, Gran)> = vec![("files", Gran::File), ("hunks", Gran::Hunk), ("lines", Gran::Line)];
        names.retain(|(_, g)| *g <= cli.level);
        for (n, _) in names {
            u.levels.push(Level { name: n, start: 0, cur: 0, granularity: 0, state: LevelState::Waiting });
        }
        u.phase = "creating worktrees".into();
    }
    if !tty {
        eprintln!("difftrim {range}: {summary}");
        eprintln!("command: {cmd_text}");
        for s in &cs.skipped {
            eprintln!("warning: skipping {s}");
        }
        if regex.is_none() {
            eprintln!("note: no --match given, any run with the same exit code counts as the failure");
        }
    }
    let mut screen = if tty { Some(Screen::start(ui.clone())) } else { None };
    let settings = Arc::new(Settings {
        cmd: cli.cmd.clone(),
        regex: regex.clone(),
        timeout: RwLock::new(Duration::from_secs_f64(cli.timeout.unwrap_or(3600.0))),
        sig: RwLock::new(None),
    });
    let mut pool = Pool::start(&repo, &root, &base, cs.clone(), jobs, settings.clone(), ui.clone())?;
    ui.lock().unwrap().phase = "baseline: full change and base".into();
    let mut warm: Vec<Vec<usize>> = vec![all.clone()];
    for _ in 1..jobs.max(2) {
        warm.push(Vec::new());
    }
    for (i, s) in warm.iter().enumerate() {
        pool.submit(Job { id: i as u64, atoms: s.clone(), retries: 0 });
    }
    let mut head_raw: Option<Raw> = None;
    let mut base_raws: Vec<Raw> = Vec::new();
    for _ in 0..warm.len() {
        let r = pool.results.recv().map_err(|_| "worker pool stopped")?;
        if r.id == 0 {
            head_raw = Some(r.raw);
        } else {
            base_raws.push(r.raw);
        }
    }
    let mut head_raw = head_raw.unwrap();
    let mut tries = 0;
    while head_raw.code == 0 && tries < cli.retries {
        tries += 1;
        pool.submit(Job { id: 0, atoms: all.clone(), retries: 0 });
        head_raw = pool.results.recv().map_err(|_| "worker pool stopped")?.raw;
    }
    let fail_msg = |what: &str, r: &Raw| format!("{what}\n--- last output ---\n{}", r.tail);
    if head_raw.timed_out {
        drop(screen.take());
        return Err(fail_msg("the test timed out on the full change", &head_raw));
    }
    if head_raw.code == 0 {
        drop(screen.take());
        return Err(fail_msg(&format!("the test passes on {} (exit 0), nothing to reduce", cli.head), &head_raw));
    }
    if regex.is_some() && !head_raw.matched {
        drop(screen.take());
        return Err(fail_msg(&format!("the test fails on {} with exit {} but its output does not match --match", cli.head, head_raw.code), &head_raw));
    }
    let sig = Sig { code: head_raw.code, regex: regex.clone() };
    let base_outcome = if base_raws.iter().all(|r| r.classify(&sig) == Outcome::Pass) {
        Outcome::Pass
    } else if base_raws.iter().any(|r| r.classify(&sig) == Outcome::Fail) {
        drop(screen.take());
        let r = base_raws.iter().find(|r| r.classify(&sig) == Outcome::Fail).unwrap();
        return Err(fail_msg(&format!("the test already fails the same way on {base_rev}"), r));
    } else {
        Outcome::Unresolved
    };
    if base_outcome == Outcome::Unresolved && !tty {
        eprintln!("warning: the test does not pass on {base_rev} (exit {}), continuing", base_raws[0].code);
    }
    let slow = base_raws.iter().map(|r| r.secs).fold(head_raw.secs, f64::max);
    if cli.timeout.is_none() {
        *settings.timeout.write().unwrap() = Duration::from_secs_f64((slow * 10.0).max(60.0));
    }
    *settings.sig.write().unwrap() = Some(sig.clone());
    {
        let mut u = ui.lock().unwrap();
        u.record(Outcome::Fail, all.len(), head_raw.secs);
        for r in &base_raws {
            u.record(r.classify(&sig), 0, r.secs);
        }
    }
    let mut oracle = Real {
        pool: &pool,
        cs: &cs,
        deps: &deps,
        jobs,
        retries: cli.retries,
        cache: HashMap::new(),
        ui: ui.clone(),
        next_id: 1000,
        plain: !tty,
        level: 0,
        best: Vec::new(),
        locs: HashMap::new(),
    };
    oracle.cache.insert(all.clone(), Outcome::Fail);
    oracle.cache.insert(Vec::new(), base_outcome);
    oracle.set_best(&all);

    if cli.naive {
        ui.lock().unwrap().phase = "naive: every hunk alone on top of base".into();
        let units = group_units(&cs, &all, Gran::Hunk);
        let start = Instant::now();
        let res = oracle.run_batch(units.clone());
        let wall = start.elapsed().as_secs_f64();
        if let Some(mut s) = screen.take() {
            s.finish();
        }
        let failing: Vec<usize> = (0..units.len()).filter(|&i| res[i] == Outcome::Fail).collect();
        let unres = res.iter().filter(|&&o| o == Outcome::Unresolved).count();
        println!("naive per-hunk run over {range}: {} hunks tested one at a time on {base_rev}", units.len());
        println!("  failing on their own: {}", failing.len());
        for &i in &failing {
            println!("    {}", describe(&cs, &units[i]));
        }
        println!("  unresolved (do not build or fail differently): {unres}");
        println!("  test runs {}  wall {:.1}s with {jobs} workers", units.len(), wall);
        if let Some(p) = &cli.json {
            let j = json!({"mode": "naive", "hunks": units.len(), "runs": units.len(), "failing_alone": failing.len(),
                "unresolved": unres, "wall_secs": wall, "jobs": jobs});
            std::fs::write(p, serde_json::to_string_pretty(&j).unwrap()).map_err(|e| e.to_string())?;
        }
        pool.shutdown();
        return Ok(0);
    }

    let mut cur = all.clone();
    let grans = [Gran::File, Gran::Hunk, Gran::Line];
    let mut level_stats = Vec::new();
    for (k, g) in grans.iter().enumerate() {
        if *g > cli.level {
            break;
        }
        let units = group_units(&cs, &cur, *g);
        let units = if cli.no_deps { units } else { order_units(units, &deps) };
        {
            let mut u = ui.lock().unwrap();
            let l = &mut u.levels[k];
            l.start = units.len();
            l.cur = units.len();
            l.state = LevelState::Active;
            u.phase = format!("reducing {}", ["files", "hunks", "lines"][k]);
        }
        oracle.level = k;
        let before = units.len();
        let mode = if cli.no_deps { Deps::Off } else if *g == Gran::Line { Deps::OnDemand } else { Deps::Closed };
        let reduced = if units.len() >= 2 { ddmin(&mut oracle, units, mode) } else { units };
        cur = reduced.iter().flatten().copied().collect();
        cur.sort_unstable();
        {
            let mut u = ui.lock().unwrap();
            let l = &mut u.levels[k];
            l.cur = reduced.len();
            l.state = if before < 2 { LevelState::Skipped } else { LevelState::Done };
        }
        let lname = ["files", "hunks", "lines"][k];
        level_stats.push(json!({"level": lname, "from": before, "to": reduced.len()}));
    }
    let culprit = cur.clone();
    let cset: HashSet<usize> = culprit.iter().copied().collect();
    let rest: Vec<usize> = all.iter().copied().filter(|a| !cset.contains(a)).collect();
    ui.lock().unwrap().phase = "checking the rest of the change".into();
    let rest_outcome = if rest.is_empty() {
        None
    } else {
        Some(oracle.cached(&rest).unwrap_or_else(|| oracle.run_batch(vec![rest.clone()])[0]))
    };
    ui.lock().unwrap().phase = "done".into();
    let (tests, fails, passes, unres, cached, closures, test_secs) = {
        let u = ui.lock().unwrap();
        (u.tests, u.fails, u.passes, u.unresolved, u.cached, u.closures, u.test_secs)
    };
    let wall = t0.elapsed().as_secs_f64();
    if let Some(mut s) = screen.take() {
        s.finish();
    }
    pool.shutdown();
    let fin = finish(&repo, &root, &base, &cs, &culprit, &rest, &cli.out, cli.split.as_deref(), &range)?;
    let (plus, minus) = cs.changed_lines(&culprit);
    let lines = plus.max(minus);
    let files = cs.files_of(&culprit).len();
    let mut report = String::new();
    let so = &mut report;
    let _ = writeln!(so);
    let _ = writeln!(
        so,
        " \x1b[1mdifftrim:\x1b[0m the failure needs \x1b[1m{} {}\x1b[0m in {} {} ({} {})\n           out of {}",
        lines,
        if lines == 1 { "line" } else { "lines" },
        files,
        if files == 1 { "file" } else { "files" },
        cs.hunks_of(&culprit),
        if cs.hunks_of(&culprit) == 1 { "hunk" } else { "hunks" },
        summary
    );
    let _ = writeln!(so);
    let plines: Vec<&str> = fin.patch.lines().collect();
    let shown: String = plines.iter().take(60).map(|l| format!("{l}\n")).collect();
    let _ = write!(so, "{}", color_patch(&shown));
    if plines.len() > 60 {
        let _ = writeln!(so, "  \x1b[2m… {} more lines in {}\x1b[0m", plines.len() - 60, cli.out.display());
    }
    let _ = writeln!(so);
    let _ = writeln!(
        so,
        "  tests run   {tests}  ({fails} fail, {passes} pass, {unres} unresolved; {cached} answered from cache, {closures} widened by dependencies)"
    );
    let _ = writeln!(so, "  wall time   {wall:.1}s with {jobs} workers ({test_secs:.1}s of test time)");
    let _ = writeln!(so, "  per-hunk    {} hunks: testing each one alone would take {} runs and cannot see interactions", cs.hunks, cs.hunks);
    let rest_text = match rest_outcome {
        None => "nothing else in the change".to_string(),
        Some(Outcome::Pass) => format!("everything else passes the test ({})", describe(&cs, &rest)),
        Some(Outcome::Fail) => "the rest of the change still fails on its own (more than one cause)".to_string(),
        Some(Outcome::Unresolved) => "the rest of the change does not build or fails differently without the culprit".to_string(),
    };
    let _ = writeln!(so, "  rest        {rest_text}");
    let _ = writeln!(
        so,
        "  patch       {}{}",
        cli.out.display(),
        if fin.applies { format!(" (applies cleanly to {base_rev})") } else { " (WARNING: git apply --check failed)".into() }
    );
    for (b, c) in &fin.branches {
        let _ = writeln!(so, "  branch      {b} {}", short(c));
    }
    let report = if use_color() { report } else { strip_ansi(&report) };
    print!("{report}");
    let _ = std::io::stdout().flush();
    if let Some(p) = &cli.json {
        let total_lines = { let (p, m) = cs.changed_lines(&all); p + m };
        let rest_word = match rest_outcome { None => "none", Some(Outcome::Pass) => "pass", Some(Outcome::Fail) => "fail", Some(Outcome::Unresolved) => "unresolved" };
        let meta = culprit.iter().filter(|&&a| !matches!(cs.atoms[a].kind, AtomKind::Lines { .. })).count();
        let rfiles: Vec<String> = cs.files_of(&culprit).iter().map(|f| f.0.clone()).collect();
        let j = json!({
            "mode": "ddmin",
            "range": range,
            "files_total": cs.files.len(),
            "hunks_total": cs.hunks,
            "atoms_total": cs.atoms.len(),
            "changed_lines_total": total_lines,
            "result_atoms": culprit.len(),
            "result_hunks": cs.hunks_of(&culprit),
            "result_plus": plus,
            "result_minus": minus,
            "result_files": rfiles,
            "tests": tests, "fails": fails, "passes": passes, "unresolved": unres,
            "cache_hits": cached, "closures": closures,
            "wall_secs": wall, "test_secs": test_secs, "jobs": jobs,
            "levels": level_stats,
            "rest": rest_word,
            "patch_applies": fin.applies,
            "whole_or_meta_atoms": meta,
        });
        std::fs::write(p, serde_json::to_string_pretty(&j).unwrap()).map_err(|e| e.to_string())?;
    }
    Ok(0)
}

fn main() {
    let cli = Cli::parse();
    match run(cli) {
        Ok(c) => std::process::exit(c),
        Err(e) => {
            eprintln!("difftrim: {e}");
            std::process::exit(1);
        }
    }
}
