//! Synthetic PE relocation and native project roundtrips; inputs are not executed.
use crate::support::*;
use serde_json::{Value, json as j};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
pub const HEADER: usize = 0x400;
const DATA: usize = 0x600;
const RELOCS: usize = 0x800;
const IMPORTS: usize = 0xa00;
const SITES: [u64; 2] = [0x2020, 0x2040];
pub const ALTERNATE: u64 = 0x10000000;
fn u16at(b: &mut [u8], at: usize, n: u16) {
    b[at..at + 2].copy_from_slice(&n.to_le_bytes());
}
fn u32at(b: &mut [u8], at: usize, n: u32) {
    b[at..at + 4].copy_from_slice(&n.to_le_bytes());
}
fn u64at(b: &mut [u8], at: usize, n: u64) {
    b[at..at + 8].copy_from_slice(&n.to_le_bytes());
}
fn words(b: &mut [u8], at: usize, ns: &[u32]) {
    for (i, n) in ns.iter().enumerate() {
        u32at(b, at + 4 * i, *n);
    }
}
pub fn make_pe(bits: u32, preferred: u64, imports: bool) -> Vec<u8> {
    let w = (bits / 8) as usize;
    let opt_size = if bits == 32 { 0xe0 } else { 0xf0 };
    let o = 0x98;
    let mut b = vec![0; 0xc00];
    b[..2].copy_from_slice(b"MZ");
    u32at(&mut b, 0x3c, 0x80);
    b[0x80..0x84].copy_from_slice(b"PE\0\0");
    u16at(&mut b, 0x84, if bits == 32 { 0x14c } else { 0x8664 });
    u16at(&mut b, 0x86, 4);
    u16at(&mut b, 0x94, opt_size as u16);
    u16at(&mut b, 0x96, 0x2022);
    u16at(&mut b, o, if bits == 32 { 0x10b } else { 0x20b });
    words(&mut b, o + 4, &[0x200, 0x600, 0, 0x1000]);
    u32at(&mut b, o + 20, 0x1000);
    if bits == 32 {
        words(&mut b, o + 24, &[0x2000, preferred as u32]);
    } else {
        u64at(&mut b, o + 24, preferred);
    }
    words(&mut b, o + 32, &[0x1000, 0x200]);
    words(&mut b, o + 56, &[0x5000, HEADER as u32]);
    u16at(&mut b, o + 68, 10);
    let dirs = o + if bits == 32 { 96 } else { 112 };
    u32at(&mut b, dirs - 4, 16);
    words(&mut b, dirs + 40, &[0x3000, 12]);
    if imports {
        words(&mut b, dirs + 8, &[0x4000, 40]);
        words(&mut b, dirs + 96, &[0x4060, (2 * w) as u32]);
    }
    for (i, (name, rva, off, flags)) in [
        (".text", 0x1000, HEADER, 0x60000020),
        (".data", 0x2000, DATA, 0xc0000040),
        (".reloc", 0x3000, RELOCS, 0x42000040),
        (".idata", 0x4000, IMPORTS, 0xc0000040),
    ]
    .into_iter()
    .enumerate()
    {
        let a = o + opt_size + i * 40;
        b[a..a + name.len()].copy_from_slice(name.as_bytes());
        words(&mut b, a + 8, &[0x200, rva, 0x200, off as u32]);
        u32at(&mut b, a + 36, flags);
    }
    b[HEADER..HEADER + 6].copy_from_slice(&hex::decode("b807000000c3").unwrap());
    for (site, value) in SITES
        .into_iter()
        .zip([preferred + 0x1000, preferred + 0x2040])
    {
        let off = DATA + (site - 0x2000) as usize;
        b[off..off + w].copy_from_slice(&value.to_le_bytes()[..w]);
    }
    let kind = if bits == 32 { 3 } else { 10 };
    words(&mut b, RELOCS, &[0x2000, 12]);
    u16at(&mut b, RELOCS + 8, (kind << 12) | 0x20);
    u16at(&mut b, RELOCS + 10, (kind << 12) | 0x40);
    if imports {
        words(&mut b, IMPORTS, &[0x4040, 0, 0, 0x4080, 0x4060]);
        for off in [0x40, 0x60] {
            b[IMPORTS + off..IMPORTS + off + w].copy_from_slice(&0x4090u64.to_le_bytes()[..w]);
        }
        b[IMPORTS + 0x80..IMPORTS + 0x8c].copy_from_slice(b"fixture.dll\0");
        b[IMPORTS + 0x92..IMPORTS + 0xa4].copy_from_slice(b"fixture_transform\0");
    }
    b
}
fn loader(
    path: &Path,
    data: &[u8],
    bits: u32,
    mapped: u64,
    apply: bool,
) -> (Vec<Value>, Vec<Value>, Vec<u64>, String) {
    fs::write(path, data).unwrap();
    let mut commands = strings(&["irj", "iij"]);
    commands.extend(SITES.map(|s| format!("p8 {} @ {:#x}", bits / 8, mapped + s)));
    let (f, d) = project(
        &commands,
        &[
            "-B".into(),
            format!("{mapped:#x}"),
            crate::support::path(path),
        ],
        apply,
    );
    assert_eq!(fs::read(path).unwrap(), data, "source PE changed");
    (
        rows(&f[0]),
        rows(&f[1]),
        f[2..].iter().map(|s| little(s)).collect(),
        d,
    )
}
pub fn inventory() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("probe.exe");
    for bits in [32, 64] {
        for preferred in [0, 0x400000] {
            for imports in [false, true] {
                let data = make_pe(bits, preferred, imports);
                for mapped in [if preferred == 0 { 0x10000 } else { preferred }, ALTERNATE] {
                    let (raw, raw_imports, unpatched, _) = loader(&p, &data, bits, mapped, false);
                    let (patched, im, values, diag) = loader(&p, &data, bits, mapped, true);
                    assert_eq!(raw, patched);
                    assert_eq!(raw_imports, im);
                    assert_eq!(im.len(), usize::from(imports));
                    assert_eq!(patched.len(), 2 + usize::from(imports));
                    let sites = patched
                        .iter()
                        .filter(|x| x.get("name").is_none_or(|v| v.is_null() || v == ""))
                        .map(|x| x["vaddr"].as_u64().unwrap())
                        .collect::<BTreeSet<_>>();
                    assert_eq!(sites, SITES.map(|s| mapped + s).into_iter().collect());
                    assert_eq!(unpatched, [preferred + 0x1000, preferred + 0x2040]);
                    assert_eq!(values, [mapped + 0x1000, mapped + 0x2040]);
                    assert!(!diag.contains("PE base relocation"));
                }
            }
        }
    }
}
pub fn invalid_relocations() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("probe.exe");
    for bits in [32, 64] {
        let kind = if bits == 32 { 3 } else { 10 };
        for (off, wide, value) in [
            (RELOCS + 4, true, 7),
            (RELOCS + 10, false, 0x1040),
            (RELOCS + 10, false, (kind << 12) | 0x22),
            (RELOCS + 10, false, (kind << 12) | 0x900),
        ] {
            let mut data = make_pe(bits, 0x400000, false);
            if wide {
                u32at(&mut data, off, value)
            } else {
                u16at(&mut data, off, value as u16)
            }
            let (rows, imports, values, d) = loader(&p, &data, bits, ALTERNATE, true);
            assert!(rows.is_empty() && imports.is_empty());
            assert_eq!(values, [0x401000, 0x402040]);
            assert!(d.contains("PE base relocation"));
        }
    }
}
fn normalized(s: &str) -> Vec<Value> {
    rows(s)
        .into_iter()
        .map(|mut row| {
            let m = row.as_object_mut().unwrap();
            for k in ["fd", "iofd", "bfid", "map"] {
                m.remove(k);
            }
            row
        })
        .collect()
}
pub fn multi_pe() {
    for bits in [32, 64] {
        for same in [false, true] {
            for patched in [false, true] {
                pe_roundtrip(bits, same, patched)
            }
        }
    }
}
fn pe_roundtrip(bits: u32, same: bool, patched: bool) {
    let t = tempfile::tempdir().unwrap();
    let a = t.path().join("a.exe");
    let b = if same {
        a.clone()
    } else {
        t.path().join("b.exe")
    };
    let prj = t.path().join("pair.prj");
    let da = make_pe(bits, 0x400000, false);
    let mut db = da.clone();
    db[HEADER + 1] = 12;
    fs::write(&a, &da).unwrap();
    if !same {
        fs::write(&b, &db).unwrap();
    }
    let mut prep = vec![
        format!("e bin.relocs.apply={patched}"),
        format!("o {} 0x20000000", path(&b)),
    ];
    prep.extend(strings(&[
        "af @ 0x10001000",
        "af @ 0x20001000",
        "afn probe_a @ 0x10001000",
        "afn probe_b @ 0x20001000",
        "CC confirmed_a @ 0x10001000",
        "CC confirmed_b @ 0x20001000",
        "axd 0x20002080 0x10002080",
    ]));
    let mut query = strings(&[
        "obj",
        "omj",
        "aflj",
        "s 0x10001000",
        "afbj~{[0].instrs}",
        "s 0x20001000",
        "afbj~{[0].instrs}",
    ]);
    for base in [0x10000000, 0x20000000] {
        query.extend(SITES.map(|site| format!("p8 {} @ {:#x}", bits / 8, base + site)));
    }
    query.extend(strings(&[
        "CC. @ 0x10001000",
        "CC. @ 0x20001000",
        "axf @ 0x10002080",
    ]));
    let mut cmd = prep.clone();
    cmd.extend(query.clone());
    cmd.push(format!("prj save {}", path(&prj)));
    let (saved, d) = project(&cmd, &["-B".into(), "0x10000000".into(), path(&a)], true);
    assert!(!d.contains("Cannot capture"));
    let before = &saved[prep.len()..prep.len() + query.len()];
    let mut cmd = vec![format!("prj open {}", path(&prj))];
    cmd.extend(query);
    let (reopened, d) = project(&cmd, &strings(&["-"]), false);
    assert!(!d.contains("Cannot restore"));
    let after = &reopened[1..];
    let objects = rows(&after[0]);
    assert_eq!(objects.len(), 2);
    assert_eq!(
        objects
            .iter()
            .map(|o| o["iofd"].to_string())
            .collect::<BTreeSet<_>>()
            .len(),
        2
    );
    assert_eq!(normalized(&before[0]), normalized(&after[0]));
    assert_eq!(normalized(&before[1]), normalized(&after[1]));
    assert_eq!(before[2..], after[2..]);
    assert_eq!(json(&after[4]), j!([0x10001000, 0x10001005]));
    assert_eq!(json(&after[6]), j!([0x20001000, 0x20001005]));
    let bb = if patched { 0x20000000 } else { 0x400000 };
    assert_eq!(
        after[7..11].iter().map(|s| little(s)).collect::<Vec<_>>(),
        [0x10001000, 0x10002040, bb + 0x1000, bb + 0x2040]
    );
    assert!(
        after[11].contains("confirmed_a")
            && after[12].contains("confirmed_b")
            && after[13].contains("0x20002080")
    );
    assert_eq!(fs::read(a).unwrap(), da);
    assert_eq!(fs::read(b).unwrap(), if same { da } else { db });
}
pub fn elf_projects() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let source = root.join("probe.c");
    fs::write(&source, "int data = 7; int main(void) { return data; }\n").unwrap();
    for (name, flags) in [
        ("exec", vec!["-no-pie"]),
        ("pie", vec!["-pie", "-fPIE"]),
        ("shared", vec!["-shared", "-fPIC"]),
    ] {
        let b = root.join(format!("{name}.elf"));
        compile(&source, &b, &flags);
        for patched in [false, true] {
            elf_roundtrip(root, &b, patched, None);
        }
    }
    let a = root.join("pie.elf");
    let b = root.join("second.elf");
    fs::write(&source, "int data = 12; int main(void) { return data; }\n").unwrap();
    compile(&source, &b, &["-pie", "-fPIE"]);
    for second in [&a, &b] {
        elf_roundtrip(root, &a, true, Some(second));
    }
}
fn elf_roundtrip(root: &Path, binary: &Path, patched: bool, second: Option<&Path>) {
    let prj = root.join("elf.prj");
    let mut bins = vec![(binary, 0x10000000u64)];
    if let Some(b) = second {
        bins.push((b, 0x20000000));
    }
    let sources: Vec<_> = bins
        .iter()
        .map(|(p, _)| (*p, fs::read(p).unwrap()))
        .collect();
    let mut sites = vec![];
    for (p, base) in &bins {
        let (f, _) = project(
            &strings(&["irj"]),
            &["-B".into(), format!("{base:#x}"), path(p)],
            patched,
        );
        sites.extend(
            rows(&f[0])
                .iter()
                .filter_map(|row| row["vaddr"].as_u64().filter(|x| *x != 0)),
        );
    }
    assert!(!sites.is_empty());
    let mut prep = vec![];
    if let Some(b) = second {
        prep.push(format!("o {} 0x20000000", path(b)));
    }
    prep.push("aaa".into());
    let mut q = strings(&["obj", "omj", "aflj"]);
    q.extend(sites.iter().map(|a| format!("p8 8 @ {a:#x}")));
    q.push("irj".into());
    let mut cmd = prep.clone();
    cmd.extend(q.clone());
    cmd.push(format!("prj save {}", path(&prj)));
    let (f, d) = project(
        &cmd,
        &["-B".into(), "0x10000000".into(), path(binary)],
        patched,
    );
    assert!(!d.contains("Cannot capture"));
    let before = &f[prep.len()..f.len() - 1];
    let mut cmd = vec![format!("prj open {}", path(&prj))];
    cmd.extend(q);
    let (f, d) = project(&cmd, &strings(&["-"]), false);
    assert!(!d.contains("Cannot restore") && !d.contains("preflight failed"));
    let after = &f[1..];
    assert_eq!(rows(&after[0]).len(), bins.len());
    assert_eq!(normalized(&before[0]), normalized(&after[0]));
    assert_eq!(normalized(&before[1]), normalized(&after[1]));
    assert_eq!(before[2..], after[2..]);
    if second.is_some() {
        let got: Vec<_> = rows(&after[1])
            .into_iter()
            .filter(|r| r["name"] == ".got.r2")
            .collect();
        assert_eq!(got.len(), 2);
        assert_eq!(
            got.iter()
                .map(|r| r["from"].to_string())
                .collect::<BTreeSet<_>>()
                .len(),
            2
        );
    }
    for (p, b) in sources {
        assert_eq!(fs::read(p).unwrap(), b);
    }
}
pub fn invalid_projects() {
    for failure in ["changed", "missing", "truncated", "duplicate", "uri"] {
        invalid_project(failure);
    }
}
fn invalid_project(failure: &str) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let binary = root.join("a.exe");
    let project_path = root.join("saved.prj");
    let mut data = make_pe(64, 0x400000, false);
    fs::write(&binary, &data).unwrap();
    let mut commands = strings(&["af @ 0x10001000", "afn saved_name @ 0x10001000"]);
    commands.push(format!("prj save {}", path(&project_path)));
    project(
        &commands,
        &["-B".into(), "0x10000000".into(), path(&binary)],
        true,
    );
    let previous = fs::read(&project_path).unwrap();
    let candidate: PathBuf = match failure {
        "changed" => {
            data[HEADER + 1] = 12;
            fs::write(&binary, &data).unwrap();
            project_path.clone()
        }
        "missing" => {
            fs::remove_file(&binary).unwrap();
            project_path.clone()
        }
        _ => {
            let mut b = previous.clone();
            match failure {
                "truncated" => b.push(1),
                "duplicate" => {
                    let mut at = 8;
                    loop {
                        assert!(at + 8 <= previous.len());
                        let size =
                            u32::from_le_bytes(previous[at..at + 4].try_into().unwrap()) as usize;
                        let kind = u32::from_le_bytes(previous[at + 4..at + 8].try_into().unwrap());
                        assert!(size >= 8 && at + size <= previous.len());
                        if kind == 0 {
                            b.extend_from_slice(&previous[at..at + size]);
                            break;
                        }
                        at += size;
                    }
                }
                "uri" => {
                    let mut uri = path(&binary).into_bytes();
                    let mut invalid = b"invalid://".to_vec();
                    invalid.resize(uri.len(), b'a');
                    uri.push(0);
                    invalid.push(0);
                    let mut found = false;
                    for at in 0..=b.len() - uri.len() {
                        if b[at..at + uri.len()] == uri {
                            b[at..at + uri.len()].copy_from_slice(&invalid);
                            found = true;
                        }
                    }
                    assert!(found);
                }
                _ => unreachable!(),
            }
            let p = root.join("invalid.prj");
            fs::write(&p, b).unwrap();
            p
        }
    };
    let prep = strings(&[
        "af @ 0x7000",
        "afn current_session @ 0x7000",
        "CC retained @ 0x7000",
    ]);
    let queries = strings(&["omj", "aflj", "p8 6 @ 0x7000", "CC. @ 0x7000"]);
    let mut cmd = prep.clone();
    cmd.extend(queries.clone());
    cmd.push(format!("prj open {}", path(&candidate)));
    cmd.extend(queries.clone());
    let (f, d) = project(
        &cmd,
        &strings(&[
            "-a",
            "x86",
            "-b",
            "64",
            "-m",
            "0x7000",
            "hex://b807000000c3",
        ]),
        false,
    );
    assert!(
        d.contains("Project preflight failed; current session retained"),
        "{failure}: {d}"
    );
    let expected = match failure {
        "changed" => "Project binary contents changed",
        "missing" => "Missing project map file",
        "uri" => "Disallowed project map URI handler",
        _ => "",
    };
    assert!(d.contains(expected));
    let before = &f[prep.len()..prep.len() + queries.len()];
    let after = &f[prep.len() + queries.len() + 1..];
    assert_eq!(before, after);
    assert!(after[1].contains("current_session") && !after[1].contains("saved_name"));
    assert_eq!(fs::read(project_path).unwrap(), previous);
}
