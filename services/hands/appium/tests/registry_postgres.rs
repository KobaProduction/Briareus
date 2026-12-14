//! Opt-in acceptance against one isolated disposable PostgreSQL instance.
//! Use BRIAREUS_APPIUM_TEST_POSTGRES=1 and a loopback-only test server.
use briareus_appium::{
    profiles::Profiles,
    registry::{Failure, RegistryStore},
};
use serde_json::json;

fn profiles(value: serde_json::Value) -> Profiles {
    Profiles::parse(&value.to_string()).unwrap()
}
fn example(id: &str, port: u16) -> serde_json::Value {
    json!({"id":id,"platform":"android","server_url":format!("http://127.0.0.1:{port}"),
        "device_id":format!("emulator-{port}"),"device_name":id,"app_id":"com.android.settings",
        "activity":".Settings"})
}
fn assert_isolated_postgres_fixture() {
    assert_eq!(
        std::env::var("BRIAREUS_APPIUM_TEST_POSTGRES").as_deref(),
        Ok("1")
    );
    assert_eq!(std::env::var("POSTGRES_HOST").as_deref(), Ok("127.0.0.1"));
}

async fn create_revisioned_registry() -> RegistryStore {
    let one = profiles(json!([example("android_one", 4723)]));
    let (registry, snapshot) = RegistryStore::from_env().await.unwrap();
    assert_eq!(snapshot.revision, 1);
    assert!(snapshot.profiles.is_empty());
    assert_eq!(registry.update(1, &one).await.unwrap(), 2);
    let two = profiles(json!([
        example("android_one", 4723),
        example("android_two", 4724)
    ]));
    assert_eq!(registry.update(2, &two).await.unwrap(), 3);
    registry
}

async fn assert_stale_revision_is_rejected(registry: &RegistryStore) {
    let one = profiles(json!([example("android_one", 4723)]));
    assert!(matches!(
        registry.update(2, &one).await,
        Err(Failure::Conflict)
    ));
}

async fn assert_registry_survives_restart(registry: &RegistryStore) {
    let (_, snapshot) = RegistryStore::from_env().await.unwrap();
    assert_eq!(snapshot.revision, 3);
    assert_eq!(snapshot.profiles.len(), 2);
    assert_eq!(registry.update(3, &profiles(json!([]))).await.unwrap(), 4);
    let (_, cleared) = RegistryStore::from_env().await.unwrap();
    assert!(cleared.profiles.is_empty());
}

#[tokio::test]
#[ignore = "requires isolated, non-production localhost PostgreSQL fixture"]
async fn postgres_schema_adoption_and_revisioned_live_registry() {
    assert_isolated_postgres_fixture();
    let registry = create_revisioned_registry().await;
    assert_stale_revision_is_rejected(&registry).await;
    assert_registry_survives_restart(&registry).await;
}
