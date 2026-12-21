#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

pub static SERIAL: Mutex<()> = Mutex::new(());

pub struct Repo {
    pub dir: PathBuf,
}

pub fn sh(dir: &Path, cmd: &str) -> String {
    let out = Command::new("sh").arg("-c").arg(cmd).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "command failed: {cmd}\n{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

impl Repo {
    pub fn new(name: &str) -> Repo {
        let dir = std::env::temp_dir().join(format!("difftrim-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        sh(&dir, "git init -q -b main && git config user.name t && git config user.email t@example.com && git config commit.gpgsign false");
        Repo { dir }
    }

    pub fn write(&self, path: &str, content: &str) {
        let p = self.dir.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    pub fn write_all(&self, files: &[(String, String)]) {
        for (p, c) in files {
            self.write(p, c);
        }
    }

    pub fn commit(&self, msg: &str) {
        sh(&self.dir, &format!("git add -A && git commit -q -m '{msg}'"));
    }

    pub fn sh(&self, cmd: &str) -> String {
        sh(&self.dir, cmd)
    }

    pub fn difftrim(&self, args: &[&str]) -> (Output, serde_json::Value) {
        let json = self.dir.join(".git").join("stats.json");
        let _ = fs::remove_file(&json);
        let out = Command::new(env!("CARGO_BIN_EXE_difftrim"))
            .current_dir(&self.dir)
            .arg("--plain")
            .arg("--json")
            .arg(&json)
            .arg("-o")
            .arg(self.dir.join(".git").join("culprit.patch"))
            .args(args)
            .env("GOTOOLCHAIN", "local")
            .env("GOFLAGS", "-p=2")
            .env("CARGO_BUILD_JOBS", "1")
            .output()
            .unwrap();
        let stats = fs::read_to_string(&json).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(serde_json::Value::Null);
        (out, stats)
    }

    pub fn patch(&self) -> String {
        fs::read_to_string(self.dir.join(".git").join("culprit.patch")).unwrap()
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        if std::env::var("DIFFTRIM_KEEP").is_err() {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

pub fn changed_lines(patch: &str) -> Vec<String> {
    patch
        .lines()
        .filter(|l| (l.starts_with('+') && !l.starts_with("+++")) || (l.starts_with('-') && !l.starts_with("---")))
        .map(|l| l.to_string())
        .collect()
}

pub fn show(out: &Output) -> String {
    format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum L {
    Go,
    Rust,
    Py,
    Js,
}

pub struct Gen {
    pub lang: L,
    pub modules: usize,
    pub funcs: usize,
}

fn fname(l: L, i: usize) -> String {
    match l {
        L::Go => format!("F{i}"),
        _ => format!("f{i}"),
    }
}

fn helper(l: L, v2: bool) -> String {
    match (l, v2) {
        (L::Go, false) => "Helper".into(),
        (L::Go, true) => "HelperV2".into(),
        (_, false) => "helper".into(),
        (_, true) => "helper_v2".into(),
    }
}

impl Gen {
    fn func(&self, i: usize, a: i64, b: i64, refactor: bool) -> String {
        let n = fname(self.lang, i);
        match (self.lang, refactor) {
            (L::Go, false) => format!("func {n}(x int) int {{\n\treturn x*{a} + {b}\n}}\n"),
            (L::Go, true) => format!("func {n}(x int) int {{\n\ty := x * {a}\n\treturn y + {b}\n}}\n"),
            (L::Rust, false) => format!("pub fn {n}(x: i64) -> i64 {{\n    x * {a} + {b}\n}}\n"),
            (L::Rust, true) => format!("pub fn {n}(x: i64) -> i64 {{\n    let y = x * {a};\n    y + {b}\n}}\n"),
            (L::Py, false) => format!("def {n}(x):\n    return x * {a} + {b}\n"),
            (L::Py, true) => format!("def {n}(x):\n    y = x * {a}\n    return y + {b}\n"),
            (L::Js, false) => format!("function {n}(x) {{\n  return x * {a} + {b};\n}}\n"),
            (L::Js, true) => format!("function {n}(x) {{\n  const y = x * {a};\n  return y + {b};\n}}\n"),
        }
    }

    fn target(&self, head: bool, bug: bool) -> String {
        let k = if bug { 6 } else { 5 };
        match (self.lang, head) {
            (L::Go, false) => "func Target(x int) int {\n\ta := x * 5\n\tb := a + 5\n\treturn b\n}\n".into(),
            (L::Go, true) => format!("func Target(x int) int {{\n\ta := x * 5\n\tb := a + {k}\n\tc := b\n\treturn c\n}}\n"),
            (L::Rust, false) => "pub fn target(x: i64) -> i64 {\n    let a = x * 5;\n    let b = a + 5;\n    b\n}\n".into(),
            (L::Rust, true) => format!("pub fn target(x: i64) -> i64 {{\n    let a = x * 5;\n    let b = a + {k};\n    let c = b;\n    c\n}}\n"),
            (L::Py, false) => "def target(x):\n    a = x * 5\n    b = a + 5\n    return b\n".into(),
            (L::Py, true) => format!("def target(x):\n    a = x * 5\n    b = a + {k}\n    c = b\n    return c\n"),
            (L::Js, false) => "function target(x) {\n  const a = x * 5;\n  const b = a + 5;\n  return b;\n}\n".into(),
            (L::Js, true) => format!("function target(x) {{\n  const a = x * 5;\n  const b = a + {k};\n  const c = b;\n  return c;\n}}\n"),
        }
    }

    fn helper_def(&self, v2: bool) -> String {
        let h = helper(self.lang, v2);
        match self.lang {
            L::Go => format!("func {h}(x int) int {{\n\treturn x + 100\n}}\n"),
            L::Rust => format!("pub fn {h}(x: i64) -> i64 {{\n    x + 100\n}}\n"),
            L::Py => format!("def {h}(x):\n    return x + 100\n"),
            L::Js => format!("function {h}(x) {{\n  return x + 100;\n}}\n"),
        }
    }

    fn uses_prev(&self, m: usize, v2: bool) -> String {
        let h = helper(self.lang, v2);
        let p = m - 1;
        match self.lang {
            L::Go => format!("func UsesPrev(x int) int {{\n\treturn m{p}.{h}(x) * 2\n}}\n"),
            L::Rust => format!("pub fn uses_prev(x: i64) -> i64 {{\n    crate::m{p}::{h}(x) * 2\n}}\n"),
            L::Py => format!("def uses_prev(x):\n    return m{p}.{h}(x) * 2\n"),
            L::Js => format!("function uses_prev(x) {{\n  return m{p}.{h}(x) * 2;\n}}\n"),
        }
    }

    fn extra(&self, m: usize, j: usize) -> String {
        match self.lang {
            L::Go => format!("func Extra{j}(xs []int) int {{\n\ttotal := 0\n\tfor _, v := range xs {{\n\t\ttotal += v * {m}\n\t}}\n\treturn total + {j}\n}}\n"),
            L::Rust => format!("pub fn extra{j}(xs: &[i64]) -> i64 {{\n    let mut total = 0;\n    for v in xs {{\n        total += v * {m};\n    }}\n    total + {j}\n}}\n"),
            L::Py => format!("def extra{j}(xs):\n    total = 0\n    for v in xs:\n        total += v * {m}\n    return total + {j}\n"),
            L::Js => format!("function extra{j}(xs) {{\n  let total = 0;\n  for (const v of xs) {{\n    total += v * {m};\n  }}\n  return total + {j};\n}}\n"),
        }
    }

    fn exports(&self, names: &[String]) -> String {
        match self.lang {
            L::Js => format!("\nmodule.exports = {{ {} }};\n", names.join(", ")),
            _ => String::new(),
        }
    }

    fn header(&self, m: usize) -> String {
        match self.lang {
            L::Go => {
                if m > 0 {
                    format!("package m{m}\n\nimport \"example.com/fx/m{}\"\n\n", m - 1)
                } else {
                    format!("package m{m}\n\n")
                }
            }
            L::Rust => String::new(),
            L::Py => {
                if m > 0 {
                    format!("from fx import m{}\n\n\n", m - 1)
                } else {
                    String::new()
                }
            }
            L::Js => {
                if m > 0 {
                    format!("const m{} = require('./m{}');\n\n", m - 1, m - 1)
                } else {
                    String::new()
                }
            }
        }
    }

    fn path(&self, m: usize) -> String {
        match self.lang {
            L::Go => format!("m{m}/m{m}.go"),
            L::Rust => format!("src/m{m}.rs"),
            L::Py => format!("fx/m{m}.py"),
            L::Js => format!("lib/m{m}.js"),
        }
    }

    fn module(&self, m: usize, head: bool, bug: bool) -> String {
        let mut s = self.header(m);
        let mut names: Vec<String> = Vec::new();
        let sep = if self.lang == L::Py { "\n\n" } else { "\n" };
        let mut parts: Vec<String> = Vec::new();
        if m == 0 {
            parts.push(self.target(head, bug));
            names.push(if self.lang == L::Go { "Target".into() } else { "target".into() });
        }
        for i in 0..self.funcs {
            let a = (m * 7 + i) as i64 % 9 + 1;
            let b = i as i64;
            let tested = i % 5 == 3;
            let deleted = head && !tested && i % 7 == 6;
            if deleted {
                continue;
            }
            let refactor = head && i % 2 == 0;
            let bump = head && !tested && i % 6 == 1;
            parts.push(self.func(i, a, if bump { b + 1000 } else { b }, refactor));
            names.push(fname(self.lang, i));
        }
        parts.push(self.helper_def(head));
        names.push(helper(self.lang, head));
        if m > 0 {
            parts.push(self.uses_prev(m, head));
            names.push(if self.lang == L::Go { "UsesPrev".into() } else { "uses_prev".into() });
        }
        if head {
            for j in 0..2 {
                parts.push(self.extra(m, j));
                names.push(format!("{}{j}", if self.lang == L::Go { "Extra" } else { "extra" }));
            }
        }
        s.push_str(&parts.join(sep));
        s.push_str(&self.exports(&names));
        s
    }

    fn scaffold(&self) -> Vec<(String, String)> {
        let mut v = Vec::new();
        match self.lang {
            L::Go => v.push(("go.mod".into(), "module example.com/fx\n\ngo 1.21\n".into())),
            L::Rust => {
                v.push(("Cargo.toml".into(), "[package]\nname = \"fx\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n".into()));
                v.push((".gitignore".into(), "target/\n".into()));
                let mods: String = (0..self.modules).map(|m| format!("pub mod m{m};\n")).collect();
                v.push(("src/lib.rs".into(), mods));
            }
            L::Py => {
                v.push(("fx/__init__.py".into(), String::new()));
            }
            L::Js => {
                v.push(("package.json".into(), "{\n  \"name\": \"fx\",\n  \"version\": \"1.0.0\",\n  \"private\": true\n}\n".into()));
            }
        }
        v.push(self.tests());
        v
    }

    fn tests(&self) -> (String, String) {
        let t = |m: usize, i: usize, x: i64| -> (String, i64) {
            let a = (m * 7 + i) as i64 % 9 + 1;
            (format!("{m}_{i}"), x * a + i as i64)
        };
        let checks: Vec<(usize, usize, i64)> = (0..self.modules).map(|m| (m, 3usize, 2i64)).chain((0..self.modules).map(|m| (m, 8, 3))).filter(|c| c.1 < self.funcs).collect();
        match self.lang {
            L::Go => {
                let mut s = String::from("package fx_test\n\nimport (\n\t\"testing\"\n\n");
                for m in 0..self.modules {
                    s.push_str(&format!("\t\"example.com/fx/m{m}\"\n"));
                }
                s.push_str(")\n\nfunc TestTarget(t *testing.T) {\n\tif got := m0.Target(3); got != 20 {\n\t\tt.Fatalf(\"Target(3) = %d, want 20\", got)\n\t}\n}\n\nfunc TestFuncs(t *testing.T) {\n");
                for (m, i, x) in &checks {
                    let (_, want) = t(*m, *i, *x);
                    s.push_str(&format!("\tif got := m{m}.F{i}({x}); got != {want} {{\n\t\tt.Errorf(\"m{m}.F{i} = %d\", got)\n\t}}\n"));
                }
                for m in 1..self.modules {
                    s.push_str(&format!("\tif got := m{m}.UsesPrev(1); got != 202 {{\n\t\tt.Errorf(\"m{m}.UsesPrev = %d\", got)\n\t}}\n"));
                }
                s.push_str("}\n");
                ("fx_test.go".into(), s)
            }
            L::Rust => {
                let mut s = String::from("#[test]\nfn target_works() {\n    assert_eq!(fx::m0::target(3), 20);\n}\n\n#[test]\nfn funcs_work() {\n");
                for (m, i, x) in &checks {
                    let (_, want) = t(*m, *i, *x);
                    s.push_str(&format!("    assert_eq!(fx::m{m}::f{i}({x}), {want});\n"));
                }
                for m in 1..self.modules {
                    s.push_str(&format!("    assert_eq!(fx::m{m}::uses_prev(1), 202);\n"));
                }
                s.push_str("}\n");
                ("tests/it.rs".into(), s)
            }
            L::Py => {
                let mut s = String::from("import unittest\n\n");
                for m in 0..self.modules {
                    s.push_str(&format!("from fx import m{m}\n"));
                }
                s.push_str("\n\nclass T(unittest.TestCase):\n    def test_target(self):\n        self.assertEqual(m0.target(3), 20)\n\n    def test_funcs(self):\n");
                for (m, i, x) in &checks {
                    let (_, want) = t(*m, *i, *x);
                    s.push_str(&format!("        self.assertEqual(m{m}.f{i}({x}), {want})\n"));
                }
                for m in 1..self.modules {
                    s.push_str(&format!("        self.assertEqual(m{m}.uses_prev(1), 202)\n"));
                }
                s.push_str("\n\nif __name__ == \"__main__\":\n    unittest.main()\n");
                ("test_fx.py".into(), s)
            }
            L::Js => {
                let mut s = String::from("const test = require('node:test');\nconst assert = require('node:assert');\n");
                for m in 0..self.modules {
                    s.push_str(&format!("const m{m} = require('../lib/m{m}');\n"));
                }
                s.push_str("\ntest('target works', () => {\n  assert.strictEqual(m0.target(3), 20);\n});\n\ntest('funcs work', () => {\n");
                for (m, i, x) in &checks {
                    let (_, want) = t(*m, *i, *x);
                    s.push_str(&format!("  assert.strictEqual(m{m}.f{i}({x}), {want});\n"));
                }
                for m in 1..self.modules {
                    s.push_str(&format!("  assert.strictEqual(m{m}.uses_prev(1), 202);\n"));
                }
                s.push_str("});\n");
                ("test/fx.test.js".into(), s)
            }
        }
    }

    pub fn base(&self) -> Vec<(String, String)> {
        let mut v = self.scaffold();
        for m in 0..self.modules {
            v.push((self.path(m), self.module(m, false, false)));
        }
        v
    }

    pub fn head(&self, bug: bool) -> Vec<(String, String)> {
        let mut v = Vec::new();
        for m in 0..self.modules {
            v.push((self.path(m), self.module(m, true, bug)));
        }
        v
    }

    pub fn cmd(&self) -> Vec<&'static str> {
        match self.lang {
            L::Go => vec!["go", "test", "-count=1", "./..."],
            L::Rust => vec!["cargo", "test", "--offline", "-q"],
            L::Py => vec!["python3", "-m", "unittest", "test_fx"],
            L::Js => vec!["node", "--test", "test/fx.test.js"],
        }
    }

    pub fn fail_match(&self) -> &'static str {
        match self.lang {
            L::Go => "--- FAIL: TestTarget",
            L::Rust => "target_works",
            L::Py => "FAIL: test_target",
            L::Js => "not ok \\d+ - target works",
        }
    }

    pub fn bug_lines(&self) -> Vec<String> {
        match self.lang {
            L::Go => vec!["-\tb := a + 5".into(), "+\tb := a + 6".into()],
            L::Rust => vec!["-    let b = a + 5;".into(), "+    let b = a + 6;".into()],
            L::Py => vec!["-    b = a + 5".into(), "+    b = a + 6".into()],
            L::Js => vec!["-  const b = a + 5;".into(), "+  const b = a + 6;".into()],
        }
    }

    pub fn setup(&self, repo: &Repo) {
        repo.write_all(&self.base());
        repo.commit("base");
        repo.sh("git checkout -q -b feature");
        repo.write_all(&self.head(true));
        repo.commit("feature with many changes");
    }
}
