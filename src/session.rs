//! Sessions on disk, user settings, and the context the first message carries (environment, AGENTS.md).
//!
//! A session is a runtime directory under $FREEHAND_HOME/sessions/<id>/ with the runtime's usual layout (prompt.md,
//! config.json, transcript.json, log/, .state/) plus session.json (cwd, created, mode). The files are those the Python
//! Freehand writes, so either can list, resume and export the other's sessions.

use crate::pyjson;
use crate::render::{edit_note, viewed_note};
use crate::runtime::agent::{default_config, plan_signs, supports_persistent, Agent};
use crate::runtime::auth;
use crate::runtime::imagefiles;
use crate::runtime::pricing::base_model;
use crate::runtime::providers::{self, ANTHROPIC, CHAT, RESPONSES};
use crate::util::{self, truthy, FileLock};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub const PROMPT: &str = include_str!("prompt.md");
pub const DEFAULT_MODEL: &str = "gpt-6.1-sol";
pub const TRASHED_AT: &str = ".trashed-at";
/// Appended to the system prompt in interactive sessions only; headless runs use prompt.md unchanged.
pub const INTERACTIVE_NOTE: &str = "\nThis is an interactive session with a person. A reply without a tool call ends \
your turn and is shown to them; their next message continues the session.\n";
pub const USER_SETTINGS: &[&str] = &[
    "model",
    "reasoning_effort",
    "api_base",
    "auth",
    "api_key_env",
    "bash_timeout_s",
    "request_extra",
    "shell_environment_policy",
    "retry_budget_s",
    "request_max_retries",
    "stream_max_retries",
    "unbounded_connection_retries",
    "stream_idle_timeout_ms",
    "compaction",
    "progress_updates",
    "request_user_input",
    "next_question",
    "send_reasoning",
    "image_max_bytes",
    "context_window",
    "max_output_tokens",
    "model_options",
    "service_tier",
    "cache_keepalive_s",
    "cache_keepalive_max",
];
pub const PROVIDER_SETTINGS: &[&str] = &[
    "model",
    "api_base",
    "auth",
    "api_key_env",
    "request_extra",
    "context_window",
    "max_output_tokens",
    "image_max_bytes",
    "model_options",
    "service_tier",
];
/// Setting `instruction_fallbacks`: read when a directory has no AGENTS.md.
pub const INSTRUCTION_FALLBACKS: &[&str] = &["CLAUDE.md"];

pub fn default_model(provider: &str) -> Value {
    match provider {
        RESPONSES => json!(DEFAULT_MODEL),
        ANTHROPIC => json!("claude-opus-5-5"),
        providers::COPILOT => json!("auto"),
        _ => Value::Null,
    }
}

/// A built-in service preset for `freehand login <service>`.
pub struct Service {
    pub name: &'static str,
    pub label: &'static str,
    pub provider: &'static str,
    pub api_key_env: Option<&'static str>,
    pub api_base: Option<&'static str>,
    pub model: Option<&'static str>,
    pub region: Option<&'static str>,
    pub deployment: bool,
    pub auth: Option<&'static str>,
}

macro_rules! svc {
    ($name:expr, $label:expr, $prov:expr, $env:expr, $base:expr, $model:expr) => {
        Service {
            name: $name,
            label: $label,
            provider: $prov,
            api_key_env: $env,
            api_base: $base,
            model: $model,
            region: None,
            deployment: false,
            auth: None,
        }
    };
}

pub fn services() -> &'static [Service] {
    static S: OnceLock<Vec<Service>> = OnceLock::new();
    S.get_or_init(|| {
        let mut v = vec![
            svc!("openai", "OpenAI", RESPONSES, Some("OPENAI_API_KEY"), None, None),
            svc!("anthropic", "Anthropic", ANTHROPIC, Some("ANTHROPIC_API_KEY"), None, None),
            svc!(
                "openrouter",
                "OpenRouter",
                CHAT,
                Some("OPENROUTER_API_KEY"),
                Some("https://openrouter.ai/api/v1"),
                Some("anthropic/claude-opus-5.5")
            ),
            svc!(
                "aimlapi",
                "AI/ML API",
                CHAT,
                Some("AIMLAPI_API_KEY"),
                Some("https://api.aimlapi.com/v1"),
                Some("anthropic/claude-opus-5.5")
            ),
            svc!(
                "gemini",
                "Google Gemini",
                CHAT,
                Some("GEMINI_API_KEY"),
                Some("https://generativelanguage.googleapis.com/v1beta/openai"),
                Some("gemini-4-neon")
            ),
            svc!(
                "deepseek",
                "DeepSeek",
                CHAT,
                Some("DEEPSEEK_API_KEY"),
                Some("https://api.deepseek.com/v1"),
                Some("deepseek-v4-pro")
            ),
            svc!(
                "kimi",
                "Moonshot Kimi",
                CHAT,
                Some("MOONSHOT_API_KEY"),
                Some("https://api.moonshot.ai/v1"),
                Some("kimi-k3.1-pro")
            ),
            svc!(
                "kimi-cn",
                "Moonshot Kimi (CN)",
                CHAT,
                Some("MOONSHOT_API_KEY"),
                Some("https://api.moonshot.cn/v1"),
                Some("kimi-k3.1-pro")
            ),
            svc!(
                "qwen",
                "Alibaba Qwen",
                CHAT,
                Some("DASHSCOPE_API_KEY"),
                Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1"),
                Some("qwen3.8-max")
            ),
            svc!(
                "qwen-cn",
                "Alibaba Qwen (CN)",
                CHAT,
                Some("DASHSCOPE_API_KEY"),
                Some("https://dashscope.aliyuncs.com/compatible-mode/v1"),
                Some("qwen3.8-max")
            ),
            svc!("zai", "Z.ai GLM", CHAT, Some("ZAI_API_KEY"), Some("https://api.z.ai/api/paas/v4"), Some("glm-5.3")),
            svc!(
                "zhipu",
                "Zhipu GLM (CN)",
                CHAT,
                Some("ZHIPU_API_KEY"),
                Some("https://open.bigmodel.cn/api/paas/v4"),
                Some("glm-5.3")
            ),
            svc!(
                "minimax",
                "MiniMax",
                CHAT,
                Some("MINIMAX_API_KEY"),
                Some("https://api.minimax.io/v1"),
                Some("MiniMax-M3")
            ),
            svc!(
                "minimax-cn",
                "MiniMax (CN)",
                CHAT,
                Some("MINIMAX_API_KEY"),
                Some("https://api.minimax.cn/v1"),
                Some("MiniMax-M3")
            ),
            svc!("xai", "xAI", CHAT, Some("XAI_API_KEY"), Some("https://api.x.ai/v1"), Some("grok-4.7")),
            svc!(
                "groq",
                "Groq",
                CHAT,
                Some("GROQ_API_KEY"),
                Some("https://api.groq.com/openai/v1"),
                Some("openai/gpt-oss-120b")
            ),
            svc!(
                "mistral",
                "Mistral",
                CHAT,
                Some("MISTRAL_API_KEY"),
                Some("https://api.mistral.ai/v1"),
                Some("mistral-large-4")
            ),
        ];
        let mut bedrock = svc!(
            "bedrock",
            "Amazon Bedrock",
            ANTHROPIC,
            Some("AWS_BEARER_TOKEN_BEDROCK"),
            Some("https://bedrock-runtime.{region}.amazonaws.com/anthropic"),
            Some("global.anthropic.claude-opus-5-5")
        );
        bedrock.region = Some("us-east-1");
        let mut bedrock_openai = svc!(
            "bedrock-openai",
            "Bedrock (OpenAI API)",
            CHAT,
            Some("AWS_BEARER_TOKEN_BEDROCK"),
            Some("https://bedrock-runtime.{region}.amazonaws.com/openai/v1"),
            Some("openai.gpt-oss-120b-1:0")
        );
        bedrock_openai.region = Some("us-east-1");
        let mut azure = svc!(
            "azure",
            "Azure OpenAI",
            RESPONSES,
            Some("AZURE_OPENAI_API_KEY"),
            Some("https://{resource}.openai.azure.com/openai/v1"),
            Some(DEFAULT_MODEL)
        );
        azure.deployment = true;
        let mut azure_claude = svc!(
            "azure-claude",
            "Azure Foundry Claude",
            ANTHROPIC,
            Some("ANTHROPIC_FOUNDRY_API_KEY"),
            Some("https://{resource}.services.ai.azure.com/anthropic"),
            Some("claude-opus-5-5")
        );
        azure_claude.deployment = true;
        let mut vertex = svc!(
            "vertex",
            "Google Vertex AI",
            CHAT,
            None,
            Some("https://aiplatform.googleapis.com/v1/projects/{project}/locations/global/endpoints/openapi"),
            Some("google/gemini-4-neon")
        );
        vertex.auth = Some("google");
        let mut vertex_claude = svc!(
            "vertex-claude",
            "Vertex AI Claude",
            ANTHROPIC,
            None,
            Some("https://aiplatform.googleapis.com/v1/projects/{project}/locations/global"),
            Some("claude-opus-5-5")
        );
        vertex_claude.auth = Some("google");
        v.extend([bedrock, bedrock_openai, azure, azure_claude, vertex, vertex_claude]);
        v
    })
}

pub fn service(name: &str) -> Option<&'static Service> {
    services().iter().find(|s| s.name == name)
}

/// What a preset's address leaves open ("{region}"): the pattern a value must match, so that no value can move the
/// address to another host, and how one is described.
pub fn place_rule(place: &str) -> Option<(&'static Regex, &'static str)> {
    static REGION: OnceLock<Regex> = OnceLock::new();
    static RESOURCE: OnceLock<Regex> = OnceLock::new();
    static PROJECT: OnceLock<Regex> = OnceLock::new();
    let (cell, pat, what) = match place {
        "region" => (&REGION, r"^[a-z]{2}(?:-[a-z]+)+-\d{1,2}$", "a region name like us-east-1"),
        "resource" => (&RESOURCE, r"^[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?$", "a resource name like my-resource"),
        "project" => (&PROJECT, r"^[a-z][a-z0-9-]{4,28}[a-z0-9]$", "a Google Cloud project ID like my-project"),
        _ => return None,
    };
    Some((cell.get_or_init(|| Regex::new(pat).unwrap()), what))
}

/// What *service*'s address leaves open, each with the value offered first.
pub fn service_places(name: &str) -> Vec<(String, String)> {
    let Some(preset) = service(name) else { return vec![] };
    static PLACE: OnceLock<Regex> = OnceLock::new();
    let re = PLACE.get_or_init(|| Regex::new(r"\{(\w+)\}").unwrap());
    re.captures_iter(preset.api_base.unwrap_or(""))
        .map(|c| {
            let place = c[1].to_string();
            let names: &[&str] = match place.as_str() {
                "region" => &["AWS_REGION", "AWS_DEFAULT_REGION"],
                "project" => &["GOOGLE_CLOUD_PROJECT", "CLOUDSDK_CORE_PROJECT", "GCLOUD_PROJECT"],
                _ => &[],
            };
            let found = names
                .iter()
                .filter_map(|n| std::env::var(n).ok())
                .map(|v| v.trim().to_string())
                .find(|v| place_rule(&place).map(|(r, _)| r.is_match(v)).unwrap_or(false));
            let offered = found.unwrap_or_else(|| {
                if place == "region" {
                    preset.region.unwrap_or("").to_string()
                } else {
                    String::new()
                }
            });
            (place, offered)
        })
        .collect()
}

pub fn place_problem(place: &str, value: &str) -> Option<String> {
    let (pattern, what) = place_rule(place)?;
    if value.is_empty() {
        return Some(format!("Enter {what}."));
    }
    if pattern.is_match(value) {
        None
    } else {
        Some(format!("'{value}' is not {what}."))
    }
}

/// What a key service sets besides its provider: its address (with *places* filled in), the variable its key is saved
/// under and its model. Nothing for the two whose provider is the service.
pub fn service_settings(
    name: &str,
    places: &[(String, String)],
    model: Option<&str>,
) -> Result<Map<String, Value>, String> {
    let Some(preset) = service(name) else { return Ok(Map::new()) };
    let Some(base) = preset.api_base else { return Ok(Map::new()) };
    let mut base = base.to_string();
    for (place, offered) in service_places(name) {
        let given =
            places.iter().find(|(p, _)| *p == place).map(|(_, v)| v.trim().to_string()).filter(|v| !v.is_empty());
        let value = given.unwrap_or(offered);
        if let Some(problem) = place_problem(&place, &value) {
            return Err(problem);
        }
        base = base.replace(&format!("{{{place}}}"), &value);
    }
    let mut out = Map::new();
    out.insert("api_base".into(), json!(base));
    if let Some(e) = preset.api_key_env {
        out.insert("api_key_env".into(), json!(e));
    }
    if let Some(m) = model.or(preset.model) {
        out.insert("model".into(), json!(m));
    }
    if let Some(a) = preset.auth {
        out.insert("auth".into(), json!(a));
    }
    Ok(out)
}

