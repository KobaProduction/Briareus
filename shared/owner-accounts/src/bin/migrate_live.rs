//! One-off operator-invoked direct PostgreSQL account transfer (#594).
//! Usage: `migrate_live --check SOURCE_ENV_FILE` (read-only) or
//! `migrate_live --transfer SOURCE_ENV_FILE`.
//! Source secrets must be in a private regular file (mode 0600), supplied by
//! an authorized operator workflow; never print them or place them in Git.
//! The protected BRIAREUS_ENCRYPTION_KEY must be the EXISTING Panel Fernet key.
//! It is reused without rotation to encrypt imported owner records, and must
//! already be provisioned as a Shared secret before switching the Hands.
//! This tool never creates, rotates or displays encryption keys.
//! Remove the one-off binary from source after accepted production migration.
use anyhow::{Context, Result, bail, ensure};
use briareus_owner_accounts::{AccountPublic, CommitIdentity, ImportAccount, Owner, OwnerStore};
use chrono::NaiveDateTime;
use fernet::Fernet;
use sha2::{Digest, Sha256};
use sqlx::{
    PgPool, Row,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{collections::BTreeMap, fs, os::unix::fs::PermissionsExt, path::Path, time::Duration};
use zeroize::Zeroizing;

fn seed(source_env: &Path) -> Result<BTreeMap<String, Zeroizing<String>>> {
    let meta =
        fs::symlink_metadata(source_env).context("protected environment file not present")?;
    ensure!(
        meta.file_type().is_file() && meta.permissions().mode() & 0o077 == 0,
        "source environment file must be a private regular file"
    );
    ensure!(
        meta.len() <= 16 * 1024,
        "source environment file exceeds 16 KiB"
    );
    let raw = Zeroizing::new(fs::read_to_string(source_env)?);
    let mut vars = BTreeMap::new();
    for line in raw.lines() {
        let (key, value) = line.split_once('=').context("bad source variable")?;
        if !key.is_empty() && !value.is_empty() {
            vars.insert(key.to_string(), Zeroizing::new(value.to_owned()));
        }
    }
    for key in [
        "BRIAREUS_ENCRYPTION_KEY",
        "POSTGRES_PASSWORD",
        "POSTGRES_USERNAME",
        "POSTGRES_DATABASE",
    ] {
        ensure!(vars.contains_key(key), "source environment missing {key}");
    }
    Ok(vars)
}

fn setting<'a>(
    vars: &'a BTreeMap<String, Zeroizing<String>>,
    name: &str,
    fallback: &'a str,
) -> &'a str {
    vars.get(name).map(|s| s.as_str()).unwrap_or(fallback)
}

fn db_options(
    vars: &BTreeMap<String, Zeroizing<String>>,
    schema: &str,
) -> Result<PgConnectOptions> {
    let port: u16 = setting(vars, "POSTGRES_PORT", "5432").parse()?;
    ensure!(port != 0, "invalid database port");
    let host = setting(vars, "POSTGRES_HOST", "postgres");
    ensure!(
        matches!(host, "postgres" | "127.0.0.1"),
        "refuse unrecognized production PostgreSQL destination"
    );
    let db = setting(vars, "POSTGRES_DATABASE", "briareus");
    ensure!(db == "briareus", "unexpected production database");
    Ok(PgConnectOptions::new_without_pgpass()
        .host(host)
        .port(port)
        .username(setting(vars, "POSTGRES_USERNAME", "postgres"))
        .password(setting(vars, "POSTGRES_PASSWORD", ""))
        .database(db)
        .options([("search_path", schema)]))
}

