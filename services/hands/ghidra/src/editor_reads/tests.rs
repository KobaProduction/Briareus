use super::*;
use serde_json::json;

fn make(operation: &str, args: Value) -> Read {
    let mut args = args;
    args["project_id"] = json!("ghp_x");
    args["program"] = json!("/Boot/program");
    serde_json::from_value(json!({"operation":operation,"arguments":args})).unwrap()
}

fn key(query: &Read) -> Key {
    let selector = query.validate().unwrap();
    Key::new(&selector, "gen1".into(), query, selector.page.is_some())
}

#[test]
fn editor_reads_rejects_mutations_aliases_and_cross_scope() {
    for name in [
        "set_comment",
        "save_program",
        "open_program",
        "run_script_inline",
        "job_list",
    ] {
        assert!(make(name, json!({})).validate().is_err());
    }
    let mut read = make("get_comment", json!({"address":"ram:10"}));
    assert!(read.validate().is_ok());
    read.arguments.insert("program".into(), json!("../BIN"));
    assert!(read.validate().is_err());
}

#[test]
fn editor_reads_rejects_bad_decompiler_and_page_arguments() {
    assert!(
        make(
            "decompile_function",
            json!({"address":"ram:10","functions":"bad"})
        )
        .validate()
        .is_err()
    );
    assert!(
        make("list_functions_enhanced", json!({"limit":102}))
            .validate()
            .is_err()
    );
}

fn sample_functions() -> Payload {
    let mut index = functions::Index::default();
    "file".clone_into(&mut index.file_id);
    assert!(
        index
            .add(&[
                json!({"name":"Fun_A","address_full":"rom:00001000"}),
                json!({"name":"Foo","address_full":"ram:00001000"}),
                json!({"name":"fun_B","address_full":"ram:00002000"}),
            ])
            .unwrap()
    );
    Payload::Functions(index)
}

#[test]
fn editor_reads_index_filters_before_offset_with_native_space_semantics() {
    let first = make(
        "list_functions_enhanced",
        json!({"filter":"FUN_","offset":1}),
    );
    let second = make("list_functions_enhanced", json!({"filter":"RaM:0x1000"}));
    let bytes = sample_functions();
    assert!(key(&first) == key(&second));
    for (read, name) in [(first, "fun_B"), (second, "Foo")] {
        let view = bytes
            .view(&key(&read), read.validate().unwrap().page.as_ref())
            .unwrap();
        assert_eq!(view["count"], 1);
        assert_eq!(view["functions"][0]["name"], name);
        assert_eq!(view["file_id"], "file");
        assert_eq!(view["session_generation"], "gen1");
    }
}

#[tokio::test]
async fn editor_reads_identical_misses_wait_for_one_result_and_reject_late_reads() {
    let query = make("get_comment", json!({"address":"ram:1"}));
    let key = key(&query);
    let mut cache = Cache::default();
    let Lookup::Start { tx, mut rx } = cache.lookup(&key).unwrap() else {
        panic!("missing leader")
    };
    let Lookup::Wait(mut follower) = cache.lookup(&key).unwrap() else {
        panic!("duplicate fetch")
    };
    cache.invalidate("other", None);
    assert!(cache.current_flight(&key, &tx));
    cache.invalidate(&key.project, Some(&key.program));
    rx.changed().await.unwrap();
    follower.changed().await.unwrap();
    assert!(matches!(&*rx.borrow(), Some(Err(STALE))));
    assert!(matches!(&*follower.borrow(), Some(Err(STALE))));
    verify_replacement(&mut cache, key, tx).await;
}

async fn verify_replacement(cache: &mut Cache, key: Key, tx: cache::Sender) {
    let Lookup::Start {
        tx: fresh,
        rx: mut fresh_rx,
    } = cache.lookup(&key).unwrap()
    else {
        panic!("missing new fetch")
    };
    let stale = Arc::new(Payload::encode(json!("old")).unwrap());
    cache.finish(&key, tx, Ok(stale), true);
    assert!(cache.current_flight(&key, &fresh));
    let valid = Arc::new(Payload::encode(json!("new")).unwrap());
    cache.finish(&key, fresh, Ok(valid.clone()), true);
    fresh_rx.changed().await.unwrap();
    let received = fresh_rx.borrow().clone().unwrap().unwrap();
    assert!(Arc::ptr_eq(&valid, &received));
    assert!(matches!(cache.lookup(&key).unwrap(), Lookup::Start { .. }));
    cache.invalidate(&key.project, None);
}

#[test]
fn editor_reads_guards_changed_file_and_session() {
    let query = make("get_comment", json!({"address":"ram:1"}));
    let key = key(&query);
    let pinned: Read = serde_json::from_value(json!({"operation":"get_comment",
        "arguments":query.arguments,"file_id":"f1","session_generation":"gen1"}))
    .unwrap();
    let same = json!({"program":key.program,"file_id":"f1","session_generation":"gen1"});
    pinned.check_source(&same, &key).unwrap();
    pinned.check_identity(&same, &key).unwrap();
    assert_eq!(
        pinned.check_identity(&json!({"file_id":"f2"}), &key),
        Err(STALE)
    );
    assert_eq!(
        pinned.check_identity(&json!({"file_id":"f1","session_generation":"gen2"}), &key),
        Err(STALE)
    );
}

#[test]
fn editor_reads_invalidate_by_path_and_always_forget_on_close() {
    let query = make("list_functions_enhanced", json!({}));
    let key = key(&query);
    let mut cache = Cache::default();
    let Lookup::Start { tx, .. } = cache.lookup(&key).unwrap() else {
        panic!("missing leader")
    };
    cache.finish(
        &key,
        tx,
        Ok(Arc::new(Payload::Functions(functions::Index::default()))),
        true,
    );
    cache.invalidate(&key.project, Some("/unrelated"));
    assert!(matches!(cache.lookup(&key).unwrap(), Lookup::Hit(_)));
    cache.invalidate(&key.project, None);
    assert!(matches!(cache.lookup(&key).unwrap(), Lookup::Start { .. }));
}

#[test]
fn editor_reads_use_path_and_dependent_groups() {
    let functions = key(&make("list_functions_enhanced", json!({})));
    let linked = key(&make("decompile_function", json!({"address":"ram:1"})));
    assert_eq!(functions.group(), "editor:/Boot/program");
    assert_eq!(linked.group(), "editor:links");
    let mut cache = Cache::default();
    let Lookup::Start { tx, rx } = cache.lookup(&linked).unwrap() else {
        panic!("missing leader")
    };
    cache.invalidate(&linked.project, Some("/other"));
    assert!(!cache.current_flight(&linked, &tx));
    assert!(matches!(&*rx.borrow(), Some(Err(STALE))));
}

#[test]
fn editor_reads_idle_index_releases_memory_without_another_request() {
    let query = make("list_functions_enhanced", json!({}));
    let key = key(&query);
    let mut cache = Cache::default();
    assert!(cache.arm().is_none());
    let Lookup::Start { tx, .. } = cache.lookup(&key).unwrap() else {
        panic!("missing leader")
    };
    cache.finish(&key, tx, Ok(Arc::new(sample_functions())), true);
    assert!(cache.arm().is_some());
    assert!(cache.arm().is_none());
    let now = std::time::Instant::now();
    cache.expire(now);
    assert!(cache.arm().is_some());
    cache.expire(now + Duration::from_secs(301));
    assert!(cache.arm().is_none());
    assert!(matches!(cache.lookup(&key).unwrap(), Lookup::Start { .. }));
}
