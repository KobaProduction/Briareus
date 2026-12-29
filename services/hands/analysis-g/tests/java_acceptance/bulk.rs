use super::*;
use std::time::Instant;

struct Fixture {
    client: JavaMcpClient,
    id: String,
    snapshot: Value,
}

impl Fixture {
    async fn connect() -> Self {
        let (client, id) = Self::disposable().await;
        let start = Instant::now();
        let snapshot = client
            .call(
                "project_statistics",
                json!({"project_id":id,"exclude_paths":["/Scale"]}),
            )
            .await;
        println!("first snapshot {:?}", start.elapsed());
        assert_eq!(snapshot["totals"]["programs"], 8);
        assert_eq!(snapshot["totals"]["functions"], 317);
        let fixture = Self {
            client,
            id,
            snapshot,
        };
        fixture.check_layout();
        fixture
    }

    async fn disposable() -> (JavaMcpClient, String) {
        let id = std::env::var("ANALYZER_G_STATS_FIXTURE_ID").unwrap();
        assert!(id.starts_with("ghp_"));
        let client = JavaMcpClient::connect(JavaEndpoint::AnalyzerG).await;
        let info = client
            .call(
                "project_read",
                json!({"project_id":id,"operation":"get_project_info"}),
            )
            .await;
        assert_eq!(info["project_name"], "coverage_native_fixture");
        (client, id)
    }

    fn check_layout(&self) {
        for i in 1..=6 {
            self.module(&format!("/Boot/module{i}.elf"));
        }
        self.module("/Boot/main.elf");
        self.module("/References/reference.elf");
    }