fn public_rows(owner: Owner) -> &'static str {
    match owner {
        Owner::Github => {
            "SELECT id,alias,auth_type,'https://api.github.com'::text as base_url, app_id::text as external_id, TRUE as verify_tls, NULL::text as ca_cert_pem, enabled, encrypted_credential, created_at, updated_at, commit_name, commit_email FROM public.github_accounts ORDER BY id"
        }
        Owner::Gitlab => {
            "SELECT id,alias,auth_type,base_url,NULL::text AS external_id,verify_tls,ca_cert_pem,enabled,encrypted_credential,created_at,updated_at,commit_name,commit_email FROM public.gitlab_accounts ORDER BY id"
        }
        Owner::Coolify => {
            "SELECT id,alias,auth_type,base_url,NULL::text AS external_id,verify_tls,ca_cert_pem,enabled,encrypted_credential,created_at,updated_at,NULL::text AS commit_name,NULL::text AS commit_email FROM public.coolify_accounts ORDER BY id"
        }
        Owner::Grafana => {
            "SELECT id,alias,auth_type,base_url,NULL::text AS external_id,verify_tls,ca_cert_pem,enabled,encrypted_credential,created_at,updated_at,NULL::text AS commit_name,NULL::text AS commit_email FROM public.grafana_accounts ORDER BY id"
        }
        Owner::Signoz => {
            "SELECT id,alias,auth_type,base_url,NULL::text AS external_id,verify_tls,ca_cert_pem,enabled,encrypted_credential,created_at,updated_at,NULL::text AS commit_name,NULL::text AS commit_email FROM public.signoz_accounts ORDER BY id"
        }
    }
}

async fn read_source(
    pool: &PgPool,
    owner: Owner,
    cipher: &Fernet,
) -> Result<Vec<(AccountPublic, Zeroizing<String>)>> {
    let rows = sqlx::query(public_rows(owner)).fetch_all(pool).await?;
    let mut result = Vec::with_capacity(rows.len());
    for r in rows {
        let created: NaiveDateTime = r.try_get("created_at")?;
        let updated: NaiveDateTime = r.try_get("updated_at")?;
        let id: String = r.try_get("id")?;
        let name: Option<String> = r.try_get("commit_name")?;
        let email: Option<String> = r.try_get("commit_email")?;
        let commit_identity = match (name, email) {
            (Some(name), Some(email)) if !name.is_empty() && !email.is_empty() => {
                Some(CommitIdentity {
                    name,
                    email,
                    account_id: Some(id.clone()),
                })
            }
            (None | Some(_), None | Some(_)) => None,
        };
        let ciphered: String = r.try_get("encrypted_credential")?;
        let decrypted = Zeroizing::new(cipher.decrypt(&ciphered).map_err(|_| {
            anyhow::anyhow!("source encryption key does not decrypt stored account")
        })?);
        let plaintext = Zeroizing::new(
            String::from_utf8(decrypted.to_vec()).context("provider credential UTF-8 invalid")?,
        );
        let p = AccountPublic {
            id,
            alias: r.try_get("alias")?,
            provider: owner.provider().to_owned(),
            auth_type: r.try_get("auth_type")?,
            base_url: r.try_get("base_url")?,
            external_id: r
                .try_get::<Option<String>, _>("external_id")?
                .filter(|s| !s.is_empty()),
            verify_tls: r.try_get("verify_tls")?,
            ca_cert_pem: r
                .try_get::<Option<String>, _>("ca_cert_pem")?
                .filter(|s| !s.is_empty()),
            enabled: r.try_get("enabled")?,
            created_at: format!("{}Z", created.format("%Y-%m-%dT%H:%M:%S%.f")),
            updated_at: format!("{}Z", updated.format("%Y-%m-%dT%H:%M:%S%.f")),
            commit_identity,
            revision: 1,
        };
        p.validate(owner).context("incompatible account metadata")?;
        ensure!(!plaintext.is_empty(), "source credential empty");
        result.push((p, plaintext));
    }
    result.sort_by(|a, b| a.0.id.cmp(&b.0.id));
    Ok(result)
}

