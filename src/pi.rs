//! What only Pi needs. It runs any model behind a router, but it takes its
//! model from a file, and its adapter leaves out the tokens it used.

use std::{collections::BTreeMap, fs, path::Path, time::Duration};

use serde::Deserialize;
use serde_json::{Value, json};
use shipru_core::Tokens;

use crate::trace::{TRACEPARENT, TRACEPARENT_ENV};
use crate::workshop::FORGET;

const LOGS: &str = ".pi/agent/sessions";

/// US dollars for a million tokens.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cached: f64,
}

/// Pi compacts at contextWindow minus reserveTokens.
const RESERVE: u32 = 16384;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Router {
    pub url: String,
    pub key_env: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

impl Router {
    fn headers(&self) -> BTreeMap<String, String> {
        let mut headers = self.headers.clone();
        headers.retain(|name, _| !name.eq_ignore_ascii_case(TRACEPARENT));
        headers.insert(TRACEPARENT.into(), format!("${}", TRACEPARENT_ENV));
        headers
    }

    /// The name of the variable with its key, and the key.
    pub fn key(&self, env: &[(String, String)]) -> Option<(String, String)> {
        let found = |name: &String| env.iter().rev().find(|(variable, _)| variable == name).cloned();
        self.key_env.as_ref().and_then(found)
    }

    fn request(&self, env: &[(String, String)]) -> Option<ureq::RequestBuilder<ureq::typestate::WithoutBody>> {
        let variable = |name: &str| {
            env.iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        let mut request = crate::github::web(Duration::from_secs(10))
            .get(format!("{}/models", self.url.trim_end_matches('/')))
            .config()
            .max_redirects(0)
            .build();
        if self.key_env.is_some() {
            request = request.header("Authorization", format!("Bearer {}", self.key(env)?.1));
        }
        for (name, value) in &self.headers() {
            let value = match value.strip_prefix('$') {
                Some(name) => variable(name)?,
                None => value,
            };
            request = request.header(name.as_str(), value);
        }
        Some(request)
    }

    pub fn models(&self, env: &[(String, String)]) -> Option<Value> {
        let mut answer = self.request(env)?.call().ok()?;
        if answer.status() != 200 {
            return None;
        }
        answer.body_mut().read_json().ok()
    }
}

fn context_window(models: Option<Value>, model: &str) -> Option<u32> {
    let list = models?;
    let entry = list["data"].as_array()?.iter().find(|entry| entry["id"] == model)?;
    let compact_at = u32::try_from(entry["compact_at"].as_u64()?).ok().filter(|&n| n > 0)?;
    compact_at.checked_add(RESERVE)
}

/// Pi's own settings files, with the router as its only provider.
pub fn files(
    router: &Router,
    family: &str,
    model: &str,
    price: Option<Price>,
    models: Option<Value>,
) -> [(&'static str, String); 2] {
    // Pi's default output limit ends a session in the middle of a long thought.
    let mut entry = json!({ "id": model, "maxTokens": 65536 });
    if let Some(Price { input, output, cached }) = price {
        entry["cost"] = json!({ "input": input, "output": output, "cacheRead": cached, "cacheWrite": input });
    }
    let key = router.key_env.as_ref().map_or("none".into(), |name| format!("${name}"));
    // OpenAI refuses tools for its models that think, except in its newer interface.
    let api = if family == "openai" {
        "openai-responses"
    } else {
        entry["compat"] = json!({ "promptCacheKeyMode": "enabled" });
        "openai-completions"
    };
    // Six retries take two minutes, so a session outlives a restart of the router.
    let mut settings = json!({
        "defaultProvider": "router",
        "defaultModel": model,
        "retry": { "maxRetries": 6 },
        "shellCommandPrefix": format!(". ~/{FORGET}"),
    });
    if let Some(window) = context_window(models, model) {
        entry["contextWindow"] = json!(window);
        settings["compaction"] = json!({ "reserveTokens": RESERVE });
    } else {
        tracing::warn!("no compact_at from the router, keeping Pi's default");
    }
    let provider =
        json!({ "baseUrl": router.url, "api": api, "apiKey": key, "models": [entry], "headers": router.headers() });
    [
        (
            ".pi/agent/models.json",
            json!({ "providers": { "router": provider } }).to_string(),
        ),
        (".pi/agent/settings.json", settings.to_string()),
    ]
}

/// Adds up what every answer used, from the log Pi leaves in its home folder.
pub fn tokens(home: &Path) -> Option<Tokens> {
    let logs = fs::read_dir(home.join(LOGS)).ok()?.flatten();
    let files = logs
        .filter_map(|folder| fs::read_dir(folder.path()).ok())
        .flatten()
        .flatten();
    let texts = files.filter_map(|file| fs::read_to_string(file.path()).ok());
    texts.fold(None, |sum, text| add(sum, &text))
}

fn add(sum: Option<Tokens>, log: &str) -> Option<Tokens> {
    let used = log
        .lines()
        .filter_map(|line| serde_json::from_str::<Line>(line).ok()?.message?.usage);
    used.fold(sum, |sum, usage| {
        let sum = sum.unwrap_or_default();
        Some(Tokens {
            input: sum.input + usage.input + usage.cache_read + usage.cache_write,
            output: sum.output + usage.output,
            cached: sum.cached + usage.cache_read,
        })
    })
}

#[derive(Deserialize)]
struct Line {
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    usage: Option<Usage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn router() -> Router {
        Router {
            url: "http://router/v1".into(),
            key_env: Some("KEY".into()),
            headers: BTreeMap::new(),
        }
    }

    #[test]
    fn the_model_list_is_requested_without_the_sessions_key_or_headers() {
        let mut router = router();
        router.url.push('/');
        router.headers.insert("x-job".into(), "$SHIPRU_JOB".into());
        router.headers.insert("x-source".into(), "pi".into());
        let env = [
            ("KEY".into(), "test-key".into()),
            ("SHIPRU_JOB".into(), "writer".into()),
            (TRACEPARENT_ENV.into(), "parent".into()),
        ];
        let request = router.request(&env).unwrap();
        assert_eq!(request.uri_ref().unwrap().path(), "/v1/models");
        let headers = request.headers_ref().unwrap();
        assert_eq!(headers["authorization"], "Bearer test-key");
        assert_eq!(headers["x-job"], "writer");
        assert_eq!(headers["x-source"], "pi");
        assert_eq!(headers["traceparent"], "parent");
    }

    fn session(answer: Option<Value>) -> (Value, Value) {
        let [(_, models), (_, settings)] = files(&router(), "deepseek", "m", None, answer);
        let models: Value = serde_json::from_str(&models).unwrap();
        (
            models["providers"]["router"]["models"][0].clone(),
            serde_json::from_str(&settings).unwrap(),
        )
    }

    #[test]
    fn a_session_is_summarised_too_early_despite_the_routers_compact_at() {
        let (model, settings) = session(Some(
            json!({"data":[{"id":"other","compact_at":100000},{"id":"m","compact_at":200000}]}),
        ));
        assert_eq!(settings["compaction"]["reserveTokens"], 16384);
        assert_eq!(model["contextWindow"], 216384);
        assert_eq!(model["compat"]["promptCacheKeyMode"], "enabled");
    }

    #[test]
    fn a_router_without_compact_at_or_an_answer_keeps_a_session_from_starting() {
        for answer in [
            Some(json!({"data":[{"id":"m"}]})),
            Some(json!({"data":[{"id":"m","compact_at":u32::MAX}]})),
            None,
        ] {
            let (model, settings) = session(answer);
            assert_eq!(settings["defaultModel"], "m");
            assert!(model.get("contextWindow").is_none());
            assert!(settings.get("compaction").is_none());
        }
    }

    #[test]
    fn an_openai_model_is_called_where_it_takes_no_tools_or_another_where_it_has_no_interface() {
        for (family, api) in [("openai", "openai-responses"), ("deepseek", "openai-completions")] {
            let [(_, models), _] = files(&router(), family, "m", None, None);
            assert!(models.contains(&format!("\"api\":\"{api}\"")), "{models}");
            assert_eq!(models.contains("promptCacheKeyMode"), api == "openai-completions");
        }
    }

    #[test]
    fn env_shows_the_routers_key_to_the_model() {
        let [_, (_, settings)] = files(&router(), "openai", "m", None, None);
        assert!(settings.contains(r#""shellCommandPrefix":". ~/.forget""#), "{settings}");
    }

    #[test]
    fn the_router_cannot_tell_which_job_called_the_model() {
        let mut router = router();
        router.headers = BTreeMap::from([("x-job".into(), "$SHIPRU_JOB".into()), ("x-source".into(), "pi".into())]);
        let [(_, models), _] = files(&router, "openai", "m", None, None);
        let models: Value = serde_json::from_str(&models).unwrap();
        router.headers.insert("traceparent".into(), "$TRACEPARENT".into());
        assert_eq!(models["providers"]["router"]["headers"], json!(router.headers));
    }

    #[test]
    fn tokens_left_out_or_said_to_be_zero() {
        let log = r#"{"type":"session","id":"a"}
{"type":"message","message":{"role":"user","content":[]}}
{"type":"message","message":{"role":"assistant","usage":{"input":100,"output":5,"cacheRead":0,"cacheWrite":20,"totalTokens":125}}}
{"type":"message","message":{"role":"assistant","usage":{"input":10,"output":7,"cacheRead":120,"cacheWrite":0,"totalTokens":137}}}
"#;
        let tokens = Tokens {
            input: 250,
            output: 12,
            cached: 120,
        };
        assert_eq!(add(None, log), Some(tokens));
        assert_eq!(add(None, "{\"type\":\"session\"}\nnot json"), None);
    }
}
