mod common;
use common::*;

fn single_line(lang: L) {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let gen = Gen { lang, modules: 4, funcs: 12 };
    let repo = Repo::new(&format!("{lang:?}-single"));
    gen.setup(&repo);
    let mut args = vec!["--base", "main", "--head", "feature", "-j", "2", "--match", gen.fail_match(), "--"];
    args.extend(gen.cmd());
    let (out, stats) = repo.difftrim(&args);
    assert!(out.status.success(), "{}", show(&out));
    assert_eq!(changed_lines(&repo.patch()), gen.bug_lines(), "{}", show(&out));
    let hunks = stats["hunks_total"].as_u64().unwrap();
    let files = stats["files_total"].as_u64().unwrap();
    assert!((30..=60).contains(&hunks), "hunks {hunks}");
    assert!(files >= 4, "files {files}");
    assert_eq!(stats["rest"], "pass", "{}", show(&out));
    assert_eq!(stats["patch_applies"], true);
    eprintln!("{lang:?}: {hunks} hunks in {files} files -> 1 line, {} tests, {:.1}s", stats["tests"], stats["wall_secs"].as_f64().unwrap());
}

#[test]
fn go_isolates_planted_line() {
    single_line(L::Go);
}

#[test]
fn rust_isolates_planted_line() {
    single_line(L::Rust);
}

#[test]
fn python_isolates_planted_line() {
    single_line(L::Py);
}

#[test]
fn js_isolates_planted_line() {
    single_line(L::Js);
}
