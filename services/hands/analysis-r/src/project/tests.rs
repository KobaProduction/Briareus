use std::{
    collections::{BTreeSet, HashMap},
    fs::{self, DirBuilder},
    os::unix::fs::{DirBuilderExt, symlink},
    path::{Path, PathBuf},
};

use serde_json::json;
use uuid::Uuid;

use super::{
    application::{ProjectRepository, module_graph, register},
    depex::Phase,
    graph::{Evidence, scan_guids, scan_ppi_descriptors},
    import::import_workspace,
    model::*,
    store::FileStore,
};

struct Temporary(PathBuf);
impl Temporary {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("briareus-project-test-{}", Uuid::new_v4()));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove test-only directory");
    }
}
fn artifact(path: &str, data: &[u8]) -> Artifact {
    Artifact {
        path: path.to_owned(),
        size: data.len() as u64,
        sha256: Digest::of(data),
    }
}
fn write(root: &Path, path: &str, data: &[u8]) -> Artifact {
    let target = root.join(path);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(target, data).unwrap();
    artifact(path, data)
}

fn put16(data: &mut [u8], at: usize, value: u16) {
    data[at..at + 2].copy_from_slice(&value.to_le_bytes());
}
fn put32(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// A PE32 image containing a normal PPI descriptor and an embedded GUID.
/// No target code is executed; the test only verifies metadata.
fn pe_image(module: &str, guid: Uuid, value: u8) -> (Image, Vec<u8>) {
    let mut bytes = vec![0; 0x800];
    bytes[..2].copy_from_slice(b"MZ");
    put32(&mut bytes, 0x3c, 0x80);
    bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
    put16(&mut bytes, 0x84, 0x14c);
    put16(&mut bytes, 0x86, 2);
    put16(&mut bytes, 0x94, 0xe0);
    let opt = 0x98;
    put16(&mut bytes, opt, 0x10b);
    put32(&mut bytes, opt + 16, 0x1000);
    put32(&mut bytes, opt + 28, 0x400000);
    put32(&mut bytes, opt + 56, 0x3000);
    put32(&mut bytes, opt + 92, 16);
    let sections = vec![
        Section {
            name: ".text".into(),
            rva: 0x1000,
            virtual_size: 0x200,
            raw_offset: 0x400,
            raw_size: 0x200,
            flags: 0x60000020,
        },
        Section {
            name: ".data".into(),
            rva: 0x2000,
            virtual_size: 0x200,
            raw_offset: 0x600,
            raw_size: 0x200,
            flags: 0xc0000040,
        },
    ];
    for (i, s) in sections.iter().enumerate() {
        let at = opt + 0xe0 + i * 40;
        bytes[at..at + s.name.len()].copy_from_slice(s.name.as_bytes());
        put32(&mut bytes, at + 8, s.virtual_size as u32);
        put32(&mut bytes, at + 12, s.rva as u32);
        put32(&mut bytes, at + 16, s.raw_size as u32);
        put32(&mut bytes, at + 20, s.raw_offset as u32);
        put32(&mut bytes, at + 36, s.flags);
    }
    bytes[0x400..0x406].copy_from_slice(&[0xb8, value, 0, 0, 0, 0xc3]);
    bytes[0x620..0x630].copy_from_slice(&guid.to_bytes_le());
    put32(&mut bytes, 0x640, 0x80000010);
    put32(&mut bytes, 0x644, 0x402020);
    put32(&mut bytes, 0x648, 0x402080);
    let path = format!("{module}/section.pe");
    let image = Image {
        artifact: artifact(&path, &bytes),
        module: module.to_owned(),
        bits: 32,
        machine: 0x14c,
        image_base: 0x400000,
        entry_rva: 0x1000,
        entry_va: 0x401000,
        image_size: 0x3000,
        directories: (0..16)
            .map(|index| Directory {
                index,
                rva: 0,
                size: 0,
            })
            .collect(),
        sections,
        rom_offset: None,
    };
    (image, bytes)
}

struct Fixture {
    source: Temporary,
    consumer: String,
    provider: String,
    guid: Uuid,
}
fn fixture() -> Fixture {
    let source = Temporary::new();
    let guid = Uuid::from_u128(123);
    let consumer = "extracted/volume-a/file-consumer".to_owned();
    let provider = "extracted/volume-a/file-provider".to_owned();
    let wrong_phase = "extracted/volume-b/file-dxe";
    let mut modules = Vec::new();
    let mut images = Vec::new();
    let mut files = Vec::new();
    let mut sections = Vec::new();
    let mut queue = Vec::new();
    for (idx, id) in [consumer.as_str(), provider.as_str(), wrong_phase]
        .iter()
        .enumerate()
    {
        let file_guid = Uuid::from_u128(1000 + idx as u128);
        let mut ffs = vec![0; 24];
        ffs[..16].copy_from_slice(&file_guid.to_bytes_le());
        ffs[18] = if idx == 2 { 7 } else { 6 };
        let file = write(&source.0, &format!("{id}/file.obj"), &ffs);
        modules.push(Module {
            id: (*id).to_owned(),
            guid: file_guid,
            name: format!("module-{idx}"),
            ffs_type: ffs[18],
            attributes: 0,
            sha256: file.sha256.clone(),
            size: file.size,
            file: file.path.clone(),
        });
        files.push(file);
        let (image, bytes) = pe_image(id, guid, (idx + 1) as u8);
        files.push(write(&source.0, &image.artifact.path, &bytes));
        sections.push(ExtractedSection {
            artifact: image.artifact.clone(),
            module: Some((*id).to_owned()),
            kind: ".pe".into(),
        });
        queue.push(json!({"module":format!("module-{idx}"),"guid":file_guid,"sha256":image.artifact.sha256,
            "file_path":source.0.join(&image.artifact.path),"image_base":"0x400000","bits":32,"status":"indexed_not_disassembled"}));
        images.push(image);
    }
    let raw = [vec![2], guid.to_bytes_le().to_vec(), vec![8]].concat();
    let depex = write(&source.0, &format!("{consumer}/section.pie.depex"), &raw);
    sections.push(ExtractedSection {
        artifact: depex.clone(),
        module: Some(consumer.clone()),
        kind: ".depex".into(),
    });
    files.push(depex.clone());
    let original = write(&source.0, "firmware.bin", b"synthetic firmware identity");
    let catalog = json!({"schema":1,"source":original,"extracted_root":"extracted",
        "regions":[],"modules":modules,"images":images,"sections":sections,
        "depex":[{"path":depex.path,"module":consumer,"sha256":depex.sha256,"valid":true,"trailing_hex":"",
            "tokens":[{"op":"PUSH","offset":0,"guid":guid},{"op":"END","offset":17}]}],
        "guid_names":{},"guid_references":[],"extracted_files":files});
    write(
        &source.0,
        "reverse-analysis/catalog.json",
        &serde_json::to_vec(&catalog).unwrap(),
    );
    write(
        &source.0,
        "reverse-analysis/analysis-queue.json",
        &serde_json::to_vec(&queue).unwrap(),
    );
    let annotation = json!([{"image":images[0].artifact.path,"va":"0x401000","rva":"0x1000","name":"analyst_name","comment":"original evidence",
        "evidence":"synthetic independent proof","sha256":images[0].artifact.sha256}]);
    write(
        &source.0,
        "reverse-analysis/annotations.json",
        &serde_json::to_vec(&annotation).unwrap(),
    );
    let publication = json!([{"source":consumer,"target":provider,"guid":guid,"relation":"requires_ppi_installed_by","evidence":"imported report",
        "provider":{"module":provider,"module_name":"module-1","image":images[1].artifact.path,"guid":guid,
            "descriptor":"0x402040","guid_va":"0x402020","interface":"0x402080","install_call":"0x401000","evidence":"imported install claim"}}]);
    write(
        &source.0,
        "reverse-analysis/verified-ppi-links.json",
        &serde_json::to_vec(&publication).unwrap(),
    );
    let inventory = json!({"schema":1,"module":"module-0","sha256":images[0].artifact.sha256,"analysis_level":2,
        "functions":[{"va":"0x401000","rva":"0x1000","name":"entry0"}]});
    write(
        &source.0,
        "reverse-analysis/module-0-functions.json",
        &serde_json::to_vec(&inventory).unwrap(),
    );
    write(&source.0, "reverse-analysis/pseudocode/entry.json", b"{}");
    write(&source.0, "reverse-analysis/xrefs/entry.json", b"[]");
    Fixture {
        source,
        consumer,
        provider,
        guid,
    }
}

#[test]
fn import_rebuilds_evidence_and_respects_phase_and_rva() {
    let f = fixture();
    let project = import_workspace(&f.source.0, None).unwrap();
    assert_eq!(project.programs.len(), 3);
    assert_eq!(project.guid_occurrences.len(), 3);
    assert_eq!(project.ppi_descriptors.len(), 2);
    assert_eq!(project.annotations.len(), 1);
    assert_eq!(project.functions.len(), 1);
    assert_eq!(project.publications.len(), 1);
    let graph = module_graph(&project, &f.consumer, Phase::Pei, &BTreeSet::new()).unwrap();
    assert_eq!(graph.requirements.len(), 1);
    let req = &graph.requirements[0];
    assert!(req.mandatory_positive);
    assert_eq!(
        req.candidates.len(),
        1,
        "DXE GUID must not be a PEI provider"
    );
    assert_eq!(req.candidates[0].module, f.provider);
    assert!(
        req.candidates[0]
            .evidence
            .iter()
            .any(|e| matches!(e, Evidence::PpiDescriptor { .. }))
    );
    assert!(
        req.candidates[0]
            .evidence
            .iter()
            .any(|e| matches!(e, Evidence::ImportedPublication { .. }))
    );
    let ready = module_graph(&project, &f.consumer, Phase::Pei, &BTreeSet::from([f.guid])).unwrap();
    assert!(
        ready
            .predicate_evaluation
            .values()
            .all(|v| v == "ready_for_supplied_guids")
    );
    let annotation = &project.annotations[0];
    let program = project.program(&annotation.location.program_id).unwrap();
    let mapped = program.address_space(0x10000000).unwrap();
    assert_eq!(mapped.va(&annotation.location).unwrap(), 0x10001000);
    assert_eq!(annotation.analyst_name, "analyst_name");
    assert_eq!(project.functions[0].discovered_name, "entry0");
    let other = project
        .programs
        .values()
        .find(|p| p.image.module == f.provider)
        .unwrap();
    assert!(mapped.va(&other.location(0x1000).unwrap()).is_err());
    assert!(program.address_space(u32::MAX as u64).is_err());
    let distinct = import_workspace(&f.source.0, Some("independent".into())).unwrap();
    assert_ne!(distinct.id, project.id);
    assert!(
        distinct
            .programs
            .keys()
            .all(|id| !project.programs.contains_key(id))
    );
}

#[test]
fn revision_store_is_immutable_idempotent_and_concurrent() {
    let f = fixture();
    let mut project = import_workspace(&f.source.0, None).unwrap();
    let temporary = Temporary::new();
    let store = FileStore::open(&temporary.0.join("store")).unwrap();
    let (reference, _) = register(&store, &project).unwrap();
    std::thread::scope(|s| {
        let threads: Vec<_> = (0..4)
            .map(|_| s.spawn(|| store.save(&project).unwrap()))
            .collect();
        for thread in threads {
            assert_eq!(thread.join().unwrap(), reference);
        }
    });
    let old = store.load(&reference).unwrap();
    project.annotations[0].comment = "revised evidence".into();
    let second = store.save(&project).unwrap();
    assert_ne!(second, reference);
    assert_eq!(
        store.load(&reference).unwrap().annotations[0].comment,
        old.annotations[0].comment
    );
    assert_eq!(
        store.load(&second).unwrap().annotations[0].comment,
        "revised evidence"
    );
    let file = store
        .root()
        .join(reference.project_id.to_string())
        .join(format!("{}.json", reference.revision));
    let mut data = fs::read(&file).unwrap();
    data[0] ^= 1;
    fs::write(&file, data).unwrap();
    assert!(store.load(&reference).is_err());
    assert!(store.load(&second).is_ok());
    let missing = temporary.0.join("missing");
    assert!(FileStore::open_existing(&missing).is_err());
    assert!(!missing.exists());
    let alias = temporary.0.join("alias");
    symlink(store.root(), &alias).unwrap();
    assert!(FileStore::open_existing(&alias).is_err());
}

#[test]
fn import_rejects_modified_input_and_invalid_origin() {
    let f = fixture();
    let target = f.source.0.join(&f.consumer).join("section.pe");
    let bytes = fs::read(&target).unwrap();
    let mut altered = bytes.clone();
    altered[0x401] ^= 1;
    fs::write(&target, altered).unwrap();
    assert!(import_workspace(&f.source.0, None).is_err());
    fs::write(&target, bytes).unwrap();
    let file = f.source.0.join("reverse-analysis/catalog.json");
    let mut catalog: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    catalog["images"][0]["entry_va"] = json!(0x1234);
    fs::write(&file, serde_json::to_vec(&catalog).unwrap()).unwrap();
    assert!(import_workspace(&f.source.0, None).is_err());
    assert!(relative_path("../outside").is_err());
    assert!(relative_path("a/../outside").is_err());
    assert!(relative_path("/absolute").is_err());
    assert!(relative_path("a//b").is_err());
    assert!(relative_path("a/./b").is_err());
    assert!("not-a-hash".parse::<Digest>().is_err());
    assert_eq!(
        Digest::of(b"abc").to_string(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn descriptor_scan_requires_exact_guid_pointer_and_flags() {
    let guid = Uuid::from_u128(345);
    let (image, bytes) = pe_image("extracted/volume-a/file-a", guid, 7);
    let project = ProjectId(Digest::of(b"project"));
    let p = Program::new(&project, image).unwrap();
    let known = HashMap::from([(guid.to_bytes_le(), guid)]);
    let occurrences = scan_guids(&p, &bytes, &known).unwrap();
    assert_eq!(occurrences.len(), 1);
    let required = BTreeSet::from([guid]);
    let descriptors = scan_ppi_descriptors(&p, &bytes, &occurrences, &required).unwrap();
    assert_eq!(descriptors.len(), 1);
    assert_eq!(descriptors[0].location.rva, 0x2040);
    let mut invalid = bytes.clone();
    put32(&mut invalid, 0x644, 0x402021);
    assert!(
        scan_ppi_descriptors(&p, &invalid, &occurrences, &required)
            .unwrap()
            .is_empty()
    );
    let mut invalid = bytes;
    put32(&mut invalid, 0x640, 0x20);
    assert!(
        scan_ppi_descriptors(&p, &invalid, &occurrences, &required)
            .unwrap()
            .is_empty()
    );
}