/// Context windows reported by the services (the cache in models.json is preferred).
pub fn known_context_window(model: &str) -> Option<i64> {
    let table: &[(&str, i64)] = &[
        ("gpt-6.2-astra", 1050000),
        ("gpt-6.2-sol", 1050000),
        ("gpt-6.1-terra", 1050000),
        ("gpt-6.1-sol", 500000),
        ("gpt-6-astra", 272000),
        ("gpt-6-sol", 272000),
        ("gpt-6-luna", 272000),
        ("gpt-5.6-sol", 272000),
        ("gpt-5.6-terra", 272000),
        ("gpt-5.6-luna", 272000),
        ("claude-fable-5-2", 1000000),
        ("claude-fable-5-1", 1000000),
        ("claude-fable-5", 1000000),
        ("claude-mythos-5-2", 1000000),
        ("claude-opus-5-5", 1000000),
        ("claude-opus-5", 1000000),
        ("claude-opus-4-8", 1000000),
        ("claude-opus-4-7", 1000000),
        ("claude-opus-4-6", 1000000),
        ("claude-sonnet-4-6", 1000000),
        ("claude-sonnet-5-5", 1000000),
        ("claude-sonnet-5", 1000000),
        ("claude-haiku-5-5", 1000000),
        ("claude-haiku-4-5", 200000),
        ("claude-sonnet-4-5", 200000),
        ("claude-opus-4-5", 200000),
        ("gemini-4-neon", 1048576),
        ("gemini-4-hydrogen", 1048576),
        ("gemini-4-carbon", 1048576),
        ("gemini-4-argon", 1048576),
        ("gemini-3.8-flash", 1048576),
        ("gemini-3.1-pro-preview", 1048576),
        ("gemini-2.5-pro", 1048576),
        ("gemini-2.5-flash", 1048576),
        ("deepseek-v4-pro", 1048576),
        ("deepseek-v4.1-flash", 1048576),
        ("deepseek-v4-flash", 1048576),
        ("deepseek-chat", 128000),
        ("deepseek-reasoner", 128000),
        ("kimi-k3.1-pro", 1048576),
        ("kimi-k3", 1048576),
        ("kimi-k2.7-code", 262144),
        ("kimi-k2.6", 262144),
        ("qwen4-max", 1000000),
        ("qwen3.8-max", 1000000),
        ("qwen3.8-flash", 1000000),
        ("glm-5.3", 1048576),
        ("glm-5.3-flash", 1048576),
        ("glm-5", 200000),
        ("glm-4.7", 200000),
        ("MiniMax-M3", 1000000),
        ("MiniMax-M3.1-Flash", 1048576),
        ("minimax-m3", 1000000),
        ("minimax-m3.1-flash", 1048576),
        ("mistral-large-4", 1048576),
        ("mistral-large-4-0", 1048576),
        ("devstral-2512", 262144),
        ("gpt-oss-120b", 131072),
        ("grok-4.7", 500000),
        ("grok-4.6", 500000),
        ("grok-4.5", 500000),
        ("grok-4", 256000),
    ];
    table.iter().find(|(m, _)| *m == model).map(|(_, w)| *w)
}

pub fn sessions_dir() -> PathBuf {
    auth::home().join("sessions")
}

pub fn settings_path() -> PathBuf {
    auth::home().join("config.json")
}

/// The person's settings; {} when there is no file. A file that is not a JSON object is an error, so that nothing goes
/// on as if the settings were the defaults (and nothing writes over what is in the file).
pub fn read_settings() -> Result<Map<String, Value>, String> {
    let path = settings_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(format!("{} cannot be read ({e}).", path.display())),
    };
    let data: Value = serde_json::from_str(&text).map_err(|e| {
        format!(
            "{} is not valid JSON (line {}, column {}: {e}). Fix it, or move the file away to start from the defaults.",
            path.display(),
            e.line(),
            e.column()
        )
    })?;
    let Value::Object(data) = data else {
        return Err(format!(
            "{} must hold a JSON object ({{...}}). Fix it, or move the file away to start from the defaults.",
            path.display()
        ));
    };
    crate::runtime::compaction::validate(data.get("compaction")).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(data)
}

/// The settings, or {} when the file cannot be used: the command line refuses to start with such a file.
pub fn load_settings() -> Map<String, Value> {
    read_settings().unwrap_or_default()
}

/// The preferences that hold for every conversation, with what they are when the settings do not name them.
pub const CONVERSATION_DEFAULTS: &[(&str, bool)] =
    &[("progress_updates", true), ("request_user_input", true), ("next_question", false)];

/// Between interactive turns: take the preferences from the settings, without rewriting the session's config.json.
/// Returns whether one changed.
pub fn apply_conversation_settings(agent: &mut Agent) -> bool {
    let Ok(settings) = read_settings() else {
        return false; // keep the last good choices while the person repairs the file
    };
    let mut changed = vec![];
    for (key, default) in CONVERSATION_DEFAULTS {
        let value = settings.get(*key).cloned().unwrap_or(json!(default));
        if value.is_boolean() && agent.cfg.get(*key) != Some(&value) {
            agent.cfg.insert(key.to_string(), value);
            changed.push(*key);
        }
    }
    if changed.iter().any(|key| ["progress_updates", "request_user_input"].contains(key)) {
        agent.load_prompt();
    }
    !changed.is_empty()
}

/// The "gateway" setting: one service that serves GPT through the Responses API and Claude through the Messages API
/// with one key (such as LiteLLM). With it, the model's name picks the API.
pub fn gateway() -> Option<Map<String, Value>> {
    load_settings().get("gateway").and_then(Value::as_object).filter(|g| truthy(g.get("api_base"))).cloned()
}

fn check_model_providers(rules: Option<&Value>) -> Result<Map<String, Value>, String> {
    let Some(rules) = rules else { return Ok(Map::new()) };
    let valid = |(pattern, provider): (&String, &Value)| {
        (1..=1000).contains(&pattern.chars().count())
            && pattern.trim() == pattern
            && !pattern.strip_suffix('*').unwrap_or(pattern).contains('*')
            && [RESPONSES, CHAT, ANTHROPIC].iter().any(|p| provider == p)
    };
    match rules.as_object() {
        Some(rules) if rules.iter().all(valid) => Ok(rules.clone()),
        _ => Err("gateway.model_providers must map model IDs or prefixes ending in * to openai-responses, \
            openai-chat or anthropic."
            .into()),
    }
}

/// Whether a gateway most likely serves a model through Chat Completions. A gateway can prefix a model with a
/// deployment name: match whole family names, including versions like Qwen3.
fn is_chat_family(slug: &str) -> bool {
    static FAMILY: OnceLock<Regex> = OnceLock::new();
    let family = FAMILY.get_or_init(|| {
        Regex::new(
            r"(?ix) (?:^|[-._])
            (?:deepseek|kimi|moonshot|qwen|qwq|glm|chatglm|minimax|grok|gpt-oss|llama|gemma|phi|
               mistral|mixtral|codestral|devstral|ministral|pixtral)
            (?:$|[-._:0-9])",
        )
        .unwrap()
    });
    family.is_match(slug)
}

/// Match the picker's id, before account pinning. The order of the keys must not decide between overlapping prefixes.
fn gateway_provider(model: &str, gw: &Map<String, Value>) -> Result<String, String> {
    let rules = check_model_providers(gw.get("model_providers"))?;
    let prefix = |key: &str| key.strip_suffix('*').is_some_and(|start| model.starts_with(start));
    let rule = rules
        .get(model)
        .or_else(|| rules.iter().filter(|(key, _)| prefix(key)).max_by_key(|(key, _)| key.len()).map(|(_, v)| v));
    if let Some(provider) = rule.and_then(Value::as_str) {
        return Ok(provider.to_string());
    }
    // Keep the original Claude and Gemini routes. For other families ignore the namespace and pinned account.
    let low = model.to_lowercase();
    let slug = model.split('@').next().unwrap_or("").rsplit('/').next().unwrap_or("");
    let provider = match low {
        _ if low.contains("claude-") => ANTHROPIC,
        _ if low.contains("gemini-") || is_chat_family(slug) => CHAT,
        _ => RESPONSES,
    };
    Ok(provider.to_string())
}

/// Keep the gateway key and account pins across protocols. The Messages API's client adds /v1 itself. An error says
/// what is wrong with the person's `model_providers`.
pub fn gateway_route(model: &str, gw: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let provider = gateway_provider(model, gw)?;
    let mut base = gw.get("api_base").and_then(Value::as_str).unwrap_or("").trim_end_matches('/');
    if provider == ANTHROPIC {
        let own = gw.get("anthropic_api_base").and_then(Value::as_str).filter(|s| !s.is_empty());
        base = own.unwrap_or_else(|| base.strip_suffix("/v1").unwrap_or(base));
    }
    let mut route = Map::new();
    route.insert("provider".into(), json!(provider));
    route.insert("api_base".into(), json!(base));
    route.insert("api_key_env".into(), gw.get("api_key_env").cloned().unwrap_or(Value::Null));
    route.insert("auth".into(), json!("api_key"));
    route.insert("accounts".into(), gw.get("accounts").cloned().unwrap_or(Value::Null));
    Ok(route)
}

/// Serialize config.json / models.json read-modify-write across concurrent processes.
fn settings_lock() -> std::io::Result<FileLock> {
    let home = auth::home();
    std::fs::create_dir_all(&home)?;
    FileLock::exclusive(&home.join("config.lock"))
}

pub fn write_settings(data: &Map<String, Value>) -> std::io::Result<()> {
    util::write_json(&settings_path(), &Value::Object(data.clone())).map(|_| ())
}

pub fn connection_settings() -> Vec<&'static str> {
    let mut v = vec!["provider", "gateway", "reasoning_effort"];
    v.extend_from_slice(PROVIDER_SETTINGS);
    v
}

/// Keep the active profile in step with the flat settings.
pub fn sync_connection(data: &mut Map<String, Value>) {
    let Some(cid) = data.get("active_connection").and_then(Value::as_str).map(str::to_string) else { return };
    let config: Map<String, Value> =
        connection_settings().into_iter().filter_map(|k| data.get(k).map(|v| (k.to_string(), v.clone()))).collect();
    if let Some(Value::Object(p)) = data.get_mut("connections").and_then(|c| c.get_mut(&cid)) {
        p.insert("config".into(), Value::Object(config));
    }
}

/// Set one key. Fails rather than replace a file it could not read.
pub fn save_setting(key: &str, value: Value) -> Result<(), String> {
    let _lock = settings_lock().map_err(|e| e.to_string())?;
    let mut data = read_settings()?;
    data.insert(key.into(), value);
    sync_connection(&mut data);
    write_settings(&data).map_err(|e| e.to_string())
}

/// Change one key that holds an object, under the lock, so that what another process saved in it meanwhile stays.
/// Fails rather than replace a value it does not understand.
pub fn change_setting(key: &str, change: impl FnOnce(&mut Map<String, Value>)) -> Result<(), String> {
    let _lock = settings_lock().map_err(|e| e.to_string())?;
    let mut data = read_settings()?;
    let slot = data.entry(key).or_insert_with(|| json!({}));
    if slot.is_null() {
        *slot = json!({});
    }
    let path = settings_path();
    let saved = slot.as_object_mut().ok_or_else(|| format!("{}: \"{key}\" must be an object.", path.display()))?;
    change(saved);
    write_settings(&data).map_err(|e| e.to_string())
}

/// (provider, api_base, api_key_env, auth mode, gateway): what makes two connections the same.
fn identity(config: &Map<String, Value>) -> (String, String, String, String, Value) {
    let name =
        config.get("provider").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(RESPONSES).to_string();
    let default_base = providers::defaults(&name).0;
    let base = config
        .get("api_base")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_base)
        .trim_end_matches('/')
        .to_string();
    let mut mode = config.get("auth").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("auto").to_string();
    if mode == "auto" && (name != RESPONSES || base != default_base.trim_end_matches('/')) {
        mode = "api_key".into();
    }
    let env = providers::key_env(config, &name).unwrap_or_default();
    (name, base, env, mode, config.get("gateway").cloned().unwrap_or(Value::Null))
}

