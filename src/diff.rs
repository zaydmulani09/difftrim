use crate::git::{git, git_bytes, CatFile};
use crate::syntax::{split_hunk, Lang};
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

pub const MODE_LINK: u32 = 0o120000;
pub const MODE_GITLINK: u32 = 0o160000;
const ZERO_SHA: &str = "0000000000000000000000000000000000000000";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub data: Vec<u8>,
    pub mode: u32,
}

impl Entry {
    pub fn digest(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.data.hash(&mut h);
        self.mode.hash(&mut h);
        h.finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Added,
    Deleted,
    Modified,
    Renamed,
}

#[derive(Clone, Debug)]
pub struct FileChange {
    pub kind: Kind,
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub old_mode: u32,
    pub new_mode: u32,
    pub base: Option<Vec<u8>>,
    pub head: Option<Vec<u8>>,
    pub base_lines: Vec<Vec<u8>>,
    pub lang: Lang,
    pub atoms: Vec<usize>,
}

impl FileChange {
    pub fn name(&self) -> &str {
        self.new_path.as_deref().or(self.old_path.as_deref()).unwrap_or("")
    }
}

#[derive(Clone, Debug)]
pub enum AtomKind {
    Lines { start: usize, end: usize, new: Vec<Vec<u8>> },
    Rename,
    Mode,
    Whole,
}

#[derive(Clone, Debug)]
pub struct Atom {
    pub file: usize,
    pub hunk: usize,
    pub kind: AtomKind,
}

#[derive(Clone, Debug)]
pub struct ChangeSet {
    pub files: Vec<FileChange>,
    pub atoms: Vec<Atom>,
    pub hunks: usize,
    pub skipped: Vec<String>,
}

pub fn split_lines(data: &[u8]) -> Vec<Vec<u8>> {
    data.split_inclusive(|&b| b == b'\n').map(|s| s.to_vec()).collect()
}

fn is_binary(data: &[u8]) -> bool {
    data[..data.len().min(8000)].contains(&0)
}

struct RawEntry {
    old_mode: u32,
    new_mode: u32,
    old_sha: String,
    new_sha: String,
    status: char,
    path: String,
    path2: Option<String>,
}

fn parse_raw(out: &[u8]) -> Result<Vec<RawEntry>, String> {
    let fields: Vec<&[u8]> = out.split(|&b| b == 0).collect();
    let mut i = 0;
    let mut res = Vec::new();
    while i < fields.len() {
        let head = String::from_utf8_lossy(fields[i]).to_string();
        if head.is_empty() {
            i += 1;
            continue;
        }
        let parts: Vec<&str> = head.trim_start_matches(':').split_whitespace().collect();
        if parts.len() < 5 {
            return Err(format!("unexpected git diff --raw output: {head}"));
        }
        let status = parts[4].chars().next().unwrap_or('M');
        let path = String::from_utf8_lossy(fields.get(i + 1).copied().unwrap_or(b"")).to_string();
        let two = status == 'R' || status == 'C';
        let path2 = if two {
            Some(String::from_utf8_lossy(fields.get(i + 2).copied().unwrap_or(b"")).to_string())
        } else {
            None
        };
        i += if two { 3 } else { 2 };
        res.push(RawEntry {
            old_mode: u32::from_str_radix(parts[0], 8).unwrap_or(0),
            new_mode: u32::from_str_radix(parts[1], 8).unwrap_or(0),
            old_sha: parts[2].to_string(),
            new_sha: parts[3].to_string(),
            status,
            path,
            path2,
        });
    }
    Ok(res)
}

fn parse_range(s: &str) -> (usize, usize) {
    let s = &s[1..];
    match s.split_once(',') {
        Some((a, b)) => (a.parse().unwrap_or(0), b.parse().unwrap_or(0)),
        None => (s.parse().unwrap_or(0), 1),
    }
}

pub fn parse_hunk_headers(patch: &str) -> Vec<(usize, usize, usize, usize)> {
    let mut out = Vec::new();
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("@@ ") {
            let mut it = rest.split_whitespace();
            let o = it.next().unwrap_or("-0,0");
            let n = it.next().unwrap_or("+0,0");
            let (os, ol) = parse_range(o);
            let (ns, nl) = parse_range(n);
            out.push((os, ol, ns, nl));
        }
    }
    out
}

