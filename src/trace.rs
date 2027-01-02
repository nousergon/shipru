//! One agent run as OpenTelemetry GenAI spans in OTLP JSON Lines, linked by W3C Trace Context.
pub(crate) const TRACEPARENT: &str = "traceparent";
pub(crate) const TRACEPARENT_ENV: &str = "TRACEPARENT";

use std::{
    collections::BTreeMap,
    io::{self, Seek, Write},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use agent_client_protocol::v1::schema::{ContentBlock, SessionUpdate, ToolCall, ToolCallStatus, ToolCallUpdate};
use chrono::{DateTime, Utc};
use flate2::{Compression, write::GzEncoder};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use shipru_core::{Fault, ItemId, Ours, Trace, Work};
use tracing::warn;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum Store {
    Command(Vec<String>),
    S3(String),
    Invalid(serde::de::IgnoredAny),
}

impl Store {
    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Invalid(_) => false,
            Self::Command(args) => args.first().is_some_and(|name| !name.trim().is_empty()),
            Self::S3(prefix) => url::Url::parse(prefix).is_ok_and(|url| {
                prefix.starts_with("s3://")
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.port().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            }),
        }
    }

    fn put(&self, key: &str, mut file: std::fs::File) -> io::Result<bool> {
        let length = file.metadata()?.len();
        file.rewind()?;
        let (args, destination) = match self {
            Self::Invalid(_) => return Err(io::ErrorKind::InvalidInput.into()),
            Self::Command(args) => (args.clone(), key.to_owned()),
            Self::S3(prefix) => (
                vec!["aws".into(), "s3".into(), "cp".into(), "-".into()],
                format!("{}/{key}", prefix.trim_end_matches('/')),
            ),
        };
        let (program, args) = args.split_first().ok_or(io::ErrorKind::InvalidInput)?;
        let mut child = Command::new(program)
            .args(args)
            .arg(destination)
            .stdin(file.try_clone()?)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(30) {
            if let Some(status) = child.try_wait()? {
                // A command that exits successfully without reading its input saved nothing.
                return Ok(status.success() && file.stream_position()? == length);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        Ok(false)
    }
}

pub(crate) struct Context {
    id: String,
    root: String,
    start: SystemTime,
}

fn span_id() -> String {
    Uuid::new_v4().simple().to_string()[..16].to_owned()
}

fn nanos(time: SystemTime) -> io::Result<String> {
    let elapsed = time.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
    Ok(u64::try_from(elapsed.as_nanos()).map_err(io::Error::other)?.to_string())
}

#[derive(Debug, Default)]
pub(crate) struct Recording {
    turns: Vec<Turn>,
    tools: BTreeMap<String, Tool>,
    agent_actions: usize,
}

#[derive(Debug)]
struct Turn {
    start: SystemTime,
    prompt: String,
    messages: Vec<String>,
}

#[derive(Debug)]
struct Tool {
    start: SystemTime,
    end: SystemTime,
    call: ToolCall,
    actions_at_result: usize,
}

impl Recording {
    pub fn prompt(&mut self, prompt: &str) {
        self.turns.push(Turn {
            start: SystemTime::now(),
            prompt: prompt.into(),
            messages: vec![String::new()],
        });
    }

    pub fn note(&mut self, update: &SessionUpdate) {
        let Some(turn) = self.turns.last_mut() else { return };
        let new_call = matches!(update, SessionUpdate::ToolCall(_));
        let update: ToolCallUpdate = match update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                if let ContentBlock::Text(text) = &chunk.content
                    && let Some(message) = turn.messages.last_mut()
                {
                    if !text.text.trim().is_empty() {
                        self.agent_actions += 1;
                    }
                    message.push_str(&text.text);
                }
                return;
            }
            SessionUpdate::ToolCall(call) => call.clone().into(),
            SessionUpdate::ToolCallUpdate(update) => update.clone(),
            _ => return,
        };
        let now = SystemTime::now();
        let tool = self.tools.entry(update.tool_call_id.to_string()).or_insert_with(|| {
            if new_call {
                self.agent_actions += 1;
            }
            turn.messages.push(String::new());
            Tool {
                actions_at_result: self.agent_actions,
                start: now,
                end: now,
                call: ToolCall::new(update.tool_call_id, "tool"),
            }
        });
        // Only a later agent message or new call shows that the router saw this result.
        if update.fields.raw_output.is_some() || update.fields.content.is_some() {
            tool.actions_at_result = self.agent_actions;
        }
        tool.end = now;
        tool.call.update(update.fields);
    }
}