fn config_of(data: &Map<String, Value>) -> Map<String, Value> {
    connection_settings().into_iter().filter_map(|k| data.get(k).map(|v| (k.to_string(), v.clone()))).collect()
}

fn connection_label(config: &Map<String, Value>) -> String {
    if config.get("provider").and_then(Value::as_str) == Some(providers::COPILOT) {
        return "GitHub Copilot".into();
    }
    if truthy(config.get("gateway")) {
        return "Gateway".into();
    }
    let (name, base, env, _, _) = identity(config);
    for s in services() {
        let own = s.api_base.unwrap_or(providers::defaults(s.provider).0).trim_end_matches('/');
        let mut pattern = regex::escape(own);
        for place in ["region", "resource", "project"] {
            let (rule, _) = place_rule(place).unwrap();
            let inner = rule.as_str().trim_start_matches('^').trim_end_matches('$');
            pattern = pattern.replace(&regex::escape(&format!("{{{place}}}")), inner);
        }
        let same_base = Regex::new(&format!("^{pattern}$")).map(|r| r.is_match(&base)).unwrap_or(false);
        let preset_env = s.api_key_env.unwrap_or(""); // none (Vertex): an address of its own, signed another way
        if s.provider == name && same_base && env == preset_env {
            return s.label.into();
        }
    }
    "Current connection".into()
}

/// Make *name* the provider of new sessions (with preset keys like api_base / api_key_env / model). Earlier
/// connections stay as profiles; the provider settings removed from the flat settings are returned for a notice.
pub fn set_default_provider(name: &str, extra: &Map<String, Value>) -> Result<Vec<String>, String> {
    let _lock = settings_lock().map_err(|e| e.to_string())?;
    let mut data = read_settings()?;
    // materialize: the flat settings become the active profile
    if !data.get("connections").map(Value::is_object).unwrap_or(false) {
        data.insert("connections".into(), json!({}));
    }
    let active = data.get("active_connection").and_then(Value::as_str).map(str::to_string);
    let known = active.as_ref().map(|c| data["connections"].get(c).is_some()).unwrap_or(false);
    if !known {
        let cid = if data["connections"].get("current").is_none() { "current".to_string() } else { uuid_hex(12) };
        let config = config_of(&data);
        data["connections"][&cid] = json!({"name": connection_label(&config), "config": config});
        data.insert("active_connection".into(), json!(cid));
    }
    sync_connection(&mut data);
    let mut config = Map::new();
    config.insert("provider".into(), json!(name));
    for (k, v) in extra {
        if !v.is_null() {
            config.insert(k.clone(), v.clone());
        }
    }
    let changed = identity(&config) != identity(&config_of(&data));
    let dropped: Vec<String> = if changed {
        PROVIDER_SETTINGS
            .iter()
            .filter(|k| data.contains_key(**k) && !extra.contains_key(**k))
            .map(|k| k.to_string())
            .collect()
    } else {
        vec![]
    };
    let found = data["connections"]
        .as_object()
        .unwrap()
        .iter()
        .find(|(_, p)| {
            p.get("config").and_then(Value::as_object).map(|c| identity(c) == identity(&config)).unwrap_or(false)
        })
        .map(|(cid, _)| cid.clone());
    let cid = match found {
        Some(c) => c,
        None => {
            let cid = uuid_hex(12);
            data["connections"][&cid] = json!({"name": connection_label(&config), "config": config});
            cid
        }
    };
    // activate
    if Some(&cid) != data.get("active_connection").and_then(Value::as_str).map(str::to_string).as_ref() {
        sync_connection(&mut data);
    }
    for k in connection_settings() {
        data.remove(k);
    }
    if let Some(Value::Object(c)) = data["connections"][&cid].get("config").cloned() {
        data.extend(c);
    }
    data.entry("provider").or_insert(json!(RESPONSES));
    data.insert("active_connection".into(), json!(cid));
    write_settings(&data).map_err(|e| e.to_string())?;
    Ok(dropped)
}

fn uuid_hex(n: usize) -> String {
    uuid::Uuid::new_v4().simple().to_string()[..n].to_string()
}

/// Why a session with this config has nothing to sign its requests with, in words for the person. None when it has,
/// and for any service but the two public ones: a gateway or a local server may need no key at all.
pub fn credentials_problem(cfg: &Map<String, Value>) -> Option<String> {
    let name = cfg.get("provider").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(RESPONSES);
    if name == providers::COPILOT {
        return Some("GitHub Copilot is not supported by the Rust port of Freehand.".into());
    }
    let default_base = providers::defaults(name).0;
    let mode = cfg.get("auth").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("auto");
    let env = providers::key_env(cfg, name).unwrap_or_default();
    if mode == "google" {
        return Some(auth::GOOGLE_UNSUPPORTED.into());
    }
    if mode == "none" || name == CHAT {
        return None;
    }
    let base = cfg.get("api_base").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(default_base);
    if base.trim_end_matches('/') != default_base.trim_end_matches('/') {
        return None;
    }
    if name == RESPONSES && (mode == "auto" || mode == "chatgpt") && auth::Store::default().has_login() {
        return None; // (only OpenAI's own address gets the sign-in: agent::plan_signs)
    }
    if (mode == "auto" || mode == "api_key") && providers::api_key(&env).is_some() {
        return None;
    }
    // A custom setting is what the person wrote, not surely a variable's name: only the documented names are shown.
    let hint = |own: &str| if env == own { env.clone() } else { "the configured key variable".into() };
    if name == ANTHROPIC {
        let env = hint("ANTHROPIC_API_KEY");
        return Some(format!(
            "No Anthropic API key. Save one with `freehand login anthropic`, or set {env}.\n(Claude subscriptions \
                cannot \
be used; Claude models need an API key.)"
        ));
    }
    if mode == "chatgpt" {
        return Some("Not signed in with ChatGPT. Run `freehand login`.".into());
    }
    let env = hint("OPENAI_API_KEY");
    Some(format!(
        "Not signed in. One of these sets Freehand up:\n  freehand login             sign in with ChatGPT (uses your \
            Plus \
or Pro plan)\n  freehand login openai      save an OpenAI API key (or set {env})\n  freehand login anthropic   save an \
Anthropic API key and use Claude models"
    ))
}

pub fn models_cache() -> Map<String, Value> {
    util::read_json(&auth::home().join("models.json")).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

/// Fetch the model list with its context windows and cache it in $FREEHAND_HOME/models.json.
pub fn remember_models(models: &[(String, String, Option<i64>)]) -> std::io::Result<()> {
    let _lock = settings_lock()?;
    let previous = models_cache();
    let mut known = previous.get("models").and_then(Value::as_object).cloned().unwrap_or_default();
    for (slug, name, window) in models {
        let mut entry = known.get(slug).and_then(Value::as_object).cloned().unwrap_or_default();
        entry.insert("display_name".into(), json!(name));
        if let Some(w) = window {
            entry.insert("context_window".into(), json!(w));
        }
        known.insert(slug.clone(), Value::Object(entry));
    }
    let mut cache = Map::new();
    cache.insert("fetched".into(), util::float(util::now()));
    cache.insert("models".into(), Value::Object(known));
    // of the catalog that the Python Freehand reads, not of a service's list
    for key in ["efforts", "catalog_synced", "catalog_tried"] {
        if let Some(e) = previous.get(key).filter(|e| truthy(Some(e))) {
            cache.insert(key.into(), e.clone());
        }
    }
    util::write_json(&auth::home().join("models.json"), &Value::Object(cache)).map(|_| ())
}

pub fn context_window(model: &str) -> Option<i64> {
    let cache = models_cache();
    let cached =
        cache.get("models").and_then(|m| m.get(model)).and_then(|e| e.get("context_window")).and_then(Value::as_i64);
    let bm = base_model(model);
    cached
        .or_else(|| known_context_window(model))
        .or_else(|| known_context_window(&bm))
        .or_else(|| known_context_window(&bm.to_lowercase()))
}

/// The levels of fixed effort. The port has no list per model (see PORTING.md): the service refuses a wrong one.
pub const EFFORTS: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];

/// The reasoning efforts that can be chosen with this config: the levels, and `persistent` where it is offered.
pub fn model_efforts(config: &Map<String, Value>) -> Vec<&'static str> {
    let native = supports_persistent(config).then_some("persistent");
    EFFORTS.iter().copied().chain(native).collect()
}

/// Only explicitly configured per-model options override connection defaults.
pub fn model_changes(config: &Map<String, Value>, model: &str) -> Map<String, Value> {
    let options = config.get("model_options").and_then(Value::as_object).filter(|o| !o.is_empty());
    let defaults = config.get("model_defaults").and_then(Value::as_object).cloned().unwrap_or_default();
    let mut changed = Map::new();
    match options {
        None => {
            let window = defaults.get("context_window").filter(|w| truthy(Some(w))).cloned();
            changed.insert("context_window".into(), window.unwrap_or_else(|| json!(context_window(model))));
        }
        Some(options) => {
            for k in ["context_window", "max_output_tokens", "image_max_bytes", "request_extra", "service_tier"] {
                changed.insert(k.into(), defaults.get(k).cloned().unwrap_or(Value::Null));
            }
            changed.insert(
                "reasoning_effort".into(),
                defaults
                    .get("reasoning_effort")
                    .cloned()
                    .unwrap_or_else(|| default_config()["reasoning_effort"].clone()),
            );
            if let Some(Value::Object(o)) = options.get(model) {
                for (k, v) in o {
                    if !v.is_null() {
                        changed.insert(k.clone(), v.clone());
                    }
                }
            }
            if !truthy(changed.get("context_window")) {
                changed.insert("context_window".into(), json!(context_window(model)));
            }
        }
    }
    // A deliberate model switch leaves Persistent for the default effort when the new model does not take it.
    // Reopening the same configuration must not silently downgrade it.
    let effort = changed.get("reasoning_effort").or_else(|| config.get("reasoning_effort"));
    if effort == Some(&json!("persistent")) && config.get("model") != Some(&json!(model)) {
        let mut next = config.clone();
        next.insert("model".into(), json!(model));
        if !supports_persistent(&next) {
            changed.insert("reasoning_effort".into(), default_config()["reasoning_effort"].clone());
        }
    }
    changed
}

/// Apply --model and --effort to a resumed session's config for this run. A new model brings its own context window and
/// output limits, as /model and a new session give it, so the context meter and compaction follow the model in use
/// rather than the one the session was saved with.
pub fn apply_run_overrides(config: &mut Map<String, Value>, overrides: Map<String, Value>) {
    let saved = config.get("model").and_then(Value::as_str);
    if let Some(model) = overrides.get("model").and_then(Value::as_str).filter(|m| Some(*m) != saved) {
        let mut wanted = config.clone();
        wanted.extend(overrides.clone());
        config.extend(model_changes(&wanted, model));
    }
    // Last, so that an explicit --effort wins over the model's own.
    config.extend(overrides);
}

