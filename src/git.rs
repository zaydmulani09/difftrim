use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

pub fn git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    git_bytes(dir, args).map(|b| String::from_utf8_lossy(&b).into_owned())
}

pub fn git_quiet(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn rev_parse(dir: &Path, rev: &str) -> Result<String, String> {
    let spec = format!("{rev}^{{commit}}");
    git(dir, &["rev-parse", "--verify", "--quiet", &spec])
        .map(|s| s.trim().to_string())
        .map_err(|_| format!("unknown revision: {rev}"))
}

pub fn toplevel(dir: &Path) -> Result<PathBuf, String> {
    let s = git(dir, &["rev-parse", "--show-toplevel"])
        .map_err(|_| format!("{} is not inside a git repository", dir.display()))?;
    Ok(PathBuf::from(s.trim()))
}

pub fn common_dir(dir: &Path) -> Result<PathBuf, String> {
    let s = git(dir, &["rev-parse", "--git-common-dir"])?;
    let p = PathBuf::from(s.trim());
    Ok(if p.is_absolute() { p } else { dir.join(p) })
}

pub struct CatFile {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl CatFile {
    pub fn new(dir: &Path) -> Result<CatFile, String> {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot run git cat-file: {e}"))?;
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Ok(CatFile { child, stdin, stdout })
    }

    pub fn get(&mut self, sha: &str) -> Result<Vec<u8>, String> {
        writeln!(self.stdin, "{sha}").map_err(|e| e.to_string())?;
        self.stdin.flush().map_err(|e| e.to_string())?;
        let mut header = String::new();
        self.stdout.read_line(&mut header).map_err(|e| e.to_string())?;
        let parts: Vec<&str> = header.split_whitespace().collect();
        if parts.len() != 3 {
            return Err(format!("missing object {sha}"));
        }
        let size: usize = parts[2].parse().map_err(|_| format!("bad cat-file header: {header}"))?;
        let mut data = vec![0u8; size];
        self.stdout.read_exact(&mut data).map_err(|e| e.to_string())?;
        let mut nl = [0u8; 1];
        self.stdout.read_exact(&mut nl).map_err(|e| e.to_string())?;
        Ok(data)
    }
}

impl Drop for CatFile {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