fn attr(key: &str, value: &str) -> Value {
    json!({ "key": key, "value": { "stringValue": value } })
}

impl Context {
    pub fn new() -> Self {
        // One Shipru process runs many agents, often at the same time.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let run = format!("{}:{}", *crate::log::RUN, NEXT.fetch_add(1, Ordering::Relaxed));
        let id: String = Sha256::digest(run)[..16].iter().map(|b| format!("{b:02x}")).collect();
        Self {
            id,
            root: span_id(),
            start: SystemTime::now(),
        }
    }

    pub fn parent(&self) -> String {
        format!("00-{}-{}-01", self.id, self.root)
    }

    pub fn save(
        &self,
        store: &Store,
        recording: &Recording,
        work: &Work,
        item: (&ItemId, Option<u64>, &str),
        result: Result<&str, Fault>,
        redact: impl Fn(&str) -> String,
    ) -> Trace {
        let date = DateTime::<Utc>::from(self.start).format("%Y-%m-%d").to_string();
        let key = format!("date={date}/{}.jsonl.gz", self.id);
        let end = SystemTime::now();
        let write = || -> io::Result<bool> {
            let mut gzip = GzEncoder::new(tempfile::tempfile()?, Compression::fast());
            let mut span = |op: &str, name: &str, start, end, code: u8, mut attrs: Vec<Value>| {
                if end < start {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let root = op == "invoke_agent";
                attrs.push(attr("gen_ai.operation.name", op));
                let mut span = json!({
                    "traceId": self.id, "spanId": if root { self.root.clone() } else { span_id() },
                    "name": format!("{op} {name}"), "kind": if op == "chat" { 3 } else { 1 },
                    "startTimeUnixNano": nanos(start)?, "endTimeUnixNano": nanos(end)?,
                    "attributes": attrs, "status": { "code": code }
                });
                if !root {
                    span["parentSpanId"] = json!(self.root);
                }
                let line = json!({ "resourceSpans": [{
                    "resource": { "attributes": [attr("service.name", "shipru")] },
                    "scopeSpans": [{ "spans": [span] }]
                }] });
                serde_json::to_writer(&mut gzip, &line)?;
                gzip.write_all(b"\n")
            };
            let (id, pull, head) = item;
            let agent = redact(&work.agent.name);
            let model_name = redact(&work.agent.model);
            let model = attr("gen_ai.request.model", &model_name);
            let mut attrs = vec![
                model.clone(),
                attr("gen_ai.agent.name", &agent),
                attr("shipru.item", &redact(&id.to_string())),
                attr("vcs.ref.head.revision", &redact(head)),
                attr("shipru.result", result.unwrap_or("failed")),
                attr("shipru.role", json!(work.role).as_str().unwrap_or("unknown")),
                attr("shipru.run.id", &crate::log::RUN.to_string()),
            ];
            if let Some(number) = pull {
                attrs.push(attr("vcs.change.id", &number.to_string()));
            }
            if let Some(tokens) = work.tokens {
                for (key, count) in [
                    ("input_tokens", tokens.input),
                    ("output_tokens", tokens.output),
                    ("cache_read.input_tokens", tokens.cached),
                ] {
                    let value = json!({ "intValue": count.to_string() });
                    attrs.push(json!({ "key": format!("gen_ai.usage.{key}"), "value": value }));
                }
            }
            let refused = result == Err(Fault::Ours(Ours::ContentRefused));
            if refused {
                attrs.push(json!({ "key": "shipru.text_left_out", "value": { "boolValue": true } }));
            }
            if let Err(fault) = result {
                attrs.push(attr("error.type", &format!("{fault:?}")));
            }
            let status = if result.is_err() { 2 } else { 1 };
            span("invoke_agent", &agent, self.start, end, status, attrs)?;
            let mask = |text: &str| mask_runs(&redact(text));
            for (i, turn) in recording.turns.iter().enumerate() {
                let mut attrs = vec![model.clone()];
                if !refused {
                    let message = |role: &str, text: &str| json!({ "role": role, "parts": [{ "type": "text", "content": mask(text) }] });
                    let input = json!([message("user", &turn.prompt)]);
                    let messages = turn.messages.iter().filter(|s| !s.is_empty());
                    let output: Vec<_> = messages.map(|s| message("assistant", s)).collect();
                    attrs.push(attr("gen_ai.input.messages", &input.to_string()));
                    attrs.push(attr("gen_ai.output.messages", &json!(output).to_string()));
                }
                let until = recording.turns.get(i + 1).map_or(end, |next| next.start);
                span("chat", &model_name, turn.start, until, 0, attrs)?;
            }
            for (id, tool) in &recording.tools {
                let call = &tool.call;
                let fallback = if refused { "tool" } else { &call.title };
                let name = mask(call.name.as_deref().unwrap_or(fallback));
                let mut attrs = vec![attr("gen_ai.tool.name", &name), attr("gen_ai.tool.call.id", &mask(id))];
                if !refused {
                    attrs.push(attr("shipru.tool.title", &mask(&call.title)));
                    let mut add = |key, value: &Value| attrs.push(attr(key, &masked(value, &redact).to_string()));
                    if let Some(input) = &call.raw_input {
                        add("gen_ai.tool.call.arguments", input);
                    }
                    if tool.actions_at_result < recording.agent_actions {
                        let result = "gen_ai.tool.call.result";
                        let content = call.raw_output.as_ref().map_or(result, |_| "shipru.tool.content");
                        if let Some(output) = &call.raw_output {
                            add(result, output);
                        }
                        if !call.content.is_empty() {
                            add(content, &json!(call.content));
                        }
                    }
                }
                let status = match call.status {
                    ToolCallStatus::Failed => 2,
                    ToolCallStatus::Completed => 1,
                    _ => 0,
                };
                span("execute_tool", &name, tool.start, tool.end, status, attrs)?;
            }
            store.put(&key, gzip.finish()?)
        };
        let saved = write().unwrap_or(false);
        if !saved {
            warn!(trace_id = self.id, saved, "could not save the agent trace");
        }
        let id = self.id.clone();
        Trace { id, date, saved }
    }
}

fn mask_runs(text: &str) -> String {
    let separator = |c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '+' | '=');
    let mut out = String::with_capacity(text.len());
    for part in text.split_inclusive(separator) {
        let run = part.trim_end_matches(separator);
        if run.len() >= 20 && run.bytes().any(|b| b.is_ascii_digit()) {
            out.push_str(&run[..6]);
            out.push_str("***");
            out.push_str(&part[run.len()..]);
        } else {
            out.push_str(part);
        }
    }
    out
}

