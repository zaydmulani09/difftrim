use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Go,
    Rust,
    Python,
    Js,
    CLike,
    Plain,
}

impl Lang {
    pub fn from_path(path: &str) -> Lang {
        let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        match ext.as_str() {
            "go" => Lang::Go,
            "rs" => Lang::Rust,
            "py" | "pyi" => Lang::Python,
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => Lang::Js,
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "java" | "cs" | "kt" | "swift"
            | "scala" | "dart" | "json" | "zig" => Lang::CLike,
            _ => Lang::Plain,
        }
    }
}

pub fn bracket_delta(line: &[u8], lang: Lang) -> i32 {
    if lang == Lang::Plain {
        return 0;
    }
    let mut d = 0i32;
    let mut i = 0;
    let n = line.len();
    while i < n {
        let c = line[i];
        match c {
            b'(' | b'[' | b'{' => d += 1,
            b')' | b']' | b'}' => d -= 1,
            b'#' if lang == Lang::Python => break,
            b'/' if lang != Lang::Python && i + 1 < n && line[i + 1] == b'/' => break,
            b'/' if lang != Lang::Python && i + 1 < n && line[i + 1] == b'*' => {
                i += 2;
                while i + 1 < n && !(line[i] == b'*' && line[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b'"' | b'`' => {
                i += 1;
                while i < n && line[i] != c {
                    if line[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'\'' => {
                if lang == Lang::Python || lang == Lang::Js {
                    i += 1;
                    while i < n && line[i] != b'\'' {
                        if line[i] == b'\\' {
                            i += 1;
                        }
                        i += 1;
                    }
                } else if i + 2 < n && line[i + 1] == b'\\' {
                    let mut j = i + 2;
                    while j < n && line[j] != b'\'' && j < i + 12 {
                        j += 1;
                    }
                    i = j;
                } else if i + 2 < n && line[i + 2] == b'\'' {
                    i += 2;
                }
            }
            _ => {}
        }
        i += 1;
    }
    d
}

pub fn indent(line: &[u8]) -> usize {
    let mut n = 0;
    for &c in line {
        match c {
            b' ' => n += 1,
            b'\t' => n += 4,
            _ => break,
        }
    }
    n
}

fn is_blank(line: &[u8]) -> bool {
    line.iter().all(|c| c.is_ascii_whitespace())
}

fn opens_block(line: &[u8]) -> bool {
    let s = String::from_utf8_lossy(line);
    let code = match s.find('#') {
        Some(p) => &s[..p],
        None => &s[..],
    };
    code.trim_end().ends_with(':')
}

pub struct Piece {
    pub start: usize,
    pub end: usize,
    pub new: Vec<Vec<u8>>,
}

fn tokens(line: &[u8]) -> HashSet<String> {
    String::from_utf8_lossy(line)
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
        .map(|t| t.to_string())
        .collect()
}

fn similar(a: &[u8], b: &[u8]) -> bool {
    let ta = tokens(a);
    let tb = tokens(b);
    if ta.is_empty() || tb.is_empty() {
        let sa: Vec<u8> = a.iter().copied().filter(|c| !c.is_ascii_whitespace()).collect();
        let sb: Vec<u8> = b.iter().copied().filter(|c| !c.is_ascii_whitespace()).collect();
        return sa == sb;
    }
    let inter = ta.intersection(&tb).count();
    let uni = ta.union(&tb).count();
    inter * 3 >= uni
}

fn align(old: &[Vec<u8>], new: &[Vec<u8>]) -> Vec<(usize, usize)> {
    let (ol, nl) = (old.len(), new.len());
    if ol == 0 || nl == 0 {
        return Vec::new();
    }
    if ol * nl > 250_000 {
        return if ol == nl { (0..ol).map(|i| (i, i)).collect() } else { Vec::new() };
    }
    let mut dp = vec![vec![0u32; nl + 1]; ol + 1];
    let sim: Vec<Vec<bool>> = old.iter().map(|a| new.iter().map(|b| similar(a, b)).collect()).collect();
    for i in (0..ol).rev() {
        for j in (0..nl).rev() {
            dp[i][j] = if sim[i][j] { dp[i + 1][j + 1] + 1 } else { dp[i + 1][j].max(dp[i][j + 1]) };
        }
    }
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < ol && j < nl {
        if sim[i][j] && dp[i][j] == dp[i + 1][j + 1] + 1 {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

pub fn split_hunk(lang: Lang, start: usize, old: &[Vec<u8>], new: &[Vec<u8>]) -> Vec<Piece> {
    let ol = old.len();
    let nl = new.len();
    let mut raw: Vec<(usize, usize, Option<usize>, Option<usize>)> = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    let mut pairs = align(old, new);
    pairs.push((ol, nl));
    for (pi, pj) in pairs {
        while i < pi {
            raw.push((start + i, start + i + 1, Some(i), None));
            i += 1;
        }
        while j < pj {
            raw.push((start + i, start + i, None, Some(j)));
            j += 1;
        }
        if pi < ol && pj < nl {
            raw.push((start + i, start + i + 1, Some(i), Some(j)));
            i += 1;
            j += 1;
        }
    }
    let mut out: Vec<Piece> = Vec::new();
    let mut cur: Option<(Piece, i32, Option<(usize, bool)>)> = None;
    for (s, e, oi, ni) in raw {
        let olds: Vec<&Vec<u8>> = oi.map(|i| &old[i]).into_iter().collect();
        let news: Vec<&Vec<u8>> = ni.map(|i| &new[i]).into_iter().collect();
        let delta: i32 = news.iter().map(|l| bracket_delta(l, lang)).sum::<i32>()
            - olds.iter().map(|l| bracket_delta(l, lang)).sum::<i32>();
        let key_line: Option<&Vec<u8>> = news.first().copied().or(olds.first().copied());
        let join = match &cur {
            None => false,
            Some((_, bal, head)) => {
                if *bal != 0 {
                    true
                } else if lang == Lang::Python {
                    match (head, key_line) {
                        (Some((hi, true)), Some(l)) => is_blank(l) || indent(l) > *hi,
                        _ => false,
                    }
                } else {
                    false
                }
            }
        };
        if join {
            let (p, bal, _) = cur.as_mut().unwrap();
            p.end = p.end.max(e);
            for l in news {
                p.new.push(l.clone());
            }
            *bal += delta;
        } else {
            if let Some((p, _, _)) = cur.take() {
                out.push(p);
            }
            let head = if lang == Lang::Python {
                key_line.map(|l| (indent(l), opens_block(l)))
            } else {
                None
            };
            cur = Some((
                Piece { start: s, end: e, new: news.into_iter().cloned().collect() },
                delta,
                head,
            ));
        }
    }
    if let Some((p, _, _)) = cur.take() {
        out.push(p);
    }
    out
}

const KEYWORDS: &[&str] = &[
    "if", "else", "for", "while", "return", "func", "fn", "def", "class", "let", "mut", "const",
    "var", "type", "struct", "enum", "impl", "pub", "use", "import", "from", "package", "self",
    "this", "true", "false", "nil", "None", "null", "new", "match", "break", "continue", "in",
    "as", "not", "and", "or", "try", "except", "finally", "with", "yield", "async", "await",
    "static", "int", "string", "bool", "void", "char", "float", "double", "long", "unsigned",
    "export", "default", "function", "switch", "case", "range", "go", "defer", "map", "chan",
    "interface", "select", "loop", "where", "trait", "mod", "crate", "super", "dyn", "ref",
    "move", "unsafe", "extern", "typedef", "sizeof", "do", "goto", "lambda", "pass", "raise",
    "global", "nonlocal", "del", "assert", "is", "elif", "True", "False", "undefined",
    "typeof", "instanceof", "throw", "catch", "extends", "implements", "Self", "Some", "Ok",
    "Err", "String", "Vec", "Option", "Result", "error", "byte", "rune", "uint", "i32", "i64",
    "u8", "u32", "u64", "usize", "isize", "f32", "f64", "str", "len", "print", "println",
    "fmt",
];

const NOISE: &[&str] = &["t", "err", "ok", "x", "y", "i", "j", "k", "n", "v", "s"];

fn noise_set() -> &'static HashSet<&'static str> {
    static K: OnceLock<HashSet<&'static str>> = OnceLock::new();
    K.get_or_init(|| NOISE.iter().copied().collect())
}

fn global_name(id: &str) -> bool {
    id.len() > 1 && !noise_set().contains(id)
}

fn keyword_set() -> &'static HashSet<&'static str> {
    static K: OnceLock<HashSet<&'static str>> = OnceLock::new();
    K.get_or_init(|| KEYWORDS.iter().copied().collect())
}

fn ident_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"[A-Za-z_$][A-Za-z0-9_$]*").unwrap())
}

fn def_res(lang: Lang) -> &'static [Regex] {
    static GO: OnceLock<Vec<Regex>> = OnceLock::new();
    static RS: OnceLock<Vec<Regex>> = OnceLock::new();
    static PY: OnceLock<Vec<Regex>> = OnceLock::new();
    static JS: OnceLock<Vec<Regex>> = OnceLock::new();
    static CL: OnceLock<Vec<Regex>> = OnceLock::new();
    static PL: OnceLock<Vec<Regex>> = OnceLock::new();
    let mk = |v: &[&str]| v.iter().map(|s| Regex::new(s).unwrap()).collect::<Vec<_>>();
    match lang {
        Lang::Go => GO.get_or_init(|| {
            mk(&[
                r"^\s*func\s+(?:\([^)]*\)\s*)?([A-Za-z_]\w*)",
                r"^\s*type\s+([A-Za-z_]\w*)",
                r"^\s*(?:var|const)\s+([A-Za-z_]\w*)",
                r"^\s*([A-Z]\w*)\s+[\w\.\*\[\]]+\s*(?:`.*`)?\s*$",
            ])
        }),
        Lang::Rust => RS.get_or_init(|| {
            mk(&[
                r"\b(?:fn|struct|enum|trait|type|mod|union)\s+([A-Za-z_]\w*)",
                r"\b(?:const|static)\s+(?:mut\s+)?([A-Za-z_]\w*)",
                r"macro_rules!\s*([A-Za-z_]\w*)",
            ])
        }),
        Lang::Python => PY.get_or_init(|| {
            mk(&[
                r"^\s*(?:async\s+)?def\s+(\w+)",
                r"^\s*class\s+(\w+)",
                r"^([A-Za-z_]\w*)\s*(?::[^=]*)?=[^=]",
            ])
        }),
        Lang::Js => JS.get_or_init(|| {
            mk(&[
                r"\bfunction\s*\*?\s*([A-Za-z_$][\w$]*)",
                r"\bclass\s+([A-Za-z_$][\w$]*)",
                r"^(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][\w$]*)",
                r"\b(?:interface|type|enum)\s+([A-Za-z_$][\w$]*)",
                r"^\s*(?:static\s+)?(?:async\s+)?([A-Za-z_$][\w$]*)\s*\([^)]*\)\s*\{",
            ])
        }),
        Lang::CLike => CL.get_or_init(|| {
            mk(&[
                r"^[A-Za-z_][\w\s\*]*?\b([A-Za-z_]\w*)\s*\(",
                r"#\s*define\s+(\w+)",
                r"\b(?:struct|union|enum|class)\s+(\w+)",
                r"typedef[^;]*\b(\w+)\s*;",
            ])
        }),
        Lang::Plain => PL.get_or_init(Vec::new),
    }
}

fn import_res() -> &'static [Regex; 6] {
    static R: OnceLock<[Regex; 6]> = OnceLock::new();
    R.get_or_init(|| {
        [
            Regex::new(r#"^\s*(?:import\s+)?(?:([A-Za-z_]\w*)\s+)?"([^"]+)"\s*\)?\s*$"#).unwrap(),
            Regex::new(r"^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+(.+?);?\s*$").unwrap(),
            Regex::new(r"^\s*from\s+\S+\s+import\s+\(?(.+?)\)?\s*$").unwrap(),
            Regex::new(r"^\s*import\s+([\w., ]+?)\s*$").unwrap(),
            Regex::new(r"^\s*import\s+(.+?)\s+from\s").unwrap(),
            Regex::new(r"\bas\s+([A-Za-z_$][\w$]*)").unwrap(),
        ]
    })
}

fn import_defs(s: &str, lang: Lang) -> Vec<String> {
    let r = import_res();
    let mut out = Vec::new();
    let names = |part: &str| -> Vec<String> {
        part.split(',')
            .filter_map(|item| {
                let item = item.trim();
                if let Some(c) = r[5].captures(item) {
                    return Some(c[1].to_string());
                }
                ident_re().find_iter(item).last().map(|m| m.as_str().to_string())
            })
            .collect()
    };
    match lang {
        Lang::Go => {
            if let Some(c) = r[0].captures(s) {
                if let Some(a) = c.get(1) {
                    out.push(a.as_str().to_string());
                } else {
                    let segs: Vec<&str> = c[2].split('/').collect();
                    let mut last = segs.last().copied().unwrap_or("");
                    if segs.len() > 1 && last.len() > 1 && last.starts_with('v') && last[1..].chars().all(|ch| ch.is_ascii_digit()) {
                        last = segs[segs.len() - 2];
                    }
                    out.push(last.replace(['-', '.'], "_"));
                }
            }
        }
        Lang::Rust => {
            if let Some(c) = r[1].captures(s) {
                let body = c[1].to_string();
                match (body.find('{'), body.rfind('}')) {
                    (Some(a), Some(b)) if b > a => out.extend(names(&body[a + 1..b])),
                    _ => out.extend(names(&body.replace("::", " "))),
                }
            }
        }
        Lang::Python => {
            if let Some(c) = r[2].captures(s) {
                out.extend(names(&c[1]));
            } else if let Some(c) = r[3].captures(s) {
                for item in c[1].split(',') {
                    let item = item.trim();
                    match r[5].captures(item) {
                        Some(a) => out.push(a[1].to_string()),
                        None => out.extend(item.split('.').next().map(|x| x.to_string())),
                    }
                }
            }
        }
        Lang::Js => {
            if let Some(c) = r[4].captures(s) {
                out.extend(names(&c[1].replace(['{', '}', '*'], ",")));
            }
        }
        _ => {}
    }
    out
}

pub fn defs(line: &[u8], lang: Lang) -> Vec<String> {
    let s = String::from_utf8_lossy(line);
    let kw = keyword_set();
    let mut out: Vec<String> = import_defs(&s, lang).into_iter().filter(|x| !x.is_empty() && !kw.contains(x.as_str())).collect();
    for re in def_res(lang) {
        if let Some(c) = re.captures(&s) {
            if let Some(m) = c.get(1) {
                let id = m.as_str();
                if !kw.contains(id) {
                    out.push(id.to_string());
                }
            }
        }
    }
    out
}

fn local_res() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"^\s*(?:(?:let|const|var)\s+(?:mut\s+)?)?\(?([A-Za-z_$][\w$]*)(?:\s*,\s*[A-Za-z_$][\w$]*)*\)?\s*(?::=|=[^=>]|:[^=:]*=[^=])").unwrap()
    })
}

pub fn local_defs(line: &[u8]) -> Vec<String> {
    let s = String::from_utf8_lossy(line);
    let kw = keyword_set();
    let mut out = Vec::new();
    if let Some(c) = local_res().captures(&s) {
        let id = c[1].to_string();
        if !kw.contains(id.as_str()) {
            out.push(id);
        }
    }
    out
}

pub fn idents(line: &[u8]) -> Vec<String> {
    let s = String::from_utf8_lossy(line);
    let kw = keyword_set();
    ident_re()
        .find_iter(&s)
        .map(|m| m.as_str())
        .filter(|id| !kw.contains(id))
        .map(|s| s.to_string())
        .collect()
}

pub struct DepGraph {
    pub adj: Vec<Vec<usize>>,
}

impl DepGraph {
    pub fn build(atom_lines: &[(Lang, usize, Vec<Vec<u8>>)]) -> DepGraph {
        let n = atom_lines.len();
        let mut defined: HashMap<String, Vec<usize>> = HashMap::new();
        let mut used: HashMap<String, Vec<usize>> = HashMap::new();
        let mut local: HashMap<(usize, String), (Vec<usize>, Vec<usize>)> = HashMap::new();
        for (i, (lang, hunk, lines)) in atom_lines.iter().enumerate() {
            let mut d: HashSet<String> = HashSet::new();
            let mut u: HashSet<String> = HashSet::new();
            let mut ld: HashSet<String> = HashSet::new();
            for l in lines {
                d.extend(defs(l, *lang));
                ld.extend(local_defs(l));
                u.extend(idents(l));
            }
            for x in d.iter().chain(ld.iter()) {
                local.entry((*hunk, x.clone())).or_default().0.push(i);
            }
            for x in &u {
                local.entry((*hunk, x.clone())).or_default().1.push(i);
            }
            for x in d.into_iter().filter(|x| global_name(x)) {
                defined.entry(x).or_default().push(i);
            }
            for x in u.into_iter().filter(|x| global_name(x)) {
                used.entry(x).or_default().push(i);
            }
        }
        let mut adj: Vec<HashSet<usize>> = vec![HashSet::new(); n];
        for (ds, us) in local.values() {
            for &a in ds {
                for &b in us {
                    if a != b {
                        adj[a].insert(b);
                        adj[b].insert(a);
                    }
                }
            }
        }
        for (name, ds) in &defined {
            if ds.len() > 24 {
                continue;
            }
            let us = match used.get(name) {
                Some(u) if u.len() <= 64 => u,
                _ => continue,
            };
            for &a in ds {
                for &b in us {
                    if a != b {
                        adj[a].insert(b);
                        adj[b].insert(a);
                    }
                }
            }
        }
        DepGraph {
            adj: adj
                .into_iter()
                .map(|s| {
                    let mut v: Vec<usize> = s.into_iter().collect();
                    v.sort_unstable();
                    v
                })
                .collect(),
        }
    }

    pub fn link_all(&mut self, atoms: &[usize]) {
        for &a in atoms {
            for &b in atoms {
                if a != b && !self.adj[a].contains(&b) {
                    self.adj[a].push(b);
                }
            }
        }
    }

    pub fn closure(&self, seed: &[usize], universe: &HashSet<usize>) -> Vec<usize> {
        let mut seen: HashSet<usize> = seed.iter().copied().collect();
        let mut stack: Vec<usize> = seed.to_vec();
        while let Some(a) = stack.pop() {
            for &b in &self.adj[a] {
                if universe.contains(&b) && seen.insert(b) {
                    stack.push(b);
                }
            }
        }
        let mut v: Vec<usize> = seen.into_iter().collect();
        v.sort_unstable();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(v: &[&str]) -> Vec<Vec<u8>> {
        v.iter().map(|s| format!("{s}\n").into_bytes()).collect()
    }

    #[test]
    fn brackets() {
        assert_eq!(bracket_delta(b"func f(x int) {", Lang::Go), 1);
        assert_eq!(bracket_delta(b"s := \"{\" // }", Lang::Go), 0);
        assert_eq!(bracket_delta(b"fn f<'a>(x: &'a str) {", Lang::Rust), 1);
        assert_eq!(bracket_delta(b"let c = '{';", Lang::Rust), 0);
        assert_eq!(bracket_delta(b"x = '(' # (", Lang::Python), 0);
    }

    #[test]
    fn split_pairs_and_balances() {
        let old = lines(&["a := 1", "b := 2"]);
        let new = lines(&["a := 3", "b := 4", "if a > b {", "  b = a", "}"]);
        let p = split_hunk(Lang::Go, 10, &old, &new);
        assert_eq!(p.len(), 3);
        assert_eq!((p[0].start, p[0].end, p[0].new.len()), (10, 11, 1));
        assert_eq!((p[1].start, p[1].end, p[1].new.len()), (11, 12, 1));
        assert_eq!((p[2].start, p[2].end, p[2].new.len()), (12, 12, 3));
    }

    #[test]
    fn python_blocks_group() {
        let new = lines(&["def f(x):", "    y = x", "    return y", "z = 1"]);
        let p = split_hunk(Lang::Python, 0, &[], &new);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].new.len(), 3);
    }

    #[test]
    fn imports_define_names() {
        assert_eq!(defs(b"\t\"path/filepath\"\n", Lang::Go), vec!["filepath"]);
        assert_eq!(defs(b"import yaml \"gopkg.in/yaml.v3\"\n", Lang::Go), vec!["yaml"]);
        assert_eq!(defs(b"\t\"github.com/x/y/v2\"\n", Lang::Go), vec!["y"]);
        assert_eq!(defs(b"use std::collections::{HashMap, HashSet};\n", Lang::Rust), vec!["HashMap", "HashSet"]);
        assert_eq!(defs(b"use crate::diff::ChangeSet;\n", Lang::Rust), vec!["ChangeSet"]);
        assert_eq!(defs(b"from fx import flaky, m0 as base\n", Lang::Python), vec!["flaky", "base"]);
        assert_eq!(defs(b"import os, numpy as np\n", Lang::Python), vec!["os", "np"]);
        assert_eq!(defs(b"import { a, b as c } from './x';\n", Lang::Js), vec!["a", "c"]);
    }

    #[test]
    fn graph_links_signature_and_calls() {
        let atoms = vec![
            (Lang::Go, 0, lines(&["func Scale(x int, k int) int {"])),
            (Lang::Go, 1, lines(&["\treturn Scale(v, 2)"])),
            (Lang::Go, 2, lines(&["\tname := \"other\""])),
            (Lang::Go, 3, lines(&["\ty := v * 2"])),
            (Lang::Go, 3, lines(&["\treturn y + 1"])),
            (Lang::Go, 4, lines(&["\treturn y + 1"])),
        ];
        let g = DepGraph::build(&atoms);
        assert_eq!(g.adj[0], vec![1]);
        assert!(g.adj[2].is_empty());
        assert_eq!(g.adj[3], vec![4]);
        assert!(g.adj[5].is_empty());
        let uni: HashSet<usize> = [0, 1, 2].into_iter().collect();
        assert_eq!(g.closure(&[1], &uni), vec![0, 1]);
    }
}
