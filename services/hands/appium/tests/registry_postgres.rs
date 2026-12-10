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
#[tokio::test]
#[ignore = "requires isolated, non-production localhost PostgreSQL fixture"]
async fn postgres_schema_adoption_and_revisioned_live_registry() {
    assert_eq!(
        std::env::var("BRIAREUS_APPIUM_TEST_POSTGRES").as_deref(),
        Ok("1")
    );
    assert_eq!(std::env::var("POSTGRES_HOST").as_deref(), Ok("127.0.0.1"));
    let one = profiles(json!([example("android_one", 4723)]));
    let (registry, snap) = RegistryStore::from_env().await.unwrap();
    assert_eq!(snap.revision, 1);
    assert!(snap.profiles.is_empty());
    assert_eq!(registry.update(1, &one).await.unwrap(), 2);
    let two = profiles(json!([
        example("android_one", 4723),
        example("android_two", 4724)
    ]));
    assert_eq!(registry.update(2, &two).await.unwrap(), 3);
    assert!(matches!(
        registry.update(2, &one).await,
        Err(Failure::Conflict)
    ));
    let (_, after_restart) = RegistryStore::from_env().await.unwrap();
    assert_eq!(after_restart.revision, 3);
    assert_eq!(after_restart.profiles.len(), 2);
    assert_eq!(registry.update(3, &profiles(json!([]))).await.unwrap(), 4);
    assert!(
        RegistryStore::from_env()
            .await
            .unwrap()
            .1
            .profiles
            .is_empty()
    );
}
