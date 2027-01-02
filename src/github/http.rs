use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shipru_core::Ours;
use tempfile::NamedTempFile;
use ureq::{
    Agent, Body, RequestBuilder,
    http::{HeaderMap, Response},
};

use crate::engine::Trouble;

const LIMIT_FILE: &str = "github-limit.json";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GithubLimit {
    limit: u32,
    remaining: u32,
    resets_at: u64,
    read_at: u64,
}

fn millis(now: SystemTime) -> Option<u64> {
    now.duration_since(UNIX_EPOCH).ok()?.as_millis().try_into().ok()
}

impl GithubLimit {
    fn valid(self) -> bool {
        self.limit > 0 && self.remaining <= self.limit && self.read_at > 0 && self.read_at < self.resets_at
    }

    fn load(folder: &Path) -> Option<Self> {
        let path = folder.join(LIMIT_FILE);
        let info = path.metadata().ok()?;
        if !info.is_file() || info.len() > 4096 {
            return None;
        }
        let text = fs::read_to_string(path).ok()?;
        // Serde also accepts a positional array for a struct.
        if !text.trim_start().starts_with('{') {
            return None;
        }
        let saved: Self = serde_json::from_str(&text).ok()?;
        (saved.valid() && saved.read_at <= millis(SystemTime::now())?).then_some(saved)
    }

    pub fn read(folder: &Path) -> Option<Self> {
        let saved = Self::load(folder)?;
        (millis(SystemTime::now())? < saved.resets_at).then_some(saved)
    }

    fn from_headers(headers: &HeaderMap, read_at: u64) -> Option<Self> {
        let header = |name: &str| {
            let mut values = headers.get_all(name).iter();
            let value = values.next()?.to_str().ok()?;
            values.next().is_none().then_some(value)
        };
        if header("x-ratelimit-resource")? != "core" {
            return None;
        }
        let number = |name| {
            let value = header(name)?;
            value.bytes().all(|b| b.is_ascii_digit()).then_some(())?;
            value.parse::<u64>().ok()
        };
        let limit = Self {
            limit: number("x-ratelimit-limit")?.try_into().ok()?,
            remaining: number("x-ratelimit-remaining")?.try_into().ok()?,
            resets_at: number("x-ratelimit-reset")?.checked_mul(1000)?,
            read_at,
        };
        limit.valid().then_some(limit)
    }

    fn tighter(self, other: Self) -> bool {
        let left = u64::from(self.remaining) * u64::from(other.limit);
        let right = u64::from(other.remaining) * u64::from(self.limit);
        left < right || (left == right && self.read_at >= other.read_at)
    }
}

struct Limits {
    folder: PathBuf,
    windows: Vec<GithubLimit>,
    saved: Option<GithubLimit>,
    written: Option<SystemTime>,
}

impl Limits {
    fn new(folder: &Path) -> Self {
        let saved = GithubLimit::load(folder);
        // The reading may predate the write. Honour the minute even across a restart.
        let written = saved.and_then(|_| folder.join(LIMIT_FILE).metadata().ok()?.modified().ok());
        Self {
            folder: folder.to_owned(),
            windows: saved.into_iter().collect(),
            saved,
            written: written.filter(|at| *at <= SystemTime::now()),
        }
    }

    fn record(&mut self, headers: &HeaderMap, now: SystemTime) -> Option<()> {
        let latest = GithubLimit::from_headers(headers, millis(now)?)?;
        // A tighter reading can arrive between writes. Keep it until its own reset,
        // which need not be when another installation resets.
        self.windows.retain(|old| old.resets_at > latest.read_at);
        match self.windows.iter_mut().find(|old| old.resets_at == latest.resets_at) {
            Some(old) if latest.tighter(*old) => *old = latest,
            Some(_) => (),
            None => self.windows.push(latest),
        }
        if self
            .written
            .is_some_and(|at| now.duration_since(at).unwrap_or_default() < Duration::from_secs(60))
        {
            return None;
        }
        let lowest = self
            .windows
            .iter()
            .copied()
            .reduce(|a, b| if a.tighter(b) { a } else { b })?;
        if self.saved == Some(lowest) {
            return None;
        }
        let mut file = NamedTempFile::new_in(&self.folder).ok()?;
        serde_json::to_writer(&mut file, &lowest).ok()?;
        file.persist(self.folder.join(LIMIT_FILE)).ok()?;
        self.written = Some(now);
        self.saved = Some(lowest);
        Some(())
    }
}

/// Speaks to the web, trusting whom this machine trusts.
pub(crate) fn web(limit: Duration) -> Agent {
    let roots = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier);
    let config = Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(limit))
        .user_agent("shipru")
        .tls_config(roots.build());
    config.build().into()
}

/// Asks GitHub or Linear, and sorts what goes wrong by what helps against it.
pub(super) struct Http {
    who: &'static str,
    api: String,
    agent: Agent,
    limits: Option<Mutex<Limits>>,
}

