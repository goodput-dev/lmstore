//! `lmstore connect <harness>`: point a coding agent's OpenTelemetry export
//! at LMStore.
//!
//! Without `--write` the command prints exactly what it would change. With
//! `--write` it updates the harness's own config file (keeping a `.bak`
//! copy and every unrelated setting), or writes an environment file for
//! harnesses configured through the environment. Harnesses that push from
//! the vendor's cloud (Cursor, Kiro) cannot be configured locally: the
//! command prints the console steps.

use anyhow::{bail, Context, Result};
use clap::{Args, ValueEnum};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// The harnesses `connect` knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Harness {
    /// Claude Code (CLI, IDE extensions): ~/.claude/settings.json `env`
    ClaudeCode,
    /// Claude Agent SDK (Python, TypeScript): prints the `env` option
    ClaudeAgentSdk,
    /// OpenAI Codex CLI: ~/.codex/config.toml `[otel]`
    Codex,
    /// Gemini CLI: ~/.gemini/settings.json `telemetry`
    GeminiCli,
    /// Qwen Code: ~/.qwen/settings.json `telemetry` (+ env file for headers)
    QwenCode,
    /// GitHub Copilot CLI: env file
    CopilotCli,
    /// GitHub Copilot Chat in VS Code: VS Code user settings
    CopilotVscode,
    /// OpenCode: env file
    Opencode,
    /// Goose: env file
    Goose,
    /// Cline (VS Code extension): env file
    Cline,
    /// Cursor enterprise OTel export (pushed from Cursor's servers)
    Cursor,
    /// Kiro enterprise OTel export (pushed from AWS)
    Kiro,
}

impl Harness {
    fn name(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "claude-code",
            Harness::ClaudeAgentSdk => "claude-agent-sdk",
            Harness::Codex => "codex",
            Harness::GeminiCli => "gemini-cli",
            Harness::QwenCode => "qwen-code",
            Harness::CopilotCli => "copilot-cli",
            Harness::CopilotVscode => "copilot-vscode",
            Harness::Opencode => "opencode",
            Harness::Goose => "goose",
            Harness::Cline => "cline",
            Harness::Cursor => "cursor",
            Harness::Kiro => "kiro",
        }
    }
}

/// What prompt and response content the harness may export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum Content {
    /// Metadata only: tokens, cost, timings, tool names and decisions
    #[default]
    Off,
    /// Also the user's prompts
    Prompts,
    /// Prompts, responses and tool input/output
    Full,
}

/// Where Claude Code's settings go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum Scope {
    /// The current user's settings
    #[default]
    User,
    /// Print a managed-settings file for administrators (Claude Code)
    Managed,
}

#[derive(Args, Debug)]
pub struct ConnectArgs {
    /// The coding agent to connect
    pub harness: Harness,

    /// LMStore's OTLP/HTTP base URL
    #[arg(
        long,
        env = "LMSTORE_OTLP_ENDPOINT",
        default_value = "http://localhost:4318"
    )]
    pub endpoint: String,

    /// A project ingest key (lms_ingest_...); omit for a server run with
    /// --no-auth
    #[arg(long, env = "LMSTORE_INGEST_KEY", hide_env_values = true)]
    pub key: Option<String>,

    /// What content the agent may export (off by default)
    #[arg(long, value_enum, default_value_t = Content::Off)]
    pub content: Content,

    /// user: your own settings; managed: print an admin-managed settings
    /// file (Claude Code)
    #[arg(long, value_enum, default_value_t = Scope::User)]
    pub scope: Scope,

    /// Also export traces where the harness supports them (beta in
    /// Claude Code)
    #[arg(long)]
    pub traces: bool,

    /// Apply the change (default: print it)
    #[arg(long)]
    pub write: bool,

    /// Home directory to read and write config under (default: $HOME)
    #[arg(long, hide = true)]
    pub home: Option<PathBuf>,
}