/// The config.json a session started in *cwd* now would get: the settings, the gateway's route, the overrides. An
/// error says which setting cannot be used.
pub fn new_config(cwd: &Path, interactive: bool, overrides: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let settings = load_settings();
    let mut gw = settings.get("gateway").and_then(Value::as_object).filter(|g| truthy(g.get("api_base"))).cloned();
    if truthy(overrides.get("provider")) {
        gw = None;
    }
    let route = gw.as_ref().map(|g| -> Result<Map<String, Value>, String> {
        let model = overrides
            .get("model")
            .or_else(|| settings.get("model"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_MODEL)
            .to_string();
        let mut r = Map::new();
        r.insert("model".into(), json!(model));
        r.extend(gateway_route(&model, g)?);
        Ok(r)
    });
    let route = route.transpose()?;
    let pick = |m: Option<&Map<String, Value>>, k: &str| {
        m.and_then(|m| m.get(k)).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
    };
    let name = pick(route.as_ref(), "provider")
        .or_else(|| pick(Some(overrides), "provider"))
        .or_else(|| pick(Some(&settings), "provider"))
        .unwrap_or_else(|| RESPONSES.to_string());
    let default_base = providers::defaults(&name).0;
    let mut config = Map::new();
    config.insert("provider".into(), json!(name));
    config.insert("model".into(), default_model(&name));
    config.insert("reasoning_effort".into(), default_config()["reasoning_effort"].clone());
    config.insert("workdir".into(), json!(cwd.to_string_lossy()));
    config.insert("auth".into(), json!("auto"));
    config.insert("api_key_env".into(), Value::Null);
    config.insert("retry_budget_s".into(), Value::Null);
    if !default_base.is_empty() {
        config.insert("api_base".into(), json!(default_base));
    }
    let same = route.is_some() || pick(Some(&settings), "provider").unwrap_or_else(|| RESPONSES.into()) == name;
    for (k, v) in &settings {
        if USER_SETTINGS.contains(&k.as_str()) && (same || !PROVIDER_SETTINGS.contains(&k.as_str())) {
            config.insert(k.clone(), v.clone());
        }
    }
    if let Some(r) = &route {
        config.extend(r.clone());
    }
    if interactive {
        config.insert("max_turns".into(), Value::Null); // no turn cap: the person can interrupt any time
        config.insert("reasoning_summary".into(), json!("auto"));
        config.entry("progress_updates").or_insert(json!(true));
    }
    config.insert("gateway".into(), gw.map(Value::Object).unwrap_or(Value::Null));
    config.insert(
        "connection_id".into(),
        settings.get("active_connection").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!("current")),
    );
    let mut defaults = Map::new();
    let keys =
        ["reasoning_effort", "context_window", "max_output_tokens", "image_max_bytes", "request_extra", "service_tier"];
    for k in keys {
        defaults.insert(k.into(), overrides.get(k).or_else(|| config.get(k)).cloned().unwrap_or(Value::Null));
    }
    config.insert("model_defaults".into(), Value::Object(defaults));
    let model = pick(Some(overrides), "model").or_else(|| pick(Some(&config), "model")).unwrap_or_default();
    let changes = model_changes(&config, &model);
    config.extend(changes);
    config.extend(overrides.clone());
    if !config.contains_key("context_window") {
        let w = pick(Some(&config), "model").and_then(|m| context_window(&m));
        config.insert("context_window".into(), json!(w));
    }
    // Last, once the address is settled: the provider's own key only goes to the provider's own address.
    let name = pick(Some(&config), "provider").unwrap_or_else(|| RESPONSES.to_string());
    let env = providers::key_env(&config, &name);
    config.insert("api_key_env".into(), json!(env));
    Ok(config)
}

/// A new session directory. *cwd* None: a workspace of its own under Freehand's home.
pub fn create(
    cwd: Option<&Path>,
    interactive: bool,
    overrides: &Map<String, Value>,
    project: bool,
) -> std::io::Result<PathBuf> {
    // Before the folder is made, so that settings that cannot be used leave nothing behind.
    let config = new_config(cwd.unwrap_or(Path::new("")), interactive, overrides).map_err(std::io::Error::other)?;
    create_with(cwd, interactive, project, |_| config)
}

/// `create` with the config that *config* gives for the session's folder, for example the one a window has shown.
pub fn create_with(
    cwd: Option<&Path>,
    interactive: bool,
    mut project: bool,
    config: impl FnOnce(&Path) -> Map<String, Value>,
) -> std::io::Result<PathBuf> {
    let sid = format!("{}-{}", util::strftime_local("%Y%m%d-%H%M%S"), uuid_hex(6));
    let d = sessions_dir().join(&sid);
    std::fs::create_dir_all(&d)?;
    let cwd = match cwd {
        Some(c) => c.to_path_buf(),
        None => {
            project = false;
            let w = auth::home().join("workspaces").join(&sid);
            std::fs::create_dir_all(&w)?;
            w.canonicalize()?
        }
    };
    std::fs::write(d.join("prompt.md"), format!("{PROMPT}{}", if interactive { INTERACTIVE_NOTE } else { "" }))?;
    let mut config = config(&cwd);
    // Decided once, when the session starts: a folder the person has not said they trust keeps its AGENTS.md and
    // project skills out of the context.
    if !config.contains_key("project_instructions") {
        config.insert("project_instructions".into(), json!(project && trust(&cwd) == Some(true)));
    }
    if !project {
        config.insert("workdir".into(), json!(cwd.to_string_lossy()));
        config.insert("project_instructions".into(), json!(false));
    }
    util::write_json_ascii(&d.join("config.json"), &Value::Object(config))?;
    let info = json!({"id": sid, "cwd": cwd.to_string_lossy(),
        "project": if project { json!(cwd.to_string_lossy()) } else { Value::Null },
                      "created": util::strftime_local("%Y-%m-%dT%H:%M:%S%z"), "interactive": interactive});
    util::write_json_ascii(&d.join("session.json"), &info)?;
    Ok(d)
}

/// A session as lists show it.
#[derive(Debug, Clone)]
pub struct Info {
    pub data: Map<String, Value>,
    pub meta: Map<String, Value>,
    pub path: PathBuf,
    pub turns: i64,
    pub updated: f64,
    pub asked: f64,
    pub has_messages: bool,
    pub title: String,
}

impl Info {
    pub fn id(&self) -> String {
        self.data
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| self.path.file_name().unwrap().to_string_lossy().into_owned())
    }
    pub fn cwd(&self) -> Option<String> {
        self.data.get("cwd").and_then(Value::as_str).map(str::to_string)
    }
    pub fn interactive(&self) -> bool {
        self.data.get("interactive").map(|v| truthy(Some(v))).unwrap_or(true)
    }
    /// The selected folder, not the working directory; older sessions were always started in a project.
    pub fn project(&self) -> Option<String> {
        match self.data.get("project") {
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => None,
            None => self.cwd(),
        }
    }
}

fn mtime(p: &Path) -> f64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn info(d: &Path) -> Option<Info> {
    let data = util::read_json(&d.join("session.json")).ok()?.as_object()?.clone();
    let meta_path = d.join(".state").join("meta.json");
    let meta = util::read_json(&meta_path).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default();
    let updated = if meta.is_empty() { mtime(&d.join("session.json")) } else { mtime(&meta_path) };
    let records = util::read_json(&d.join("messages.json")).ok().and_then(|v| v.as_array().cloned());
    let (asked, has_messages) = match records {
        Some(r) if !r.is_empty() => (r.last().and_then(|x| x.get("time")).and_then(Value::as_f64).unwrap_or(0.0), true),
        _ => (0.0, false),
    };
    let title = data
        .get("title")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| first_user_text(d));
    Some(Info {
        turns: meta.get("turn").and_then(Value::as_i64).unwrap_or(0),
        asked: if asked != 0.0 { asked } else { updated },
        updated,
        has_messages,
        title,
        data,
        meta,
        path: d.to_path_buf(),
    })
}

/// transcript.json whether wrapped in {"items": [...]} or edited as a bare list.
pub fn transcript_items(d: &Path) -> Vec<Value> {
    let Ok(data) = util::read_json(&d.join("transcript.json")) else { return vec![] };
    let items = match &data {
        Value::Object(m) => m.get("items").cloned().unwrap_or(Value::Null),
        other => other.clone(),
    };
    items.as_array().map(|a| a.iter().filter(|i| i.is_object()).cloned().collect()).unwrap_or_default()
}

/// The person's first words in the session, without the context block that precedes them.
pub fn first_user_text(d: &Path) -> String {
    for it in transcript_items(d) {
        if it.get("role").and_then(Value::as_str) == Some("user") {
            let text = match it.get("content") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(a)) => a.iter().filter_map(|c| c.get("text").and_then(Value::as_str)).collect(),
                _ => String::new(),
            };
            let text = text.rsplit("</context>").next().unwrap_or("").trim().to_string();
            return if text.is_empty() { String::new() } else { clip_title(text.lines().next().unwrap_or(""), 80) };
        }
    }
    String::new()
}

/// A first line too long to be a title, ended at a word with an ellipsis.
pub fn clip_title(line: &str, limit: usize) -> String {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= limit {
        return line.to_string();
    }
    let mut cut: String = chars[..limit - 1].iter().collect();
    if let Some(space) = cut.rfind(' ') {
        if cut[..space].chars().count() > limit / 2 {
            cut.truncate(space);
        }
    }
    format!("{}…", cut.trim_end_matches([' ', ',', ';', ':', '-']))
}

fn session_dirs() -> Vec<PathBuf> {
    std::fs::read_dir(sessions_dir())
        .map(|rd| rd.filter_map(Result::ok).map(|e| e.path()).filter(|p| p.is_dir()).collect())
        .unwrap_or_default()
}

/// Every session the person has sent a message in, or that has run a model call; the one written to last first.
pub fn all_sessions() -> Vec<Info> {
    let mut found: Vec<Info> =
        session_dirs().iter().filter_map(|d| info(d)).filter(|s| s.turns != 0 || s.has_messages).collect();
    found.sort_by(|a, b| b.asked.partial_cmp(&a.asked).unwrap_or(std::cmp::Ordering::Equal));
    found
}

pub fn matching_sessions(prefix: &str) -> Vec<PathBuf> {
    let named = |d: &PathBuf| d.file_name().is_some_and(|n| n.to_string_lossy().starts_with(prefix));
    session_dirs().into_iter().filter(named).collect()
}

pub fn find(prefix: &str) -> Option<PathBuf> {
    let matches = matching_sessions(prefix);
    if matches.len() == 1 {
        matches.into_iter().next()
    } else {
        None
    }
}

/// Sessions started in *cwd* (the interactive ones, unless told otherwise), most recently used first.
pub fn for_cwd(cwd: &Path, interactive_only: bool) -> Vec<Info> {
    let want = cwd.to_string_lossy();
    let mut found: Vec<Info> = session_dirs()
        .iter()
        .filter_map(|d| info(d))
        .filter(|s| {
            s.cwd().as_deref() == Some(&want)
                && (s.turns != 0 || s.has_messages)
                && (s.interactive() || !interactive_only)
        })
        .collect();
    found.sort_by(|a, b| b.asked.partial_cmp(&a.asked).unwrap_or(std::cmp::Ordering::Equal));
    found
}

