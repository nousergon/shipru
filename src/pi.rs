//! What only Pi needs. It runs any model behind a router, but it takes its
//! model from a file, and its adapter leaves out the tokens it used.

use std::{collections::BTreeMap, fs, path::Path};

use serde::Deserialize;
use serde_json::json;
use shipru_core::Tokens;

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

/// Pi's own settings files, with the router as its only provider.
pub fn files(
    url: &str,
    key_variable: Option<&str>,
    headers: Option<&BTreeMap<String, String>>,
    family: &str,
    model: &str,
    price: Option<Price>,
) -> [(&'static str, String); 2] {
    // Pi's own default, 16384, ends a session in the middle of a long thought.
    let mut entry = json!({ "id": model, "maxTokens": 65536 });
    if let Some(Price { input, output, cached }) = price {
        entry["cost"] = json!({ "input": input, "output": output, "cacheRead": cached, "cacheWrite": input });
    }
    let key = key_variable.map_or("none".into(), |name| format!("${name}"));
    // OpenAI refuses tools for its models that think, except in its newer interface.
    let api = if family == "openai" {
        "openai-responses"
    } else {
        "openai-completions"
    };
    let mut provider = json!({ "baseUrl": url, "api": api, "apiKey": key, "models": [entry] });
    let mut headers = headers.cloned().unwrap_or_default();
    headers.retain(|name, _| !name.eq_ignore_ascii_case("traceparent"));
    headers.insert("traceparent".into(), "$TRACEPARENT".into());
    provider["headers"] = json!(headers);
    // Six retries take two minutes, so a session outlives a restart of the router.
    let settings = json!({
        "defaultProvider": "router",
        "defaultModel": model,
        "retry": { "maxRetries": 6 },
        "shellCommandPrefix": format!(". ~/{FORGET}"),
    });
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

    #[test]
    fn an_openai_model_is_called_where_it_takes_no_tools_or_another_where_it_has_no_interface() {
        for (family, api) in [("openai", "openai-responses"), ("deepseek", "openai-completions")] {
            let [(_, models), _] = files("http://router/v1", None, None, family, "m", None);
            assert!(models.contains(&format!("\"api\":\"{api}\"")), "{models}");
            assert!(models.contains("$TRACEPARENT"));
        }
    }

    #[test]
    fn env_shows_the_routers_key_to_the_model() {
        let [_, (_, settings)] = files("http://router/v1", Some("KEY"), None, "openai", "m", None);
        assert!(settings.contains(r#""shellCommandPrefix":". ~/.forget""#), "{settings}");
    }

    #[test]
    fn the_router_cannot_tell_which_job_called_the_model() {
        let headers = BTreeMap::from([("x-job".into(), "$SHIPRU_JOB".into()), ("x-source".into(), "pi".into())]);
        let [(_, models), _] = files("http://router/v1", None, Some(&headers), "openai", "m", None);
        let models: serde_json::Value = serde_json::from_str(&models).unwrap();
        let sent = &models["providers"]["router"]["headers"];
        for (key, value) in headers {
            assert_eq!(sent[key], value);
        }
        assert_eq!(sent["traceparent"], "$TRACEPARENT");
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