/// One planned change.
#[derive(Debug)]
pub enum Action {
    /// Merge `patch` into a JSON file (objects merge, other values replace)
    MergeJson { path: PathBuf, patch: Value },
    /// Set keys of a TOML table, creating the file and table if needed
    MergeToml {
        path: PathBuf,
        table: &'static str,
        entries: Vec<(&'static str, toml_edit::Item)>,
    },
    /// Write a shell environment file (`export K='v'` lines), mode 0600
    EnvFile {
        path: PathBuf,
        vars: Vec<(String, String)>,
    },
    /// Nothing to write: instructions to follow
    Note(String),
}

/// What `connect` would do for these arguments.
pub fn plan(args: &ConnectArgs, home: &Path) -> Result<Vec<Action>> {
    let base = args.endpoint.trim_end_matches('/').to_string();
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        bail!("--endpoint must be an http(s) URL, got {:?}", args.endpoint);
    }
    let key = args.key.as_deref().filter(|k| !k.is_empty());
    let header_env = key.map(|k| format!("Authorization=Bearer {k}"));
    let env_file = |name: &str| {
        home.join(".config/lmstore/connect")
            .join(format!("{name}.env"))
    };
    let on = |c: Content| if args.content >= c { "true" } else { "false" };
    let mut actions = Vec::new();