fn expected_digest(rows: &[(AccountPublic, Zeroizing<String>)]) -> Result<String> {
    let mut hash = Sha256::new();
    for (p, _) in rows {
        let encoded = serde_json::to_vec(p)?;
        hash.update((encoded.len() as u64).to_be_bytes());
        hash.update(&encoded);
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (apply, source_file) = match args.as_slice() {
        [cmd, file] if cmd == "--check" => (false, Path::new(file)),
        [cmd, file] if cmd == "--transfer" => (true, Path::new(file)),
        _ => bail!("expected --check SOURCE_ENV_FILE or --transfer SOURCE_ENV_FILE"),
    };
    let vars = seed(source_file)?;
    let shared_key = Zeroizing::new(setting(&vars, "BRIAREUS_ENCRYPTION_KEY", "").to_owned());
    let cipher = Fernet::new(&shared_key).context("invalid shared Fernet encryption key")?;
    let source = PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(8))
        .connect_with(db_options(&vars, "public")?)
        .await?;

    // Preflight every provider and the expected total before creating any
    // owner schema. A wrong source database must not partially activate owners.
    let mut batches = Vec::new();
    let mut total = 0usize;
    for owner in Owner::ALL {
        let rows = read_source(&source, owner, &cipher).await?;
        let expected = expected_digest(&rows)?;
        total += rows.len();
        batches.push((owner, rows, expected));
    }
    ensure!(
        total == 9,
        "expected nine production accounts; stopped with {total} encountered"
    );
    if !apply {
        for (owner, rows, digest) in &batches {
            println!(
                "source {}: {} accounts, expected metadata hash {}..",
                owner.provider(),
                rows.len(),
                &digest[..12]
            );
        }
        println!("SOURCE CHECK VERIFIED: all {total} accounts, no secret values emitted");
        return Ok(());
    }

    // The existing Panel Fernet key is reused for owner storage without
    // rotation; source and destination keys must never diverge at cutover.
    for (owner, rows, expected) in batches {
        OwnerStore::prepare_empty(&source, owner).await?;
        let owned = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(db_options(&vars, owner.schema())?)
            .await?;
        let store = OwnerStore::new(owned.clone(), owner, shared_key.as_str()).await?;
        let (active, _) = store.ownership_state().await?;
        ensure!(
            !active,
            "owner {} already active; refuse repeated production cutover",
            owner.provider()
        );
        for (p, secret) in &rows {
            store
                .stage(ImportAccount {
                    public: p.clone(),
                    credential: Zeroizing::new(secret.to_string()),
                })
                .await?;
        }
        let (copied, digest) = store.manifest().await?;
        ensure!(
            copied == rows.len() && digest == expected,
            "owner {} transfer mismatch",
            owner.provider()
        );
        let again = read_source(&source, owner, &cipher).await?;
        ensure!(
            again.len() == rows.len()
                && expected_digest(&again)? == expected
                && again
                    .iter()
                    .zip(&rows)
                    .all(|((ap, ac), (bp, bc))| ap == bp && ac == bc),
            "source account or secret changed during copy for {}",
            owner.provider()
        );
        store.activate(rows.len(), &expected).await?;
        let imported = store.list().await?;
        ensure!(
            imported.len() == rows.len(),
            "owner {} count mismatch after cutover",
            owner.provider()
        );
        for (p, secret) in &rows {
            ensure!(
                imported.iter().any(|a| a == p),
                "owner {} missing public record",
                owner.provider()
            );
            if p.enabled {
                let v = store.resolve(&p.id).await?;
                ensure!(
                    v.public == *p && v.credential.as_str() == secret.as_str(),
                    "credential checksum mismatch for {}",
                    owner.provider()
                );
            }
        }
        println!(
            "transferred {}: {} verified accounts, durable owner state active",
            owner.provider(),
            rows.len()
        );
        owned.close().await;
    }
    println!("TRANSFER VERIFIED: all {total} accounts, no secret values emitted");
    Ok(())
}

#[cfg(test)]
mod source_env_tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn source_configuration_rejects_non_private_or_linked_files() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::write(&source, "BRIAREUS_ENCRYPTION_KEY=test\n").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(seed(&source).is_err());

        fs::set_permissions(&source, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(seed(&source).is_err());
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
        let link = temp.path().join("linked");
        symlink(&source, &link).unwrap();
        assert!(seed(&link).is_err());
    }
}
