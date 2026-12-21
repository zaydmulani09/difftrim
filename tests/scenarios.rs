mod common;
use common::*;

fn lock() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

fn go_args<'a>(m: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
    let mut a = vec!["--base", "main", "--head", "feature", "--match", m];
    a.extend_from_slice(extra);
    a.extend(["--", "go", "test", "-count=1", "./..."]);
    a
}

#[test]
fn interaction_needs_both_changes() {
    let _g = lock();
    let gen = Gen { lang: L::Go, modules: 4, funcs: 12 };
    let repo = Repo::new("interaction");
    repo.write_all(&gen.base());
    repo.write("m0/limits.go", "package m0\n\nconst Base = 10\n");
    repo.write("m1/limits.go", "package m1\n\nimport \"example.com/fx/m0\"\n\nconst Factor = 10\n\nfunc Limit() int {\n\treturn m0.Base + Factor\n}\n");
    repo.write("limit_test.go", "package fx_test\n\nimport (\n\t\"testing\"\n\n\t\"example.com/fx/m1\"\n)\n\nfunc TestLimit(t *testing.T) {\n\tif m1.Limit() >= 25 {\n\t\tt.Fatalf(\"limit too high: %d\", m1.Limit())\n\t}\n}\n");
    repo.commit("base");
    repo.sh("git checkout -q -b feature");
    repo.write_all(&gen.head(false));
    repo.write("m0/limits.go", "package m0\n\nconst Base = 14\n");
    repo.write("m1/limits.go", "package m1\n\nimport \"example.com/fx/m0\"\n\nconst Factor = 14\n\nfunc Limit() int {\n\treturn m0.Base + Factor\n}\n");
    repo.commit("feature");
    let (out, stats) = repo.difftrim(&go_args("--- FAIL: TestLimit", &["-j", "2"]));
    assert!(out.status.success(), "{}", show(&out));
    assert_eq!(
        sorted(changed_lines(&repo.patch())),
        sorted(vec!["-const Base = 10".into(), "+const Base = 14".into(), "-const Factor = 10".into(), "+const Factor = 14".into()]),
        "{}",
        show(&out)
    );
    assert_eq!(stats["result_hunks"], 2);
    let (out, stats) = repo.difftrim(&go_args("--- FAIL: TestLimit", &["-j", "2", "--naive"]));
    assert!(out.status.success(), "{}", show(&out));
    assert_eq!(stats["failing_alone"], 0, "{}", show(&out));
}

#[test]
fn signature_change_keeps_call_sites() {
    let _g = lock();
    let gen = Gen { lang: L::Go, modules: 4, funcs: 12 };
    let repo = Repo::new("signature");
    let scale = |head: bool| {
        if head {
            "package m0\n\nfunc Scale(x int, k int) int {\n\treturn x * (k + 1)\n}\n".to_string()
        } else {
            "package m0\n\nfunc Scale(x int) int {\n\treturn x * 2\n}\n".to_string()
        }
    };
    let uses1 = |head: bool| {
        let a = if head { "m0.Scale(v, 2)" } else { "m0.Scale(v)" };
        let b = if head { "m0.Scale(m0.Scale(v, 2), 2)" } else { "m0.Scale(m0.Scale(v))" };
        format!("package m1\n\nimport \"example.com/fx/m0\"\n\nfunc Double(v int) int {{\n\treturn {a}\n}}\n\nfunc Quad(v int) int {{\n\treturn {b}\n}}\n")
    };
    let uses2 = |head: bool| {
        let a = if head { "m0.Scale(v, 2)" } else { "m0.Scale(v)" };
        format!("package m2\n\nimport \"example.com/fx/m0\"\n\nfunc Twice(v int) int {{\n\tr := {a}\n\treturn r\n}}\n")
    };
    repo.write_all(&gen.base());
    repo.write("m0/scale.go", &scale(false));
    repo.write("m1/uses.go", &uses1(false));
    repo.write("m2/uses.go", &uses2(false));
    repo.write("double_test.go", "package fx_test\n\nimport (\n\t\"testing\"\n\n\t\"example.com/fx/m1\"\n)\n\nfunc TestDouble(t *testing.T) {\n\tif got := m1.Double(3); got != 6 {\n\t\tt.Fatalf(\"Double(3) = %d\", got)\n\t}\n}\n");
    repo.commit("base");
    repo.sh("git checkout -q -b feature");
    repo.write_all(&gen.head(false));
    repo.write("m0/scale.go", &scale(true));
    repo.write("m1/uses.go", &uses1(true));
    repo.write("m2/uses.go", &uses2(true));
    repo.commit("feature");
    let want = sorted(vec![
        "-func Scale(x int) int {".into(),
        "+func Scale(x int, k int) int {".into(),
        "-\treturn x * 2".into(),
        "+\treturn x * (k + 1)".into(),
        "-\treturn m0.Scale(v)".into(),
        "+\treturn m0.Scale(v, 2)".into(),
        "-\treturn m0.Scale(m0.Scale(v))".into(),
        "+\treturn m0.Scale(m0.Scale(v, 2), 2)".into(),
        "-\tr := m0.Scale(v)".into(),
        "+\tr := m0.Scale(v, 2)".into(),
    ]);
    let (out, with) = repo.difftrim(&go_args("--- FAIL: TestDouble", &["-j", "1"]));
    assert!(out.status.success(), "{}", show(&out));
    assert_eq!(sorted(changed_lines(&repo.patch())), want, "{}", show(&out));
    let (out, without) = repo.difftrim(&go_args("--- FAIL: TestDouble", &["-j", "1", "--no-deps"]));
    assert!(out.status.success(), "{}", show(&out));
    let plain = changed_lines(&repo.patch());
    for w in &want {
        assert!(plain.contains(w), "plain ddmin lost {w}");
    }
    let (tw, tn) = (with["tests"].as_u64().unwrap(), without["tests"].as_u64().unwrap());
    let (uw, un) = (with["unresolved"].as_u64().unwrap(), without["unresolved"].as_u64().unwrap());
    eprintln!(
        "signature change: {} lines in {tw} tests ({uw} unresolved) with dependency grouping, {} lines in {tn} tests ({un} unresolved) without",
        want.len(),
        plain.len()
    );
    assert!(tw < tn, "{tw} vs {tn}");
    assert!(plain.len() >= want.len());
}

