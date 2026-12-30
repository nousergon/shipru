//! A run of one agent, in OpenTelemetry GenAI spans. Only masked OTLP JSON reaches the store.

use std::{
    collections::BTreeMap,
    io::{self, Seek, Write},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use agent_client_protocol::v1::schema::{ContentBlock, SessionUpdate};
use chrono::{DateTime, Utc};
use flate2::{Compression, write::GzEncoder};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use shipru_core::{ItemId, Trace, Work};
use tracing::warn;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum Store {
    Command(Vec<String>),
    S3(String),
}

impl Store {
    pub(crate) fn valid(&self) -> bool {
        match self {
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
        let aws;
        let (program, args, dest) = match self {
            Self::Command(args) => {
                let Some((program, args)) = args.split_first() else {
                    return Ok(false);
                };
                (program.as_str(), args, key.to_owned())
            }
            Self::S3(prefix) => {
                aws = ["s3".into(), "cp".into(), "-".into()];
                ("aws", &aws[..], format!("{}/{key}", prefix.trim_end_matches('/')))
            }
        };
        let mut child = Command::new(program)
            .args(args)
            .arg(dest)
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
    fields: Value,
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
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                if let ContentBlock::Text(text) = &chunk.content
                    && let Some(message) = turn.messages.last_mut()
                {
                    message.push_str(&text.text);
                }
            }
            SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_) => {
                let fields = json!(update);
                let Some(id) = fields["toolCallId"].as_str() else {
                    return;
                };
                let now = SystemTime::now();
                let tool = self.tools.entry(id.into()).or_insert_with(|| {
                    turn.messages.push(String::new());
                    Tool {
                        start: now,
                        end: now,
                        fields: json!({}),
                    }
                });
                tool.end = now;
                for key in ["title", "name", "rawInput", "rawOutput", "content", "status"] {
                    if let Some(value) = fields.get(key) {
                        tool.fields[key] = value.clone();
                    }
                }
            }
            _ => {}
        }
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
        let id = Sha256::digest(run)[..16]
            .iter()
            .fold(String::new(), |hex, byte| format!("{hex}{byte:02x}"));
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
        result: Result<&str, shipru_core::Fault>,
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
                let mut line = json!({
                    "traceId": self.id, "spanId": if root { self.root.clone() } else { span_id() },
                    "name": format!("{op} {}", redact(name)), "kind": if op == "chat" { 3 } else { 1 },
                    "startTimeUnixNano": nanos(start)?, "endTimeUnixNano": nanos(end)?,
                    "attributes": attrs, "status": { "code": code }
                });
                if !root {
                    line["parentSpanId"] = json!(self.root);
                }
                serde_json::to_writer(&mut gzip, &line)?;
                gzip.write_all(b"\n")
            };
            let (id, pull, head) = item;
            let model = attr("gen_ai.request.model", &redact(&work.agent.model));
            let mut attrs = vec![
                model.clone(),
                attr("gen_ai.agent.name", &redact(&work.agent.name)),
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
                    attrs.push(
                        json!({ "key": format!("gen_ai.usage.{key}"), "value": { "intValue": count.to_string() } }),
                    );
                }
            }
            if let Err(fault) = result {
                attrs.push(attr("error.type", &format!("{fault:?}")));
            }
            let status = if result.is_err() { 2 } else { 1 };
            span("invoke_agent", &work.agent.name, self.start, end, status, attrs)?;
            for (i, turn) in recording.turns.iter().enumerate() {
                let message = |role: &str, text: &str| json!({ "role": role, "parts": [{ "type": "text", "content": redact(text) }] });
                let input = json!([message("user", &turn.prompt)]);
                let output: Vec<_> = turn
                    .messages
                    .iter()
                    .filter(|s| !s.is_empty())
                    .map(|s| message("assistant", s))
                    .collect();
                let until = recording.turns.get(i + 1).map_or(end, |next| next.start);
                let attrs = vec![
                    model.clone(),
                    attr("gen_ai.input.messages", &input.to_string()),
                    attr("gen_ai.output.messages", &json!(output).to_string()),
                ];
                span("chat", &work.agent.model, turn.start, until, 0, attrs)?;
            }
            for (id, tool) in &recording.tools {
                let fields = &tool.fields;
                let name = fields["name"].as_str().or(fields["title"].as_str()).unwrap_or("tool");
                let mut attrs = vec![
                    attr("gen_ai.tool.name", &redact(name)),
                    attr("gen_ai.tool.call.id", &redact(id)),
                ];
                let result = "gen_ai.tool.call.result";
                let content = fields.get("rawOutput").map_or(result, |_| "shipru.tool.content");
                for (field, key) in [
                    ("rawInput", "gen_ai.tool.call.arguments"),
                    ("rawOutput", result),
                    ("content", content),
                    ("title", "shipru.tool.title"),
                ] {
                    if let Some(value) = fields.get(field) {
                        attrs.push(attr(key, &masked(value, &redact).to_string()));
                    }
                }
                let status = match fields["status"].as_str() {
                    Some("failed") => 2,
                    Some("completed") => 1,
                    _ => 0,
                };
                span("execute_tool", name, tool.start, tool.end, status, attrs)?;
            }
            store.put(&key, gzip.finish()?)
        };
        let saved = write().unwrap_or(false);
        if !saved {
            warn!(trace_id = self.id, "could not save the agent trace");
        }
        Trace {
            id: self.id.clone(),
            date,
            saved,
        }
    }
}

// Mask decoded strings, including object keys, before JSON escaping can hide a match.
fn masked(value: &Value, redact: &impl Fn(&str) -> String) -> Value {
    match value {
        Value::String(s) => Value::String(redact(s)),
        Value::Array(items) => Value::Array(items.iter().map(|v| masked(v, redact)).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (redact(k), masked(v, redact))).collect()),
        other => other.clone(),
    }
}