    match args.harness {
        Harness::ClaudeCode => {
            let mut env = Map::new();
            let mut set = |k: &str, v: &str| {
                env.insert(k.into(), Value::String(v.into()));
            };
            set("CLAUDE_CODE_ENABLE_TELEMETRY", "1");
            set("OTEL_LOGS_EXPORTER", "otlp");
            set("OTEL_METRICS_EXPORTER", "otlp");
            set("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf");
            set("OTEL_EXPORTER_OTLP_ENDPOINT", &base);
            if let Some(h) = &header_env {
                set("OTEL_EXPORTER_OTLP_HEADERS", h);
            }
            if args.traces {
                set("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "1");
                set("OTEL_TRACES_EXPORTER", "otlp");
            }
            if args.content >= Content::Prompts {
                set("OTEL_LOG_USER_PROMPTS", "1");
            }
            if args.content >= Content::Full {
                set("OTEL_LOG_ASSISTANT_RESPONSES", "1");
                set("OTEL_LOG_TOOL_DETAILS", "1");
                set("OTEL_LOG_TOOL_CONTENT", "1");
            }
            let patch = json!({ "env": Value::Object(env) });
            match args.scope {
                Scope::User => actions.push(Action::MergeJson {
                    path: home.join(".claude/settings.json"),
                    patch,
                }),
                Scope::Managed => actions.push(Action::Note(format!(
                    "Add this to the managed settings file (Linux: \
                     /etc/claude-code/managed-settings.json, macOS: \
                     /Library/Application Support/ClaudeCode/managed-settings.json), \
                     or merge it into your MDM policy. Managed settings take \
                     precedence over user settings, so users cannot turn the \
                     export off:\n\n{}",
                    serde_json::to_string_pretty(&patch)?
                ))),
            }
        }
        Harness::ClaudeAgentSdk => {
            let mut lines = vec![
                ("CLAUDE_CODE_ENABLE_TELEMETRY", "1".to_string()),
                ("OTEL_LOGS_EXPORTER", "otlp".into()),
                ("OTEL_METRICS_EXPORTER", "otlp".into()),
                ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf".into()),
                ("OTEL_EXPORTER_OTLP_ENDPOINT", base.clone()),
            ];
            if let Some(h) = &header_env {
                lines.push(("OTEL_EXPORTER_OTLP_HEADERS", h.clone()));
            }
            if args.content >= Content::Prompts {
                lines.push(("OTEL_LOG_USER_PROMPTS", "1".into()));
            }
            let py: Vec<String> = lines
                .iter()
                .map(|(k, v)| format!("        {k:?}: {v:?},"))
                .collect();
            let ts: Vec<String> = lines
                .iter()
                .map(|(k, v)| format!("    {k}: {v:?},"))
                .collect();
            actions.push(Action::Note(format!(
                "The Agent SDK runs Claude Code, so pass the exporter settings \
                 through its env option. Sessions show up with harness \
                 claude-code and surface sdk-py / sdk-ts.\n\nPython:\n\n    \
                 options = ClaudeAgentOptions(\n      env={{\n{}\n      }},\n    )\n\n\
                 TypeScript (env replaces the environment, so keep process.env):\n\n    \
                 query({{ prompt, options: {{ env: {{\n    ...process.env,\n{}\n    }} }} }})",
                py.join("\n"),
                ts.join("\n")
            )));
        }
        Harness::Codex => {
            let exporter = |signal: &str| {
                let mut inner = toml_edit::InlineTable::new();
                inner.insert("endpoint", format!("{base}/v1/{signal}").into());
                inner.insert("protocol", "binary".into());
                if let Some(k) = key {
                    let mut headers = toml_edit::InlineTable::new();
                    headers.insert("Authorization", format!("Bearer {k}").into());
                    inner.insert("headers", toml_edit::Value::InlineTable(headers));
                }
                let mut outer = toml_edit::InlineTable::new();
                outer.insert("otlp-http", toml_edit::Value::InlineTable(inner));
                toml_edit::value(toml_edit::Value::InlineTable(outer))
            };
            let mut entries = vec![
                ("exporter", exporter("logs")),
                ("metrics_exporter", exporter("metrics")),
            ];
            if args.traces {
                entries.push(("trace_exporter", exporter("traces")));
            }
            entries.push((
                "log_user_prompt",
                toml_edit::value(args.content >= Content::Prompts),
            ));
            entries.push((
                "log_agent_responses",
                toml_edit::value(args.content >= Content::Full),
            ));
            actions.push(Action::MergeToml {
                path: home.join(".codex/config.toml"),
                table: "otel",
                entries,
            });
        }
        Harness::GeminiCli => {
            let mut telemetry = json!({
                "enabled": true,
                "target": "local",
                "otlpEndpoint": base,
                "otlpProtocol": "http",
                "logPrompts": args.content >= Content::Prompts,
                "traces": args.traces,
            });
            if let Some(k) = key {
                telemetry["otlpHeaders"] = json!({ "Authorization": format!("Bearer {k}") });
            }
            actions.push(Action::MergeJson {
                path: home.join(".gemini/settings.json"),
                patch: json!({ "telemetry": telemetry }),
            });
        }
        Harness::QwenCode => {
            actions.push(Action::MergeJson {
                path: home.join(".qwen/settings.json"),
                patch: json!({ "telemetry": {
                    "enabled": true,
                    "otlpEndpoint": base,
                    "otlpProtocol": "http",
                    // Qwen Code logs prompts unless told not to.
                    "logPrompts": args.content >= Content::Prompts,
                }}),
            });
            if let Some(h) = &header_env {
                actions.push(Action::EnvFile {
                    path: env_file("qwen-code"),
                    vars: vec![("OTEL_EXPORTER_OTLP_HEADERS".into(), h.clone())],
                });
            }
        }
        Harness::CopilotCli => {
            let mut vars = vec![
                ("COPILOT_OTEL_ENABLED".to_string(), "true".to_string()),
                ("OTEL_EXPORTER_OTLP_ENDPOINT".into(), base.clone()),
            ];
            if let Some(h) = &header_env {
                vars.push(("OTEL_EXPORTER_OTLP_HEADERS".into(), h.clone()));
            }
            vars.push((
                "OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT".into(),
                if args.content >= Content::Prompts {
                    "SPAN_ONLY"
                } else {
                    "NO_CONTENT"
                }
                .into(),
            ));
            actions.push(Action::EnvFile {
                path: env_file("copilot-cli"),
                vars,
            });
            if base.starts_with("http://") {
                actions.push(Action::Note(
                    "Copilot CLI exports only to https:// endpoints and silently drops \
                     an http:// one. Serve LMStore's OTLP/HTTP port with TLS \
                     (see the TLS section of the configuration docs) or put it behind \
                     an HTTPS proxy, then rerun with --endpoint https://..."
                        .into(),
                ));
            }
        }
        Harness::CopilotVscode => {
            // VS Code's settings take a URL but no headers: the key goes in
            // the path (/k/{key}, project ingest keys only).
            let endpoint = match key {
                Some(k) => format!("{base}/k/{k}"),
                None => base.clone(),
            };
            actions.push(Action::MergeJson {
                path: vscode_settings(home),
                patch: json!({
                    "github.copilot.chat.otel.enabled": true,
                    "github.copilot.chat.otel.exporterType": "otlp-http",
                    "github.copilot.chat.otel.otlpEndpoint": endpoint,
                    "github.copilot.chat.otel.captureContent": args.content >= Content::Prompts,
                }),
            });
        }
        Harness::Opencode | Harness::Goose => {
            let mut vars = vec![("OTEL_EXPORTER_OTLP_ENDPOINT".to_string(), base.clone())];
            if let Some(h) = &header_env {
                vars.push(("OTEL_EXPORTER_OTLP_HEADERS".into(), h.clone()));
            }
            if args.harness == Harness::Goose {
                vars.push((
                    "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT".into(),
                    on(Content::Prompts).into(),
                ));
            }
            actions.push(Action::EnvFile {
                path: env_file(args.harness.name()),
                vars,
            });
            if args.harness == Harness::Opencode {
                actions.push(Action::Note(
                    "OpenCode's background service needs the same variables: \
                     `opencode service set env OTEL_EXPORTER_OTLP_ENDPOINT <url>` \
                     (and OTEL_EXPORTER_OTLP_HEADERS)."
                        .into(),
                ));
            }
        }
        Harness::Cline => {
            let mut vars = vec![
                (
                    "CLINE_OTEL_TELEMETRY_ENABLED".to_string(),
                    "true".to_string(),
                ),
                ("CLINE_OTEL_LOGS_EXPORTER".into(), "otlp".into()),
                ("CLINE_OTEL_METRICS_EXPORTER".into(), "otlp".into()),
                (
                    "CLINE_OTEL_EXPORTER_OTLP_PROTOCOL".into(),
                    "http/protobuf".into(),
                ),
                ("CLINE_OTEL_EXPORTER_OTLP_ENDPOINT".into(), base.clone()),
            ];
            if let Some(k) = key {
                vars.push((
                    "CLINE_OTEL_EXPORTER_OTLP_HEADERS".into(),
                    format!("Authorization=Bearer {k}"),
                ));
            }
            actions.push(Action::EnvFile {
                path: env_file("cline"),
                vars,
            });
            actions.push(Action::Note(
                "Cline reads these only from the environment VS Code starts with: \
                 start VS Code (`code .`) from a shell that has sourced the file. \
                 Enterprise accounts can set the same values in Cline's remote settings."
                    .into(),
            ));
        }
        Harness::Cursor => {
            if !base.starts_with("https://") {
                actions.push(Action::Note(
                    "Cursor pushes from its own servers, so the endpoint must be a \
                     public https:// URL that reaches LMStore's OTLP/HTTP port."
                        .into(),
                ));
            }
            actions.push(Action::Note(format!(
                "Cursor's enterprise OpenTelemetry export is configured by a team \
                 admin in the Cursor dashboard, not locally:\n\n  1. Team Settings > \
                 OpenTelemetry Export > enable\n  2. Endpoint: {base}\n  3. Header: \
                 Authorization = Bearer {}\n  4. Save. Cursor sends OTLP/HTTP protobuf \
                 to /v1/logs and /v1/metrics; repeats of the same event (at-least-once \
                 delivery) are dropped by LMStore on cursor.event.id.",
                key.unwrap_or("<ingest key>")
            )));
        }
        Harness::Kiro => {
            if !base.starts_with("https://") {
                actions.push(Action::Note(
                    "Kiro pushes from AWS, so the endpoint must be a public https:// URL.".into(),
                ));
            }
            let secret = json!({
                "OTEL_EXPORTER_OTLP_ENDPOINT": base,
                "OTEL_EXPORTER_OTLP_HEADERS": format!("Authorization=Bearer {}", key.unwrap_or("<ingest key>")),
            });
            actions.push(Action::Note(format!(
                "Kiro's enterprise OpenTelemetry export reads its destination from an \
                 AWS Secrets Manager secret (see Kiro's \"Prepare credentials\" docs). \
                 Store this JSON as the secret, then enable the export in the Kiro \
                 console. Real-time events need OTLP/HTTP (protobuf); daily metrics \
                 use gRPC by default, so either expose LMStore's gRPC port (4317) or \
                 choose HTTP for metrics too:\n\n{}",
                serde_json::to_string_pretty(&secret)?
            )));
        }
    }
    Ok(actions)
}

fn vscode_settings(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Code/User/settings.json")
    } else if cfg!(target_os = "windows") {
        home.join("AppData/Roaming/Code/User/settings.json")
    } else {
        home.join(".config/Code/User/settings.json")
    }
}