/// *src*'s journal into *new*, whole lines only and written in one step: another process may be appending to it, and a
/// trailing line caught mid-write would otherwise join the next record written here onto itself.
fn copy_journal(src: &Path, new: &Path) -> std::io::Result<()> {
    let data = match std::fs::read(src.join("log/journal.jsonl")) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    match data.iter().rposition(|b| *b == b'\n') {
        Some(end) => util::write_atomic(&new.join("log/journal.jsonl"), &data[..=end]),
        None => Ok(()),
    }
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

/// A new session in *d*'s folder holding its conversation, titled "… (branch)". *d* is left as it is.
pub fn fork(d: &Path) -> Result<PathBuf, String> {
    let items = transcript_items(d);
    let src = info(d).ok_or_else(|| format!("{} is not a session", d.display()))?;
    let cwd = src.cwd().map(PathBuf::from).unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    let new = create(Some(&cwd), src.interactive(), &Map::new(), src.project().is_some()).map_err(|e| e.to_string())?;
    let io = |e: std::io::Error| e.to_string();
    for name in ["config.json", "prompt.md", "snapshots.json"] {
        if d.join(name).exists() {
            std::fs::copy(d.join(name), new.join(name)).map_err(io)?;
        }
    }
    for name in ["images", imagefiles::DIRECTORY, "snapshots.git"] {
        if d.join(name).is_dir() {
            copy_dir(&d.join(name), &new.join(name)).map_err(io)?;
        }
    }
    std::fs::create_dir_all(new.join("log")).map_err(io)?;
    copy_journal(d, &new).map_err(io)?;
    let messages = util::read_json(&d.join("messages.json")).unwrap_or(json!([]));
    util::write_json(&new.join("messages.json"), &messages).map_err(io)?;
    std::fs::create_dir_all(new.join(".state")).map_err(io)?;
    let mut meta = src.meta.clone();
    meta.insert("status".into(), json!("idle"));
    meta.insert("finish_summary".into(), Value::Null);
    util::write_json(&new.join(".state/meta.json"), &Value::Object(meta)).map_err(io)?;
    let mut copy = Agent::new(&new).map_err(io)?; // writes the transcript with its hash and last good copy
    copy.log_to_stderr = false;
    copy.start()?;
    copy.items = items;
    copy.save_transcript(true).map_err(io)?;
    copy.save_meta();
    let title = if src.title.is_empty() { "Untitled".to_string() } else { src.title.clone() };
    let title = if title.ends_with("(branch)") { title } else { format!("{title} (branch)") };
    set_title(&new, &title).map_err(io)?;
    Ok(new)
}

/// Keep a session idle until its directory has moved or been removed: the locks are held until they are dropped.
/// Refused while a turn runs in the session elsewhere, and while the Python Freehand still saves a file checkpoint
/// after a reply (it holds checkpoint.lock, shared).
pub fn locked(d: &Path) -> Result<[FileLock; 2], String> {
    let state = d.join(".state");
    // The lock is created only inside the session folder itself, not where a link leads.
    for folder in [d, &state] {
        if std::fs::symlink_metadata(folder).is_ok_and(|m| !m.is_dir()) {
            return Err(format!("{} is a link or not a directory", folder.display()));
        }
    }
    let take = |name: &str, busy: &str| {
        let lock = state.join(name);
        if lock.is_symlink() {
            return Err(format!("{} is a link", lock.display()));
        }
        // Taken even when nothing has made the lock file yet (a session that never ran).
        FileLock::try_exclusive(&lock).map_err(|e| e.to_string())?.ok_or_else(|| busy.to_string())
    };
    Ok([
        take("session.lock", "the model is working in that session in another Freehand; stop it there first")?,
        take("checkpoint.lock", "A file checkpoint or deletion is in progress. Try again shortly.")?,
    ])
}

/// Take a session out of every list by moving it to trash/ under Freehand's home: not deleted, so a mistake can be
/// undone by moving it back. Refused while a turn runs in it elsewhere.
pub fn trash(d: &Path) -> Result<PathBuf, String> {
    let _lock = locked(d)?;
    let name = d.file_name().unwrap().to_string_lossy().into_owned();
    let mut target = auth::home().join("trash").join(&name);
    std::fs::create_dir_all(target.parent().unwrap()).map_err(|e| e.to_string())?;
    if target.exists() {
        target = target.with_file_name(format!("{name}-{}", util::now() as i64));
    }
    std::fs::write(d.join(TRASHED_AT), b"").map_err(|e| e.to_string())?;
    std::fs::rename(d, &target).map_err(|e| e.to_string())?;
    Ok(target)
}

pub fn set_title(d: &Path, title: &str) -> std::io::Result<()> {
    let path = d.join("session.json");
    let mut data = util::read_json(&path)?;
    data["title"] = json!(title);
    util::write_json(&path, &data).map(|_| ())
}

pub fn clean_title(reply: &str) -> String {
    static LABEL: OnceLock<Regex> = OnceLock::new();
    let label = LABEL.get_or_init(|| Regex::new(r"(?i)^(title|标题)\s*[:：]\s*").unwrap());
    let mut line = reply.trim().lines().find(|x| !x.trim().is_empty()).unwrap_or("").to_string();
    let wrap: &[char] = &['*', '_', '`', '"', '\'', '“', '”', '‘', '’', '「', '」', '『', '』'];
    for _ in 0..2 {
        line = line.trim().trim_start_matches('#').trim().trim_matches(wrap).trim().to_string();
        line = label.replace(&line, "").into_owned();
    }
    line.trim_end_matches(['.', '。', '!', '！']).trim().chars().take(80).collect()
}

/// A message as the person wrote it: without the project context put before the first one.
pub fn user_text(text: &str) -> String {
    let text =
        if text.starts_with("<context>") { text.split_once("</context>").map(|(_, r)| r).unwrap_or("") } else { text };
    text.trim().to_string()
}

fn python_num(v: Option<&Value>) -> String {
    match v {
        Some(Value::Number(n)) if n.is_f64() => pyjson::float_repr(n.as_f64().unwrap()),
        Some(Value::Number(n)) => n.to_string(),
        _ => "None".into(),
    }
}

/// The records of a session's journal. Only a line feed separates them: a Unicode line separator can be part of a
/// message. A line that is not JSON is left out.
pub fn journal(d: &Path) -> Vec<Value> {
    let raw = std::fs::read(d.join("log/journal.jsonl")).unwrap_or_default();
    raw.split(|b| *b == b'\n').filter_map(|line| serde_json::from_slice(line).ok()).collect()
}

/// The journal without what a rewind (Esc Esc in the Python Freehand) took back: everything from the message it went
/// back before. A message queued during a turn, or shared output, does not start a turn.
pub fn after_rewinds(events: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = vec![];
    let mut starts: Vec<usize> = vec![];
    for e in events {
        match e.get("kind").and_then(Value::as_str) {
            Some("rewind") => {
                let n = e.get("users").and_then(Value::as_i64).unwrap_or(0).max(0) as usize;
                if n < starts.len() {
                    out.truncate(starts[n]);
                    starts.truncate(n);
                }
                continue;
            }
            Some("user") if !truthy(e.get("queued")) && !truthy(e.get("context_only")) => starts.push(out.len()),
            _ => {}
        }
        out.push(e);
    }
    out
}

/// The conversation after rewinds as Markdown: every message, command, output and context edit, including what the
/// model later removed from its own context.
pub fn export_markdown(d: &Path, max_output_lines: usize) -> String {
    let s = info(d);
    let meta = s.as_ref().map(|s| s.meta.clone()).unwrap_or_default();
    let cfg = util::read_json(&d.join("config.json")).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default();
    let name = d.file_name().unwrap().to_string_lossy().into_owned();
    let data = s.as_ref().map(|s| s.data.clone()).unwrap_or_default();
    let title = s.as_ref().map(|s| s.title.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| name.clone());
    let py = |v: Option<&Value>| match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => "None".into(),
        Some(other) => other.to_string(),
    };
    let mut out: Vec<String> = vec![
        format!("# {title}"),
        String::new(),
        format!(
            "Freehand session `{name}` · {} · {} {} · started {}",
            py(data.get("cwd")),
            cfg.get("provider").and_then(Value::as_str).unwrap_or("openai-responses"),
            py(cfg.get("model")),
            py(data.get("created"))
        ),
        String::new(),
    ];
    let fence = "````";
    let mut open_console = false;
    for ev in after_rewinds(journal(d)) {
        let kind = ev.get("kind").and_then(Value::as_str).unwrap_or("");
        if open_console && ["user", "assistant", "tool_call", "transcript_edit", "interrupt"].contains(&kind) {
            out.extend([fence.to_string(), String::new()]);
            open_console = false;
        }
        let text = ev.get("text").and_then(Value::as_str).unwrap_or("");
        match kind {
            "user" if !truthy(ev.get("context_only")) => {
                let q = if truthy(ev.get("queued")) { " (queued while the model worked)" } else { "" };
                out.extend([format!("## You{q}"), String::new(), user_text(text), String::new()]);
            }
            "user" => out.extend([
                "## You (shared)".into(),
                String::new(),
                format!("{fence}text"),
                text.to_string(),
                fence.into(),
                String::new(),
            ]),
            "assistant" if !text.is_empty() => {
                out.extend(["## Model".into(), String::new(), text.to_string(), String::new()])
            }
            "tool_call" => {
                let args: Value =
                    serde_json::from_str(ev.get("args").and_then(Value::as_str).unwrap_or("{}")).unwrap_or(json!({}));
                let tool = ev.get("tool").and_then(Value::as_str).unwrap_or("");
                if tool == "bash" {
                    out.extend([
                        format!("{fence}console"),
                        format!("$ {}", args.get("command").and_then(Value::as_str).unwrap_or("")),
                    ]);
                    open_console = true;
                } else if tool == "apply_patch" {
                    out.extend([
                        format!("{fence}diff"),
                        args.get("patch").and_then(Value::as_str).unwrap_or("").trim().to_string(),
                        fence.into(),
                        String::new(),
                    ]);
                } else if tool == "finish" {
                    out.extend([
                        format!("**Finished:** {}", args.get("summary").and_then(Value::as_str).unwrap_or("")),
                        String::new(),
                    ]);
                } else {
                    out.extend([format!("`{tool}` {}", pyjson::dumps(&args)), String::new()]);
                }
            }
            "tool_result" if ev.get("tool").and_then(Value::as_str) == Some("bash") => {
                if !open_console {
                    out.push(format!("{fence}console"));
                }
                let body_text = ev
                    .get("output")
                    .and_then(Value::as_str)
                    .and_then(|p| std::fs::read(p).ok())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .map(|t| t.split_once('\n').map(|(_, r)| r.to_string()).unwrap_or(t))
                    .unwrap_or_default();
                let mut body: Vec<String> = body_text.trim_end_matches('\n').lines().map(str::to_string).collect();
                if body.len() > max_output_lines {
                    let half = max_output_lines / 2;
                    let n = body.len();
                    let mut cut = body[..half].to_vec();
                    cut.push(format!("… {} lines …", n - max_output_lines));
                    cut.extend(body[n - half..].iter().cloned());
                    body = cut;
                }
                let status = if truthy(ev.get("killed")) {
                    "killed (timeout)".into()
                } else {
                    format!("exit {}", python_num(ev.get("exit_code")))
                };
                out.extend(body);
                out.extend([format!("[{status}, {}s]", python_num(ev.get("duration_s"))), fence.into(), String::new()]);
                open_console = false;
            }
            "transcript_edit" if ev.get("viewed").and_then(Value::as_array).map(|v| !v.is_empty()).unwrap_or(false) => {
                out.extend([
                    format!("> ◉ The model viewed {}", viewed_note(ev["viewed"].as_array().unwrap())),
                    String::new(),
                ]);
            }
            "transcript_edit" => {
                let who = if ev.get("when").and_then(Value::as_str) == Some("between turns") {
                    "You edited"
                } else {
                    "The model edited"
                };
                let mut e = ev.clone();
                e["before"] = ev.get("items_before").cloned().unwrap_or(Value::Null);
                e["after"] = ev.get("items_after").cloned().unwrap_or(Value::Null);
                out.extend([format!("> ↺ {who} the context: {}", edit_note(&e)), String::new()]);
            }
            "interrupt" => out.extend(["> ⏹ interrupted".into(), String::new()]),
            _ => {}
        }
    }
    if open_console {
        out.extend([fence.into(), String::new()]);
    }
    if !meta.is_empty() {
        let i = |k: &str| meta.get(k).and_then(Value::as_i64).unwrap_or(0);
        let cached =
            if i("input_tokens") != 0 { 100.0 * i("cached_tokens") as f64 / i("input_tokens") as f64 } else { 0.0 };
        let cost = if meta.get("cost_known").map(|v| truthy(Some(v))).unwrap_or(true) {
            format!("${:.2} at API prices", meta.get("cost_usd").and_then(Value::as_f64).unwrap_or(0.0))
        } else {
            "cost unknown".into()
        };
        use crate::runtime::agent::thousands;
        out.extend([
            "---".into(),
            String::new(),
            format!(
                "{} model calls · {} tool calls · input {} tokens ({cached:.0}% cached) · output {} · {cost}",
                i("model_calls"),
                i("tool_calls"),
                thousands(i("input_tokens")),
                thousands(i("output_tokens"))
            ),
            String::new(),
        ]);
    }
    out.join("\n")
}

// ---- context for the first message ---------------------------------------------------------------------------- //

