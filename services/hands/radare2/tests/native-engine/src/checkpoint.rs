//! Test native checkpoint protocol directly, independent of the Rust HTTP adapter.
use crate::{
    pe::{ALTERNATE, HEADER, make_pe},
    support::path,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
struct Worker {
    child: Child,
    next: u64,
    buffer: Vec<u8>,
}
impl Worker {
    fn start(root: &Path, state: &Path) -> Self {
        let child = Command::new("r2mcp")
            .args(["-s", &path(root)])
            .env("R2MCP_CHECKPOINT_DIR", state)
            .env("R2_NOPLUGINS", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut w = Self {
            child,
            next: 0,
            buffer: vec![],
        };
        let r=w.request("initialize",json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"native-checkpoint-contract","version":"1"}}));
        assert!(r.get("result").is_some());
        w.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        w
    }
    fn send(&mut self, v: Value) {
        let mut bytes = serde_json::to_vec(&v).unwrap();
        bytes.push(b'\n');
        let s = self.child.stdin.as_mut().unwrap();
        s.write_all(&bytes).unwrap();
        s.flush().unwrap();
    }
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.next,"method":method,"params":params}));
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(i) = self.buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<_> = self.buffer.drain(..=i).collect();
                let r: Value = serde_json::from_slice(&line).unwrap();
                if r["id"] == self.next {
                    return r;
                }
                continue;
            }
            let ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis();
            assert!(ms > 0, "native response deadline");
            let out = self.child.stdout.as_mut().unwrap();
            let mut fd = libc::pollfd {
                fd: out.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // poll reads only the owned child pipe and enforces a finite deadline.
            let ready = unsafe { libc::poll(&mut fd, 1, ms as i32) };
            assert!(ready > 0, "native checkpoint response timed out");
            let mut chunk = [0; 65536];
            let n = out.read(&mut chunk).unwrap();
            assert!(n > 0, "native worker exited without responding");
            self.buffer.extend_from_slice(&chunk[..n]);
            assert!(
                self.buffer.len() <= 16 * 1024 * 1024,
                "native response exceeded bound"
            );
        }
    }
    fn tool(&mut self, name: &str, args: Value) -> Value {
        self.request("tools/call", json!({"name":name,"arguments":args}))
    }
    fn text(&mut self, name: &str, args: Value) -> String {
        let r = self.tool(name, args);
        let v = &r["result"];
        assert!(v.is_object() && v["isError"] != true, "{name}: {r}");
        v["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["type"] == "text")
            .map(|v| v["text"].as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn wait(&mut self) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                return Some(s);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn kill(&mut self) {
        let _ = self.child.kill();
        assert!(self.wait().is_some());
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.child.stdin.take();
        if self.wait().is_none() {
            self.kill();
        }
    }
}
struct Fixture {
    _temp: tempfile::TempDir,
    state: PathBuf,
    a: PathBuf,
    b: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::Builder::new()
            .prefix("briareus-checkpoint-")
            .tempdir()
            .unwrap();
        let state = temp.path().join("private-state");
        fs::create_dir(&state).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        let a = temp.path().join("a.exe");
        let b = temp.path().join("b.exe");
        let mut data = make_pe(64, 0x400000, false);
        fs::write(&a, &data).unwrap();
        data[HEADER + 1] = 9;
        fs::write(&b, &data).unwrap();
        Self {
            _temp: temp,
            state,
            a,
            b,
        }
    }
    fn worker(&self) -> Worker {
        Worker::start(self._temp.path(), &self.state)
    }
    fn files(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.state)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|s| s == "r2cp"))
            .collect()
    }
    fn original(&self) -> [Vec<u8>; 2] {
        [fs::read(&self.a).unwrap(), fs::read(&self.b).unwrap()]
    }
}
const ENTRY: &str = "0x401000";
fn open(w: &mut Worker, p: &Path) -> String {
    w.text("open_file", json!({"file_path":path(p)}))
}
fn analyze(w: &mut Worker, p: &Path, name: &str, comment: &str) -> BTreeMap<&'static str, String> {
    assert!(open(w, p).to_lowercase().contains("opened successfully"));
    assert!(
        w.text("analyze", json!({"level":2}))
            .contains("Analysis completed")
    );
    assert_eq!(
        w.text("rename_function", json!({"address":ENTRY,"name":name})),
        "ok"
    );
    assert_eq!(
        w.text(
            "set_function_prototype",
            json!({"address":ENTRY,"prototype":format!("int {name}(void)")})
        ),
        "ok"
    );
    assert_eq!(
        w.text("set_comment", json!({"address":ENTRY,"message":comment})),
        "ok"
    );
    assert_eq!(w.text("use_decompiler", json!({"name":"ghidra"})), "ok");
    let s = snapshot(w);
    assert!(
        s["prototype"].contains(name)
            && s["disassembly"].contains(comment)
            && s["decompilation"].contains("return")
    );
    s
}
fn snapshot(w: &mut Worker) -> BTreeMap<&'static str, String> {
    [
        ("count", w.text("list_functions", json!({"count":true}))),
        (
            "prototype",
            w.text("get_function_prototype", json!({"address":ENTRY})),
        ),
        (
            "disassembly",
            w.text("disassemble_function", json!({"address":ENTRY})),
        ),
        (
            "decompilation",
            w.text("decompile_function", json!({"address":ENTRY})),
        ),
        (
            "bytes",
            w.text("hexdump", json!({"address":ENTRY,"size":"6"})),
        ),
        (
            "relocation",
            w.text("hexdump", json!({"address":"0x402020","size":"8"})),
        ),
    ]
    .into_iter()
    .collect()
}
fn reopen(w: &mut Worker, p: &Path) -> BTreeMap<&'static str, String> {
    assert!(open(w, p).contains("Restored analysis checkpoint"));
    assert_eq!(w.text("use_decompiler", json!({"name":"ghidra"})), "ok");
    assert!(
        w.text("analyze", json!({"level":2}))
            .contains("Re-analysis skipped")
    );
    snapshot(w)
}
fn close(w: &mut Worker) {
    assert_eq!(w.text("close_file", json!({})), "File closed successfully.");
}
pub fn unknown_return() {
    let f = Fixture::new();
    let original = f.original();
    let declared;
    {
        let mut w = f.worker();
        assert!(
            open(&mut w, &f.a)
                .to_lowercase()
                .contains("opened successfully")
        );
        assert!(
            w.text("analyze", json!({"level":2}))
                .contains("Analysis completed")
        );
        assert_eq!(
            w.text(
                "rename_function",
                json!({"address":ENTRY,"name":"return_probe"})
            ),
            "ok"
        );
        let before = w.text("get_function_prototype", json!({"address":ENTRY}));
        assert!(before.trim().starts_with("? return_probe ("));
        assert_eq!(
            w.tool(
                "set_function_prototype",
                json!({"address":ENTRY,"prototype":before.trim()})
            )["result"]["isError"],
            true
        );
        assert_eq!(
            w.text("get_function_prototype", json!({"address":ENTRY})),
            before
        );
        assert_eq!(
            w.text(
                "set_function_prototype",
                json!({"address":ENTRY,"prototype":"void return_probe(void)"})
            ),
            "ok"
        );
        declared = w.text("get_function_prototype", json!({"address":ENTRY}));
        assert_eq!(declared.trim(), "void return_probe ();");
        close(&mut w);
    }
    {
        let mut w = f.worker();
        assert!(open(&mut w, &f.a).contains("Restored analysis checkpoint"));
        assert_eq!(
            w.text("get_function_prototype", json!({"address":ENTRY})),
            declared
        );
        close(&mut w);
    }
    assert_eq!(f.original()[0], original[0]);
}
pub fn handoff() {
    let f = Fixture::new();
    let original = f.original();
    let before;
    {
        let mut w = f.worker();
        before = analyze(&mut w, &f.a, "managed_a", "alpha; beta @ data");
        assert!(open(&mut w, &f.a).to_lowercase().contains("already opened"));
        assert_eq!(
            w.tool("open_file", json!({"file_path":path(&f.b)}))["error"]["code"],
            -32071
        );
        assert_eq!(w.wait().unwrap().code(), Some(0));
    }
    {
        let mut w = f.worker();
        let other = analyze(&mut w, &f.b, "managed_b", "separate binary");
        assert_ne!(before["prototype"], other["prototype"]);
        assert_ne!(before["bytes"], other["bytes"]);
        assert_eq!(
            w.tool("open_file", json!({"file_path":path(&f.a)}))["error"]["code"],
            -32071
        );
        assert_eq!(w.wait().unwrap().code(), Some(0));
    }
    {
        let mut w = f.worker();
        assert_eq!(before, reopen(&mut w, &f.a));
        assert_eq!(
            w.text(
                "set_comment",
                json!({"address":ENTRY,"message":"committed"})
            ),
            "ok"
        );
        w.kill();
    }
    {
        let mut w = f.worker();
        assert!(reopen(&mut w, &f.a)["disassembly"].contains("committed"));
        close(&mut w);
    }
    assert_eq!(original, f.original());
    assert_eq!(f.files().len(), 2);
}
pub fn failed_open() {
    let f = Fixture::new();
    let before;
    let cp;
    let data;
    {
        let mut w = f.worker();
        before = analyze(&mut w, &f.a, "managed_a", "original");
        cp = f.files().into_iter().next().unwrap();
        data = fs::read(&cp).unwrap();
        assert_eq!(&data[..8], b"BRCP0002");
        let mut hash = Sha256::new();
        hash.update(&data[..72]);
        hash.update(&data[104..]);
        assert_eq!(hash.finalize().as_slice(), &data[72..104]);
        let alias = f._temp.path().join("alias");
        symlink(&cp, &alias).unwrap();
        for p in [
            path(&cp),
            path(&alias),
            format!("file://{}", path(&cp)),
            format!("zip://{}", path(&cp)),
            path(&f._temp.path().join("missing")),
        ] {
            assert_eq!(
                w.tool("open_file", json!({"file_path":p}))["result"]["isError"],
                true,
                "{p}"
            );
            assert_eq!(before, snapshot(&mut w));
        }
        {
            let mut contender = f.worker();
            assert_eq!(
                contender.tool("open_file", json!({"file_path":path(&f.b)}))["result"]["isError"],
                true
            );
        }
        assert_eq!(before, snapshot(&mut w));
        close(&mut w);
    }
    let mut corrupt = data.clone();
    *corrupt.last_mut().unwrap() ^= 1;
    fs::write(&cp, corrupt).unwrap();
    {
        let mut w = f.worker();
        assert_eq!(
            w.tool("open_file", json!({"file_path":path(&f.a)}))["result"]["isError"],
            true
        );
    }
    fs::write(cp, data).unwrap();
    {
        let mut w = f.worker();
        assert_eq!(before, reopen(&mut w, &f.a));
    }
}
pub fn identity() {
    let f = Fixture::new();
    {
        let mut w = f.worker();
        analyze(&mut w, &f.a, "managed_a", "base-specific metadata");
        close(&mut w);
    }
    {
        let mut w = f.worker();
        assert!(
            !w.text(
                "open_file",
                json!({"file_path":path(&f.a),"baddr":format!("{ALTERNATE:#x}")})
            )
            .contains("Restored analysis checkpoint")
        );
        assert!(
            w.text("analyze", json!({"level":2}))
                .contains("Analysis completed")
        );
        assert!(
            !w.text(
                "get_function_prototype",
                json!({"address":format!("{:#x}",ALTERNATE+0x1000)})
            )
            .contains("managed_a")
        );
        close(&mut w);
    }
    let mut data = fs::read(&f.a).unwrap();
    data[HEADER + 1] = 11;
    fs::write(&f.a, data).unwrap();
    {
        let mut w = f.worker();
        assert!(!open(&mut w, &f.a).contains("Restored analysis checkpoint"));
        assert!(
            w.text("analyze", json!({"level":2}))
                .contains("Analysis completed")
        );
        assert!(
            !w.text("get_function_prototype", json!({"address":ENTRY}))
                .contains("managed_a")
        );
        close(&mut w);
    }
    assert_eq!(f.files().len(), 3);
}