/// Merge `patch` into `base`: objects merge key by key, anything else
/// replaces.
pub fn merge_json(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                merge_json(b.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (b, p) => *b = p.clone(),
    }
}

fn shell_quote(v: &str) -> String {
    format!("'{}'", v.replace('\'', r"'\''"))
}

/// The new contents of a file an action changes (None for notes).
pub fn render(action: &Action) -> Result<Option<(PathBuf, String)>> {
    Ok(match action {
        Action::MergeJson { path, patch } => {
            let mut doc = match std::fs::read_to_string(path) {
                Ok(text) if !text.trim().is_empty() => serde_json::from_str(&text).with_context(|| {
                    format!(
                        "{} is not plain JSON (comments or trailing commas?); add the settings by hand",
                        path.display()
                    )
                })?,
                _ => json!({}),
            };
            merge_json(&mut doc, patch);
            Some((path.clone(), serde_json::to_string_pretty(&doc)? + "\n"))
        }
        Action::MergeToml {
            path,
            table,
            entries,
        } => {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            let mut doc: toml_edit::DocumentMut = text
                .parse()
                .with_context(|| format!("{} is not valid TOML", path.display()))?;
            if !doc.contains_table(table) {
                doc[*table] = toml_edit::table();
            }
            for (k, v) in entries {
                doc[*table][*k] = v.clone();
            }
            Some((path.clone(), doc.to_string()))
        }
        Action::EnvFile { path, vars } => {
            let mut text =
                String::from("# Written by `lmstore connect`. Source it from your shell rc:\n");
            text.push_str(&format!("#   . {}\n", path.display()));
            for (k, v) in vars {
                text.push_str(&format!("export {}={}\n", k, shell_quote(v)));
            }
            Some((path.clone(), text))
        }
        Action::Note(_) => None,
    })
}

