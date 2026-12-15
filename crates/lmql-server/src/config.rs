//! Server configuration loading: a TOML (or JSON) file, then `LMQL_*`
//! environment variables.
//!
//! Environment variables keep the `LMQL_` prefix (pre-rebrand name) so that
//! existing deployments keep working. The general form is
//! `LMQL_<SECTION>_<KEY>`, matching `[section] key = ...` in the file, e.g.
//! `LMQL_SERVER_HTTP_ADDRESS`, `LMQL_STORAGE_DATA_DIR`, `LMQL_AUTH_API_KEYS`
//! (comma separated), `LMQL_DISTRIBUTED_NODE_MODE`.
//!
//! The storage backend is a table in the file, so it has its own variables:
//! `LMQL_STORAGE_BACKEND` (`local`, `s3` or `memory`) and, for S3,
//! `LMQL_STORAGE_S3_{BUCKET,REGION,ENDPOINT,ACCESS_KEY_ID,SECRET_ACCESS_KEY}`
//! (also accepted as `LMQL_S3_{BUCKET,REGION,ENDPOINT,ACCESS_KEY,SECRET_KEY}`;
//! credentials fall back to `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY`).
//!
//! Other `LMQL_*` variables (`LMQL_SERVER`, `LMQL_API_KEY` used by the CLI
//! client, bench variables) are ignored here.

use lmql_core::{Config, Error, Result, StorageBackend};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

/// Sections of [`Config`] that `LMQL_<SECTION>_<KEY>` variables address.
const SECTIONS: &[&str] = &[
    "server",
    "storage",
    "ingest",
    "index",
    "compaction",
    "distributed",
    "tls",
    "auth",
    "maintenance",
    "query",
];

/// Load the configuration: defaults, overlaid with the file at `path` (if
/// any), overlaid with `LMQL_*` environment variables.
pub fn load_config(path: Option<&Path>) -> Result<Config> {
    let mut config = match path {
        Some(path) => config_from_file(path)?,
        None => Config::default(),
    };
    apply_env_overrides(&mut config, std::env::vars())?;
    Ok(config)
}

/// Read a config file. `.json` files are parsed as JSON, anything else as
/// TOML. Missing sections and fields take their defaults.
pub fn config_from_file(path: &Path) -> Result<Config> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| Error::Config(format!("cannot read config file {}: {}", path.display(), e)))?;
    let is_json = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    let parsed = if is_json {
        serde_json::from_str(&text).map_err(|e| e.to_string())
    } else {
        toml::from_str(&text).map_err(|e| e.to_string())
    };
    parsed.map_err(|e| Error::Config(format!("invalid config file {}: {}", path.display(), e)))
}

/// Apply `LMQL_*` overrides from `vars` (normally `std::env::vars()`).
///
/// Returns the names of the variables that were applied.
pub fn apply_env_overrides(
    config: &mut Config,
    vars: impl IntoIterator<Item = (String, String)>,
) -> Result<Vec<String>> {
    let vars: HashMap<String, String> = vars.into_iter().collect();
    let mut applied = Vec::new();

    let mut value = serde_json::to_value(&*config)
        .map_err(|e| Error::Config(format!("cannot serialize config: {}", e)))?;

    let mut names: Vec<&String> = vars.keys().filter(|k| k.starts_with("LMQL_")).collect();
    names.sort();
    for name in names {
        let rest = name["LMQL_".len()..].to_ascii_lowercase();
        let Some((section, key)) = SECTIONS.iter().find_map(|section| {
            rest.strip_prefix(section)
                .and_then(|r| r.strip_prefix('_'))
                .map(|key| (*section, key))
        }) else {
            continue;
        };
        let Some(field) = value
            .get_mut(section)
            .and_then(|s| s.as_object_mut())
            .and_then(|s| s.get_mut(key))
        else {
            continue;
        };
        if field.is_object() {
            // Tables (storage.backend) have dedicated variables below.
            continue;
        }
        *field = parse_like(field, &vars[name])
            .map_err(|e| Error::Config(format!("invalid value for {}: {}", name, e)))?;
        applied.push(name.clone());
    }

    *config = serde_json::from_value(value)
        .map_err(|e| Error::Config(format!("invalid LMQL_* environment override: {}", e)))?;

    apply_backend_overrides(config, &vars, &mut applied)?;
    Ok(applied)
}

/// Parse `raw` into a JSON value of the same kind as `current`.
fn parse_like(current: &Value, raw: &str) -> std::result::Result<Value, String> {
    let raw = raw.trim();
    Ok(match current {
        Value::Bool(_) => Value::Bool(parse_bool(raw)?),
        Value::Number(n) if n.is_u64() || n.is_i64() => Value::from(
            raw.parse::<u64>()
                .map_err(|e| format!("expected an integer: {}", e))?,
        ),
        Value::Number(_) => Value::from(
            raw.parse::<f64>()
                .map_err(|e| format!("expected a number: {}", e))?,
        ),
        Value::Array(_) => Value::Array(
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| Value::String(s.to_string()))
                .collect(),
        ),
        // Strings, durations ("10s", "100ms") and unset options
        _ => Value::String(raw.to_string()),
    })
}