#[test]
fn flaky_failure_with_retries() {
    let _g = lock();
    let gen = Gen { lang: L::Py, modules: 4, funcs: 12 };
    let repo = Repo::new("flaky");
    repo.write_all(&gen.base());
    repo.commit("base");
    repo.sh("git checkout -q -b feature");
    repo.write_all(&gen.head(false));
    let m0 = std::fs::read_to_string(repo.dir.join("fx/m0.py")).unwrap();
    let m0 = format!("from fx import flaky\n\n\n{}", m0.replace("    c = b\n", "    c = b + flaky.bump()\n"));
    repo.write("fx/m0.py", &m0);
    repo.write(
        "fx/flaky.py",
        "import os\n\n\ndef bump():\n    path = os.path.join(os.getcwd(), \".flaky_count\")\n    try:\n        with open(path) as f:\n            n = int(f.read() or \"0\")\n    except OSError:\n        n = 0\n    with open(path, \"w\") as f:\n        f.write(str(n + 1))\n    return 1 if n % 3 == 0 else 0\n",
    );
    repo.commit("feature");
    let (out, stats) = repo.difftrim(&["--base", "main", "--head", "feature", "-j", "2", "--retries", "2", "--match", "FAIL: test_target", "--", "python3", "-m", "unittest", "test_fx"]);
    assert!(out.status.success(), "{}", show(&out));
    let lines = changed_lines(&repo.patch());
    for want in ["+from fx import flaky", "+    c = b + flaky.bump()", "+import os", "+def bump():", "+    return 1 if n % 3 == 0 else 0"] {
        assert!(lines.iter().any(|l| l == want), "missing {want}\n{}", show(&out));
    }
    assert!(!lines.iter().any(|l| l.contains("extra") || l.contains("helper")), "{}", show(&out));
    assert_eq!(stats["rest"], "pass");
}

fn numstat(repo: &Repo, a: &str, b: &str) -> (u64, u64) {
    let out = repo.sh(&format!("git diff --numstat --no-renames {a} {b}"));
    let mut add = 0;
    let mut del = 0;
    for l in out.lines() {
        let p: Vec<&str> = l.split('\t').collect();
        add += p[0].parse::<u64>().unwrap_or(0);
        del += p[1].parse::<u64>().unwrap_or(0);
    }
    (add, del)
}