impl Http {
    pub(super) fn new(who: &'static str, api: &str) -> Self {
        Self {
            who,
            api: api.trim_end_matches('/').to_owned(),
            limits: None,
            agent: web(Duration::from_secs(60)),
        }
    }

    pub(super) fn record_limits(&mut self, folder: &Path) {
        self.limits = Some(Mutex::new(Limits::new(folder)));
    }

    fn observe(&self, answer: &Response<Body>) {
        if let Some(limits) = &self.limits
            && let Ok(mut limits) = limits.lock()
        {
            limits.record(answer.headers(), SystemTime::now());
        }
    }

    pub(super) fn get(&self, token: &str, path: &str) -> Result<Value, Trouble> {
        let request = self.agent.get(format!("{}{path}", self.api));
        self.read(path, signed(request, token).call())
    }

    pub(super) fn text(&self, token: &str, path: &str) -> Result<String, Trouble> {
        let request = self.agent.get(format!("{}{path}", self.api));
        let answer = signed(request, token).call();
        let mut answer = self.answered(path, answer)?;
        answer
            .body_mut()
            .read_to_string()
            .map_err(|error| self.unreachable(&error))
    }

    pub(super) fn post(&self, token: &str, path: &str, body: &Value) -> Result<Value, Trouble> {
        let request = self.agent.post(format!("{}{path}", self.api));
        self.read(path, signed(request, token).send_json(body))
    }

    pub(super) fn put(&self, token: &str, path: &str, body: &Value) -> Result<Value, Trouble> {
        let request = self.agent.put(format!("{}{path}", self.api));
        self.read(path, signed(request, token).send_json(body))
    }

    /// False if already absent.
    pub(super) fn delete(&self, token: &str, path: &str) -> Result<bool, Trouble> {
        let request = self.agent.delete(format!("{}{path}", self.api));
        let answer = signed(request, token).call();
        if let Ok(response) = &answer
            && response.status() == 404
        {
            self.observe(response);
            return Ok(false);
        }
        self.answered(path, answer).map(|_| true)
    }

    pub(super) fn graphql(&self, token: &str, query: &str, variables: &Value) -> Result<Value, Trouble> {
        self.graphql_with(token, query, variables, true)
    }

    pub(super) fn graphql_with(
        &self,
        token: &str,
        query: &str,
        variables: &Value,
        allow_missing: bool,
    ) -> Result<Value, Trouble> {
        let mut answer = self.post(token, "/graphql", &json!({ "query": query, "variables": variables }))?;
        if !allow_missing {
            return complete_graphql(answer);
        }
        // It answers part of a question and lists what it couldn't. A missing issue is one of those.
        let errors = answer["errors"].as_array().map(Vec::as_slice).unwrap_or_default();
        let real = errors.iter().find(|error| {
            let deep = error["path"].as_array().is_some_and(|path| path.len() > 1);
            error["type"] != "NOT_FOUND" || !deep
        });
        if let Some(error) = real {
            let what = match error["type"].as_str() {
                Some("RATE_LIMITED" | "RATE_LIMIT") => Ours::Unreachable,
                _ => Ours::Refused,
            };
            return Err(trouble(what, format!("{} said: {}", self.who, error["message"])));
        }
        Ok(answer["data"].take())
    }
    fn read(&self, path: &str, answer: Result<Response<Body>, ureq::Error>) -> Result<Value, Trouble> {
        let mut answer = self.answered(path, answer)?;
        answer.body_mut().read_json().map_err(|error| self.unreachable(&error))
    }

    fn answered(&self, path: &str, answer: Result<Response<Body>, ureq::Error>) -> Result<Response<Body>, Trouble> {
        let mut answer = answer.map_err(|error| self.unreachable(&error))?;
        self.observe(&answer);
        let status = answer.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(answer);
        }
        let headers = answer.headers();
        let spent =
            headers.contains_key("retry-after") || headers.get("x-ratelimit-remaining").is_some_and(|left| left == "0");
        let what = match status {
            401 => Ours::Credential,
            403 | 429 if spent => Ours::Unreachable,
            403 => Ours::Credential,
            500.. => Ours::Unreachable,
            _ => Ours::Refused,
        };
        let said: Value = answer.body_mut().read_json().unwrap_or_default();
        // GitHub and Linear put it in different places.
        let said = said.pointer("/errors/0/message").unwrap_or(&said["message"]);
        let path = path.split('?').next().unwrap_or_default();
        let who = self.who;
        Err(trouble(what, format!("{who} answered {status} for {path}: {said}")))
    }

    fn unreachable(&self, error: &ureq::Error) -> Trouble {
        trouble(Ours::Unreachable, format!("{} did not answer: {error}", self.who))
    }
}

