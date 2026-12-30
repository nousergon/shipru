//! What Claude Code and Codex need to ask their models through the router. Each speaks a protocol of its own, so a
//! router serves it under a path of its own.

use serde_json::json;

/// How the router knows who asks: the header's name, the variable that holds the key, and the key.
pub struct Key<'a> {
    pub header: &'a str,
    pub variable: &'a str,
    pub value: &'a str,
}

/// The variables for this program, or none if it is another one.
pub fn variables(runs: &str, address: &str, key: Option<&Key>) -> Vec<(String, String)> {
    let mut variables = vec![];
    match runs {
        "claude" => {
            variables.push(("ANTHROPIC_BASE_URL", address.to_owned()));
            variables.extend(key.map(|key| ("ANTHROPIC_CUSTOM_HEADERS", format!("{}: {}", key.header, key.value))));
        }
        "codex" => {
            let mut provider = json!({
                "name": "router", "base_url": address, "wire_api": "responses", "requires_openai_auth": true,
            });
            // Codex runs no command with a variable whose name says key, secret or token. Nor with this one.
            let mut kept = json!({ "ignore_default_excludes": false });
            if let Some(key) = key {
                provider["env_http_headers"] = json!({ key.header: key.variable });
                kept["exclude"] = json!([key.variable]);
            }
            let settings = json!({
                "model_provider": "router",
                "model_providers": { "router": provider },
                // They ask other addresses than the router's.
                "features": { "apps": false, "plugins": false },
                "analytics": { "enabled": false },
                "shell_environment_policy": kept,
            });
            variables.push(("CODEX_CONFIG", settings.to_string()));
        }
        _ => return vec![],
    }
    // The key on its own too: Codex reads it there, and Shipru takes each value out of what an agent says.
    variables.extend(key.map(|key| (key.variable, key.value.to_owned())));
    variables
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}