    fn module(&self, path: &str) -> &Value {
        self.snapshot["modules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["path"] == path)
            .unwrap()
    }

    async fn call(&self, name: &'static str, mut args: Value) -> Value {
        args["project_id"] = json!(self.id);
        self.client.call(name, args).await
    }

    async fn open(&self, path: &str) {
        self.call(
            "program_session",
            json!({"operation":"open_project_program","path":path,"auto_analyze":false}),
        )
        .await;
    }

    async fn close(&self, path: &str) {
        self.call("program_session",json!({"operation":"close_program","name":path.rsplit('/').next().unwrap(),"save":true})).await;
    }

    async fn native_total(&self) -> u64 {
        let mut total = 0;
        for module in self.snapshot["modules"].as_array().unwrap() {
            let path = module["path"].as_str().unwrap();
            self.open(path).await;
            let count = self
                .call("query_actions", json!({"kind":"count","program":path}))
                .await;
            total += count["action_count"].as_u64().unwrap();
            assert_eq!(module["counts"]["functions"], count["action_count"]);
            self.close(path).await;
        }
        total
    }

    async fn compare_native(&self, scope: Value) {
        let start = Instant::now();
        let total = self.native_total().await;
        let old = start.elapsed();
        assert_eq!(self.snapshot["totals"]["functions"], total);
        let start = Instant::now();
        let stats = self.call("project_statistics", scope).await;
        assert_eq!(self.snapshot["totals"], stats["totals"]);
        println!(
            "{total} functions: open/count/close {old:?}, snapshot {:?}",
            start.elapsed()
        );
    }

    async fn scopes(&self) {
        let dup = self
            .call(
                "project_statistics",
                json!({"deduplicate":true,"exclude_paths":["/Scale"]}),
            )
            .await;
        assert_eq!(dup["totals"]["functions"], 280);
        assert!(
            dup["excluded"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["duplicate_of"] == "/Boot/main.elf")
        );
        self.check_references(&dup).await;
        self.partial_scope().await;
    }

    async fn check_references(&self, dup: &Value) {
        let refs = self
            .call(
                "project_statistics",
                json!({"reference_paths":["/References"],"exclude_paths":["/Scale"]}),
            )
            .await;
        assert_eq!(refs["totals"], dup["totals"]);
    }

    async fn partial_scope(&self) {
        let partial = self
            .call(
                "project_statistics",
                json!({"tree":"/Boot","paths":["/Boot/module1.elf","/Boot/missing.elf"]}),
            )
            .await;
        assert_eq!(partial["totals"]["programs"], 1);
        assert_eq!(partial["unavailable"][0]["path"], "/Boot/missing.elf");
        assert_eq!(partial["complete"], false);
    }

    async fn items(&self, path: &str) -> Vec<Value> {
        self.open(path).await;
        let list = self
            .call(
                "query_actions",
                json!({"kind":"list","program":path,"limit":100}),
            )
            .await;
        Self::annotations(list)
    }

    fn annotations(list: Value) -> Vec<Value> {
        let tag = Uuid::new_v4().simple().to_string();
        list["actions"]
            .as_array()
            .unwrap()
            .iter()
            .take(36)
            .enumerate()
            .map(|(i, f)| {
                json!({
                    "address":f["address"],"expected_native_name":f["name"],
                    "name":format!("fixture_{}_{i}",&tag[..8]),"confidence":"hypothesis",
                    "description":"Synthetic increment function",
                    "evidence":{"kind":"manual","reference":"fixture source"}
                })
            })
            .collect()
    }

    fn batch(&self, path: &str, items: &[Value]) -> Value {
        json!({"project_id":self.id,"program":path,"file_id":self.module(path)["file_id"],
              "request_id":Uuid::new_v4().to_string(),"items":items})
    }

    async fn individual(&self, path: &str, items: &[Value]) {
        for mut item in items.iter().cloned() {
            item["program"] = json!(path);
            let result = self.call("annotate_action", item).await;
            assert_eq!(result["readback_verified"], true);
        }
        self.call(
            "program_save",
            json!({"program":path,"operation":"save_program"}),
        )
        .await;
    }

    async fn timed_writes(&self) {
        let path = "/Boot/module2.elf";
        let items = self.items(path).await;
        let start = Instant::now();
        self.individual(path, &items[..16]).await;
        let old = start.elapsed();
        let request = self.batch(path, &items[16..32]);
        let start = Instant::now();
        let result = self.client.call("batch_annotate_actions", request).await;
        println!(
            "16 writes incl save: single {old:?}, batch {:?}",
            start.elapsed()
        );
        self.check_saved(path, result, 32).await;
    }

    async fn check_saved(&self, path: &str, result: Value, count: u64) {
        assert_eq!(result["saved"], true, "{result}");
        assert!(
            result["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|i| i["status"] == "applied")
        );
        self.close(path).await;
        let stats = self
            .call("project_statistics", json!({"paths":[path]}))
            .await;
        assert_eq!(stats["totals"]["covered"], count);
    }

    async fn mixed(&self) {
        let path = "/Boot/module3.elf";
        let mut items = self.items(path).await;
        items[1]["expected_native_name"] = json!("stale");
        items[2]["name"] = json!("??");
        items[3]["confidence"] = json!("strong_hypothesis");
        items[4]["confidence"] = json!("traced");
        items[5] = items[0].clone();
        items[6]["address"] = json!("00ffffff");
        let request = self.batch(path, &items[..7]);
        self.timeout_and_repeat(request).await;
        self.close(path).await;
    }

    async fn timeout_and_repeat(&self, request: Value) {
        let mut first = Box::pin(self.client.call("batch_annotate_actions", request.clone()));
        assert!(
            tokio::time::timeout(Duration::from_millis(1), &mut first)
                .await
                .is_err()
        );
        let lost = first.await;
        check_mixed(&lost);
        let repeated = self.client.call("batch_annotate_actions", request).await;
        assert_eq!(repeated["save_attempted"], false, "{repeated}");
        assert_eq!(repeated["items"][0]["status"], "already_applied");
        assert_eq!(repeated["items"][3]["status"], "already_applied");
        assert_eq!(repeated["items"][1]["status"], "conflict");
    }

    async fn interleave(&self) {
        let path = "/Boot/module5.elf";
        let other = "/Boot/module6.elf";
        let items = self.items(path).await;
        self.open(other).await;
        let request = self.batch(path, &items);
        let result = self.concurrent_read(request, other).await;
        self.check_saved(path, result, 36).await;
        self.close(other).await;
    }

    async fn concurrent_read(&self, request: Value, other: &str) -> Value {
        let reader = JavaMcpClient::connect(JavaEndpoint::AnalyzerG).await;
        let mut write = Box::pin(self.client.call("batch_annotate_actions", request));
        let read = reader.call(
            "query_actions",
            json!({"project_id":self.id,"program":other,"kind":"count"}),
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(65), &mut write)
                .await
                .is_err()
        );
        tokio::select! {
            count=read=>assert_eq!(count["action_count"],43),
            result=&mut write=>panic!("Writer completed before concurrent read: {result}"),
        }
        reader.close().await;
        write.await
    }

    async fn race(&self) {
        let path = "/Boot/module4.elf";
        let mut items = self.items(path).await;
        let a = self.batch(path, &items[..1]);
        items[0]["name"] = json!(format!("competitor_{}", Uuid::new_v4().simple()));
        let b = self.batch(path, &items[..1]);
        let other = JavaMcpClient::connect(JavaEndpoint::AnalyzerG).await;
        let (one, two) = tokio::join!(
            self.client.call("batch_annotate_actions", a),
            other.call("batch_annotate_actions", b)
        );
        let mut statuses =
            [&one["items"][0]["status"], &two["items"][0]["status"]].map(|s| s.as_str().unwrap());
        statuses.sort();
        assert_eq!(statuses, ["applied", "conflict"]);
        other.close().await;
        self.close(path).await;
    }
}

fn check_mixed(result: &Value) {
    assert_eq!(result["saved"], true, "{result}");
    assert_eq!(result["save_attempted"], true);
    let statuses = result["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["status"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        statuses,
        [
            "applied", "conflict", "rejected", "applied", "rejected", "rejected", "rejected"
        ]
    );
    println!("timeout, eventual outcome {statuses:?}");
}

#[tokio::test]
#[ignore = "requires the isolated coverage_native_fixture with the eight synthetic ELF files"]
async fn native_bulk_contract() {
    let fixture = Fixture::connect().await;
    fixture.scopes().await;
    for _ in 0..3 {
        fixture
            .compare_native(json!({"exclude_paths":["/Scale"]}))
            .await;
    }
    fixture.timed_writes().await;
    fixture.mixed().await;
    fixture.client.close().await;
}

#[tokio::test]
#[ignore = "requires exclusive use of the isolated coverage_native_fixture"]
async fn concurrent_bulk_contract() {
    let fixture = Fixture::connect().await;
    fixture.race().await;
    fixture.interleave().await;
    fixture.client.close().await;
}

#[tokio::test]
#[ignore = "requires 200 extra synthetic ELF files in /Scale in the disposable fixture"]
async fn scale_snapshot() {
    let (client, id) = Fixture::disposable().await;
    let scope = json!({"project_id":id,"tree":"/Scale"});
    let start = Instant::now();
    let snapshot = client.call("project_statistics", scope.clone()).await;
    println!("200 modules first snapshot {:?}", start.elapsed());
    assert_eq!(snapshot["complete"], true);
    assert_eq!(snapshot["totals"]["programs"], 200);
    assert_eq!(snapshot["totals"]["functions"], 7400);
    let fixture = Fixture {
        client,
        id,
        snapshot,
    };
    for i in 1..=200 {
        fixture.module(&format!("/Scale/scale{i}.elf"));
    }
    fixture.compare_native(scope).await;
    fixture.client.close().await;
}

#[path = "bulk/cross_vocabulary.rs"]
mod cross_vocabulary;