#[test]
fn split_branches_with_renames_binaries_modes_and_links() {
    let _g = lock();
    let gen = Gen { lang: L::Py, modules: 4, funcs: 12 };
    let repo = Repo::new("split");
    repo.write_all(&gen.base());
    let util: String = (0..30).map(|i| format!("def u{i}(x):\n    return x + {i}\n\n\n")).collect();
    repo.write("fx/util.py", &util);
    repo.write("fx/old.py", "def old():\n    return 1\n");
    repo.write("scripts/run.sh", "#!/bin/sh\necho run\n");
    std::fs::write(repo.dir.join("data.bin"), [0u8, 1, 2, 3, 255, 0, 7]).unwrap();
    repo.sh("ln -s fx/m1.py link.py");
    repo.commit("base");
    repo.sh("git checkout -q -b feature");
    repo.write_all(&gen.head(true));
    repo.sh("git mv fx/util.py fx/helpers.py");
    let helpers = util.replace("return x + 7\n", "return x + 70\n");
    repo.write("fx/helpers.py", &helpers);
    repo.sh("git rm -q fx/old.py");
    repo.write("fx/new_feature.py", "def shiny(x):\n    return [x] * 3\n");
    repo.sh("chmod +x scripts/run.sh");
    std::fs::write(repo.dir.join("data.bin"), [0u8, 9, 9, 9, 255, 0, 7, 8]).unwrap();
    repo.sh("rm link.py && ln -s fx/m2.py link.py");
    repo.commit("feature");
    let (out, stats) = repo.difftrim(&["--base", "main", "--head", "feature", "-j", "2", "--split", "--match", "FAIL: test_target", "--", "python3", "-m", "unittest", "test_fx"]);
    assert!(out.status.success(), "{}", show(&out));
    assert_eq!(changed_lines(&repo.patch()), gen.bug_lines(), "{}", show(&out));
    assert_eq!(stats["rest"], "pass");
    let culprit_vs_head = repo.sh("git diff difftrim/rest feature");
    assert_eq!(changed_lines(&culprit_vs_head), gen.bug_lines(), "rest differs from head by more than the culprit");
    let culprit = repo.sh("git diff main difftrim/culprit");
    assert_eq!(changed_lines(&culprit), gen.bug_lines());
    let (ca, cd) = numstat(&repo, "main", "difftrim/culprit");
    let (ra, rd) = numstat(&repo, "main", "difftrim/rest");
    let (ha, hd) = numstat(&repo, "main", "feature");
    assert_eq!((ca + ra, cd + rd), (ha, hd));
    let rest_tree = repo.sh("git ls-tree -r difftrim/rest");
    assert!(rest_tree.contains("fx/helpers.py") && !rest_tree.contains("fx/util.py"));
    assert!(rest_tree.contains("100755 blob") && rest_tree.contains("scripts/run.sh"));
    assert!(rest_tree.contains("120000 blob"));
    assert!(!rest_tree.contains("fx/old.py"));
    assert_eq!(repo.sh("git rev-parse difftrim/rest:data.bin"), repo.sh("git rev-parse feature:data.bin"));
    let wt = format!("{}-restcheck", repo.dir.display());
    repo.sh(&format!("git worktree add -q {wt} difftrim/rest && (cd {wt} && python3 -m unittest -q test_fx 2>/dev/null); rc=$?; git worktree remove --force {wt}; exit $rc"));
}

#[test]
fn hunk_level_stops_early() {
    let _g = lock();
    let gen = Gen { lang: L::Py, modules: 4, funcs: 12 };
    let repo = Repo::new("hunklevel");
    gen.setup(&repo);
    let (out, stats) = repo.difftrim(&["--base", "main", "--head", "feature", "--level", "hunk", "--match", "FAIL: test_target", "--", "python3", "-m", "unittest", "test_fx"]);
    assert!(out.status.success(), "{}", show(&out));
    assert_eq!(stats["result_hunks"], 1);
    let lines = changed_lines(&repo.patch());
    assert!(lines.len() > 2 && lines.contains(&"+    b = a + 6".to_string()), "{lines:?}");
}

#[test]
fn hanging_candidates_time_out() {
    let _g = lock();
    let repo = Repo::new("timeout");
    let noise = |head: bool| -> String {
        (0..40).map(|i| if head && i % 3 == 0 { format!("line {i} changed\n") } else { format!("line {i}\n") }).collect()
    };
    repo.write("test.sh", "if grep -q HANG a.txt && ! grep -q UNHANG a.txt; then sleep 300; fi\nif grep -q BUG a.txt; then exit 1; fi\nexit 0\n");
    repo.write("a.txt", &noise(false));
    repo.write("b.txt", &noise(false));
    repo.commit("base");
    repo.sh("git checkout -q -b feature");
    repo.write("a.txt", &format!("HANG\n{}UNHANG\n", noise(true).replace("line 10\n", "line 10 BUG\n")));
    repo.write("b.txt", &noise(true));
    repo.commit("feature");
    let start = std::time::Instant::now();
    let (out, stats) = repo.difftrim(&["--base", "main", "--head", "feature", "-j", "1", "--timeout", "1", "--", "sh", "test.sh"]);
    assert!(out.status.success(), "{}", show(&out));
    assert_eq!(changed_lines(&repo.patch()), vec!["-line 10".to_string(), "+line 10 BUG".to_string()]);
    assert!(stats["unresolved"].as_u64().unwrap() >= 1, "{}", show(&out));
    assert!(start.elapsed().as_secs() < 60);
}

#[test]
fn large_commit_scales() {
    let _g = lock();
    let gen = Gen { lang: L::Go, modules: 12, funcs: 110 };
    let repo = Repo::new("large");
    gen.setup(&repo);
    let (out, stats) = repo.difftrim(&["--base", "main", "--head", "feature", "-j", "2", "--match", gen.fail_match(), "--", "go", "test", "-count=1", "./..."]);
    assert!(out.status.success(), "{}", show(&out));
    assert_eq!(changed_lines(&repo.patch()), gen.bug_lines(), "{}", show(&out));
    let lines = stats["changed_lines_total"].as_u64().unwrap();
    let hunks = stats["hunks_total"].as_u64().unwrap();
    let tests = stats["tests"].as_u64().unwrap();
    eprintln!("large: {hunks} hunks, {lines} changed lines -> 1 line in {tests} tests, {:.1}s", stats["wall_secs"].as_f64().unwrap());
    assert!(lines > 2000, "{lines}");
    assert!(tests < 60, "{tests}");
}