/// Git run by Freehand itself in a folder nobody has looked at yet: a repository's own .git/config can name a command
/// (core.fsmonitor) that git would run, so opening a folder would run code from it.
pub fn git_root(cwd: &Path) -> Option<PathBuf> {
    let out = Command::new("git")
        .args(["-c", "core.fsmonitor=false", "rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() && !s.is_empty() {
        Some(PathBuf::from(s))
    } else {
        None
    }
}

fn resolve(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// What a trust decision is recorded for: the repository a folder is in, or the folder itself.
pub fn project_key(cwd: &Path) -> String {
    let c = resolve(cwd);
    git_root(&c).unwrap_or(c).to_string_lossy().into_owned()
}

/// Some(true/false) once the person has said whether they trust this folder (`projects` in config.json), else None.
pub fn trust(cwd: &Path) -> Option<bool> {
    let settings = load_settings();
    match settings.get("projects").and_then(|p| p.get(project_key(cwd))).and_then(Value::as_str) {
        Some("trusted") => Some(true),
        Some("untrusted") => Some(false),
        _ => None,
    }
}

pub fn set_trust(cwd: &Path, trusted: bool) -> Result<(), String> {
    let _lock = settings_lock().map_err(|e| e.to_string())?;
    let mut data = read_settings()?;
    let mut projects = data.get("projects").and_then(Value::as_object).cloned().unwrap_or_default();
    projects.insert(project_key(cwd), json!(if trusted { "trusted" } else { "untrusted" }));
    data.insert("projects".into(), Value::Object(projects));
    write_settings(&data).map_err(|e| e.to_string())
}

/// AGENTS.md (or the first `instruction_fallbacks` file, CLAUDE.md by default) from the repository root down to cwd,
/// outermost first.
pub fn project_files(cwd: &Path) -> Vec<PathBuf> {
    let cwd = resolve(cwd);
    let root = git_root(&cwd).map(|r| resolve(&r)).unwrap_or_else(|| cwd.clone());
    let mut dirs: Vec<PathBuf> = vec![cwd.clone()];
    dirs.extend(cwd.ancestors().skip(1).filter(|p| p.starts_with(&root)).map(Path::to_path_buf));
    let mut found = vec![];
    let defaults = || INSTRUCTION_FALLBACKS.iter().map(|n| json!(n)).collect::<Vec<_>>();
    let fallbacks = match read_settings().map(|s| s.get("instruction_fallbacks").cloned()) {
        Ok(Some(Value::Array(a))) => a,
        Ok(_) => defaults(),
        // An unreadable setting may have disabled optional instructions. AGENTS.md still applies.
        Err(_) => vec![],
    };
    let mut names = vec!["AGENTS.md".to_string()];
    for n in fallbacks.iter().filter_map(Value::as_str) {
        // plain, visible file names only: no separators, `.`/`..`, hidden names or absolute paths
        if !n.is_empty()
            && !n.contains('/')
            && !n.starts_with('.')
            && !n.contains('\\')
            && !names.iter().any(|x| x == n)
        {
            names.push(n.to_string());
        }
    }
    for d in dirs.iter().rev() {
        for name in &names {
            if d.join(name).is_file() {
                found.push(d.join(name));
                break;
            }
        }
    }
    found
}

fn uname() -> (String, String, String) {
    // SAFETY: uname fills a zeroed struct of fixed-size C strings.
    unsafe {
        let mut u: libc::utsname = std::mem::zeroed();
        if libc::uname(&mut u) != 0 {
            return (String::new(), String::new(), String::new());
        }
        let s = |f: &[libc::c_char]| std::ffi::CStr::from_ptr(f.as_ptr()).to_string_lossy().into_owned();
        (s(&u.sysname), s(&u.release), s(&u.machine))
    }
}

pub fn environment(cwd: &Path) -> String {
    let (system, release, machine) = uname();
    let os_name = if system == "Darwin" {
        let v = Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        format!("macOS {v}")
    } else {
        format!("{system} {release}")
    };
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "sh".into());
    let shell = Path::new(&shell).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(shell);
    let mut lines = vec![
        format!("cwd: {}", cwd.display()),
        format!("os: {os_name} ({machine})"),
        format!("shell: {shell} (commands run in bash -lc)"),
        format!("date: {}", util::strftime_local("%Y-%m-%d")),
    ];
    if let Some(root) = git_root(cwd) {
        lines.push(format!("git repository: {}", root.display()));
    }
    lines.join("\n")
}

/// The person's own instructions for every session: AGENTS.md in $FREEHAND_HOME.
pub fn user_file() -> Option<PathBuf> {
    let f = auth::home().join("AGENTS.md");
    f.is_file().then_some(f)
}

/// Bytes of a SKILL.md searched for its header.
const HEADER_LIMIT: u64 = 64 * 1024;

/// The `key: value` lines between the two `---` lines that open a SKILL.md, and whether the header was read to its end
/// (or there is none). A value may be quoted, or run over indented lines after `>` or `|`. Nothing else of YAML is
/// read.
fn parse_header(source: impl Read) -> std::io::Result<(Map<String, Value>, bool)> {
    let mut source = std::io::BufReader::new(source.take(HEADER_LIMIT));
    let mut left = HEADER_LIMIT as usize;
    let mut next = || -> std::io::Result<Option<String>> {
        let mut line = vec![];
        let n = source.read_until(b'\n', &mut line)?;
        left -= n;
        // A line cut at the limit is left out: a field cut short could give the skill a different name.
        let whole = n > 0 && (left > 0 || line.ends_with(b"\n"));
        Ok(whole.then(|| String::from_utf8_lossy(&line).into_owned()))
    };
    let mut out = Map::new();
    if next()?.unwrap_or_default().trim_start_matches('\u{feff}').trim() != "---" {
        return Ok((out, true));
    }
    let mut key: Option<String> = None;
    while let Some(line) = next()? {
        if line.trim_end() == "---" {
            return Ok((out, true));
        }
        if let Some(k) = &key {
            if line.starts_with(' ') || line.starts_with('\t') {
                let prev = out.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                out.insert(k.clone(), json!(format!("{prev} {}", line.trim()).trim()));
                continue;
            }
        }
        let Some((name, value)) = line.split_once(':') else { continue };
        if name.trim().is_empty() || name.trim_start().starts_with('#') {
            continue;
        }
        let (k, v) = (name.trim().to_string(), value.trim());
        let quoted = |q: char| v.strip_prefix(q).and_then(|r| r.strip_suffix(q));
        let v = if [">", "|", ">-", "|-"].contains(&v) { "" } else { quoted('"').or(quoted('\'')).unwrap_or(v) };
        out.insert(k.clone(), json!(v));
        key = Some(k);
    }
    Ok((out, false))
}

/// Where skills are looked for; a skill in a later folder replaces one of the same name. First the shared personal ones
/// (only in the default profile, ~/.freehand), then Freehand's own, then (in a folder the person trusts) the
/// repository's and cwd's.
pub fn skill_dirs(cwd: &Path, project: bool) -> Vec<PathBuf> {
    let home = util::home_dir();
    let managed = auth::home();
    let managed = std::path::absolute(&managed).unwrap_or(managed);
    let mut dirs = vec![];
    if managed == home.join(".freehand") {
        dirs.push(home.join(".agents/skills"));
    }
    dirs.push(managed.join("skills"));
    if project {
        let cwd = resolve(cwd);
        let home = resolve(&home);
        for base in [git_root(&cwd).unwrap_or_else(|| cwd.clone()), cwd] {
            // A trusted home is not a project that overrides the person's skills, in any profile.
            if base == home {
                continue;
            }
            for dir in [base.join(".agents/skills"), base.join(".freehand/skills")] {
                if !dirs.contains(&dir) {
                    dirs.push(dir);
                }
            }
        }
    }
    dirs
}

#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub model_invocation: bool,
}

/// Skills as the Agent Skills format has them: a directory with a SKILL.md that opens with a name and a description.
/// One entry per name; a later directory (the project's) replaces an earlier one (the person's).
pub fn skills(cwd: &Path, project: bool) -> Vec<Skill> {
    let mut found: Vec<Skill> = vec![];
    for root in skill_dirs(cwd, project) {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&root)
            .map(|rd| rd.filter_map(Result::ok).map(|e| e.path().join("SKILL.md")).filter(|p| p.is_file()).collect())
            .unwrap_or_default();
        files.sort();
        for f in files {
            let Ok((meta, complete)) = std::fs::File::open(&f).and_then(parse_header) else { continue };
            let get = |k: &str| meta.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let name = Some(get("name"))
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| f.parent().unwrap().file_name().unwrap().to_string_lossy().into_owned());
            let description: String =
                get("description").split_whitespace().collect::<Vec<_>>().join(" ").chars().take(500).collect();
            // An open header may turn the model's use off further down: such a skill is for the person only.
            let invocation = complete
                && !["true", "yes", "1"].contains(&get("disable-model-invocation").trim().to_lowercase().as_str());
            let skill = Skill { name: name.clone(), description, path: f.clone(), model_invocation: invocation };
            match found.iter_mut().find(|s| s.name == name) {
                Some(s) => *s = skill,
                None => found.push(skill),
            }
        }
    }
    found
}

/// Environment and instructions, sent once at the start of a session as part of the first message: the person's own
/// AGENTS.md, the project's, and where the skills are. *project* is false in a folder the person does not trust.
pub fn context_block(cwd: &Path, max_chars: usize, project: bool) -> String {
    let mut parts = vec![format!("<environment>\n{}\n</environment>", environment(cwd))];
    let mut files: Vec<(PathBuf, &str)> = user_file().map(|f| vec![(f, "user_instructions")]).unwrap_or_default();
    if project {
        files.extend(project_files(cwd).into_iter().map(|f| (f, "project_instructions")));
    }
    for (f, tag) in files {
        let raw = std::fs::read(&f).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let text = if raw.chars().count() > max_chars {
            format!("{}\n…[truncated; full file: {}]", raw.chars().take(max_chars).collect::<String>(), f.display())
        } else {
            raw
        };
        parts.push(format!("<{tag} path=\"{}\">\n{}\n</{tag}>", f.display(), text.trim()));
    }
    let listed: Vec<Skill> = skills(cwd, project).into_iter().filter(|s| s.model_invocation).collect();
    if !listed.is_empty() {
        let rows: Vec<String> =
            listed.iter().map(|s| format!("- {}: {} ({})", s.name, s.description, s.path.display())).collect();
        parts.push(format!(
            "<skills>\nInstructions the person keeps for particular kinds of task, one file each. Read a file when \
                your \
task matches its description.\n{}\n</skills>",
            rows.join("\n")
        ));
    }
    format!("<context>\n{}\n</context>\n\n", parts.join("\n"))
}