impl ChangeSet {
    pub fn load(repo: &Path, base: &str, head: &str) -> Result<ChangeSet, String> {
        let raw = git_bytes(
            repo,
            &["diff", "--raw", "-z", "-M", "--no-abbrev", "--no-ext-diff", "--no-textconv", base, head],
        )?;
        let entries = parse_raw(&raw)?;
        let mut cat = CatFile::new(repo)?;
        let mut cs = ChangeSet { files: Vec::new(), atoms: Vec::new(), hunks: 0, skipped: Vec::new() };
        for e in entries {
            let (kind, old_path, new_path) = match e.status {
                'A' => (Kind::Added, None, Some(e.path.clone())),
                'D' => (Kind::Deleted, Some(e.path.clone()), None),
                'M' | 'T' => (Kind::Modified, Some(e.path.clone()), Some(e.path.clone())),
                'R' => (Kind::Renamed, Some(e.path.clone()), e.path2.clone()),
                _ => {
                    cs.skipped.push(format!("{} (status {})", e.path, e.status));
                    continue;
                }
            };
            if e.old_mode == MODE_GITLINK || e.new_mode == MODE_GITLINK {
                cs.skipped.push(format!("{} (submodule)", e.path));
                continue;
            }
            let base = if old_path.is_some() && e.old_sha != ZERO_SHA { Some(cat.get(&e.old_sha)?) } else { None };
            let headc = if new_path.is_some() && e.new_sha != ZERO_SHA { Some(cat.get(&e.new_sha)?) } else { None };
            let lang = Lang::from_path(new_path.as_deref().or(old_path.as_deref()).unwrap());
            let fi = cs.files.len();
            let base_lines = base.as_deref().map(split_lines).unwrap_or_default();
            let whole = base.as_deref().map(is_binary).unwrap_or(false)
                || headc.as_deref().map(is_binary).unwrap_or(false)
                || e.old_mode == MODE_LINK
                || e.new_mode == MODE_LINK;
            cs.files.push(FileChange {
                kind: kind.clone(),
                old_path,
                new_path,
                old_mode: e.old_mode,
                new_mode: e.new_mode,
                base: base.clone(),
                head: headc.clone(),
                base_lines: base_lines.clone(),
                lang,
                atoms: Vec::new(),
            });
            if whole {
                cs.push_atom(fi, AtomKind::Whole);
                continue;
            }
            if kind == Kind::Renamed {
                cs.push_atom(fi, AtomKind::Rename);
            }
            if kind != Kind::Added && kind != Kind::Deleted && e.old_mode != e.new_mode {
                cs.push_atom(fi, AtomKind::Mode);
            }
            let head_lines = headc.as_deref().map(split_lines).unwrap_or_default();
            let mut hunks: Vec<(usize, usize, usize, usize)> = Vec::new();
            match kind {
                Kind::Added => {
                    if !head_lines.is_empty() {
                        hunks.push((0, 0, 0, head_lines.len()));
                    }
                }
                Kind::Deleted => {
                    if !base_lines.is_empty() {
                        hunks.push((0, base_lines.len(), 0, 0));
                    }
                }
                _ => {
                    if e.old_sha != e.new_sha {
                        let p = git(
                            repo,
                            &["diff", "-U0", "--no-color", "--no-ext-diff", "--no-textconv", &e.old_sha, &e.new_sha],
                        )?;
                        for (os, ol, ns, nl) in parse_hunk_headers(&p) {
                            let bs = if ol == 0 { os } else { os - 1 };
                            let hs = if nl == 0 { ns } else { ns - 1 };
                            hunks.push((bs, ol, hs, nl));
                        }
                    }
                }
            }
            for (bs, ol, hs, nl) in hunks {
                let old = &base_lines[bs..bs + ol];
                let new = &head_lines[hs..hs + nl];
                let hunk = cs.hunks;
                cs.hunks += 1;
                for p in split_hunk(lang, bs, old, new) {
                    let id = cs.atoms.len();
                    cs.atoms.push(Atom { file: fi, hunk, kind: AtomKind::Lines { start: p.start, end: p.end, new: p.new } });
                    cs.files[fi].atoms.push(id);
                }
            }
            if cs.files[fi].atoms.is_empty() {
                cs.push_atom(fi, AtomKind::Whole);
            }
        }
        cs.verify()?;
        Ok(cs)
    }