fn write_file(path: &Path, text: &str, private: bool) -> Result<Option<PathBuf>> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let backup = if path.exists() {
        let b = PathBuf::from(format!("{}.bak", path.display()));
        std::fs::copy(path, &b).with_context(|| format!("backing up {}", path.display()))?;
        Some(b)
    } else {
        None
    };
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = private;
    Ok(backup)
}

pub fn run(args: ConnectArgs) -> Result<()> {
    let home = match &args.home {
        Some(h) => h.clone(),
        None => dirs::home_dir().context("cannot find the home directory; pass --home")?,
    };
    let actions = plan(&args, &home)?;
    let key = args.key.as_deref();
    let mut wrote_env = Vec::new();
    println!(
        "lmstore connect {} → {}",
        args.harness.name(),
        args.endpoint
    );
    if key.is_none() {
        println!("(no --key: data is accepted only by a server run with --no-auth)");
    }
    println!();
    for action in &actions {
        match render(action)? {
            None => {
                if let Action::Note(text) = action {
                    println!("{}\n", text);
                }
            }
            Some((path, text)) => {
                if args.write {
                    let private = matches!(action, Action::EnvFile { .. });
                    let backup = write_file(&path, &text, private)?;
                    match backup {
                        Some(b) => println!(
                            "Updated {} (previous version in {})",
                            path.display(),
                            b.display()
                        ),
                        None => println!("Wrote {}", path.display()),
                    }
                    if private {
                        wrote_env.push(path);
                    }
                } else {
                    println!("Would write {}:\n", path.display());
                    for line in text.lines() {
                        println!("    {line}");
                    }
                    println!();
                }
            }
        }
    }
    if args.write {
        for p in wrote_env {
            println!(
                "Load it in new shells: echo '. {}' >> ~/.bashrc  (or ~/.zshrc)",
                p.display()
            );
        }
        println!(
            "\nRestart {} so it picks up the settings, then check:",
            args.harness.name()
        );
        println!("  lmstore query 'from events() | where event.time > ago(1h) | summarize n = count() by event.harness'");
        println!("or open Sessions in the web UI.");
    } else if actions.iter().any(|a| !matches!(a, Action::Note(_))) {
        println!("Run again with --write to apply (existing files are backed up to *.bak).");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(harness: Harness) -> ConnectArgs {
        ConnectArgs {
            harness,
            endpoint: "http://lmstore.test:4318/".into(),
            key: Some("lms_ingest_secret".into()),
            content: Content::Off,
            scope: Scope::User,
            traces: false,
            write: false,
            home: None,
        }
    }

    fn rendered(a: &ConnectArgs, home: &Path) -> Vec<(PathBuf, String)> {
        plan(a, home)
            .unwrap()
            .iter()
            .filter_map(|x| render(x).unwrap())
            .collect()
    }

    #[test]
    fn claude_code_merges_env_and_keeps_other_settings() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(".claude/settings.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"model":"opus","env":{"FOO":"1"}}"#).unwrap();
        let out = rendered(&args(Harness::ClaudeCode), home.path());
        let v: Value = serde_json::from_str(&out[0].1).unwrap();
        assert_eq!(v["model"], "opus");
        assert_eq!(v["env"]["FOO"], "1");
        assert_eq!(v["env"]["CLAUDE_CODE_ENABLE_TELEMETRY"], "1");
        assert_eq!(
            v["env"]["OTEL_EXPORTER_OTLP_ENDPOINT"],
            "http://lmstore.test:4318"
        );
        assert_eq!(
            v["env"]["OTEL_EXPORTER_OTLP_HEADERS"],
            "Authorization=Bearer lms_ingest_secret"
        );
        assert!(
            v["env"].get("OTEL_LOG_USER_PROMPTS").is_none(),
            "content is off by default"
        );
        assert!(v["env"].get("OTEL_TRACES_EXPORTER").is_none());

        let mut a = args(Harness::ClaudeCode);
        a.content = Content::Full;
        a.traces = true;
        let v: Value = serde_json::from_str(&rendered(&a, home.path())[0].1).unwrap();
        assert_eq!(v["env"]["OTEL_LOG_USER_PROMPTS"], "1");
        assert_eq!(v["env"]["OTEL_LOG_TOOL_DETAILS"], "1");
        assert_eq!(v["env"]["OTEL_TRACES_EXPORTER"], "otlp");
    }

    #[test]
    fn codex_sets_otel_table_and_keeps_the_rest() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(".codex/config.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "# my config\nmodel = \"gpt-5-codex\"\n\n[otel]\nenvironment = \"prod\"\n",
        )
        .unwrap();
        let out = rendered(&args(Harness::Codex), home.path());
        let text = &out[0].1;
        assert!(
            text.starts_with("# my config\nmodel = \"gpt-5-codex\""),
            "{text}"
        );
        let v: toml::Value = toml::from_str(text).unwrap();
        let otel = &v["otel"];
        assert_eq!(otel["environment"].as_str(), Some("prod"));
        assert_eq!(
            otel["exporter"]["otlp-http"]["endpoint"].as_str(),
            Some("http://lmstore.test:4318/v1/logs")
        );
        assert_eq!(
            otel["exporter"]["otlp-http"]["protocol"].as_str(),
            Some("binary")
        );
        assert_eq!(
            otel["exporter"]["otlp-http"]["headers"]["Authorization"].as_str(),
            Some("Bearer lms_ingest_secret")
        );
        assert_eq!(
            otel["metrics_exporter"]["otlp-http"]["endpoint"].as_str(),
            Some("http://lmstore.test:4318/v1/metrics")
        );
        assert_eq!(otel["log_user_prompt"].as_bool(), Some(false));
        assert!(otel.get("trace_exporter").is_none());
    }

    #[test]
    fn gemini_and_qwen_turn_prompt_logging_off() {
        let home = tempfile::tempdir().unwrap();
        let v: Value =
            serde_json::from_str(&rendered(&args(Harness::GeminiCli), home.path())[0].1).unwrap();
        assert_eq!(v["telemetry"]["enabled"], true);
        assert_eq!(v["telemetry"]["otlpProtocol"], "http");
        assert_eq!(v["telemetry"]["logPrompts"], false);
        assert_eq!(
            v["telemetry"]["otlpHeaders"]["Authorization"],
            "Bearer lms_ingest_secret"
        );

        let out = rendered(&args(Harness::QwenCode), home.path());
        let v: Value = serde_json::from_str(&out[0].1).unwrap();
        assert_eq!(v["telemetry"]["logPrompts"], false);
        assert!(out[1].1.contains(
            "export OTEL_EXPORTER_OTLP_HEADERS='Authorization=Bearer lms_ingest_secret'"
        ));
    }

    #[test]
    fn env_file_harnesses() {
        let home = tempfile::tempdir().unwrap();
        for (h, needle) in [
            (Harness::CopilotCli, "export COPILOT_OTEL_ENABLED='true'"),
            (
                Harness::Opencode,
                "export OTEL_EXPORTER_OTLP_ENDPOINT='http://lmstore.test:4318'",
            ),
            (
                Harness::Goose,
                "export OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT='false'",
            ),
            (
                Harness::Cline,
                "export CLINE_OTEL_EXPORTER_OTLP_HEADERS='Authorization=Bearer lms_ingest_secret'",
            ),
        ] {
            let out = rendered(&args(h), home.path());
            assert!(out[0]
                .0
                .ends_with(format!(".config/lmstore/connect/{}.env", h.name())));
            assert!(out[0].1.contains(needle), "{h:?}: {}", out[0].1);
        }
        let notes = plan(&args(Harness::CopilotCli), home.path()).unwrap();
        assert!(notes
            .iter()
            .any(|a| matches!(a, Action::Note(n) if n.contains("https://"))));
    }

    #[test]
    fn copilot_vscode_puts_the_key_in_the_path() {
        let home = tempfile::tempdir().unwrap();
        let out = rendered(&args(Harness::CopilotVscode), home.path());
        let v: Value = serde_json::from_str(&out[0].1).unwrap();
        assert_eq!(
            v["github.copilot.chat.otel.otlpEndpoint"],
            "http://lmstore.test:4318/k/lms_ingest_secret"
        );
        assert_eq!(v["github.copilot.chat.otel.captureContent"], false);
    }

    #[test]
    fn jsonc_settings_are_not_overwritten() {
        let home = tempfile::tempdir().unwrap();
        let path = vscode_settings(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{\n  // comment\n  \"a\": 1,\n}\n").unwrap();
        let actions = plan(&args(Harness::CopilotVscode), home.path()).unwrap();
        let err = render(&actions[0]).unwrap_err();
        assert!(err.to_string().contains("by hand"), "{err}");
    }

    #[test]
    fn cloud_push_harnesses_only_print() {
        let home = tempfile::tempdir().unwrap();
        for h in [Harness::Cursor, Harness::Kiro, Harness::ClaudeAgentSdk] {
            let actions = plan(&args(h), home.path()).unwrap();
            assert!(
                actions.iter().all(|a| matches!(a, Action::Note(_))),
                "{h:?}"
            );
        }
        let kiro = plan(&args(Harness::Kiro), home.path()).unwrap();
        assert!(kiro
            .iter()
            .any(|a| matches!(a, Action::Note(n) if n.contains("OTEL_EXPORTER_OTLP_HEADERS"))));
    }

    #[test]
    fn write_keeps_a_backup_and_env_files_are_private() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(".gemini/settings.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"theme":"dark"}"#).unwrap();
        let mut a = args(Harness::GeminiCli);
        a.write = true;
        a.home = Some(home.path().to_path_buf());
        run(a).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["telemetry"]["enabled"], true);
        assert_eq!(
            std::fs::read_to_string(format!("{}.bak", path.display())).unwrap(),
            r#"{"theme":"dark"}"#
        );

        let mut a = args(Harness::Goose);
        a.write = true;
        a.home = Some(home.path().to_path_buf());
        run(a).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let p = home.path().join(".config/lmstore/connect/goose.env");
            assert_eq!(
                std::fs::metadata(p).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn bad_endpoint_is_rejected() {
        let mut a = args(Harness::ClaudeCode);
        a.endpoint = "localhost:4318".into();
        assert!(plan(&a, Path::new("/tmp")).is_err());
    }
}
