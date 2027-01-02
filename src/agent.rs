//! One session with a coding agent, over the Agent Client Protocol. The same
//! code talks to every agent, so none is special here.

use std::{
    path::Path,
    process::Command,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use agent_client_protocol::{
    Agent, ByteStreams, Client, Error, ErrorCode, UntypedMessage, on_receive_notification, on_receive_request,
    schema::ProtocolVersion,
    v1::{
        ConnectionTo,
        schema::{
            ContentBlock, InitializeRequest, NewSessionRequest, PermissionOption, PermissionOptionKind, PromptRequest,
            RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse, SelectedPermissionOutcome,
            SessionConfigKind, SessionConfigOptionCategory, SessionNotification, SessionUpdate, SetSessionModeRequest,
            StopReason,
        },
    },
};
use serde::Deserialize;
use serde_json::Value;
use shipru_core::{Fault, Ours, Tokens};
use tokio::io::AsyncReadExt;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tracing::warn;

use crate::{
    engine::{Failure, Shutdown, Trouble},
    sandbox::{Sandbox, room_left},
};

/// How long each answer to a further question may take. The work is done by then, and is not lost if none comes.
const FURTHER: Duration = Duration::from_secs(5 * 60);
/// The protocol's own code for it.
const QUOTA_EXCEEDED: ErrorCode = ErrorCode::new(-32003);
/// Some agents report an empty balance by code alone.
const OUT_OF_CREDIT: ErrorCode = ErrorCode::new(-32004);

/// What to ask in the same session once the work is done, by the last message of the work and what the agent said to each
/// question since. `None` ends it.
pub type Further<'a> = dyn Fn(&str, &[String]) -> Option<String> + 'a;

/// How to start an agent and what to ask of it.
pub struct Ask<'a> {
    pub record: bool,
    pub command: &'a [String],
    /// The agent's own name for how freely it may act, if it has one.
    pub mode: Option<&'a str>,
    pub prompt: String,
    pub further: &'a Further<'a>,
    pub limit: Duration,
    /// How long it may take to answer at all.
    pub start: Duration,
    /// What it may cost, in millionths of a US dollar. It ends when the agent says that it has used this much, so what
    /// it asked its model for since then comes on top. Only the model's own side could refuse that.
    pub budget: Option<u64>,
    /// The disk that it writes to, and how many bytes have to stay free there.
    pub free: (&'a Path, u64),
    pub stop: &'a Shutdown,
}

/// What the agent said and used. Filled in as it comes, so a session that fails still counts.
#[derive(Debug, Default)]
pub struct Heard {
    pub(crate) recording: Option<crate::trace::Recording>,
    pub(crate) started: bool,
    /// A stop can cut off a further question after the work is done.
    pub(crate) interrupted: bool,
    /// Whether the session ended by itself, even if an earlier answer is usable.
    pub(crate) ended: bool,
    /// The agent's own name and version.
    pub program: Option<String>,
    pub model: Option<String>,
    /// A tool call clears the message, but the model has still answered.
    pub(crate) wrote: bool,
    /// The last message of its work.
    pub text: String,
    /// What it said to each further question.
    pub answers: Vec<String>,
    /// The work is done. Whatever ends the session after that takes nothing away from it.
    done: bool,
    pub tokens: Option<Tokens>,
    /// In millionths of a US dollar.
    pub cost: Option<u64>,
}

/// Runs one session to its end.
pub fn ask(sandbox: &Sandbox<'_>, ask: &Ask<'_>) -> (Heard, Result<(), Failure>) {
    let heard = Arc::new(Mutex::new(Heard {
        recording: ask.record.then(Default::default),
        ..Heard::default()
    }));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
    let result = runtime
        .map_err(|error| stopped(format!("no runtime: {error}")))
        .and_then(|runtime| runtime.block_on(watch(sandbox, ask, &heard)));
    let heard = std::mem::take(&mut *lock(&heard));
    let (heard, result) = heard.finish(result);
    if heard.started {
        ask.stop.ended(heard.interrupted);
    }
    (heard, result)
}

fn interrupted() -> Failure {
    Failure {
        fault: Fault::Ours(Ours::Interrupted),
        detail: "Shipru was stopped during the session".into(),
    }
}

/// Ends the session if it takes too long, has used its money, fills the disk or Shipru is stopping. Leaving here kills the agent.
async fn watch(sandbox: &Sandbox<'_>, ask: &Ask<'_>, heard: &Arc<Mutex<Heard>>) -> Result<(), Failure> {
    let stopping = async {
        loop {
            let left = ask.stop.remaining();
            if left.is_zero() {
                break;
            }
            tokio::time::sleep(left.min(Duration::from_millis(200))).await;
        }
    };
    let spent = async {
        let used_up = || {
            ask.budget
                .is_some_and(|budget| lock(heard).cost.is_some_and(|cost| cost >= budget))
        };
        while !used_up() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    let full = async {
        loop {
            if let Err(full) = room_left(ask.free.0, ask.free.1) {
                return full;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    tokio::select! {
        result = talk(sandbox, ask, heard) => result,
        () = tokio::time::sleep(ask.limit) => {
            // A full disk may have slowed it down, so that comes first.
            room_left(ask.free.0, ask.free.1)?;
            Err(Failure {
                fault: Fault::Ours(Ours::OutOfTime),
                detail: format!("the agent was still working after {} minutes", ask.limit.as_secs() / 60),
            })
        }
        () = spent => Err(Failure {
            fault: Fault::Ours(Ours::Spent),
            detail: "the session was ended because the agent has used what it may spend in a day".into(),
        }),
        full = full => Err(full.into()),
        () = stopping => Err(interrupted()),
    }
}

async fn talk(sandbox: &Sandbox<'_>, ask: &Ask<'_>, heard: &Arc<Mutex<Heard>>) -> Result<(), Failure> {
    let Some((program, args)) = ask.command.split_first() else {
        return Err(stopped("the agent has no command".into()));
    };
    let mut command = Command::new(program);
    command.args(args);
    // Preparing the room may have taken us past the request to stop.
    if ask.stop.stopping() {
        return Err(interrupted());
    }
    let mut child = sandbox.start(command)?;
    lock(heard).started = true;
    let (Some(input), Some(output), Some(mut errors)) = (child.take_stdin(), child.take_stdout(), child.take_stderr())
    else {
        return Err(stopped("the agent could not be reached".into()));
    };

    let listener = Arc::clone(heard);
    let mut mode_failure = None;
    let session = Client
        .v1()
        .on_receive_notification(
            async move |update: SessionNotification, _| {
                lock(&listener).note(update.update);
                Ok(())
            },
            on_receive_notification!(),
        )
        .on_receive_request(
            // The sandbox already allows all that the agent may do. What it has to ask for, it doesn't get.
            async move |asked: RequestPermissionRequest, responder, _| {
                let no = |option: &PermissionOption| option.kind == PermissionOptionKind::RejectOnce;
                // Without a plain no to choose, only ending its turn is left.
                let answer = asked
                    .options
                    .into_iter()
                    .find(no)
                    .map_or(RequestPermissionOutcome::Cancelled, |no| {
                        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(no.option_id))
                    });
                responder.respond(RequestPermissionResponse::new(answer))
            },
            on_receive_request!(),
        )
        .connect_with(
            ByteStreams::new(input.compat_write(), output.compat()),
            async |agent: ConnectionTo<Agent>| {
                let hello = agent
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task();
                let hello = tokio::time::timeout(ask.start, hello)
                    .await
                    .map_err(|_| Error::new(ErrorCode::INTERNAL_ERROR, "it did not answer"))??;
                lock(heard).program = hello.agent_info.map(|info| format!("{} {}", info.name, info.version));
                let session = agent
                    .send_request(NewSessionRequest::new(sandbox.code))
                    .block_task()
                    .await?;
                lock(heard).model = session.config_options.iter().flatten().find_map(|option| {
                    let (Some(SessionConfigOptionCategory::Model), SessionConfigKind::Select(choice)) =
                        (&option.category, &option.kind)
                    else {
                        return None;
                    };
                    let model = choice.current_value.0.trim();
                    (!model.is_empty()).then(|| model.to_owned())
                });
                let session = session.session_id;
                if let Some(mode) = ask.mode {
                    let mode = SetSessionModeRequest::new(session.clone(), mode.to_owned());
                    // The error and standard error may both repeat the rejected mode.
                    agent.send_request(mode).block_task().await.inspect_err(|error| {
                        mode_failure = Some(format!("session/set_mode failed with code {}", i32::from(error.code)));
                    })?;
                }
                // Agents report tokens in a field the protocol has not settled yet, so this one is read as plain JSON.
                let turn = async |prompt: String| {
                    if let Some(recording) = &mut lock(heard).recording {
                        recording.prompt(&prompt);
                    }
                    let prompt = PromptRequest::new(session.clone(), vec![ContentBlock::from(prompt)]);
                    let sent = agent.send_request(UntypedMessage::new("session/prompt", prompt)?);
                    let turn = serde_json::from_value::<Turn>(sent.block_task().await?);
                    let turn =
                        turn.map_err(|_| Error::new(ErrorCode::INTERNAL_ERROR, "it ended without saying how"))?;
                    let mut heard = lock(heard);
                    if let Some(used) = &turn.usage {
                        heard.tokens = Some(used.after(heard.tokens.unwrap_or_default()));
                    }
                    heard.done |= turn.stop_reason == StopReason::EndTurn;
                    Ok::<_, Error>(turn.stop_reason)
                };
                let ended = turn(ask.prompt.clone()).await?;
                while lock(heard).done {
                    let question = {
                        let heard = lock(heard);
                        (ask.further)(&heard.text, &heard.answers)
                    };
                    let Some(question) = question else { break };
                    lock(heard).answers.push(String::new());
                    if !matches!(tokio::time::timeout(FURTHER, turn(question)).await, Ok(Ok(_))) {
                        warn!(
                            agent = lock(heard).program,
                            "the agent gave no answer to a further question"
                        );
                        break;
                    }
                }
                Ok(ended)
            },
        );

    // The agent's own complaints are the best clue when it fails to start.
    let mut complaints = Vec::new();
    let listen = async {
        let mut buffer = [0; 4096];
        while let Ok(length @ 1..) = errors.read(&mut buffer).await {
            complaints.extend_from_slice(&buffer[..length]);
            let extra = complaints.len().saturating_sub(4096);
            complaints.drain(..extra);
        }
        std::future::pending::<()>().await;
    };
    let ended = tokio::select! {
        ended = session => ended,
        () = listen => return Err(stopped("the agent could not be reached".into())),
    };
    let ended = ended.map_err(|error| {
        let (what, refusal) = classify(&error, &lock(heard).text);
        // Even a short name in the data may repeat part of the job. Keep it out of the log.
        let program = lock(heard).program.clone();
        warn!(agent = program, code = i32::from(error.code), fault = ?what, "the agent failed");
        if let Some(detail) = mode_failure.or(refusal) {
            return Failure {
                fault: Fault::Ours(what),
                detail,
            };
        }
        let complaints = String::from_utf8_lossy(&complaints);
        Failure {
            fault: Fault::Ours(what),
            detail: format!(
                "the agent failed: {}{}\n{}",
                error.message,
                error.data.map(|data| format!(" {data}")).unwrap_or_default(),
                complaints.trim()
            ),
        }
    })?;

    match ended {
        StopReason::EndTurn => Ok(()),
        reason => {
            let why = match reason {
                StopReason::MaxTokens => "reached the longest answer it may give",
                StopReason::MaxTurnRequests => "reached its own limit of steps",
                StopReason::Refusal => "refused the task",
                StopReason::Cancelled => "was cancelled",
                _ => "gave up for a reason that Shipru doesn't know",
            };
            warn!(agent = lock(heard).program, why, ?reason, "the agent ended early");
            Err(stopped(format!("the agent {why}")))
        }
    }
}

fn classify(error: &Error, text: &str) -> (Ours, Option<String>) {
    let names = error.data.as_ref().map(named).unwrap_or_default();
    match error.code {
        ErrorCode::AUTH_REQUIRED => return (Ours::Credential, None),
        // A plan whose hours or week are used up starts again by itself.
        QUOTA_EXCEEDED => return (Ours::Spent, None),
        OUT_OF_CREDIT => return (Ours::Unpaid, Some(Ours::Unpaid.words().into())),
        _ if unpaid(&error.message, &names) => return (Ours::Unpaid, None),
        _ => {}
    }
    // A failed turn may leave the provider's error in the last message and only a generic error in ACP.
    if let Ok(reply) = serde_json::from_str::<Value>(text)
        && reply["type"] == "error"
        && reply["error"]["type"] == "invalid_request_error"
        && let Some(words) = reply["error"]["message"].as_str()
        && !words.trim().is_empty()
    {
        return (Ours::ContentRefused, Some(words.to_owned()));
    }
    if has_status(&error.message, &names, "400") {
        let words = error.data.as_ref().and_then(|data| {
            ["/response/message", "/error/message", "/message"]
                .into_iter()
                .filter_map(|path| data.pointer(path)?.as_str())
                .find(|words| !words.trim().is_empty())
        });
        let message = error.message.strip_prefix("Internal error: ").unwrap_or(&error.message);
        let reason = words.unwrap_or_else(|| message.strip_prefix("400: ").unwrap_or(message));
        return (Ours::ContentRefused, Some(reason.to_owned()));
    }
    (Ours::AgentStopped, None)
}

impl Heard {
    fn finish(mut self, result: Result<(), Failure>) -> (Self, Result<(), Failure>) {
        self.interrupted = result
            .as_ref()
            .is_err_and(|failure| failure.fault == Fault::Ours(Ours::Interrupted));
        self.ended = self.started && !result.as_ref().is_err_and(|failure| failure.fault.cut_short());
        let result = if self.done { Ok(()) } else { result };
        (self, result)
    }

    /// The one that it is saying now.
    fn message(&mut self) -> &mut String {
        self.answers.last_mut().unwrap_or(&mut self.text)
    }

    fn note(&mut self, update: SessionUpdate) {
        if let Some(recording) = &mut self.recording {
            recording.note(&update);
        }
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                if let ContentBlock::Text(text) = chunk.content {
                    self.wrote |= !text.text.trim().is_empty();
                    self.message().push_str(&text.text);
                }
            }
            // What comes after a tool call is a new message.
            SessionUpdate::ToolCall(_) => self.message().clear(),
            SessionUpdate::UsageUpdate(usage) => {
                let dollars = usage.cost.filter(|cost| cost.currency == "USD").map(|cost| cost.amount);
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked to fit")]
                if let Some(amount) = dollars.filter(|amount| (0.0..1e9).contains(amount)) {
                    self.cost = Some((amount * 1e6).round() as u64);
                }
            }
            _ => {}
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Turn {
    stop_reason: StopReason,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    total_tokens: u64,
    output_tokens: u64,
    cached_read_tokens: Option<u64>,
}

impl Usage {
    /// Agents differ on whether input includes what came from the cache. The total always does.
    fn after(&self, before: Tokens) -> Tokens {
        Tokens {
            input: before.input + self.total_tokens.saturating_sub(self.output_tokens),
            output: before.output + self.output_tokens,
            cached: before.cached + self.cached_read_tokens.unwrap_or(0),
        }
    }
}

/// When the code doesn't say whether the model wants money before it goes on, look for the HTTP status or the
/// provider's words. Only their letters count: one writes `usageLimitExceeded`, another `usage_limit_exceeded`
/// or "usage limit exceeded".
fn unpaid(message: &str, names: &[String]) -> bool {
    const SIGNS: [&str; 10] = [
        "insufficientbalance",
        "insufficientcredit",
        "insufficientquota",
        "exceededyourcurrentquota",
        "creditbalance",
        "availablecredits",
        "outofcredit",
        "paymentrequired",
        "usagelimit",
        "spendlimit",
    ];
    let said = format!("{message} {}", names.join(" ")).to_lowercase();
    let letters: String = said.chars().filter(char::is_ascii_alphabetic).collect();
    has_status(message, names, "402") || SIGNS.iter().any(|sign| letters.contains(sign))
}

fn has_status(message: &str, names: &[String], status: &str) -> bool {
    message
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word == status)
        || names.iter().any(|name| name == status)
}

/// The names and numbers in what came with an error, such as `usageLimitExceeded` or an HTTP status.
fn named(data: &Value) -> Vec<String> {
    let name = |text: &str| {
        let plain = text.len() <= 40 && text.chars().all(|c| c.is_ascii_alphabetic() || c == '_');
        plain.then(|| text.to_owned())
    };
    match data {
        Value::String(text) => name(text).into_iter().collect(),
        Value::Number(number) => vec![number.to_string()],
        Value::Array(all) => all.iter().flat_map(named).collect(),
        Value::Object(all) => all
            .iter()
            .flat_map(|(key, value)| name(key).into_iter().chain(named(value)))
            .collect(),
        Value::Null | Value::Bool(_) => Vec::new(),
    }
}

fn stopped(detail: String) -> Failure {
    Trouble {
        what: Ours::AgentStopped,
        detail,
    }
    .into()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Error, Heard, Ours, classify, interrupted, named, unpaid};

    #[test]
    fn a_tool_call_erases_the_only_sign_of_an_answer() {
        let mut heard = Heard::default();
        for update in [
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"looking"}}),
            json!({"sessionUpdate":"tool_call","toolCallId":"one","title":"read"}),
        ] {
            heard.note(serde_json::from_value(update).unwrap());
        }
        assert!(heard.text.is_empty());
        assert!(heard.wrote);
    }

    #[test]
    fn shutdown_during_a_further_question_loses_the_work_or_hides_the_cutoff() {
        let heard = Heard {
            started: true,
            done: true,
            ..Heard::default()
        };
        let (heard, result) = heard.finish(Err(interrupted()));
        assert!(result.is_ok());
        assert!(heard.interrupted);
    }

    #[test]
    fn a_timeout_during_a_further_question_counts_as_a_finished_session() {
        let heard = Heard {
            started: true,
            done: true,
            ..Heard::default()
        };
        let (heard, result) = heard.finish(Err(super::Failure {
            fault: super::Fault::Ours(super::Ours::OutOfTime),
            detail: String::new(),
        }));
        assert!(result.is_ok());
        assert!(!heard.ended);
    }

    #[test]
    fn a_credit_error_without_payment_words_looks_like_a_broken_agent() {
        let error = Error::new(-32004, "Request failed");
        assert_eq!(classify(&error, ""), (Ours::Unpaid, Some(Ours::Unpaid.words().into())));
    }

    #[test]
    fn a_used_up_credit_is_taken_for_an_agent_that_broke() {
        for (said, empty) in [
            (
                "Internal error: 400: Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits.",
                true,
            ),
            (
                r#"Internal error: router API error (429): {"message":"You exceeded your current quota, please check your plan and billing details.","type":"insufficient_quota","param":null,"code":"insufficient_quota"}"#,
                true,
            ),
            // OpenAI says it inside an answer with status 200, and Pi passes on the sentence alone.
            (
                "Internal error: You exceeded your current quota, please check your plan and billing details.",
                true,
            ),
            ("Internal error: 402: Insufficient Balance", true),
            (
                "Internal error: 402: The agent could not complete the request. No error details were provided.",
                true,
            ),
            ("429 credit_balance_exhausted", true),
            ("spend_limit_exceeded", true),
            ("spendLimitExceeded", true),
            ("You have used all available credits.", true),
            ("429 rate_limit_exceeded: try again in 20 s", false),
        ] {
            assert_eq!(unpaid(said, &[]), empty, "{said}");
        }
    }

    #[test]
    fn a_log_that_hides_why_an_agent_failed_or_shows_a_key() {
        let data = json!({
            "message": "Your key sk-1234 is out of credit",
            "codexErrorInfo": { "responseStreamDisconnected": { "httpStatusCode": 429 } },
            "key": "sk-1234",
        });
        let mut said = named(&data);
        said.sort();
        assert_eq!(
            said,
            [
                "429",
                "codexErrorInfo",
                "httpStatusCode",
                "key",
                "message",
                "responseStreamDisconnected"
            ]
        );
    }
}