// A search needs a complete answer, even when the missing object is a deleted issue.
fn complete_graphql(mut answer: Value) -> Result<Value, Trouble> {
    let incomplete = || trouble(Ours::Unreachable, "Incomplete GraphQL response".into());
    if let Some(errors) = answer.get("errors")
        && !errors.as_array().is_some_and(Vec::is_empty)
    {
        return Err(incomplete());
    }
    answer
        .get_mut("data")
        .filter(|data| data.is_object())
        .map(Value::take)
        .ok_or_else(incomplete)
}

/// Without a token it asks as anybody.
fn signed<B>(request: RequestBuilder<B>, token: &str) -> RequestBuilder<B> {
    if token.is_empty() {
        request
    } else if token.starts_with("lin_api_") {
        // Linear wants its keys bare, and only what an app got for a person with this word.
        request.header("Authorization", token)
    } else {
        request.header("Authorization", format!("Bearer {token}"))
    }
}

pub(super) fn trouble(what: Ours, detail: String) -> Trouble {
    Trouble { what, detail }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_malformed_graphql_answer_panics_during_a_bug_lookup() {
        for answer in [
            json!([]),
            json!("invalid"),
            json!({"data": null}),
            json!({"data": {}, "errors": {}}),
        ] {
            assert!(complete_graphql(answer).is_err());
        }
        let data = json!({"repository": {"object": null}});
        assert_eq!(complete_graphql(json!({"data": data})).unwrap(), data);
    }

    fn answer(resource: &str, limit: u32, remaining: u32, reset: u64) -> Response<Body> {
        Response::builder()
            .status(if remaining == 0 { 403 } else { 200 })
            .header("X-RateLimit-Resource", resource)
            .header("X-RateLimit-Limit", limit)
            .header("X-RateLimit-Remaining", remaining)
            .header("X-RateLimit-Reset", reset)
            .body(Body::builder().data("{}"))
            .unwrap()
    }

    #[test]
    fn a_burst_of_answers_replaces_the_limit_more_than_once() {
        use std::os::unix::fs::MetadataExt;

        let folder = tempfile::tempdir().unwrap();
        let mut http = Http::new("GitHub", "");
        http.record_limits(folder.path());
        let start = millis(SystemTime::now()).unwrap();
        let reset = start / 1000 + 3600;
        http.answered("/", Ok(answer("core", 5000, 4999, reset))).unwrap();
        let path = folder.path().join(LIMIT_FILE);
        let first = fs::File::open(&path).unwrap();
        let saved = GithubLimit::read(folder.path()).unwrap();
        assert!((start..=millis(SystemTime::now()).unwrap()).contains(&saved.read_at));
        assert_eq!(
            (saved.limit, saved.remaining, saved.resets_at),
            (5000, 4999, reset * 1000)
        );
        for remaining in (4900..4999).rev() {
            http.answered("/", Ok(answer("core", 5000, remaining, reset))).unwrap();
        }
        assert_eq!(first.metadata().unwrap().ino(), path.metadata().unwrap().ino());
        assert_eq!(GithubLimit::read(folder.path()), Some(saved));
    }

    #[test]
    fn a_refusal_loses_the_limit_or_another_resource_takes_its_place() {
        let folder = tempfile::tempdir().unwrap();
        let mut http = Http::new("GitHub", "");
        http.record_limits(folder.path());
        let reset = millis(SystemTime::now()).unwrap() / 1000 + 3600;
        for resource in ["search", "core"] {
            let refused = http.answered("/", Ok(answer(resource, 5000, 0, reset))).unwrap_err();
            assert_eq!(refused.what, Ours::Unreachable);
            let saved = GithubLimit::read(folder.path());
            assert_eq!(
                saved.map(|reading| reading.remaining),
                (resource == "core").then_some(0)
            );
        }
    }

    #[test]
    fn a_busier_installation_is_hidden_by_one_with_fewer_requests_left() {
        let folder = tempfile::tempdir().unwrap();
        let mut limits = Limits::new(folder.path());
        let start = SystemTime::now();
        let seconds = millis(start).unwrap() / 1000;
        let first = answer("core", 100, 20, seconds + 600);
        let busy = answer("core", 5000, 100, seconds + 120);
        let later = |seconds| start + Duration::from_secs(seconds);
        assert!(limits.record(first.headers(), start).is_some());
        let mut limits = Limits::new(folder.path());
        assert!(limits.record(busy.headers(), later(10)).is_none());
        assert!(limits.record(first.headers(), later(61)).is_some());
        let saved = limits.saved.unwrap();
        assert_eq!(saved.remaining, 100);
        assert_eq!(saved.read_at, millis(later(10)).unwrap());
        assert!(
            limits
                .record(answer("core", 5000, 4999, seconds + 3600).headers(), later(121))
                .is_some()
        );
        assert_eq!(limits.saved.unwrap().remaining, 20);
    }
}