/// Whether the ChatGPT sign-in would sign a session with this config (re-exported for the interface).
pub fn uses_plan(cfg: &Map<String, Value>) -> bool {
    plan_signs(cfg)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::Mutex;

    /// FREEHAND_HOME is process-wide: tests that set it run one at a time.
    pub static HOME: Mutex<()> = Mutex::new(());

    pub fn with_home<T>(f: impl FnOnce(&Path) -> T) -> T {
        let _g = HOME.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FREEHAND_HOME", dir.path());
        let r = f(dir.path());
        std::env::remove_var("FREEHAND_HOME");
        r
    }

    /// The default profile in a home folder of its own, which *f* gets: $HOME, and $FREEHAND_HOME in it.
    fn with_profile<T>(f: impl FnOnce(&Path) -> T) -> T {
        with_home(|tmp| {
            let home = tmp.canonicalize().unwrap();
            let before = std::env::var_os("HOME");
            std::env::set_var("HOME", &home);
            std::env::set_var("FREEHAND_HOME", home.join(".freehand"));
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&home)));
            match before {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            r.unwrap_or_else(|e| std::panic::resume_unwind(e))
        })
    }

    fn add_skill(root: &Path, folder: &str, text: impl AsRef<[u8]>) -> PathBuf {
        let file = root.join(folder).join("SKILL.md");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        file
    }

    fn skill_paths(cwd: &Path, project: bool) -> Vec<PathBuf> {
        skills(cwd, project).into_iter().map(|s| s.path).collect()
    }

    #[test]
    fn the_default_profile_reads_shared_skills_and_a_later_folder_wins() {
        with_profile(|home| {
            let work = home.join("work");
            std::fs::create_dir(&work).unwrap();
            let shared = add_skill(&home.join(".agents/skills"), "report", "---\ndescription: Shared\n---\n");
            assert_eq!(skill_paths(&work, false), [shared]);
            let own = add_skill(&home.join(".freehand/skills"), "report", "---\ndescription: Own\n---\n");
            let theirs = add_skill(&work.join(".agents/skills"), "report", "---\ndescription: Project\n---\n");
            assert_eq!(skill_paths(&work, false), [own]);
            assert_eq!(skill_paths(&work, true), [theirs]);
        });
    }

    #[test]
    fn a_trusted_home_folder_is_not_a_project_that_overrides_the_persons_skills() {
        with_profile(|home| {
            add_skill(&home.join(".agents/skills"), "notes", "---\nname: release-notes\n---\n");
            let own = add_skill(&home.join(".freehand/skills"), "notes", "---\nname: release-notes\n---\n");
            assert_eq!(skill_paths(home, true), [own]);
        });
    }

    #[test]
    fn a_custom_profile_has_only_its_own_personal_skills() {
        with_profile(|home| {
            let custom = home.join("custom");
            std::env::set_var("FREEHAND_HOME", &custom);
            let text = "---\ndescription: Personal skill\n---\n";
            add_skill(&home.join(".agents/skills"), "shared-only", text);
            add_skill(&home.join(".freehand/skills"), "default-only", text);
            let own = add_skill(&custom.join("skills"), "profile-only", text);
            for project in [false, true] {
                assert_eq!(skill_paths(home, project), std::slice::from_ref(&own));
                let block = context_block(home, 40000, project);
                assert!(block.contains("profile-only"), "{block}");
                assert!(!block.contains("shared-only") && !block.contains("default-only"), "{block}");
            }
        });
    }

    #[test]
    fn a_linked_skill_keeps_its_own_name_and_broken_links_are_left_out() {
        use std::os::unix::fs::symlink;
        with_profile(|home| {
            let shared = home.join(".agents/skills");
            std::fs::create_dir_all(&shared).unwrap();
            add_skill(home, "library", "---\ndescription: Shared notes\n---\n");
            symlink(home.join("library"), shared.join("notes")).unwrap();
            symlink(home.join("absent"), shared.join("missing")).unwrap();
            symlink(shared.join("loop"), shared.join("loop")).unwrap();
            let found = skills(home, false);
            assert_eq!(found.len(), 1, "{found:?}");
            assert_eq!((found[0].name.as_str(), &found[0].path), ("notes", &shared.join("notes/SKILL.md")));
        });
    }

    #[test]
    fn a_skill_header_is_read_up_to_64_kib_and_an_open_one_keeps_the_skill_manual() {
        with_home(|home| {
            let root = home.join("skills");
            let read = |text: &[u8]| {
                add_skill(&root, "notes", text);
                let found = skills(home, false);
                (found[0].name.clone(), found[0].description.clone(), found[0].model_invocation)
            };
            let row = |name: &str, description: &str, model| (name.to_string(), description.to_string(), model);
            let comment = format!("---\n#{}\nname: digest\ndescription: \"Compare\"\n---\n", " ".repeat(8000));
            assert_eq!(read(comment.as_bytes()), row("digest", "Compare", true), "a long comment is no limit");
            let bom = ["\u{feff}---\r\nname: digest\r\n---\r\n".as_bytes(), &[b'x'; 100_000]].concat();
            assert_eq!(read(&bom), row("digest", "", true), "a byte order mark, and a long body");
            for filler in [format!("name: {}", "x".repeat(100_000)), "# café\n".repeat(12_000)] {
                let text =
                    format!("---\ndescription: Notes\n{filler}\nname: late\ndisable-model-invocation: true\n---\n");
                assert_eq!(read(text.as_bytes()), row("notes", "Notes", false));
            }
            assert!(!context_block(home, 40000, false).contains("Notes"));
            assert_eq!(read(b"# No header\n"), row("notes", "", true));
        });
    }

    #[test]
    fn a_skill_header_ends_at_a_line_of_its_own_and_only_a_pair_of_quotes_goes() {
        let read = |text: &str| parse_header(text.as_bytes()).unwrap();
        let (m, complete) = read("---\ndescription: >-\n  Verify it.\n  ---\n  Check it.\n---\nname: body\n");
        assert_eq!(m["description"], "Verify it. --- Check it.");
        assert!(complete && !m.contains_key("name"));
        let (m, _) = read("---\na: Label it as \"ready\"\nb: 'x'\nc: \"\nd: \"x'\n---\n");
        assert_eq!((&m["a"], &m["b"]), (&json!("Label it as \"ready\""), &json!("x")));
        assert_eq!((&m["c"], &m["d"]), (&json!("\""), &json!("\"x'")));
    }

    #[test]
    fn the_home_is_private_to_its_owner_even_if_an_older_version_left_it_open() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        with_home(|tmp| {
            let fresh = tmp.join("parent/fresh");
            std::env::set_var("FREEHAND_HOME", &fresh);
            assert_eq!(auth::home(), fresh);
            assert_eq!(mode(&fresh), 0o700);
            assert_ne!(mode(&tmp.join("parent")), 0o700, "only the home itself is closed");
            let old = tmp.join("old");
            std::fs::create_dir(&old).unwrap();
            std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::env::set_var("FREEHAND_HOME", &old);
            auth::home();
            assert_eq!(mode(&old), 0o700);
        });
    }

    #[test]
    fn titles() {
        assert_eq!(clean_title("**Title: \"Fix the parser\".**"), "Fix the parser\""); // as the Python clean_title
        assert_eq!(clean_title("**Fix the parser**"), "Fix the parser");
        assert_eq!(clean_title("# 标题：修复"), "修复");
        let long = "word ".repeat(30);
        let t = clip_title(long.trim(), 80);
        assert!(t.ends_with('…') && t.chars().count() <= 80);
        assert_eq!(clip_title("short", 80), "short");
    }

    #[test]
    fn a_skill_header_reads_folded_values() {
        let header = "---\nname: pdf\ndescription: >\n  Read and\n  write PDFs\n# c: x\n---\nbody";
        let (m, _) = parse_header(header.as_bytes()).unwrap();
        assert_eq!(m["name"], "pdf");
        assert_eq!(m["description"], "Read and write PDFs");
        assert_eq!(parse_header("no front matter".as_bytes()).unwrap(), (Map::new(), true));
    }

    #[test]
    fn service_addresses_fill_their_places() {
        let s = service_settings("bedrock", &[("region".into(), "eu-west-1".into())], None).unwrap();
        assert_eq!(s["api_base"], "https://bedrock-runtime.eu-west-1.amazonaws.com/anthropic");
        assert!(service_settings("azure", &[("resource".into(), "evil.com/x".into())], None).is_err());
        assert!(service_settings("openai", &[], None).unwrap().is_empty());
    }

    fn api(model: &str, gw: Value) -> String {
        gateway_route(model, gw.as_object().unwrap()).unwrap()["provider"].as_str().unwrap().to_string()
    }

    #[test]
    fn gateway_routes_by_model_name() {
        let gw: Map<String, Value> =
            serde_json::from_value(json!({"api_base": "http://127.0.0.1:4000/v1", "api_key_env": "K"})).unwrap();
        assert_eq!(gateway_route("gw-claude-opus-5-5", &gw).unwrap()["api_base"], "http://127.0.0.1:4000");
        for (model, provider) in [
            ("gw-claude-opus-5-5", ANTHROPIC),
            ("gw-Claude-Opus-5-5", ANTHROPIC),
            ("gemini-4-neon", CHAT),
            ("gpt-6", RESPONSES),
        ] {
            assert_eq!(api(model, json!({})), provider, "{model}");
        }
    }

    #[test]
    fn a_gateway_serves_the_common_chat_families_through_chat_completions() {
        // Upstream 2ad3d37
        for model in [
            "gw-prod-kimi-k3.1-pro",
            "vendor/DeepSeek-R1",
            "gw-Qwen3-Coder",
            "team/GLM-5",
            "gw-MiniMax-M4",
            "meta-llama/Llama-3.3-70B-Instruct",
            "llama3.2:latest",
            "google/gemma-3-27b-it",
            "mistralai/Codestral-2501",
            "gw-devstral-2512",
            "mixtral-8x7b",
            "moonshot-v1-8k",
            "qwq-32b",
            "microsoft/Phi-4",
            "openai/gpt-oss-20b",
            "x-ai/grok-4.7",
        ] {
            assert_eq!(api(model, json!({})), CHAT, "{model}");
            assert_eq!(api(model, json!({"model_providers": {model: RESPONSES}})), RESPONSES, "{model}");
        }
        for model in [
            "gw-gpt-6.3-astra",
            "openai/o3",
            "notqwen3",
            "gw-llamatic",
            "ophi-4",
            "deepseek-team/gpt-6",
            "private@team-minimax",
            "gw-unlisted",
        ] {
            assert_eq!(api(model, json!({})), RESPONSES, "{model}");
        }
    }

    #[test]
    fn a_gateways_rules_prefer_the_exact_id_then_the_longest_prefix_then_the_defaults() {
        let mut gw = json!({"api_base": "https://gateway.example/v1/", "anthropic_api_base": "https://messages.example",
            "model_providers": {"gw-*": CHAT, "gw-private-*": ANTHROPIC, "gw-private-kimi-k3": RESPONSES}});
        for (model, provider) in [
            ("gw-claude-custom", CHAT),
            ("gw-private-a", ANTHROPIC),
            ("gw-private-kimi-k3", RESPONSES),
            ("GW-private-a", RESPONSES),
            ("unlisted", RESPONSES),
        ] {
            let route = gateway_route(model, gw.as_object().unwrap()).unwrap();
            assert_eq!(route["provider"], provider, "{model}");
            let base = if provider == ANTHROPIC { "https://messages.example" } else { "https://gateway.example/v1" };
            assert_eq!(route["api_base"], base, "{model}");
            assert_eq!(
                route.keys().collect::<Vec<_>>(),
                ["provider", "api_base", "api_key_env", "auth", "accounts"],
                "the order of the Python code"
            );
        }
        gw["model_providers"]["*"] = json!(CHAT);
        assert_eq!(api("unlisted", gw.clone()), CHAT);
        assert_eq!(api("gw-private-a", gw), ANTHROPIC);
    }

    #[test]
    fn a_gateway_with_wrong_rules_makes_no_session() {
        for rules in [
            json!([]),
            json!(null),
            json!({"": CHAT}),
            json!({" a": CHAT}),
            json!({"a*b": ANTHROPIC}),
            json!({"a**": ANTHROPIC}),
            json!({"x": "copilot"}),
            json!({"x": {}}),
        ] {
            let gw = json!({"api_base": "https://gateway.example/v1", "model_providers": rules});
            let e = gateway_route("x", gw.as_object().unwrap()).unwrap_err();
            assert!(e.starts_with("gateway.model_providers must map"), "{e}");
            with_home(|home| {
                save_setting("gateway", gw.clone()).unwrap();
                assert_eq!(create(Some(home), false, &Map::new(), true).unwrap_err().to_string(), e);
                assert!(!sessions_dir().exists(), "nothing is left of it");
                let own = json!({"provider": RESPONSES});
                assert!(new_config(home, false, own.as_object().unwrap()).is_ok(), "without the gateway");
            });
        }
    }

    #[test]
    fn the_send_reasoning_setting_reaches_new_sessions() {
        with_home(|_| {
            save_setting("send_reasoning", json!(true)).unwrap();
            assert_eq!(new_config(Path::new("/tmp/project"), true, &Map::new()).unwrap()["send_reasoning"], true);
        });
    }

    #[test]
    fn the_image_limit_follows_the_connection_and_the_model() {
        with_home(|_| {
            save_setting("image_max_bytes", json!(3_000_000)).unwrap();
            let options = json!({"small": {"image_max_bytes": 500_000}, "large": {"context_window": 200000}});
            save_setting("model_options", options).unwrap();
            let o: Map<String, Value> = serde_json::from_value(json!({"model": "small"})).unwrap();
            let c = new_config(Path::new("/tmp/project"), true, &o).unwrap();
            assert_eq!(c["image_max_bytes"], 500_000);
            let keys: Vec<&str> = c["model_defaults"].as_object().unwrap().keys().map(String::as_str).collect();
            let order = ["reasoning_effort", "context_window", "max_output_tokens", "image_max_bytes"];
            assert_eq!(keys, [&order[..], &["request_extra", "service_tier"]].concat());
            assert_eq!(c["model_defaults"]["image_max_bytes"], 3_000_000);
            assert_eq!(model_changes(&c, "large")["image_max_bytes"], 3_000_000);
        });
    }

    #[test]
    fn new_config_for_an_interactive_session() {
        with_home(|_| {
            let cwd = Path::new("/tmp/project");
            let c = new_config(cwd, true, &Map::new()).unwrap();
            assert_eq!(c["provider"], RESPONSES);
            assert_eq!(c["model"], DEFAULT_MODEL);
            assert_eq!(c["max_turns"], Value::Null);
            assert_eq!(c["progress_updates"], true);
            assert_eq!(c["context_window"], 500000);
            assert_eq!(c["connection_id"], "current");
            let o: Map<String, Value> = serde_json::from_value(json!({"provider": "anthropic"})).unwrap();
            let c = new_config(cwd, false, &o).unwrap();
            assert_eq!(c["model"], "claude-opus-5-5");
            assert_eq!(c["api_key_env"], "ANTHROPIC_API_KEY");
            assert!(!c.contains_key("max_turns"));
            for provider in [RESPONSES, ANTHROPIC] {
                let o = json!({"provider": provider, "api_base": "https://gateway.example/v1"});
                assert_eq!(new_config(cwd, false, o.as_object().unwrap()).unwrap()["api_key_env"], Value::Null);
            }
        });
    }

    #[test]
    fn sessions_are_created_listed_and_found() {
        with_home(|home| {
            let cwd = home.join("work");
            std::fs::create_dir_all(&cwd).unwrap();
            let d = create(Some(&cwd), true, &Map::new(), true).unwrap();
            assert!(d.join("prompt.md").is_file() && d.join("config.json").is_file());
            let raw = std::fs::read_to_string(d.join("session.json")).unwrap();
            assert!(raw.starts_with("{\n \"id\": "));
            assert!(for_cwd(&cwd, true).is_empty()); // no message and no call yet
            std::fs::write(
                d.join("transcript.json"),
                r#"{"items": [{"role": "user", "content": "<context>x</context>\n\nhello there"}]}"#,
            )
            .unwrap();
            util::write_json(&d.join("messages.json"), &json!([{"time": 1.0}])).unwrap();
            let found = for_cwd(&cwd, true);
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].title, "hello there");
            let id = d.file_name().unwrap().to_string_lossy().into_owned();
            assert_eq!(find(&id[..20]), Some(d.clone()));
            let copy = fork(&d).unwrap();
            assert_eq!(info(&copy).unwrap().title, "hello there (branch)");
            assert_eq!(transcript_items(&copy).len(), 1);
            let moved = trash(&d).unwrap();
            assert!(moved.join(TRASHED_AT).exists() && !d.exists());
        });
    }

    fn journal_of(d: &Path, events: &[Value]) {
        std::fs::create_dir_all(d.join("log")).unwrap();
        let lines: String = events.iter().map(|e| format!("{e}\n")).collect();
        std::fs::write(d.join("log/journal.jsonl"), lines).unwrap();
    }

    #[test]
    fn the_export_leaves_out_what_a_rewind_took_back() {
        with_home(|home| {
            let d = create(Some(home), true, &Map::new(), true).unwrap();
            for separator in [" ", "\u{2028}", "\u{2029}", "\u{85}"] {
                let events = [
                    json!({"kind": "user", "text": "First"}),
                    json!({"kind": "user", "text": "Kept follow-up", "queued": true}),
                    json!({"kind": "user", "text": "Kept context", "context_only": true}),
                    json!({"kind": "user", "text": format!("Discard{separator}this")}),
                    json!({"kind": "assistant", "text": "Discarded answer"}),
                    json!({"kind": "user", "text": "Discarded follow-up", "queued": true}),
                    json!({"kind": "tool_call", "tool": "bash", "args": "{\"command\": \"echo Discarded\"}"}),
                    json!({"kind": "rewind", "users": 1}),
                    json!({"kind": "user", "text": "Discarded replacement"}),
                    json!({"kind": "rewind", "users": 1}),
                    json!({"kind": "user", "text": "Final version"}),
                ];
                journal_of(&d, &events);
                let text = export_markdown(&d, 60);
                assert!(!text.contains("Discard") && !text.contains("````console"), "{text}");
                for kept in ["First", "Kept follow-up", "Kept context", "Final version"] {
                    assert!(text.contains(kept), "{kept}: {text}");
                }
            }
        });
    }

    #[test]
    fn a_rewind_to_the_start_leaves_out_every_earlier_turn() {
        with_home(|home| {
            let d = create(Some(home), true, &Map::new(), true).unwrap();
            let events = [
                json!({"kind": "user", "text": "Discarded"}),
                json!({"kind": "assistant", "text": "Discarded answer"}),
                json!({"kind": "rewind", "users": 0}),
                json!({"kind": "user", "text": "New conversation"}),
            ];
            journal_of(&d, &events);
            let text = export_markdown(&d, 60);
            assert!(!text.contains("Discarded") && text.contains("New conversation"), "{text}");
        });
    }

    #[test]
    fn a_broken_journal_line_costs_the_export_only_that_line() {
        with_home(|home| {
            let d = create(Some(home), true, &Map::new(), true).unwrap();
            std::fs::create_dir_all(d.join("log")).unwrap();
            let journal = b"{\"kind\": \"user\", \"text\": \"before\"}\n{\"kind\": \"\xff\"}\n\
                {\"kind\": \"user\", \"text\": \"after\"}\n";
            std::fs::write(d.join("log/journal.jsonl"), journal).unwrap();
            let text = export_markdown(&d, 60);
            assert!(text.contains("before") && text.contains("after"), "{text}");
        });
    }

    #[test]
    fn trust_is_recorded_per_project() {
        with_home(|home| {
            let dir = home.join("p");
            std::fs::create_dir_all(&dir).unwrap();
            assert_eq!(trust(&dir), None);
            set_trust(&dir, true).unwrap();
            assert_eq!(trust(&dir), Some(true));
            set_trust(&dir, false).unwrap();
            assert_eq!(trust(&dir), Some(false));
        });
    }

    #[test]
    fn default_provider_keeps_the_old_connection_as_a_profile() {
        with_home(|_| {
            save_setting("model", json!("gpt-6.1-sol")).unwrap();
            let extra = service_settings("deepseek", &[], None).unwrap();
            let dropped = set_default_provider(CHAT, &extra).unwrap();
            assert!(dropped.is_empty());
            let s = load_settings();
            assert_eq!(s["provider"], CHAT);
            assert_eq!(s["model"], "deepseek-v4-pro");
            assert_eq!(s["connections"].as_object().unwrap().len(), 2);
            assert_eq!(s["connections"]["current"]["config"]["model"], "gpt-6.1-sol");
        });
    }

    #[test]
    fn context_block_has_instructions_and_skills_only_when_trusted() {
        with_home(|home| {
            let dir = home.join("repo");
            std::fs::create_dir_all(dir.join(".agents/skills/pdf")).unwrap();
            std::fs::write(dir.join("AGENTS.md"), "Use tabs.\n").unwrap();
            std::fs::write(dir.join(".agents/skills/pdf/SKILL.md"), "---\nname: pdf\ndescription: PDFs\n---\n")
                .unwrap();
            let trusted = context_block(&dir, 40000, true);
            assert!(trusted.starts_with("<context>\n<environment>\ncwd: "));
            assert!(trusted.contains("<project_instructions path="));
            assert!(trusted.contains("- pdf: PDFs ("));
            assert!(trusted.ends_with("</context>\n\n"));
            let untrusted = context_block(&dir, 40000, false);
            assert!(!untrusted.contains("Use tabs.") && !untrusted.contains("<skills>"));
        });
    }

    #[test]
    fn the_instruction_fallbacks_setting_turns_claude_md_off() {
        with_home(|home| {
            let dir = home.join("proj");
            std::fs::create_dir_all(&dir).unwrap();
            let names = |d: &Path| -> Vec<String> {
                project_files(d).iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect()
            };
            std::fs::write(dir.join("CLAUDE.md"), "claude rules").unwrap();
            assert_eq!(names(&dir), ["CLAUDE.md"]);
            save_setting("instruction_fallbacks", json!([])).unwrap();
            assert!(project_files(&dir).is_empty());
            save_setting("instruction_fallbacks", json!(["RULES.md"])).unwrap();
            std::fs::write(dir.join("RULES.md"), "r").unwrap();
            assert_eq!(names(&dir), ["RULES.md"]);
            std::fs::write(dir.join("AGENTS.md"), "a").unwrap();
            assert_eq!(names(&dir), ["AGENTS.md"]);
            save_setting("instruction_fallbacks", json!("RULES.md")).unwrap();
            std::fs::remove_file(dir.join("AGENTS.md")).unwrap();
            assert_eq!(names(&dir), ["CLAUDE.md"], "a value that is not a list means the default");
        });
    }

    #[test]
    fn overrides_of_a_resumed_session_bring_the_models_own_limits() {
        with_home(|_| {
            let config = |options: Value| {
                let c = json!({"model": "gpt-6.1-sol", "context_window": 500000, "reasoning_effort": "medium",
                               "model_defaults": {}, "model_options": options});
                c.as_object().unwrap().clone()
            };
            let apply = |options: Value, overrides: Value| {
                let mut c = config(options);
                apply_run_overrides(&mut c, overrides.as_object().unwrap().clone());
                (c["model"].clone(), c["context_window"].clone(), c["reasoning_effort"].clone())
            };
            let small = json!("gpt-6-sol");
            assert_eq!(apply(json!({}), json!({"model": small})), (small.clone(), json!(272000), json!("medium")));
            let options = json!({"gpt-6-sol": {"context_window": 120000, "reasoning_effort": "low"}});
            let own = apply(options.clone(), json!({"model": small}));
            assert_eq!(own, (small.clone(), json!(120000), json!("low")), "the window configured for the model");
            let both = apply(options, json!({"model": small, "reasoning_effort": "max"}));
            assert_eq!(both, (small, json!(120000), json!("max")), "an explicit effort is kept");
            let effort = apply(json!({}), json!({"reasoning_effort": "max"}));
            assert_eq!(effort, (json!("gpt-6.1-sol"), json!(500000), json!("max")), "the window stays");
        });
    }

    #[test]
    fn a_fetched_model_list_keeps_what_python_wrote_about_its_catalog() {
        // Upstream #1039: without its times, the Python Freehand reads the whole catalog again.
        with_home(|home| {
            let path = home.join("models.json");
            let cache = r#"{"fetched": 1.0, "catalog_synced": 5.5, "models": {"m": {"cost": {"input": 1}}},
                "catalog_tried": 6.5, "efforts": {"m": "low high"}}"#;
            std::fs::write(&path, cache).unwrap();
            remember_models(&[("m".into(), "Model".into(), Some(1000))]).unwrap();
            let kept = models_cache();
            let keys: Vec<&String> = kept.keys().collect();
            assert_eq!(keys, ["fetched", "models", "efforts", "catalog_synced", "catalog_tried"]);
            assert_eq!((&kept["catalog_synced"], &kept["catalog_tried"]), (&json!(5.5), &json!(6.5)));
            assert_eq!(kept["models"]["m"]["cost"]["input"], 1);
        });
    }

    #[test]
    fn repeating_the_saved_model_on_a_resume_keeps_the_saved_settings() {
        // Upstream #975: `--resume ID --model <the same>` put the model's configured options over the session's own.
        with_home(|home| {
            std::fs::write(
                home.join("models.json"),
                r#"{"models": {"gpt-6.1-sol": {"context_window": 500000}, "gpt-6-sol": {"context_window": 272000}}}"#,
            )
            .unwrap();
            let config = json!({"model": "gpt-6.1-sol", "provider": "openai-responses", "context_window": 500000,
                "reasoning_effort": "high", "max_output_tokens": 8000, "service_tier": "priority",
                "model_defaults": {"reasoning_effort": "medium"},
                "model_options": {
                    "gpt-6.1-sol": {"reasoning_effort": "low", "context_window": 400000, "max_output_tokens": 4000,
                        "service_tier": "flex"},
                    "gpt-6-sol": {"reasoning_effort": "low", "max_output_tokens": 2048}}});
            let mut config = config.as_object().unwrap().clone();
            let saved = config.clone();
            let mut apply = |overrides: Value| {
                apply_run_overrides(&mut config, overrides.as_object().unwrap().clone());
                config.clone()
            };
            assert_eq!(apply(json!({"model": "gpt-6.1-sol"})), saved);
            let effort = apply(json!({"model": "gpt-6.1-sol", "reasoning_effort": "medium"}));
            assert_eq!((&effort["reasoning_effort"], &effort["max_output_tokens"]), (&json!("medium"), &json!(8000)));
            let other = apply(json!({"model": "gpt-6-sol"}));
            let values = ["context_window", "reasoning_effort", "max_output_tokens", "service_tier"];
            assert_eq!(values.map(|k| other[k].clone()), [json!(272000), json!("low"), json!(2048), Value::Null]);
        });
    }

    #[test]
    fn unreadable_settings_leave_out_the_optional_instructions_but_not_agents_md() {
        with_home(|home| {
            let dir = home.join("proj");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("CLAUDE.md"), "claude rules").unwrap();
            save_setting("instruction_fallbacks", json!([])).unwrap();
            std::fs::write(settings_path(), "{broken").unwrap();
            assert!(project_files(&dir).is_empty(), "the setting may have turned CLAUDE.md off");
            std::fs::write(dir.join("AGENTS.md"), "project rules").unwrap();
            assert_eq!(project_files(&dir).len(), 1);
            let block = context_block(&dir, 40000, true);
            assert!(block.contains("project rules") && !block.contains("claude rules"), "{block}");
        });
    }

    #[test]
    fn the_instruction_fallbacks_ignore_paths_hidden_names_and_duplicates() {
        with_home(|home| {
            let top = home.join("proj");
            let sub = top.join("sub");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(top.join("OUTSIDE.md"), "x").unwrap();
            std::fs::write(sub.join(".hidden.md"), "x").unwrap();
            std::fs::write(sub.join("RULES.md"), "r").unwrap();
            let outside = top.join("OUTSIDE.md").to_string_lossy().into_owned();
            let bad = json!(["../OUTSIDE.md", "sub/RULES.md", outside, "..", ".", ".hidden.md", "a\\b.md", 3, ""]);
            save_setting("instruction_fallbacks", bad.clone()).unwrap();
            assert!(project_files(&sub).is_empty());
            let mut good = bad.as_array().unwrap().clone();
            good.extend([json!("RULES.md"), json!("RULES.md")]);
            save_setting("instruction_fallbacks", Value::Array(good)).unwrap();
            let found = project_files(&sub);
            assert_eq!(found.len(), 1);
            assert!(found[0].ends_with("sub/RULES.md"));
        });
    }
}