// Mask decoded strings, including object keys, before JSON escaping can hide a match.
fn masked(value: &Value, redact: &impl Fn(&str) -> String) -> Value {
    match value {
        Value::String(s) => Value::String(mask_runs(&redact(s))),
        Value::Array(items) => Value::Array(items.iter().map(|v| masked(v, redact)).collect()),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            let mut next = 2usize;
            for (key, value) in map {
                let mut name = mask_runs(&redact(key));
                // Keep both values when prefixes coincide, reserving original keys even if visited later.
                if name != *key {
                    let base = name.len();
                    while map.contains_key(&name) || out.contains_key(&name) {
                        name.truncate(base);
                        name.push_str(&format!(" #{next}"));
                        next += 1;
                    }
                }
                out.insert(name, masked(value, redact));
            }
            Value::Object(out)
        }
        Value::Number(n) if redact(&n.to_string()) != n.to_string() => json!("***"),
        other => other.clone(),
    }
}

#[test]
fn matching_prefixes_overwrite_tool_results() {
    let input = json!({"abcdef-1234567890123": 1, "abcdef-1234567890124": 2, "abcdef***": 3});
    let result = masked(&input, &str::to_owned);
    assert_eq!(result, json!({"abcdef*** #2": 1, "abcdef*** #3": 2, "abcdef***": 3}));
    assert_eq!(masked(&result, &str::to_owned), result);
}

#[test]
fn masking_loses_separators_or_shortens_a_long_name() {
    let text = "0123456789abcdef0123456789abcdef01234567/abcdefghijklmnopqrst.1234567890123456789éab_+cd=ef-ghijklmn09";
    let masked = mask_runs(text);
    assert_eq!(masked, "012345***/abcdefghijklmnopqrst.1234567890123456789éab_+cd***");
    assert_eq!(mask_runs(&masked), masked);
}