    fn push_atom(&mut self, file: usize, kind: AtomKind) {
        let id = self.atoms.len();
        self.atoms.push(Atom { file, hunk: self.hunks, kind });
        self.hunks += 1;
        self.files[file].atoms.push(id);
    }

    fn verify(&self) -> Result<(), String> {
        let all = vec![true; self.atoms.len()];
        let got = self.materialize(&all);
        for f in &self.files {
            if let Some(p) = &f.new_path {
                let want = f.head.clone().map(|d| Entry { data: d, mode: f.new_mode });
                if got.get(p) != Some(&want) {
                    return Err(format!("internal error: cannot rebuild {p} from its hunks"));
                }
            }
        }
        let none = vec![false; self.atoms.len()];
        let got = self.materialize(&none);
        for f in &self.files {
            if let Some(p) = &f.old_path {
                let want = f.base.clone().map(|d| Entry { data: d, mode: f.old_mode });
                if got.get(p) != Some(&want) {
                    return Err(format!("internal error: cannot rebuild base of {p}"));
                }
            }
        }
        Ok(())
    }

    pub fn materialize(&self, sel: &[bool]) -> BTreeMap<String, Option<Entry>> {
        let mut out: BTreeMap<String, Option<Entry>> = BTreeMap::new();
        let put = |out: &mut BTreeMap<String, Option<Entry>>, p: &str, e: Option<Entry>| {
            let slot = out.entry(p.to_string()).or_insert(None);
            if e.is_some() || slot.is_none() {
                *slot = e;
            }
        };
        for f in &self.files {
            let chosen: Vec<usize> = f.atoms.iter().copied().filter(|&a| sel[a]).collect();
            if let Some(&w) = f.atoms.iter().find(|&&a| matches!(self.atoms[a].kind, AtomKind::Whole)) {
                if sel[w] {
                    if let Some(p) = &f.old_path {
                        put(&mut out, p, None);
                    }
                    if let Some(p) = &f.new_path {
                        put(&mut out, p, f.head.clone().map(|d| Entry { data: d, mode: f.new_mode }));
                    }
                } else {
                    if let Some(p) = &f.new_path {
                        put(&mut out, p, None);
                    }
                    if let Some(p) = &f.old_path {
                        put(&mut out, p, f.base.clone().map(|d| Entry { data: d, mode: f.old_mode }));
                    }
                }
                continue;
            }
            let renamed = chosen.iter().any(|&a| matches!(self.atoms[a].kind, AtomKind::Rename));
            let moded = chosen.iter().any(|&a| matches!(self.atoms[a].kind, AtomKind::Mode));
            let mut lines: Vec<(usize, usize, usize)> = Vec::new();
            for &a in &chosen {
                if let AtomKind::Lines { start, end, .. } = &self.atoms[a].kind {
                    lines.push((*start, *end, a));
                }
            }
            lines.sort();
            let mut data: Vec<u8> = Vec::new();
            let mut pos = 0usize;
            for (s, e, a) in &lines {
                for l in &f.base_lines[pos.min(*s)..*s] {
                    data.extend_from_slice(l);
                }
                if let AtomKind::Lines { new, .. } = &self.atoms[*a].kind {
                    for l in new {
                        data.extend_from_slice(l);
                    }
                }
                pos = pos.max(*e);
            }
            for l in &f.base_lines[pos.min(f.base_lines.len())..] {
                data.extend_from_slice(l);
            }
            let (path, mode, exists) = match f.kind {
                Kind::Added => (f.new_path.clone().unwrap(), f.new_mode, !chosen.is_empty()),
                Kind::Deleted => (f.old_path.clone().unwrap(), f.old_mode, chosen.len() < f.atoms.len()),
                Kind::Modified => (f.old_path.clone().unwrap(), if moded { f.new_mode } else { f.old_mode }, true),
                Kind::Renamed => (
                    if renamed { f.new_path.clone().unwrap() } else { f.old_path.clone().unwrap() },
                    if moded { f.new_mode } else { f.old_mode },
                    true,
                ),
            };
            for p in [&f.old_path, &f.new_path].into_iter().flatten() {
                if *p != path {
                    put(&mut out, p, None);
                }
            }
            put(&mut out, &path, if exists { Some(Entry { data, mode }) } else { None });
        }
        out
    }

