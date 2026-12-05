//! Check C output against native P-code and symbol maps for synthetic routines.
use crate::{pe, support::*};
use regex::Regex;
use roxmltree::{Document, Node};
use std::{collections::BTreeMap, fs};
const BASE: u64 = 0x1000;
const READ: &str = "5589e58b4508837d0c01740a837d0c0274098b00c9c30fb600c9c30fb700c9c3";
const WRITE: &str =
    "5589e58b4508837d0c01740d837d0c02740e8b4d108908c9c38a4d108808c9c3668b4d10668908c9c3";
fn native(code: &str, commands: &[String]) -> Vec<String> {
    let mut args = strings(&[
        "-q0",
        "-N",
        "-a",
        "x86",
        "-b",
        "32",
        "-m",
        "0x1000",
        "-e",
        "anal.cc=cdecl",
    ]);
    args.push(format!("hex://{code}"));
    // The width oracle permits trailing diagnostic frames, as did the original.
    let (out, _) = run(
        "r2",
        &args,
        format!("{}\nq\n", commands.join("\n")).as_bytes(),
    );
    let f: Vec<_> = out.split(|b| *b == 0).collect();
    assert!(f.len() > commands.len() && f[0].is_empty());
    f[1..commands.len() + 1]
        .iter()
        .map(|b| std::str::from_utf8(b).unwrap().trim().to_owned())
        .collect()
}
fn tag(n: Node<'_, '_>, name: &str) -> bool {
    n.has_tag_name(name)
}
fn attr<'a, 'input>(n: Node<'a, 'input>, key: &str) -> &'a str {
    n.attribute(key).expect("native XML attribute")
}
fn nodes<'a, 'input>(doc: &'a Document<'input>) -> BTreeMap<&'a str, Node<'a, 'input>> {
    doc.descendants()
        .filter(|n| tag(*n, "addr") && n.parent().is_some_and(|p| tag(p, "varnodes")))
        .map(|n| (attr(n, "ref"), n))
        .collect()
}
fn seq_address(op: Node<'_, '_>) -> Option<u64> {
    op.children()
        .find(|n| tag(*n, "seqnum"))
        .map(|n| u64::from_str_radix(attr(n, "offset").trim_start_matches("0x"), 16).unwrap())
}
fn access_widths(xml: &str, opcode: &str, sites: &BTreeMap<u64, u64>) -> BTreeMap<u64, u64> {
    let doc = Document::parse(xml).expect("native P-code XML");
    let map = nodes(&doc);
    let mut result = BTreeMap::new();
    for op in doc
        .descendants()
        .filter(|n| tag(*n, "op") && n.attribute("code") == Some(opcode))
    {
        let Some(address) = seq_address(op) else {
            continue;
        };
        if !sites.contains_key(&address) {
            continue;
        }
        let refs: Vec<_> = op.children().filter(|n| tag(*n, "addr")).collect();
        let node = map[attr(
            if opcode == "2" {
                refs[0]
            } else {
                *refs.last().unwrap()
            },
            "ref",
        )];
        assert!(
            result
                .insert(address, attr(node, "size").parse().unwrap())
                .is_none(),
            "duplicate access"
        );
    }
    result
}
fn exact(code: &str, signature: &str, opcode: &str, expected: [(u64, u64); 3]) {
    let f = native(
        code,
        &[
            "af".into(),
            "afn probe".into(),
            format!("'afs {signature}"),
            "e r2ghidra.casts".into(),
            "pdg".into(),
            "pdgx".into(),
            "e r2ghidra.deadcode=true".into(),
            "pdgx".into(),
        ],
    );
    assert_eq!(f[3], "true");
    assert!(
        Regex::new(r"\*\((?:uint8_t|uchar|int8_t|char) \*\)")
            .unwrap()
            .is_match(&f[4])
    );
    assert!(
        Regex::new(r"\*\((?:uint16_t|ushort|int16_t|short) \*\)")
            .unwrap()
            .is_match(&f[4])
    );
    let sites = expected
        .map(|(addr, size)| (BASE + addr, size))
        .into_iter()
        .collect();
    for xml in [&f[5], &f[7]] {
        assert_eq!(access_widths(xml, opcode, &sites), sites);
    }
}
pub fn loads() {
    exact(
        READ,
        "uint32_t probe(uint32_t *address, uint32_t width)",
        "2",
        [(0x12, 4), (0x16, 1), (0x1b, 2)],
    )
}
pub fn stores() {
    exact(
        WRITE,
        "void probe(uint32_t *address, uint32_t width, uint32_t value)",
        "3",
        [(0x15, 4), (0x1c, 1), (0x24, 2)],
    )
}
fn symbols<'a, 'input>(doc: &'a Document<'input>) -> BTreeMap<&'a str, Node<'a, 'input>> {
    doc.descendants()
        .filter(|n| {
            tag(*n, "symbol")
                && n.ancestors()
                    .skip(1)
                    .take(4)
                    .map(|p| p.tag_name().name())
                    .eq(["mapsym", "symbollist", "scope", "localdb"])
        })
        .map(|n| (attr(n, "name"), n))
        .collect()
}
fn stack_import(named: bool) {
    let code = concat!(
        "5589e583ec148d45ec50c645ec01c645ed02c645ee03c645ef04",
        "c645f005c645f106c645f207c645f308c645f409c645f50a",
        "c645f60bc645f70cc645f80dc645f90ec645fa0fc645fb10",
        "c645fc11e80500000083c404c9c38b4424040fb64001c3"
    );
    let mut prep = strings(&["af", "af @ 0x1058"]);
    if named {
        prep.extend(strings(&[
            "afvn selected_byte var_13h",
            "afvt selected_byte uint8_t",
        ]));
    }
    prep.extend(strings(&[
        "afvj",
        "e r2ghidra.verbose=true",
        "pdgj",
        "pdgd",
        "afvj",
    ]));
    let f = native(code, &prep);
    let f = &f[f.len() - 5..];
    assert_eq!(f[0], f[4]);
    let v = json(&f[4]);
    let variables: BTreeMap<_, _> = v["bp"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| (v["name"].as_str().unwrap(), v))
        .collect();
    assert_eq!(variables["var_14h"]["type"], "int32_t");
    let byte_name = if named { "selected_byte" } else { "var_13h" };
    assert_eq!(
        variables[byte_name]["type"],
        if named { "uint8_t" } else { "int8_t" }
    );
    let out = json(&f[2]);
    let c = out["code"].as_str().unwrap();
    for s in ["return;", "fcn.00001058(&", "var_4h = 0x11;"] {
        assert!(c.contains(s), "{s} missing");
    }
    let skipped = if named { "var_14h" } else { "var_13h" };
    assert!(c.contains(&format!("Not importing overlapping variable {skipped}")));
    let doc = Document::parse(&f[3]).unwrap();
    let syms = symbols(&doc);
    assert!(!syms.contains_key(skipped));
    let retained = if named { byte_name } else { "var_14h" };
    assert_eq!(attr(syms[retained], "typelock"), "true");
    assert!(c.contains(if named {
        "selected_byte = 2;"
    } else {
        "var_14h._1_1_ = 2;"
    }));
}
pub fn automatic_locals() {
    stack_import(false)
}
pub fn named_local() {
    stack_import(true)
}
pub fn narrow_stack() {
    let code = "5589e5518a45088845ff8d45ff50e80900000083c4040fb645ffc9c38b442404fe00c3";
    let f = native(
        code,
        &strings(&[
            "af",
            "af @ 0x101c",
            "afn byte_helper @ 0x101c",
            "'afs void byte_helper(uint8_t *p) @ 0x101c",
            "afn probe",
            "'afs uint32_t probe(uint8_t input)",
            "afvj",
            "pdgj",
            "pdgx",
            "pdgd",
            "afvj",
        ]),
    );
    let f = &f[f.len() - 5..];
    assert_eq!(f[0], f[4]);
    let v = json(&f[4]);
    let vars: BTreeMap<_, _> = v["bp"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| (v["name"].as_str().unwrap(), v))
        .collect();
    assert_eq!(vars["var_1h"]["type"], "int8_t");
    let out = json(&f[1]);
    let c = out["code"].as_str().unwrap();
    for s in [
        "var_1h = input;",
        "byte_helper(&var_1h);",
        "return (uint32_t)var_1h;",
    ] {
        assert!(c.contains(s), "{s} missing");
    }
    let doc = Document::parse(&f[3]).unwrap();
    let syms = symbols(&doc);
    assert_eq!(attr(syms["input"], "typelock"), "true");
    assert_eq!(attr(syms["var_1h"], "namelock"), "true");
    assert_ne!(syms["var_1h"].attribute("typelock"), Some("true"));
    let doc = Document::parse(&f[2]).unwrap();
    let map = nodes(&doc);
    let mut stack = BTreeMap::new();
    for op in doc.descendants().filter(|n| tag(*n, "op")) {
        let Some(addr) = seq_address(op) else {
            continue;
        };
        if ![0x1007, 0x1016].contains(&addr) {
            continue;
        }
        for r in op.children().filter(|n| tag(*n, "addr")) {
            let node = map[attr(r, "ref")];
            if node.attribute("space") == Some("stack")
                && node.attribute("offset") == Some("0xfffffffb")
            {
                stack.insert(addr, attr(node, "size"));
            }
        }
    }
    assert_eq!(stack, [(0x1007, "1"), (0x1016, "1")].into_iter().collect());
}
pub fn compiler_profile() {
    for bits in [32, 64] {
        let t = tempfile::tempdir().unwrap();
        let b = t.path().join("probe.exe");
        let p = t.path().join("probe.prj");
        let x = t.path().join("explicit.prj");
        let data = pe::make_pe(bits, 0x400000, false);
        fs::write(&b, &data).unwrap();
        let q = strings(&["e r2ghidra.compiler", "pdgss"]);
        let auto = ["default".into(), format!("x86:LE:{bits}:default:windows")];
        let gcc = ["gcc".into(), format!("x86:LE:{bits}:default:gcc")];
        let mut cmd = q.clone();
        cmd.push(format!("prj save {}", path(&p)));
        let (f, _) = project(&cmd, &["-B".into(), "0x10000000".into(), path(&b)], true);
        assert_eq!(f[..2], auto);
        let mut cmd = vec![format!("prj open {}", path(&p))];
        cmd.extend(q.clone());
        cmd.push("e r2ghidra.compiler=gcc".into());
        cmd.extend(q.clone());
        cmd.push(format!("prj save {}", path(&x)));
        cmd.push("e r2ghidra.compiler=default".into());
        cmd.extend(q.clone());
        let (f, d) = project(&cmd, &strings(&["-"]), false);
        assert!(!d.contains("Cannot restore"));
        assert_eq!(f[1..3], auto);
        assert_eq!(f[4..6], gcc);
        assert_eq!(f[8..10], auto);
        let mut cmd = vec![format!("prj open {}", path(&x))];
        cmd.extend(q);
        let (f, d) = project(&cmd, &strings(&["-"]), false);
        assert!(!d.contains("Cannot restore"));
        assert_eq!(f[1..], gcc);
        assert_eq!(fs::read(b).unwrap(), data);
    }
}
