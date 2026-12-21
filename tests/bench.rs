mod common;
use common::*;

fn row(name: &str, repo: &Repo, args: &[&str]) -> serde_json::Value {
    let (out, s) = repo.difftrim(args);
    assert!(out.status.success(), "{}", show(&out));
    let runs = s.get("tests").or(s.get("runs")).cloned().unwrap_or_default();
    let result = if s["mode"] == "naive" {
        format!("{} hunks fail alone", s["failing_alone"])
    } else {
        format!("+{} -{}", s["result_plus"], s["result_minus"])
    };
    eprintln!("| {name} | {} | {runs} | {:.1}s | {result} |", s["jobs"], s["wall_secs"].as_f64().unwrap_or(0.0));
    s
}

fn with_cmd<'a>(base: &[&'a str], gen: &'a Gen) -> Vec<&'a str> {
    let mut v = base.to_vec();
    v.push("--match");
    v.push(gen.fail_match());
    v.push("--");
    v.extend(gen.cmd());
    v
}

#[test]
#[ignore]
fn bench_table() {
    eprintln!("| case | workers | test runs | wall | result |");
    eprintln!("|---|---|---|---|---|");
    for (lang, modules, funcs, label) in [
        (L::Go, 4, 12, "Go, 41 hunks"),
        (L::Rust, 4, 12, "Rust, 41 hunks"),
        (L::Go, 12, 110, "Go, 817 hunks"),
    ] {
        let gen = Gen { lang, modules, funcs };
        let repo = Repo::new(&format!("bench-{lang:?}-{funcs}"));
        gen.setup(&repo);
        row(&format!("{label}, difftrim"), &repo, &with_cmd(&["--base", "main", "--head", "feature", "-j", "1"], &gen));
        row(&format!("{label}, difftrim"), &repo, &with_cmd(&["--base", "main", "--head", "feature", "-j", "4"], &gen));
        row(&format!("{label}, each hunk alone"), &repo, &with_cmd(&["--base", "main", "--head", "feature", "-j", "4", "--naive"], &gen));
    }
    let gen = Gen { lang: L::Py, modules: 4, funcs: 12 };
    let repo = Repo::new("bench-slow");
    let mut base = gen.base();
    for (p, c) in base.iter_mut() {
        if p == "test_fx.py" {
            *c = c.replace("import unittest\n", "import time\nimport unittest\n").replace(
                "class T(unittest.TestCase):\n",
                "class T(unittest.TestCase):\n    @classmethod\n    def setUpClass(cls):\n        time.sleep(1)\n\n",
            );
        }
    }
    repo.write_all(&base);
    repo.commit("base");
    repo.sh("git checkout -q -b feature");
    repo.write_all(&gen.head(true));
    repo.commit("feature");
    row("Python, 41 hunks, 1s test, difftrim", &repo, &with_cmd(&["--base", "main", "--head", "feature", "-j", "1"], &gen));
    row("Python, 41 hunks, 1s test, difftrim", &repo, &with_cmd(&["--base", "main", "--head", "feature", "-j", "4"], &gen));
    row("Python, 41 hunks, 1s test, each hunk alone", &repo, &with_cmd(&["--base", "main", "--head", "feature", "-j", "4", "--naive"], &gen));
}