    pub fn find_file(&self, path: &str) -> Option<usize> {
        let mut hit = None;
        for (i, f) in self.files.iter().enumerate() {
            for p in [&f.old_path, &f.new_path].into_iter().flatten() {
                if p == path || p.ends_with(&format!("/{path}")) || path.ends_with(&format!("/{p}")) {
                    if hit.is_some() && hit != Some(i) {
                        return None;
                    }
                    hit = Some(i);
                }
            }
        }
        hit
    }

    pub fn origins(&self, f: usize, sel: &[bool]) -> Vec<Result<usize, usize>> {
        let file = &self.files[f];
        let mut lines: Vec<(usize, usize, usize)> = Vec::new();
        for &a in &file.atoms {
            if !sel[a] {
                continue;
            }
            if let AtomKind::Lines { start, end, .. } = &self.atoms[a].kind {
                lines.push((*start, *end, a));
            }
        }
        lines.sort();
        let mut out = Vec::new();
        let mut pos = 0usize;
        for (s, e, a) in &lines {
            for b in pos.min(*s)..*s {
                out.push(Ok(b));
            }
            if let AtomKind::Lines { new, .. } = &self.atoms[*a].kind {
                for _ in new {
                    out.push(Err(*a));
                }
            }
            pos = pos.max(*e);
        }
        for b in pos.min(file.base_lines.len())..file.base_lines.len() {
            out.push(Ok(b));
        }
        out
    }

    pub fn atom_lines(&self, a: usize) -> Vec<Vec<u8>> {
        let at = &self.atoms[a];
        let f = &self.files[at.file];
        match &at.kind {
            AtomKind::Lines { start, end, new } => {
                let mut v: Vec<Vec<u8>> = f.base_lines[*start..*end].to_vec();
                v.extend(new.iter().cloned());
                v
            }
            _ => Vec::new(),
        }
    }

    pub fn changed_lines(&self, atoms: &[usize]) -> (usize, usize) {
        let mut plus = 0;
        let mut minus = 0;
        for &a in atoms {
            match &self.atoms[a].kind {
                AtomKind::Lines { start, end, new } => {
                    minus += end - start;
                    plus += new.len();
                }
                AtomKind::Whole => {
                    let f = &self.files[self.atoms[a].file];
                    minus += f.base.as_deref().map(|d| split_lines(d).len()).unwrap_or(0);
                    plus += f.head.as_deref().map(|d| split_lines(d).len()).unwrap_or(0);
                }
                _ => {}
            }
        }
        (plus, minus)
    }

    pub fn files_of(&self, atoms: &[usize]) -> Vec<(String, usize, usize)> {
        let mut map: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &a in atoms {
            map.entry(self.atoms[a].file).or_default().push(a);
        }
        map.into_iter()
            .map(|(f, v)| {
                let (p, m) = self.changed_lines(&v);
                (self.files[f].name().to_string(), p, m)
            })
            .collect()
    }

    pub fn hunks_of(&self, atoms: &[usize]) -> usize {
        let mut h: Vec<usize> = atoms.iter().map(|&a| self.atoms[a].hunk).collect();
        h.sort_unstable();
        h.dedup();
        h.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers() {
        let p = "diff --git a/x b/x\n@@ -3 +3 @@ fn\n-a\n+b\n@@ -10,0 +11,2 @@\n+c\n+d\n@@ -20,2 +22,0 @@\n";
        assert_eq!(parse_hunk_headers(p), vec![(3, 1, 3, 1), (10, 0, 11, 2), (20, 2, 22, 0)]);
    }
}