fn parse_bool(raw: &str) -> std::result::Result<bool, String> {
    match raw.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        other => Err(format!("expected true or false, got {:?}", other)),
    }
}

/// First non-empty variable among `names`.
fn first_var(vars: &HashMap<String, String>, names: &[&str]) -> Option<(String, String)> {
    names.iter().find_map(|n| {
        vars.get(*n)
            .filter(|v| !v.trim().is_empty())
            .map(|v| (n.to_string(), v.trim().to_string()))
    })
}

fn apply_backend_overrides(
    config: &mut Config,
    vars: &HashMap<String, String>,
    applied: &mut Vec<String>,
) -> Result<()> {
    if let Some((name, kind)) = first_var(vars, &["LMQL_STORAGE_BACKEND"]) {
        config.storage.backend = match kind.to_ascii_lowercase().as_str() {
            "local" | "localfs" | "local_fs" | "fs" => match &config.storage.backend {
                StorageBackend::LocalFs { path } => StorageBackend::LocalFs { path: path.clone() },
                _ => StorageBackend::LocalFs {
                    path: config.storage.data_dir.join("segments"),
                },
            },
            "s3" => match &config.storage.backend {
                s3 @ StorageBackend::S3 { .. } => s3.clone(),
                _ => StorageBackend::S3 {
                    bucket: String::new(),
                    region: "us-east-1".to_string(),
                    endpoint: None,
                    access_key_id: None,
                    secret_access_key: None,
                },
            },
            "memory" => StorageBackend::Memory,
            other => {
                return Err(Error::Config(format!(
                    "invalid value for {}: {:?} (expected local, s3 or memory)",
                    name, other
                )))
            }
        };
        applied.push(name);
    }

    if let StorageBackend::S3 {
        bucket,
        region,
        endpoint,
        access_key_id,
        secret_access_key,
    } = &mut config.storage.backend
    {
        let mut set = |target: &mut Option<String>, names: &[&str]| {
            if let Some((name, value)) = first_var(vars, names) {
                *target = Some(value);
                applied.push(name);
            }
        };
        let mut b = Some(std::mem::take(bucket)).filter(|b| !b.is_empty());
        set(&mut b, &["LMQL_STORAGE_S3_BUCKET", "LMQL_S3_BUCKET"]);
        let mut r = Some(std::mem::take(region)).filter(|r| !r.is_empty());
        set(&mut r, &["LMQL_STORAGE_S3_REGION", "LMQL_S3_REGION"]);
        set(endpoint, &["LMQL_STORAGE_S3_ENDPOINT", "LMQL_S3_ENDPOINT"]);
        set(
            access_key_id,
            &[
                "LMQL_STORAGE_S3_ACCESS_KEY_ID",
                "LMQL_STORAGE_S3_ACCESS_KEY",
                "LMQL_S3_ACCESS_KEY",
            ],
        );
        set(
            secret_access_key,
            &[
                "LMQL_STORAGE_S3_SECRET_ACCESS_KEY",
                "LMQL_STORAGE_S3_SECRET_KEY",
                "LMQL_S3_SECRET_KEY",
            ],
        );
        // Standard AWS variables only when nothing else gave credentials
        if access_key_id.is_none() {
            set(access_key_id, &["AWS_ACCESS_KEY_ID"]);
        }
        if secret_access_key.is_none() {
            set(secret_access_key, &["AWS_SECRET_ACCESS_KEY"]);
        }
        *bucket = b.ok_or_else(|| {
            Error::Config(
                "S3 storage needs a bucket: set storage.backend.bucket or LMQL_STORAGE_S3_BUCKET"
                    .into(),
            )
        })?;
        *region = r.unwrap_or_else(|| "us-east-1".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lmql_core::NodeMode;
    use std::time::Duration;

    fn vars(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn env_overrides_sections() {
        let mut config = Config::default();
        let applied = apply_env_overrides(
            &mut config,
            vars(&[
                ("LMQL_SERVER_HTTP_ADDRESS", "127.0.0.1:18080"),
                ("LMQL_STORAGE_DATA_DIR", "/tmp/lmstore-data"),
                ("LMQL_STORAGE_SEGMENT_FLUSH_INTERVAL", "250ms"),
                ("LMQL_AUTH_ENABLED", "false"),
                ("LMQL_AUTH_API_KEYS", "a, b,"),
                ("LMQL_INGEST_MAX_BATCH_SIZE", "42"),
                ("LMQL_DISTRIBUTED_NODE_MODE", "query_only"),
                ("LMQL_DISTRIBUTED_NODE_ID", "node-7"),
                ("LMQL_MAINTENANCE_ENABLED", "0"),
                ("LMQL_QUERY_FILE_SOURCE_ROOTS", "/srv/a,/srv/b"),
                // Client-side and unrelated variables are ignored
                ("LMQL_SERVER", "http://localhost:8080"),
                ("LMQL_API_KEY", "x"),
                ("LMQL_SERVER_NOPE", "x"),
                ("HOME", "/root"),
            ]),
        )
        .unwrap();

        assert_eq!(config.server.http_address, "127.0.0.1:18080");
        assert_eq!(config.storage.data_dir, Path::new("/tmp/lmstore-data"));
        assert_eq!(
            config.storage.segment_flush_interval,
            Duration::from_millis(250)
        );
        assert!(!config.auth.enabled);
        assert_eq!(config.auth.api_keys, vec!["a", "b"]);
        assert_eq!(config.ingest.max_batch_size, 42);
        assert_eq!(config.distributed.node_mode, NodeMode::QueryOnly);
        assert_eq!(config.distributed.node_id.as_deref(), Some("node-7"));
        assert!(!config.maintenance.enabled);
        assert_eq!(
            config.query.file_source_roots,
            [Path::new("/srv/a"), Path::new("/srv/b")]
        );
        assert_eq!(applied.len(), 10);
    }

    #[test]
    fn env_sets_ingest_keys() {
        let mut config = Config::default();
        let hash = "ab".repeat(32);
        let keys_var = format!("p1=k1, p2=sha256:{}", hash);
        apply_env_overrides(
            &mut config,
            vars(&[
                ("LMQL_AUTH_INGEST_KEYS", keys_var.as_str()),
                ("LMQL_SERVER_OTLP_HTTP_ADDRESS", "127.0.0.1:14318"),
            ]),
        )
        .unwrap();
        let keys = &config.auth.ingest_keys;
        assert_eq!(keys.len(), 2);
        assert_eq!(
            (keys[0].project.as_str(), keys[0].key.as_deref()),
            ("p1", Some("k1"))
        );
        assert_eq!(keys[1].key_sha256.as_deref(), Some(hash.as_str()));
        assert_eq!(config.server.otlp_http_address, "127.0.0.1:14318");
    }

    #[test]
    fn env_rejects_bad_values() {
        let mut config = Config::default();
        let err =
            apply_env_overrides(&mut config, vars(&[("LMQL_AUTH_ENABLED", "maybe")])).unwrap_err();
        assert!(err.to_string().contains("LMQL_AUTH_ENABLED"), "{}", err);

        let err = apply_env_overrides(&mut config, vars(&[("LMQL_INGEST_MAX_BATCH_SIZE", "lots")]))
            .unwrap_err();
        assert!(
            err.to_string().contains("LMQL_INGEST_MAX_BATCH_SIZE"),
            "{}",
            err
        );
    }

    #[test]
    fn env_selects_s3_backend() {
        let mut config = Config::default();
        apply_env_overrides(
            &mut config,
            vars(&[
                ("LMQL_STORAGE_BACKEND", "S3"),
                ("LMQL_STORAGE_S3_BUCKET", "traces"),
                ("LMQL_S3_ENDPOINT", "http://minio:9000"),
                ("AWS_ACCESS_KEY_ID", "ak"),
                ("LMQL_S3_SECRET_KEY", "sk"),
            ]),
        )
        .unwrap();
        match config.storage.backend {
            StorageBackend::S3 {
                bucket,
                region,
                endpoint,
                access_key_id,
                secret_access_key,
            } => {
                assert_eq!(bucket, "traces");
                assert_eq!(region, "us-east-1");
                assert_eq!(endpoint.as_deref(), Some("http://minio:9000"));
                assert_eq!(access_key_id.as_deref(), Some("ak"));
                assert_eq!(secret_access_key.as_deref(), Some("sk"));
            }
            other => panic!("expected S3, got {:?}", other),
        }

        let mut config = Config::default();
        let err =
            apply_env_overrides(&mut config, vars(&[("LMQL_STORAGE_BACKEND", "s3")])).unwrap_err();
        assert!(err.to_string().contains("bucket"), "{}", err);
    }

    #[test]
    fn example_config_file_parses() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/example.toml");
        let config = config_from_file(&path).unwrap();
        assert_eq!(config.server.http_address, "0.0.0.0:8080");
        assert_eq!(config.storage.data_dir, Path::new("/var/lib/lmql/data"));
        assert_eq!(
            config.distributed.wal_flush_interval,
            Duration::from_millis(100)
        );
        // Sections the example leaves out take their defaults
        assert!(config.auth.enabled);
        assert!(!config.tls.enabled);
    }

    #[test]
    fn partial_toml_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lmstore.toml");
        std::fs::write(
            &path,
            "[server]\nhttp_address = \"127.0.0.1:9999\"\n\n[storage.backend]\ntype = \"Memory\"\n",
        )
        .unwrap();
        let config = config_from_file(&path).unwrap();
        assert_eq!(config.server.http_address, "127.0.0.1:9999");
        assert_eq!(config.server.otlp_address, "0.0.0.0:4317");
        assert!(matches!(config.storage.backend, StorageBackend::Memory));

        std::fs::write(&path, "[server\n").unwrap();
        assert!(config_from_file(&path).is_err());
    }
}
