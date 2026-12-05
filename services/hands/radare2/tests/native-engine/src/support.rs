use serde_json::Value;
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
pub fn path(p: &Path) -> String {
    p.to_str().expect("UTF-8 fixture path").to_owned()
}
pub fn run(program: &str, args: &[String], input: &[u8]) -> (Vec<u8>, String) {
    // GNU timeout bounds every subprocess, including compiler invocations.
    let mut child = Command::new("timeout")
        .args(["--kill-after=2s", "30s", program])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start native fixture");
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "{program} failed: {}: {stderr}",
        output.status
    );
    (output.stdout, stderr)
}
pub fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}
pub fn frames(args: &[String], commands: &[String]) -> (Vec<String>, String) {
    let input = format!("{}\nq\n", commands.join("\n"));
    let (out, err) = run("r2", args, input.as_bytes());
    let f: Vec<_> = out.split(|b| *b == 0).collect();
    assert_eq!(f[0], b"", "initial frame");
    assert!(f.len() > commands.len(), "missing native frames");
    assert!(
        f[commands.len() + 1..].iter().all(|v| v.is_empty()),
        "extra native frames"
    );
    (
        f[1..commands.len() + 1]
            .iter()
            .map(|v| std::str::from_utf8(v).unwrap().trim().to_owned())
            .collect(),
        err,
    )
}
pub fn project(commands: &[String], extra: &[String], apply: bool) -> (Vec<String>, String) {
    let mut args = strings(&[
        "-q0",
        "-N",
        "-e",
        "scr.color=0",
        "-e",
        "bin.cache=false",
        "-e",
    ]);
    args.push(format!("bin.relocs.apply={apply}"));
    args.extend_from_slice(extra);
    frames(&args, commands)
}
pub fn json(s: &str) -> Value {
    serde_json::from_str(s).expect("native JSON")
}
pub fn rows(s: &str) -> Vec<Value> {
    json(s).as_array().unwrap().clone()
}
pub fn little(s: &str) -> u64 {
    let b = hex::decode(s).unwrap();
    assert!(b.len() <= 8);
    let mut out = [0; 8];
    out[..b.len()].copy_from_slice(&b);
    u64::from_le_bytes(out)
}
pub fn compile(source: &Path, out: &Path, flags: &[&str]) {
    let mut args = strings(&["-O0"]);
    args.extend(strings(flags));
    args.extend(["-o".into(), path(out), path(source)]);
    run("cc", &args, b"");
}
