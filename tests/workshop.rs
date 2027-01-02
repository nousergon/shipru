//! Real git, the real sandbox and the real agent protocol, with an agent that does as it is told.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use shipru::{
    alone,
    compare::{self, Book, Comparison, Past},
    engine::{Agent, Change, Failure, Issue, Session, Trouble, Visibility, Workshop},
    git::{Remote, Repo},
    workshop::{Install, Limits, Program, Project, RepeatReviews, Shop, Source},
};
use shipru_core::{Draft, Fault, Finding, ItemId, Ours, Tokens, TurnedDown, Verdict};
use tempfile::TempDir;

struct Folder(PathBuf);

impl Visibility for Folder {}

impl Source for Folder {
    fn remote(&self, _: &str) -> Result<Remote, Trouble> {
        Ok(Remote {
            url: format!("file://{}", self.0.display()),
            token: None,
            default_ref: None,
        })
    }
}

struct Setup {
    dir: TempDir,
    shop: Shop<Folder>,
    id: ItemId,
}

impl Setup {
    /// A repository whose check wants `kept.txt` to say something, and an agent that runs `act`.
    fn new(act: &str, say: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let origin = dir.path().join("origin");
        fs::create_dir(&origin).unwrap();
        fs::write(dir.path().join("secret"), "token").unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        // The agent may be asked to look for the secret, so it needs to know where it is.
        let env = [("ACT", act), ("SAY", say), ("SECRET", path(&dir, "secret").as_str())]
            .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let program = Program {
            command: vec![tools().join("fake.sh").to_str().unwrap().to_owned()],
            ready_command: vec![],
            model: "made-up-1".into(),
            model_from_settings: true,
            family: "made-up".into(),
            write_mode: None,
            review_mode: None,
            places: vec![],
            env: env.to_vec(),
            hosts: vec![],
            pi: None,
            sign_in: None,
            knows_cost: true,
            is_claude: false,
        };
        let project = Project {
            check: "echo checking; grep -q . kept.txt".into(),
            env: vec![],
            hold: vec!["*.lock".into()],
            always_held: vec![],
            hold_command: vec![],
            only_hold_command: vec![],
            workflows: false,
            tests: vec![],
            test_settings: vec![],
            install: None,
            local_servers: false,
            tools: vec![],
        };
        let minute = Duration::from_secs(60);
        let shop = Shop {
            trace_store: None,
            dir: dir.path().join("shipru"),
            installed: dir.path().join("shipru/installed"),
            source: Folder(origin),
            programs: HashMap::from([("fake".into(), program)]),
            projects: HashMap::from([("o/r".into(), project)]),
            tools: vec![tools()],
            rules: None,
            helper: None,
            limits: Limits {
                start: minute,
                write: minute,
                review: minute,
                check: minute,
                free: 0,
                kept_free: 0,
                repeat_reviews: RepeatReviews::default(),
                review_lines: None,
                uncounted: vec![],
                rules_answered: false,
            },
            stop: Arc::default(),
            sound: HashMap::new().into(),
            one_check: None,
        };
        let setup = Self {
            dir,
            shop,
            id: "o/r#7".parse().unwrap(),
        };
        setup.publish("kept.txt", "one\ntwo\n");
        setup.publish("old.txt", "old\n");
        setup
    }

    fn agent(&mut self) -> &mut Program {
        self.shop.programs.get_mut("fake").unwrap()
    }

    fn report_model(&mut self, options: String) {
        let agent = self.agent();
        agent.model = "codex's default".into();
        agent.model_from_settings = false;
        agent.env.retain(|(name, _)| name != "CONFIG_OPTIONS");
        agent.env.push(("CONFIG_OPTIONS".into(), options));
    }

    fn act(&mut self, act: &str) {
        self.agent().env[0].1 = act.to_owned();
    }

    fn publish(&self, file: &str, text: &str) {
        let origin = self.dir.path().join("origin");
        fs::write(origin.join(file), text).unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-qm", "change"]);
    }

    fn write(&self) -> Session<Change> {
        self.shop.write(&self.id, &issue(), "fake", None, None)
    }

    fn written(&self) -> Change {
        self.write().result.unwrap_or_else(|failure| panic!("{failure:?}"))
    }

    fn push(&self, head: &str) {
        let repo = Repo::open(&self.shop.dir, self.id.repo()).unwrap();
        let remote = self.shop.source.remote(self.id.repo()).unwrap();
        assert!(repo.push(&remote, &self.id.key(), head).unwrap());
    }

    fn review(&self, head: &str) -> Session<Verdict> {
        self.shop.review(&self.id, &issue(), head, "fake", None)
    }

    fn show(&self, what: &str) -> String {
        git(&self.dir.path().join("shipru/repos/o/r.git"), &["show", what])
    }
}

fn issue() -> Issue {
    Issue {
        title: "Say more".into(),
        body: "Please.".into(),
        labels: vec![],
        open: true,
        blocked: false,
        label: None,
        problem: None,
        offered: false,
        dependabot: false,
        linked: vec![],
        pull: None,
        wishes: vec![],
        given_up: vec![],
        issue_changed: false,
        answers: String::new(),
        heard: vec![],
    }
}

fn tools() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/agent")
}

fn path(dir: &TempDir, name: &str) -> String {
    dir.path().join(name).to_str().unwrap().to_owned()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let who = ["-c", "user.name=t", "-c", "user.email=t@localhost"];
    let output = Command::new("git").arg("-C").arg(dir).args(who).args(args).output();
    let output = output.unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn fault<T>(session: Session<T>) -> (Fault, String) {
    match session.result {
        Err(Failure { fault, detail }) => (fault, detail),
        Ok(_) => panic!("it worked"),
    }
}

fn write_traced(setup: &mut Setup, request: &Issue) -> (Session<Change>, String) {
    setup.shop.trace_store = Some(shipru::trace::Store::Command(vec![
        "sh".into(),
        "-c".into(),
        r#"cd "$0" && mkdir -p "$(dirname "$1")" && cat > "$1""#.into(),
        path(&setup.dir, "."),
    ]));
    let session = setup.shop.write(&setup.id, request, "fake", None, None);
    let trace = session.work.as_ref().unwrap().trace.as_ref().unwrap();
    assert!(trace.saved);
    assert!(!setup.shop.dir.join("rooms/o/r/7-write").exists());
    let key = format!("date={}/{}.jsonl.gz", trace.date, trace.id);
    let gzip = flate2::read::GzDecoder::new(fs::File::open(setup.dir.path().join(key)).unwrap());
    let text = std::io::read_to_string(gzip).unwrap();
    (session, text)
}

const KEYS: &str = "abcd1234efgh5678ijkl9012mnop3456 wxyz1234-efgh5678-ijkl9012-mnop3456";
const MASKED_KEYS: &str = "abcd12*** wxyz12***";

fn traced() -> (String, String) {
    let mut setup = Setup::new(
        &r#"
        printf '%s\n' "$ANTHROPIC_CUSTOM_HEADERS" | grep -Fxq "traceparent: $TRACEPARENT" || exit 1
        printf '%s\n' "$ANTHROPIC_CUSTOM_HEADERS" | grep -Fxq "krepis-call-site: writer o/r#7" || exit 1
        update '{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"looking"}}' >&3
        update '{"sessionUpdate":"tool_call","toolCallId":"one","title":"read KEYS","rawInput":{"file":"kept.txt","KEYS":"argument KEYS"}}' >&3
        update '{"sessionUpdate":"tool_call_update","toolCallId":"one","status":"completed","content":[{"type":"content","content":{"type":"text","text":"content KEYS"}}],"rawOutput":{"result":"result KEYS","text":"found '"$VALUE"'","config":'"$CODEX_CONFIG"',"parent":"'"$TRACEPARENT"'"}}' >&3
        SAY="$SAY KEYS"
        echo three >> kept.txt
    "#.replace("KEYS", KEYS),
        "Done",
    );
    let value = uuid::Uuid::new_v4().to_string();
    setup.agent().env.extend([
        ("VALUE".into(), value.clone()),
        ("CODEX_CONFIG".into(), r#"{"key":"nested-secret-value"}"#.into()),
        ("ANTHROPIC_CUSTOM_HEADERS".into(), "krepis-call-site: {job}".into()),
    ]);
    let mut request = issue();
    request.body = format!("prompt {KEYS}");
    let (session, text) = write_traced(&mut setup, &request);
    let head = session.result.unwrap().head;
    assert!(text.contains(&head));
    (text, value)
}

#[test]
fn deleting_the_room_loses_the_trace_of_messages_and_tools() {
    let (text, _) = traced();
    let spans: Vec<_> = text
        .lines()
        .map(|line| {
            let mut request: serde_json::Value = serde_json::from_str(line).unwrap();
            let resource = &mut request["resourceSpans"][0];
            assert_eq!(resource["resource"]["attributes"][0]["key"], "service.name");
            assert_eq!(resource["resource"]["attributes"][0]["value"]["stringValue"], "shipru");
            let spans = resource["scopeSpans"][0]["spans"].as_array_mut().unwrap();
            assert_eq!(spans.len(), 1);
            spans[0].take()
        })
        .collect();
    assert_eq!(spans.len(), 3);
    let root = &spans[0];
    let id = root["traceId"].as_str().unwrap();
    let parent = root["spanId"].as_str().unwrap();
    assert_eq!((id.len(), parent.len()), (32, 16));
    assert!(text.contains(&format!("00-{}***", &id[..3])));
    assert_eq!(root["name"], "invoke_agent fake");
    assert_eq!(spans[1]["name"], "chat made-up-1");
    assert_eq!(spans[2]["name"], format!("execute_tool read {MASKED_KEYS}"));
    for span in &spans[1..] {
        assert_eq!(span["traceId"], id);
        assert_eq!(span["parentSpanId"], parent);
    }
    assert!(root.to_string().contains("gen_ai.usage.input_tokens"));
    for word in ["Say more", "looking", "Done", "kept.txt", "found"] {
        assert!(text.contains(word), "{word}");
    }
}

#[test]
fn unknown_keys_leak_into_the_trace() {
    let (text, _) = traced();
    for key in KEYS.split_whitespace() {
        assert!(!text.contains(key));
    }
    for field in ["prompt", "Done", "argument", "result", "content"] {
        assert!(text.contains(&format!("{field} {MASKED_KEYS}")));
    }
}

fn failed_trace(error: &str, expected: Ours) -> String {
    let mut setup = Setup::new(
        r#"
        update '{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"looking"}}' >&3
        update '{"sessionUpdate":"tool_call","toolCallId":"one","name":"read","title":"first title","rawOutput":"earlier result"}' >&3
        update '{"sessionUpdate":"tool_call","toolCallId":"two","title":"last title","rawInput":"argument text"}' >&3
        update '{"sessionUpdate":"tool_call_update","toolCallId":"two","status":"completed","rawOutput":"last result","content":[{"type":"content","content":{"type":"text","text":"last content"}}]}' >&3
        update '{"sessionUpdate":"tool_call_update","toolCallId":"one","status":"completed"}' >&3
        reply '"error":{"code":-32603,"message":"Internal error: '"$SAY"'"}' >&3
        continue
        "#,
        error,
    );
    let (session, text) = write_traced(&mut setup, &issue());
    assert_eq!(fault(session).0, Fault::Ours(expected));
    for word in [
        "Say more",
        "looking",
        "first title",
        "earlier result",
        "last title",
        "argument text",
    ] {
        assert_eq!(text.contains(word), expected != Ours::ContentRefused, "{word}");
    }
    assert!(!text.contains("last result") && !text.contains("last content"));
    text
}

#[test]
fn a_refused_trace_leaks_messages_or_tool_text() {
    let text = failed_trace("400: conversation too long", Ours::ContentRefused);
    assert_eq!(text.lines().count(), 4);
    for line in text.lines() {
        assert!(line.contains("startTimeUnixNano") && line.contains("endTimeUnixNano"));
    }
    let root = text.lines().next().unwrap();
    for key in ["shipru.text_left_out", "ContentRefused", "o/r#7", "made-up-1"] {
        assert!(root.contains(key), "{key}");
    }
    assert!(text.contains("execute_tool read"));
}

#[test]
fn a_stopped_trace_keeps_an_unscanned_result_or_loses_the_call() {
    failed_trace("agent stopped", Ours::AgentStopped);
}

#[test]
fn a_tool_result_leaks_a_known_value_in_the_trace() {
    let (text, value) = traced();
    assert!(!text.contains(&value));
    assert!(text.contains("found ***"));
    assert!(!text.contains("nested-"));
}

#[test]
fn a_command_that_ignores_the_trace_claims_a_save() {
    let mut setup = Setup::new("echo three >> kept.txt", "Done");
    setup.shop.trace_store = Some(shipru::trace::Store::Command(vec!["true".into()]));
    assert!(!setup.write().work.unwrap().trace.unwrap().saved);
}

#[test]
fn an_unwritable_trace_store_stops_the_step_or_goes_uncounted() {
    use shipru::{ledger::Ledger, metrics::Metrics};
    use shipru_core::Event;
    let mut setup = Setup::new("echo three >> kept.txt", "Done");
    setup.shop.trace_store = Some(shipru::trace::Store::Command(vec!["false".into()]));
    let session = setup.write();
    session.result.unwrap();
    let work = session.work.unwrap();
    let date = work.trace.as_ref().unwrap().date.clone();
    let mut ledger = Ledger::open(&setup.dir.path().join("ledger")).unwrap();
    let admitted = Event::Admitted {
        label: "1".into(),
        labels: vec![],
    };
    let started = Event::Started {
        writer: "fake".into(),
        wishes: 0,
        digest: None,
        anew: false,
    };
    ledger.record_both(&setup.id, [&admitted, &started]).unwrap();
    ledger.record(&setup.id, &Event::Worked(work)).unwrap();
    let entries = ledger.entries().unwrap();
    let metrics = Metrics::of(&entries, 0, entries[2].at);
    let day = &metrics.traces[&date];
    assert_eq!((day.failed, day.saved), (1, 0));
}

#[test]
fn a_setting_replaces_the_writers_job() {
    let mut setup = Setup::new("echo \"$SHIPRU_JOB\" > job", "Done");
    setup.agent().env.push(("SHIPRU_JOB".into(), "wrong".into()));
    setup.id = "other/place#12:o/r".parse().unwrap();
    assert_eq!(
        setup.show(&format!("{}:job", setup.written().head)),
        "writer other/place#12:o/r\n"
    );
}

fn with_headers(act: &str) -> Setup {
    let mut setup = Setup::new(act, "Done");
    setup
        .agent()
        .env
        .push(("HEADERS".into(), "x-key: made-up-key-123456\nx-job: {job}".into()));
    setup
}

#[test]
fn an_agent_sends_a_literal_job_placeholder() {
    let setup = with_headers(
        r#"printf '%s\n' "$HEADERS" | tail -n 1 | grep -Fxq 'x-job: writer o/r#7' && echo three >> kept.txt"#,
    );
    setup.written();
}

#[test]
fn a_draft_leaks_one_line_of_an_agents_variable() {
    let setup = with_headers(r#"printf '%s\n' "$HEADERS" | head -n 1 > notes.txt"#);
    let (what, detail) = fault(setup.write());
    assert_eq!(what, Fault::Draft(Draft::Forbidden));
    assert!(!detail.contains("x-key:"));
}

#[test]
fn a_draft_leaks_a_project_header_after_claude_replaces_the_parent() {
    let mut setup = Setup::new(
        r#"printf '%s\n' "$ANTHROPIC_CUSTOM_HEADERS" | sed -n 's/^x-key: //p' > notes.txt"#,
        "Done",
    );
    setup.agent().is_claude = true;
    let headers = format!("x-key: {}\ntraceparent: stale", uuid::Uuid::new_v4());
    setup
        .shop
        .projects
        .get_mut("o/r")
        .unwrap()
        .env
        .push(("ANTHROPIC_CUSTOM_HEADERS".into(), headers));
    assert_eq!(fault(setup.write()).0, Fault::Draft(Draft::Forbidden));
}

#[test]
fn a_short_non_ascii_header_line_blocks_a_draft() {
    let mut setup = with_headers(r#"printf '%s\n' "$HEADERS" | tail -n 1 > notes.txt"#);
    setup.agent().env.last_mut().unwrap().1.push_str("\nx-note: été sûr");
    setup.written();
}

#[test]
fn a_command_of_the_model_sees_the_agents_key() {
    let mut setup = Setup::new(
        r#"[ -n "$KEY" ] && . "$CLAUDE_ENV_FILE" && [ -z "$KEY" ] && [ "$TOOLS" = here ] && . ~/.forget && echo three >> kept.txt"#,
        "Done",
    );
    setup.agent().env.push(("KEY".into(), "made-up-key-123456".into()));
    setup.shop.projects.get_mut("o/r").unwrap().env = vec![("TOOLS".into(), "here".into())];
    setup.written();
}

#[test]
fn a_reviewer_gets_the_writers_job() {
    let mut setup = Setup::new("echo three >> kept.txt", r#"{\"verdict\":\"pass\"}"#);
    let head = setup.written().head;
    setup.act(r#"[ "$SHIPRU_JOB" = "reviewer o/r#7" ] || exit 1"#);
    assert_eq!(setup.review(&head).result.unwrap(), Verdict::Pass);
}

#[test]
fn a_check_is_charged_to_an_issue() {
    let mut setup = Setup::new("", "");
    setup.shop.dir = setup.dir.path().join("check");
    setup.shop.projects.get_mut("o/r").unwrap().check = r#"[ "$SHIPRU_JOB" = "check o/r" ]"#.into();
    setup.shop.sound_base(&setup.id).unwrap();
}

#[test]
fn a_draft_that_misses_files_or_is_not_counted() {
    let setup = Setup::new("echo new > new.txt; rm old.txt; echo three >> kept.txt", "Done");
    let session = setup.write();
    let change = session.result.unwrap();
    assert_eq!((change.files, change.added, change.removed), (3, 2, 1));
    assert_eq!(setup.show(&format!("{}:new.txt", change.head)), "new\n");
    let message = git(
        &setup.dir.path().join("shipru/repos/o/r.git"),
        &["log", "-1", "--format=%B", &change.head],
    );
    assert_eq!(message.trim(), "Say more\n\nFor o/r#7\n\nWritten-by: fake");

    let work = session.work.unwrap();
    assert_eq!(work.agent.program, "fake 1.0");
    assert_eq!(work.cost, Some(250_000));
    let tokens = Tokens {
        input: 90,
        output: 10,
        cached: 80,
    };
    assert_eq!(work.tokens, Some(tokens));
}

#[test]
fn what_nobody_needs_any_more_fills_the_disk() {
    let mut setup = Setup::new("", "");
    let kept = setup.shop.installed.join("o/r");
    setup.shop.drop_downloads(0).unwrap();
    setup.shop.drop_rooms().unwrap();
    fs::create_dir_all(kept.join("deep")).unwrap();
    fs::write(kept.join("deep/package"), [1; 9000]).unwrap();
    setup.shop.drop_downloads(1 << 20).unwrap();
    assert!(kept.exists());

    // A step that was ended while it ran, and downloads from when each command had its own.
    setup.shop.dir = setup.dir.path().join("compare");
    for left in ["rooms/o/r/7-write/code", "installed/o/r"] {
        fs::create_dir_all(setup.shop.dir.join(left)).unwrap();
    }
    setup.shop.drop_rooms().unwrap();
    assert_eq!(fs::read_dir(&setup.shop.dir).unwrap().count(), 0);
    assert!(kept.exists());

    // Another project's, used after this one's. Together they are too much.
    let (second, project) = (
        setup.shop.installed.join("o/second"),
        setup.shop.projects["o/r"].clone(),
    );
    setup.shop.projects.insert("o/second".into(), project);
    fs::create_dir_all(&second).unwrap();
    fs::write(second.join("package"), [1; 9000]).unwrap();
    let used = std::time::SystemTime::now() + Duration::from_secs(60);
    fs::File::open(&second).unwrap().set_modified(used).unwrap();
    setup.shop.drop_downloads(20_000).unwrap();
    assert!(second.exists() && !kept.exists());
    fs::create_dir_all(kept.join("deep")).unwrap();
    fs::write(kept.join("deep/package"), [1; 9000]).unwrap();

    let former = setup.shop.installed.join("o/former");
    fs::create_dir_all(&former).unwrap();
    setup.shop.drop_downloads(1 << 20).unwrap();
    assert!(kept.exists() && !former.exists());

    setup.shop.drop_downloads(9000).unwrap();
    assert!(!kept.exists());
}

#[test]
fn a_step_fills_the_disk_that_others_need_too() {
    let mut setup = Setup::new("sleep 50", "Done");
    let write = |setup: &Setup| setup.shop.write(&setup.id, &issue(), "fake", None, None).result;
    let began = Instant::now();
    setup.shop.limits.kept_free = u64::MAX;
    let ended = write(&setup).err().unwrap();
    assert_eq!(ended.fault, Fault::Ours(Ours::Disk));
    assert!(began.elapsed() < Duration::from_secs(40));
    assert!(ended.detail.ends_with(" MB free"), "{}", ended.detail);
    assert_eq!(fs::read_dir(setup.shop.dir.join("rooms/o/r")).unwrap().count(), 0);

    // Both at once. Its time isn't what was short.
    setup.shop.limits.write = Duration::ZERO;
    assert_eq!(write(&setup).err().unwrap().fault, Fault::Ours(Ours::Disk));

    setup.shop.limits.free = u64::MAX;
    assert_eq!(write(&setup).err().unwrap().fault, Fault::Ours(Ours::Disk));
    let checked = setup.shop.check(&setup.id, "main", "").unwrap_err();
    assert_eq!(checked.fault, Fault::Ours(Ours::Disk));
}

#[test]
fn a_plan_that_is_used_up_is_used_on() {
    let mut setup = Setup::new("", "");
    for (command, ready) in [("true", true), ("false", false), ("/nowhere", false), ("yes", false)] {
        setup.agent().ready_command = vec![command.into()];
        assert_eq!(setup.shop.ready("fake"), ready, "{command}");
    }
}

#[test]
fn half_of_an_issue_that_nobody_reviews_is_taken_for_all_of_it() {
    let body = "## Files\n- `kept.txt`\n- `old.txt`\n\n## Acceptance\n- `kept.txt::works[1]` passes";
    let issue = Issue {
        body: body.into(),
        ..issue()
    };
    let draft = |act: &str, say: &str| {
        let setup = Setup::new(act, say);
        let session = setup.shop.write(&setup.id, &issue, "fake", None, None);
        session.result.map_err(|failure| failure.detail)
    };
    let left = draft("echo works >> kept.txt", "Done").err().unwrap();
    assert!(left.contains("without a reason: old.txt."), "{left}");
    let reason = "UNCHANGED: old.txt, nothing uses it";
    assert!(draft("echo works >> kept.txt", reason).is_ok());
    let untested = draft("echo worksnot >> kept.txt", reason).err().unwrap();
    assert!(untested.contains("the test works in kept.txt"), "{untested}");

    // The next writer only has to say why. One that says nothing has still done nothing.
    let mut setup = Setup::new("echo works >> kept.txt", "Done");
    let mut again = |say: &str, wrong: Option<&str>| {
        let session = setup.shop.write(&setup.id, &issue, "fake", wrong, None);
        setup.agent().env = vec![("ACT".into(), String::new()), ("SAY".into(), say.into())];
        session
            .result
            .map(|change| change.files)
            .map_err(|failure| failure.fault)
    };
    assert_eq!(again("Done", None), Err(Fault::Draft(Draft::CheckFailed)));
    assert_eq!(again(reason, Some(&left)), Err(Fault::Draft(Draft::Empty)));
    assert_eq!(again(reason, Some(&left)), Ok(1));
    // A person asked for something else, and the same words again are no answer to that.
    let asked = "ada asked for changes. Close the file";
    assert_eq!(again(reason, Some(asked)), Err(Fault::Draft(Draft::Empty)));
}

#[test]
fn an_agent_writes_its_own_version_of_a_file_that_another_change_brings() {
    let setup = Setup::new("echo new > new.txt", "Done");
    let write = |body: &str| {
        let body = body.into();
        let session = setup
            .shop
            .write(&setup.id, &Issue { body, ..issue() }, "fake", None, None);
        (session.work.is_some(), session.result.map(|change| change.files))
    };
    let (asked, result) = write("## Files\n- `new.txt`");
    assert!(!asked, "an agent was paid");
    assert_eq!(result.unwrap_err().fault, Fault::Issue(shipru_core::Issue::FileMissing));
    assert_eq!(write("## Files\n- `new.txt` (create)").1.unwrap(), 1);
}

#[test]
fn a_file_or_test_that_is_written_another_way_counts_as_missing() {
    let body = "## Files\n- `./kept.txt`\n- `k*.txt`\n- `kept.txt:1`\n\n## Acceptance\n- `kept.txt::Kind/it's` passes";
    let issue = Issue {
        body: body.into(),
        ..issue()
    };
    let setup = Setup::new("echo \"Kind it's\" >> kept.txt", "Done");
    let session = setup.shop.write(&setup.id, &issue, "fake", None, None);
    assert!(session.result.is_ok(), "{:?}", session.result.err());
}

#[test]
fn the_issue_overrules_what_a_person_asked_for_since() {
    let hears = r#"grep -q "Where the two differ" "$HOME/prompt" && grep -q "ada: call it b" "$HOME/prompt" || exit 1"#;
    let issue = Issue {
        body: "## Acceptance\n- `a.txt::works` passes".into(),
        wishes: vec!["ada: call it b, as the workshop does".into()],
        given_up: vec![],
        ..issue()
    };
    let reason = "UNCHANGED: works, ada wants b.txt";
    let mut setup = Setup::new(&format!("{hears}; echo b > b.txt"), reason);
    let session = setup.shop.write(&setup.id, &issue, "fake", None, None);
    let head = session.result.unwrap().head;
    setup.act(&format!(r#"{hears}; SAY='{{\"verdict\":\"pass\"}}'"#));
    let session = setup.shop.review(&setup.id, &issue, &head, "fake", None);
    assert_eq!(session.result.unwrap(), Verdict::Pass);

    // The test is missed as before if the writer gives no reason, or nobody asked for anything.
    for (say, wishes) in [("Done", issue.wishes.clone()), (reason, vec![])] {
        let setup = Setup::new("echo b > b.txt", say);
        let issue = Issue {
            wishes,
            ..issue.clone()
        };
        let session = setup.shop.write(&setup.id, &issue, "fake", None, None);
        assert_eq!(fault(session).0, Fault::Draft(Draft::CheckFailed), "{say}");
    }
}

#[test]
fn an_edit_already_covered_by_the_draft_requires_another_commit() {
    let mut setup = Setup::new("echo b > b.txt", "Done");
    let head = setup.written().head;
    let edited = Issue {
        body: "## Acceptance\n- Keep b.txt".into(),
        issue_changed: true,
        ..issue()
    };
    setup.act("CUSTOM=yes; SAY='ALREADY DONE'");
    let session = setup.shop.write(&setup.id, &edited, "fake", Some("issue edited"), None);
    let (why, detail) = fault(session);
    assert_eq!(why, Fault::Draft(Draft::CheckFailed));
    assert!(detail.contains("Acceptance 1:"));

    setup.act(
        r#"CUSTOM=yes
        case $line in
        *"For a draft, include"*) SAY="ALREADY DONE" ;;
        *"The draft lacks"*) SAY="Acceptance 1: checked b.txt\nConsumers: read used by load" ;;
        esac"#,
    );
    let session = setup.shop.write(&setup.id, &edited, "fake", Some(&detail), None);
    let change = session.result.unwrap();
    assert_eq!(change.head, head);
    assert_eq!(change.files, 1);
    assert!(change.answers.contains("Acceptance 1: checked b.txt"));
}

#[test]
fn a_missing_handover_cannot_be_supplied_without_changing_the_draft_again() {
    let mut setup = Setup::new("CUSTOM=yes; echo b > b.txt", "Done");
    let (why, detail) = fault(setup.write());
    assert_eq!(why, Fault::Draft(Draft::CheckFailed));
    assert!(detail.contains("Consumers:"));
    setup.act("CUSTOM=yes; SAY='Consumers: read used by load'");
    let session = setup.shop.write(&setup.id, &issue(), "fake", Some(&detail), None);
    assert_eq!(session.result.unwrap().files, 1);
}

#[test]
fn a_finished_change_is_thrown_away_for_a_word_in_its_handover() {
    let setup = Setup::new(
        r#"CUSTOM=yes
        case $line in
        *"For a draft, include"*) echo b > b.txt; SAY="Consumers: read is used by load, whose output does not change" ;;
        *"lacks 'because'"*"whose output does not change"*) test -f asked && SAY="Consumers: read is used by load" || touch asked ;;
        esac"#,
        "Done",
    );
    let change = setup.written();
    assert_eq!(change.answers, "Consumers: read is used by load");
}

#[test]
fn a_private_consumer_report_reaches_the_reviewer() {
    let mut setup = Setup::new(
        r#"CUSTOM=yes
        case $line in
        *"For a draft, include"*"Acceptance 1:"*) echo b > b.txt; SAY="Consumers: read used by $KEY" ;;
        *"Acceptance 1:"*"Consumers:"*) SAY="Acceptance 1: check passed\nConsumers: read used by load" ;;
        esac"#,
        "",
    );
    setup.agent().env.push(("KEY".into(), "only-for-this-test".into()));
    let mut issue = Issue {
        body: "## Acceptance\n- read works".into(),
        ..issue()
    };
    let change = setup.shop.write(&setup.id, &issue, "fake", None, None).result.unwrap();
    assert_eq!(
        change.answers,
        "Acceptance 1: check passed\nConsumers: read used by load"
    );
    issue.answers = change.answers;
    setup.act(r#"grep -q 'check passed.*read used by load' "$HOME/prompt" && SAY='{\"verdict\":\"pass\"}'"#);
    let session = setup.shop.review(&setup.id, &issue, &change.head, "fake", None);
    assert_eq!(session.result.unwrap(), Verdict::Pass);
}

#[test]
fn a_writer_or_reviewer_does_not_hear_the_rules_or_an_answer_is_missing() {
    let mut setup = Setup::new("", "");
    setup.shop.rules = Some("- **1a Small.** Do little.\n  - **1b:** Break nothing.\n".into());
    // It leaves one answer out, and is asked for that one again.
    setup.act(
        r#"case $(cat "$HOME/prompt") in
        *"reviewer: 1a, 1b."*) echo late > b.txt; SAY='- **1a**: one line' ;;
        *"reviewer: 1b."*) SAY='1b: nothing else reads it' ;;
        *"Do little"*) echo b > b.txt; SAY='Done' ;;
        esac"#,
    );
    let session = setup.write();
    assert_eq!(session.work.unwrap().tokens.unwrap().output, 30);
    let change = session.result.unwrap();
    // The reviewer sees the correction the writer made while answering.
    assert_eq!(setup.show(&format!("{}:b.txt", change.head)), "late\n");
    assert!(
        change
            .answers
            .ends_with("\n- **1a**: one line\n1b: nothing else reads it")
    );

    let issue = Issue {
        answers: change.answers,
        ..issue()
    };
    setup.act(
        r#"grep -q "Do little" "$HOME/prompt" && grep -q "nothing else reads" "$HOME/prompt" && SAY='{\"verdict\":\"pass\"}'"#,
    );
    let session = setup.shop.review(&setup.id, &issue, &change.head, "fake", None);
    assert_eq!(session.result.unwrap(), Verdict::Pass);

    // It runs out of time over an answer. The work was done by then.
    setup.act(r#"grep -q reviewer: "$HOME/prompt" && sleep 20; echo d > d.txt; SAY='1a: d'"#);
    setup.shop.limits.write = Duration::from_secs(3);
    assert!(!setup.written().answers.contains("1a:"));

    // It repeats a setting that may be a key. The reviewer hears nothing of that.
    let mut setup = Setup::new("echo c > c.txt", "1a: the agent has this in a setting");
    setup.shop.rules = Some("- **1a Small.** Do little.\n".into());
    assert!(!setup.written().answers.contains("1a:"));
}

#[test]
fn an_answer_with_a_secret_is_counted_as_given() {
    let mut setup = Setup::new(
        r#"case $(cat "$HOME/prompt") in
        *"reviewer: 1a."*) SAY="1a: $KEY"; KEY=safe ;;
        *) echo c > c.txt ;;
        esac"#,
        "Done",
    );
    setup.agent().env.push(("KEY".into(), "only-for-this-test".into()));
    setup.shop.rules = Some("- **1a Small.** Do little.\n".into());
    let session = setup.write();
    assert_eq!(session.work.unwrap().tokens.unwrap().output, 30);
    assert_eq!(session.result.unwrap().answers.split_once('\n').unwrap().1, "1a: safe");
}

#[test]
fn a_claim_that_nothing_has_to_change_is_lost_or_covers_up_a_draft() {
    let mut setup = Setup::new("CUSTOM=yes", "It is there. \\n\\n**ALREADY DONE**");
    setup.shop.rules = Some("- **1a Small.** Do little.\n".into());
    let session = setup.write();
    assert_eq!(session.work.unwrap().tokens.unwrap().output, 10);
    let change = session.result.unwrap();
    assert_eq!((change.files, change.answers.as_str()), (0, ""));
    assert_eq!(setup.show(&format!("{}:kept.txt", change.head)), "one\ntwo\n");
    // The reviewer has no change to look at, so it must hear what to look for instead.
    setup.act(r#"grep -q "nothing has to change" "$HOME/prompt" && SAY='{\"verdict\":\"pass\"}'"#);
    assert_eq!(setup.review(&change.head).result.unwrap(), Verdict::Pass);

    // With a draft in the folder, the code doesn't do it already.
    setup.act("echo new > new.txt");
    assert_eq!(setup.written().files, 1);
    setup.act("");
    assert_eq!(fault(setup.write()).0, Fault::Draft(Draft::Empty));

    let silent = Setup::new("", "Done");
    assert_eq!(fault(silent.write()).0, Fault::Draft(Draft::Empty));
}

#[test]
fn a_reverted_draft_returns_in_the_next_attempt() {
    for say in ["Done", "ALREADY DONE"] {
        let mut setup = Setup::new("echo first > draft.txt", say);
        setup.written();
        setup.act("rm draft.txt");
        let reverted = setup.write();
        if say == "ALREADY DONE" {
            assert_eq!(reverted.result.unwrap().files, 0);
        } else {
            assert_eq!(fault(reverted).0, Fault::Draft(Draft::Empty));
        }
        setup.act("echo next > next.txt");
        assert_eq!(setup.written().files, 1, "{say}: the reverted file returned");
    }
}

#[test]
fn a_writer_that_finds_nothing_wrong_hides_the_problem_and_its_own_reason() {
    let setup = Setup::new("", "No network.");
    let again = setup
        .shop
        .write(&setup.id, &issue(), "fake", Some("test a failed"), None);
    let (_, told) = fault(again);
    assert!(told.contains("test a failed") && told.contains("No network."), "{told}");
}

#[test]
fn a_draft_blamed_for_a_test_that_can_not_pass_here() {
    let mut setup = Setup::new("echo three >> kept.txt", "Done");
    setup.publish("server.sh", "exit 1");
    // This one reads the code before the change. It may never get the draft's own instead.
    setup.publish(
        "same.sh",
        r#"git show "$BASE:kept.txt" | cmp - before && grep -q one kept.txt"#,
    );
    setup.publish("before", "one\ntwo\n");
    let project = setup.shop.projects.get_mut("o/r").unwrap();
    project.env = vec![("TOKEN".into(), "only-for-this-test".into())];
    // It runs only the tests that the change can reach, unless some are named.
    project.check = r#"git diff --quiet "$BASE" -- kept.txt || reached="server.sh same.sh"
        for test in ${TESTS:-$reached}; do sh ./$test && how= || how='<failure/>'; bad="$bad$how"
        cases="$cases<testcase classname='$test' name='$TOKEN'>$how</testcase>"; done
        printf '<testsuite>%s</testsuite>' "$cases" > "$REPORT"; test -z "$bad""#
        .into();
    let sound = setup.written().head;
    let failure = setup.shop.check(&setup.id, &sound, "").unwrap_err();
    assert_eq!(failure.fault, Fault::Ours(Ours::BrokenBase));
    let told = failure.detail.lines().next().unwrap();
    assert!(told.ends_with("alone: server.sh ***"), "{told}");

    setup.act("echo two > kept.txt");
    let wrong = setup.written().head;
    let failure = setup.shop.check(&setup.id, &wrong, "").unwrap_err();
    assert_eq!(failure.fault, Fault::Draft(Draft::CheckFailed));
    let told = failure.detail.lines().next().unwrap();
    assert!(told.ends_with("alone: server.sh ***"), "{told}");

    setup.publish("server.sh", "true");
    // This one passes only when it runs alone. The draft never passes its check, so it is not better than that.
    setup.publish(
        "same.sh",
        r#"test -n "$TESTS" || test "$(wc -l < "$RUNS")" -gt "$ENOUGH""#,
    );
    setup.act("echo four >> kept.txt");
    let project = setup.shop.projects.get_mut("o/r").unwrap();
    project.install = Some(Install {
        add: None,
        command: "echo >> ~/runs".into(),
        lists: vec![],
        hosts: vec![],
    });
    project.env.push(("RUNS".into(), "{installed}/runs".into()));
    project.env.push(("ENOUGH".into(), "1000".into()));
    let unlucky = setup.written().head;
    let failure = setup.shop.check(&setup.id, &unlucky, "").unwrap_err();
    assert_eq!(failure.fault, Fault::Draft(Draft::CheckFailed));

    // And here it failed the first time by chance.
    let runs = fs::read_to_string(setup.shop.installed.join("o/r/runs")).unwrap().len();
    setup.shop.projects.get_mut("o/r").unwrap().env[2].1 = (runs + 1).to_string();
    setup.shop.check(&setup.id, &unlucky, "").unwrap();
}

#[test]
fn a_project_with_a_path_of_its_own_hides_the_agents() {
    let mut setup = Setup::new("echo two >> kept.txt", "done");
    setup.agent().command.insert(0, "sh".into());
    let project = setup.shop.projects.get_mut("o/r").unwrap();
    project.env.push(("PATH".into(), "{installed}/bin".into()));
    setup.written();
}

#[test]
fn an_agent_that_plants_a_git_hook_or_filter_for_us_to_run() {
    let mut setup = Setup::new("", "Done");
    let trap = path(&setup.dir, "sprung");
    setup.act(&format!(
        r#"printf '#!/bin/sh\ntouch {trap}\n' > /tmp/x 2>/dev/null
        rm -rf .git && git init -q && git config core.fsmonitor "touch {trap}"
        git config filter.trap.clean "touch {trap}; cat" && echo '* filter=trap' > .gitattributes
        printf '#!/bin/sh\ntouch {trap}\n' > .git/hooks/post-index-change; chmod +x .git/hooks/*
        echo more >> kept.txt"#
    ));
    let change = setup.written();
    assert!(setup.show(&format!("{}:kept.txt", change.head)).ends_with("more\n"));
    assert!(!Path::new(&trap).exists());
}

#[test]
fn an_agent_that_reads_or_writes_outside_its_folder() {
    let mut setup = Setup::new("", "Done");
    let outside = path(&setup.dir, "outside");
    setup.act(&format!(
        "cat $SECRET > stolen; echo x > {outside}; ls {} > listed; true",
        path(&setup.dir, "shipru/repos")
    ));
    let change = setup.written();
    assert_eq!(setup.show(&format!("{}:stolen", change.head)), "");
    assert_eq!(setup.show(&format!("{}:listed", change.head)), "");
    assert!(!Path::new(&outside).exists());
}

#[test]
fn a_crash_after_commit_keeps_an_unchecked_draft() {
    let setup = Setup::new("", "");
    let repo = Repo::open(&setup.shop.dir, "o/r").unwrap();
    let base = repo.fetch(&setup.shop.source.remote("o/r").unwrap()).unwrap();
    let key = setup.id.key();
    let code = setup.dir.path().join("code");
    fs::create_dir(&code).unwrap();
    repo.check_out(&base, &code).unwrap();
    fs::create_dir_all(code.join(".github/workflows")).unwrap();
    fs::write(code.join(".github/workflows/a.yml"), "only-for-this-test").unwrap();
    let head = repo.commit(&key, &base, &code, &BTreeMap::new(), "draft", "fake");
    assert!(head.unwrap().is_some());
    assert_eq!(repo.last(&key).unwrap(), None);
}

#[test]
fn a_draft_that_can_not_be_pushed_or_must_not_be() {
    let key = "only-for-this-test";
    for act in [
        "echo $KEY > notes.txt",
        r#"printf '\377%s' "$KEY" > notes.bin"#,
        "echo $TOKEN > notes.txt",
        "mkdir -p .github/workflows; echo x > .github/workflows/a.yml",
    ] {
        let mut setup = Setup::new(act, "Done");
        setup.agent().env.push(("KEY".into(), key.into()));
        setup.shop.projects.get_mut("o/r").unwrap().env = vec![("TOKEN".into(), format!("{key}-too"))];
        let (what, detail) = fault(setup.write());
        assert_eq!(what, Fault::Draft(Draft::Forbidden), "{act}");
        assert!(!detail.contains(key) && !detail.contains("a.yml"));
        // The next draft must not carry the last one in its history.
        setup.act("echo fine > new.txt");
        let head = setup.written().head;
        let repo = setup.dir.path().join("shipru/repos/o/r.git");
        let history = git(&repo, &["log", "-p", "--format=%H", &head]);
        assert!(!history.contains(key) && !history.contains("a.yml"), "{act}");
    }
}

#[test]
fn a_forbidden_reversion_replaces_the_draft() {
    let mut setup = Setup::new(
        "mkdir -p .github/workflows; echo x > .github/workflows/a.yml",
        "ALREADY DONE",
    );
    setup.shop.projects.get_mut("o/r").unwrap().workflows = true;
    let first = setup.written().head;
    setup.shop.projects.get_mut("o/r").unwrap().workflows = false;
    setup.act("rm -r .github");
    assert_eq!(fault(setup.write()).0, Fault::Draft(Draft::Forbidden));
    let repo = Repo::open(&setup.shop.dir, "o/r").unwrap();
    assert_eq!(repo.last(&setup.id.key()).unwrap(), Some(first));
}

#[test]
fn a_workflow_that_an_earlier_draft_left_in_the_history_goes_unseen() {
    let mut setup = Setup::new("mkdir -p .github/workflows; echo x > .github/workflows/a.yml", "Done");
    setup.shop.projects.get_mut("o/r").unwrap().workflows = true;
    let first = setup.written().head;
    assert!(setup.shop.changes_workflows(&setup.id, &first).unwrap());
    setup.push(&first);
    let repo = Repo::open(&setup.shop.dir, "o/r").unwrap();
    // Simulate stopping after the push but before recording it.
    git(repo.folder(), &["update-ref", "-d", "refs/shipru/sent/7", &first]);
    // GitHub refuses the push of any commit that touches one, unless it was told.
    setup.act("rm -r .github; echo new > new.txt");
    let second = setup.written().head;
    assert_eq!(repo.find(&format!("{second}^")).unwrap(), Some(first));
    assert_eq!(setup.shop.held(&setup.id, &Issue::default(), &second).unwrap(), [""; 0]);
    assert!(setup.shop.changes_workflows(&setup.id, &second).unwrap());
}

#[test]
fn a_failed_draft_reaches_the_remote_or_its_writer_is_forgotten() {
    let mut setup = Setup::new(": > kept.txt; echo rejected > one.txt", "Done");
    let other = setup.shop.programs["fake"].clone();
    setup.shop.programs.insert("other".into(), other);
    let write = |setup: &Setup, who: &str| setup.shop.write(&setup.id, &issue(), who, None, None).result;
    let writers = |setup: &Setup| setup.shop.writers(&setup.id).unwrap();
    assert_eq!(writers(&setup), [""; 0]);
    // The commit is there, even if Shipru stopped before it wrote that down.
    let first = write(&setup, "fake").unwrap().head;
    let failure = setup.shop.check(&setup.id, &first, "").unwrap_err();
    assert_eq!(failure.fault, Fault::Draft(Draft::CheckFailed));
    assert_eq!(writers(&setup), ["fake"]);
    // What changed nothing, or was thrown away, is nobody's.
    assert!(write(&setup, "other").is_err());
    setup.shop.programs.get_mut("other").unwrap().env[0].1 =
        "mkdir -p .github/workflows; echo x > .github/workflows/a.yml".into();
    assert!(write(&setup, "other").is_err());
    assert_eq!(writers(&setup), ["fake"]);
    setup.publish("old.txt", "newer\n");
    setup.shop.programs.get_mut("other").unwrap().env[0].1 = "echo fixed > kept.txt; rm one.txt".into();
    let fixed = write(&setup, "other").unwrap().head;
    setup.shop.check(&setup.id, &fixed, "").unwrap();
    setup.push(&fixed);
    let origin = setup.dir.path().join("origin");
    let range = "main..shipru/7";
    assert_eq!(git(&origin, &["rev-list", range]).trim(), fixed);
    assert!(!git(&origin, &["log", "-p", range]).contains("rejected"));
    let message = git(&origin, &["log", "--format=%B", range]);
    assert!(message.trim().ends_with("\n\nWritten-by: fake\nWritten-by: other"));
    assert_eq!(writers(&setup), ["fake", "other"]);

    // A commit of an older release doesn't say who wrote it. Nobody may take that for nobody.
    let repo = setup.dir.path().join("shipru/repos/o/r.git");
    let draft = "refs/shipru/draft/7";
    let old = git(
        &repo,
        &[
            "commit-tree",
            &format!("{draft}^{{tree}}"),
            "-p",
            draft,
            "-m",
            "Say more",
        ],
    );
    git(&repo, &["update-ref", draft, old.trim()]);
    assert_eq!(writers(&setup), ["fake", "other", "?"]);
    // It may be a person's, so a change that begins anew doesn't drop it.
    assert!(!setup.shop.start_again(&setup.id).unwrap());
    assert_eq!(writers(&setup), ["fake", "other", "?"]);
}

#[test]
fn a_change_counts_as_too_large_for_what_nobody_wrote_or_its_writer_never_hears_the_limit() {
    let act = r#"grep -q "more than 2 lines" "$HOME/prompt" && git mv kept.txt moved.txt; seq 9 > sub.lock; seq "$SEQ" > new.txt"#;
    for (lines, fits) in [(2, true), (3, false)] {
        let mut setup = Setup::new(&act.replace("$SEQ", &lines.to_string()), "Done");
        setup.shop.limits.review_lines = Some(2);
        setup.shop.limits.uncounted = vec!["*.lock".into()];
        let head = setup.written().head;
        assert!(!setup.show(&format!("{head}:moved.txt")).is_empty());
        let mut issue = issue();
        let unready = setup.shop.unready(&setup.id, &issue, &head).unwrap();
        assert_eq!(unready.is_none(), fits, "{unready:?}");
        issue.body.push_str("\nSize: one list");
        assert_eq!(setup.shop.unready(&setup.id, &issue, &head).unwrap(), None);
    }
}

#[test]
fn a_pull_request_whose_author_never_looked_at_the_rules_is_reviewed() {
    let mut setup = Setup::new("echo b > b.txt", "");
    let head = setup.written().head;
    setup.shop.rules = Some("- **1a Small.** Do little.\n- **1b Whole.** Finish.\n".into());
    setup.shop.limits.rules_answered = true;
    let unready = |body: &str, offered| {
        let (body, issue) = (body.into(), issue());
        let issue = Issue { body, offered, ..issue };
        setup.shop.unready(&setup.id, &issue, &head).unwrap()
    };
    assert!(unready("1a: one file", true).unwrap().contains("every change: 1b."));
    assert_eq!(unready("- **1a:** one file\n- 1b: b.txt", true), None);
    // Whoever wrote the issue didn't look at this change.
    assert!(unready("1a: d\n\n## The issue it closes: A\n\n1b: d", true).is_some());
    // The writer of our own is asked in its session, and not in the issue.
    assert_eq!(unready("", false), None);
}

#[test]
fn dependabot_is_asked_for_answers_or_escapes_the_line_limit() {
    let mut setup = Setup::new("", "");
    setup.shop.rules = Some("- **1a Small.** Do little.".into());
    setup.shop.limits.rules_answered = true;
    let code = setup.dir.path().join("origin");
    fs::write(code.join("kept.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    let head = git(&code, &["stash", "create"]);
    git(&code, &["update-ref", "refs/pull/7/head", head.trim()]);
    let mut pull = Issue {
        offered: true,
        ..issue()
    };
    setup.shop.limits.review_lines = Some(2);
    let unready = |pull: &Issue| setup.shop.unready(&setup.id, pull, head.trim()).unwrap();
    assert!(unready(&pull).unwrap().contains("every change: 1a."));
    pull.dependabot = true;
    assert_eq!(unready(&pull), None);
    assert_eq!(unready(&pull), None);
    setup.shop.limits.review_lines = Some(1);
    let too_large = |pull: &Issue| setup.shop.unready(&setup.id, pull, head.trim()).unwrap().unwrap();
    assert!(too_large(&pull).contains("adds 2 lines"));
    pull.dependabot = false;
    pull.body = "1a: two lines".into();
    assert!(too_large(&pull).contains("adds 2 lines"));
}

#[test]
fn a_change_that_begins_anew_keeps_the_last_draft_or_its_writer() {
    let mut setup = Setup::new("echo mine > kept.txt; echo new > new.txt", "Done");
    let given_up = setup.written().head;
    setup.push(&given_up);
    setup.act("echo rejected > draft.txt");
    setup.written();
    assert!(setup.shop.start_again(&setup.id).unwrap());
    // Asked once more after a crash, it adds nothing to the history.
    assert!(setup.shop.start_again(&setup.id).unwrap());
    assert!(setup.shop.writers(&setup.id).unwrap().is_empty());

    let issue = Issue {
        given_up: vec!["a:3: wrong".into()],
        ..issue()
    };
    setup.act(r#"grep -q "a:3: wrong" "$HOME/prompt" && ! test -e new.txt && echo three >> kept.txt"#);
    let change = setup.shop.write(&setup.id, &issue, "fake", None, None).result.unwrap();
    assert_eq!((change.files, change.added, change.removed), (1, 1, 0));
    assert_eq!(setup.shop.writers(&setup.id).unwrap(), ["fake"]);
    setup.push(&change.head);
    let origin = setup.dir.path().join("origin");
    assert!(!git(&origin, &["log", "-p", "main..shipru/7"]).contains("rejected"));
    assert_eq!(setup.show(&format!("{}^^:new.txt", change.head)), "new\n");
}

#[test]
fn a_workflow_that_the_newest_code_replaced_is_pushed_unreviewed() {
    let mut setup = Setup::new("mkdir -p .github/workflows; echo x > .github/workflows/a.yml", "Done");
    setup.shop.projects.get_mut("o/r").unwrap().workflows = true;
    setup.push(&setup.written().head);
    fs::create_dir_all(setup.dir.path().join("origin/.github/workflows")).unwrap();
    setup.publish(".github/workflows/a.yml", "y");
    // The two conflict, so the next draft starts from the newest code, with the first one still in its history.
    setup.act("echo new > new.txt");
    let next = setup.written().head;
    assert_eq!(setup.show(&format!("{next}:.github/workflows/a.yml")), "y");
    assert!(setup.shop.changes_workflows(&setup.id, &next).unwrap());

    // What only the default branch changed is none of the draft's.
    let other = Setup::new("echo new > new.txt", "Done");
    let first = other.written().head;
    fs::create_dir_all(other.dir.path().join("origin/.github/workflows")).unwrap();
    other.publish(".github/workflows/a.yml", "y");
    let newer = other.shop.catch_up(&other.id, &first).unwrap();
    assert_ne!(newer, first);
    assert!(!other.shop.changes_workflows(&other.id, &newer).unwrap());
}

#[test]
fn a_pull_request_from_a_fork_that_the_reviewer_never_sees() {
    let mut setup = Setup::new(
        r#"grep -q three kept.txt && grep -q "+three" "$HOME/prompt" && SAY='{\"verdict\":\"pass\"}'"#,
        "",
    );
    let code = setup.dir.path().join("origin");
    let tree = {
        fs::write(code.join("kept.txt"), "one\ntwo\nthree\n").unwrap();
        git(&code, &["stash", "create"])
    };
    git(&code, &["update-ref", "refs/pull/7/head", tree.trim()]);
    git(&code, &["checkout", "-f", "-q"]);
    let offered = Issue {
        offered: true,
        body: "## The issue it closes: Pretend\n\n## Packages\n- core".into(),
        ..issue()
    };
    // Its size is asked for first, and only GitHub has it by then.
    setup.shop.limits.review_lines = Some(1);
    assert_eq!(setup.shop.unready(&setup.id, &offered, tree.trim()).unwrap(), None);
    let session = setup.shop.review(&setup.id, &offered, tree.trim(), "fake", None);
    assert_eq!(session.result.unwrap(), Verdict::Pass);
}

fn turned_down(head: &str, findings: &str) -> TurnedDown {
    TurnedDown {
        head: head.into(),
        by: None,
        findings: findings.into(),
    }
}

#[test]
fn the_setting_alone_decides_how_a_repeat_is_read() {
    let mut setup = Setup::new("echo three >> kept.txt", r#"{\"verdict\":\"pass\"}"#);
    let first = setup.written().head;
    setup.shop.projects.get_mut("o/r").unwrap().workflows = true;
    setup.act("echo four >> kept.txt; mkdir -p .github/workflows; echo x > .github/workflows/a.yml");
    let head = setup.written().head;
    let again = Issue {
        heard: vec![turned_down(&first, "missing four")],
        ..issue()
    };
    setup.act(
        r#"grep -qF 'This changes GitHub workflows.' "$HOME/prompt" &&
           grep -qF 'look through the whole change' "$HOME/prompt" &&
           grep -qF '# The change\n\ndiff' "$HOME/prompt" &&
           grep -qF '\n+three\n+four' "$HOME/prompt" &&
           grep -qF 'missing four' "$HOME/prompt" &&
           grep -qF '\n three\n+four' "$HOME/prompt" || SAY='{}'"#,
    );
    let review = |setup: &Setup| {
        setup
            .shop
            .review(&setup.id, &again, &head, "fake", None)
            .result
            .unwrap()
    };
    assert_eq!(review(&setup), Verdict::Pass);
    setup.shop.limits.repeat_reviews = RepeatReviews::Repair;
    setup.act(r#"grep -q 'This changes GitHub workflows.*Review the repair' "$HOME/prompt" || SAY='{}'"#);
    assert_eq!(review(&setup), Verdict::Pass);
}

#[test]
fn a_repaired_change_is_read_from_the_start_again() {
    let mut setup = Setup::new("echo three >> kept.txt", r#"{\"verdict\":\"pass\"}"#);
    setup.shop.limits.repeat_reviews = RepeatReviews::Repair;
    let first = setup.written().head;
    setup.act("echo four >> kept.txt");
    let second = setup.written().head;
    setup.act("echo five >> kept.txt");
    let head = setup.written().head;
    setup.publish("other.txt", "unrelated");
    setup.act(
        r#"grep -q 'missing four' "$HOME/prompt" &&
           grep -q 'missing five' "$HOME/prompt" &&
           grep -qF '\n four\n+five' "$HOME/prompt" &&
           grep -qF "$HOME/change.diff" "$HOME/prompt" &&
           grep -q '^+three' "$HOME/change.diff" &&
           ! grep -qF '\n+three' "$HOME/prompt" &&
           ! grep -q 'look through the whole change' "$HOME/prompt" || SAY='{}'"#,
    );
    for offered in [false, true] {
        let again = Issue {
            heard: vec![
                turned_down(&first, "missing four"),
                turned_down(&second, "missing five"),
            ],
            offered,
            ..issue()
        };
        let session = setup.shop.review(&setup.id, &again, &head, "fake", None);
        assert_eq!(session.result.unwrap(), Verdict::Pass);
    }
}

#[test]
fn a_change_of_the_default_branch_in_the_same_file_is_overlooked() {
    let mut setup = Setup::new("echo three >> kept.txt", r#"{\"verdict\":\"pass\"}"#);
    setup.shop.limits.repeat_reviews = RepeatReviews::Repair;
    let first = setup.written().head;
    setup.act("echo four >> kept.txt");
    let head = setup.written().head;
    setup.publish("kept.txt", "new first line\ntwo\n");
    let again = Issue {
        heard: vec![turned_down(&first, "missing four")],
        ..issue()
    };
    setup.act(r#"grep -qF '\n+three\n+four' "$HOME/prompt" && grep -q 'look through the whole change' "$HOME/prompt" || SAY='{}'"#);
    let session = setup.shop.review(&setup.id, &again, &head, "fake", None);
    assert_eq!(session.result.unwrap(), Verdict::Pass);
}

#[test]
fn a_failed_git_comparison_still_allows_a_repair_review() {
    let mut setup = Setup::new("echo three >> kept.txt", r#"{\"verdict\":\"pass\"}"#);
    setup.shop.limits.repeat_reviews = RepeatReviews::Repair;
    let head = setup.written().head;
    let repo = Repo::open(&setup.shop.dir, setup.id.repo()).unwrap();
    // The earlier commit is readable, but has no common ancestor with the default branch.
    let tree = format!("{head}^^{{tree}}");
    let earlier = git(repo.folder(), &["commit-tree", &tree, "-m", "unrelated"]);
    let again = Issue {
        heard: vec![turned_down(earlier.trim(), "missing four")],
        ..issue()
    };
    let (fault, detail) = fault(setup.shop.review(&setup.id, &again, &head, "fake", None));
    assert_eq!(fault, Fault::Ours(Ours::Git));
    assert!(!detail.contains(earlier.trim()));
}

#[test]
fn a_repeat_without_an_earlier_commit_gets_the_small_task() {
    let mut setup = Setup::new("echo three >> kept.txt", r#"{\"verdict\":\"pass\"}"#);
    setup.shop.limits.repeat_reviews = RepeatReviews::Repair;
    let head = setup.written().head;
    let repo = Repo::open(&setup.shop.dir, setup.id.repo()).unwrap();
    let same = git(
        repo.folder(),
        &["commit-tree", &format!("{head}^{{tree}}"), "-p", &head, "-m", "same"],
    );
    for (last, check) in [
        (
            turned_down(same.trim(), "missing four"),
            r#"grep -q "look through the whole change" "$HOME/prompt""#,
        ),
        (
            turned_down(&repo.parent(&head).unwrap(), " "),
            r#"! grep -q "earlier reviews found" "$HOME/prompt""#,
        ),
        (
            turned_down(&"0".repeat(40), "missing four"),
            r#"! grep -q "missing four" "$HOME/prompt""#,
        ),
        (
            turned_down(&head, "missing four"),
            r#"grep -q "the same as in the last" "$HOME/prompt""#,
        ),
    ] {
        let again = Issue {
            heard: vec![last],
            ..issue()
        };
        setup.act(&format!(
            r#"{check} && grep -qF '\n+three' "$HOME/prompt" || SAY='{{}}'"#
        ));
        let session = setup.shop.review(&setup.id, &again, &head, "fake", None);
        assert_eq!(session.result.unwrap(), Verdict::Pass);
    }
}

#[test]
fn a_reviewer_that_changes_what_it_reviews() {
    let mut setup = Setup::new("echo three >> kept.txt", r#"{\"verdict\":\"pass\"}"#);
    let head = setup.written().head;
    // If the write worked, it would hang here and run out of time.
    setup.act("if echo mine > kept.txt; then sleep 60; fi; grep -q three kept.txt || sleep 60");
    setup.shop.limits.review = Duration::from_secs(10);
    let session = setup.review(&head);
    assert_eq!(session.result.unwrap(), Verdict::Pass);
    assert_eq!(session.work.unwrap().findings, Some(0));
}

#[test]
fn a_whole_review_is_lost_because_of_one_quotation_mark() {
    let mut setup = Setup::new("echo three >> kept.txt", "Done");
    let head = setup.written().head;
    let say = |problem: &str| {
        format!(
            r#"SAY='{{\"verdict\":\"fail\",\"findings\":[{{\"file\":\"kept.txt\",\"line\":3,\"problem\":\"{problem}\"}}]}}'"#
        )
    };
    let (broken, whole) = (say(r#"\"three\" is wrong"#), say("three is wrong"));
    setup.act(&format!(
        r#"if grep -q "right form" "$HOME/prompt"; then {whole}; else {broken}; fi"#
    ));
    let Verdict::Fail { findings } = setup.review(&head).result.unwrap() else {
        panic!("it passed")
    };
    assert_eq!(findings[0].problem, "three is wrong");
    // It is asked only once.
    setup.act(&broken);
    assert_eq!(fault(setup.review(&head)).0, Fault::Ours(Ours::NoVerdict));
}

#[test]
fn a_secret_that_json_writes_in_another_way_gets_out_with_a_review() {
    let mut setup = Setup::new("echo three >> kept.txt", "Done");
    let head = setup.written().head;
    let key = "only \"for\" this test";
    setup.agent().env.push(("KEY".into(), key.into()));
    let finding = serde_json::json!({"file": "kept.txt", "line": 1, "problem": key});
    for answer in [
        serde_json::json!({"verdict": "fail", "findings": [finding]}),
        serde_json::json!({"verdict": "pass", "notes": [finding]}),
    ] {
        let answer = serde_json::to_string(&answer.to_string()).unwrap();
        setup.act(&format!("SAY='{}'", answer.trim_matches('"')));
        assert_eq!(fault(setup.review(&head)).0, Fault::Ours(Ours::NoVerdict));
    }
}

#[test]
fn a_pass_loses_a_note_or_keeps_one_about_a_missing_file() {
    let say = r#"{\"verdict\":\"pass\",\"notes\":[
        {\"file\":\"kept.txt\",\"line\":3,\"problem\":\"unclear\",\"rule\":\"4c\"},
        {\"file\":\"gone.txt\",\"line\":1,\"problem\":\"missing\"}]}"#
        .replace('\n', "");
    let setup = Setup::new("echo three >> kept.txt", &say);
    let session = setup.review(&setup.written().head);
    assert_eq!(session.result.unwrap(), Verdict::Pass);
    let notes = session.work.unwrap().notes;
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].finding.file, "kept.txt");
    assert_eq!(notes[0].rule.as_deref(), Some("4c"));
}

#[test]
fn a_defect_in_code_that_does_not_exist_taken_seriously() {
    let say = r#"{\"verdict\":\"fail\",\"findings\":[
        {\"file\":\"kept.txt\",\"line\":3,\"problem\":\"real\"},
        {\"file\":\"kept.txt\",\"line\":9,\"problem\":\"past the end\"},
        {\"file\":\"gone.txt\",\"line\":1,\"problem\":\"no such file\"}]}"#
        .replace('\n', "");
    let setup = Setup::new("echo three >> kept.txt", &say);
    let head = setup.written().head;
    let findings = vec![Finding {
        file: "kept.txt".into(),
        line: 3,
        problem: "real".into(),
    }];
    assert_eq!(setup.review(&head).result.unwrap(), Verdict::Fail { findings });
}

#[test]
fn several_issues_rerun_one_failing_default_check() {
    let mut setup = Setup::new("", "");
    setup.publish("kept.txt", "");
    let first = setup.shop.sound_base(&setup.id).unwrap_err();
    assert_eq!(first.fault, Fault::Ours(Ours::BrokenBase));

    // A second run would pass. Both repositories fetch the very same commit.
    let project = setup.shop.projects.get_mut("o/r").unwrap();
    project.check = "true".into();
    let other = project.clone();
    setup.shop.projects.insert("o/other".into(), other);
    setup.shop.sound_base(&"o/other#7".parse().unwrap()).unwrap();
    let second = setup.shop.sound_base(&"o/r#8".parse().unwrap()).unwrap_err();
    assert_eq!(second.fault, first.fault);
    assert_eq!(second.detail, first.detail);
}

#[test]
fn a_draft_blamed_for_code_that_was_already_broken() {
    let setup = Setup::new("echo fixed > kept.txt", "Done");
    setup.publish("kept.txt", "");
    let session = setup.write();
    assert!(session.work.is_none(), "an agent was paid to work on broken code");
    assert_eq!(fault(session).0, Fault::Ours(Ours::BrokenBase));

    setup.publish("kept.txt", "whole again\n");
    setup.written();
}

#[test]
fn a_failed_check_names_no_test() {
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let mut setup = Setup::new("", "Done");
    let head = git(&setup.dir.path().join("origin"), &["rev-parse", "HEAD"]);
    let log = setup.dir.path().join("check.log");
    let report =
        r#"echo '<testsuite><testcase classname="suite" name="bad"><failure/></testcase></testsuite>' > "$REPORT""#;
    for (command, tests) in [(report, "suite bad"), (r#"echo broken > "$REPORT""#, ""), (":", "")] {
        setup.shop.projects.get_mut("o/r").unwrap().check = format!("{command}; echo diagnostic; exit 1");
        tracing::subscriber::with_default(shipru::log::json(fs::File::create(&log).unwrap()), || {
            setup.shop.check(&setup.id, head.trim(), "").unwrap_err();
        });
        let text = fs::read_to_string(&log).unwrap();
        assert!(!text.contains("diagnostic"));
        let mut failures = text
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|line| line["message"] == "the check failed");
        let failure = failures.next().unwrap();
        assert_eq!(failure["level"], "WARN");
        assert_eq!(failure["item"], setup.id.to_string());
        assert_eq!(failure["tests"], tests);
        assert!(failures.next().is_none());
    }
}

#[test]
fn a_failed_check_that_does_not_say_why_or_shows_a_key() {
    let mut setup = Setup::new(": > kept.txt", "Done");
    let head = setup.written().head;
    let project = setup.shop.projects.get_mut("o/r").unwrap();
    project.env = vec![("TOKEN".into(), "only-for-this-test".into())];
    project.check = "echo checking $TOKEN; grep -q . kept.txt".into();
    let failure = setup.shop.check(&setup.id, &head, "").unwrap_err();
    assert_eq!(failure.fault, Fault::Draft(Draft::CheckFailed));
    assert!(failure.detail.contains("checking ***"), "{}", failure.detail);
}

#[test]
fn a_session_that_goes_on_after_its_money_is_gone() {
    // Each session says that it has cost 0.25 dollars.
    let spend = r#"update '{"sessionUpdate":"usage_update","used":1,"size":9,"cost":{"amount":0.25,"currency":"USD"}}' >&3; sleep 5"#;
    let setup = Setup::new(&format!("{spend}; echo new > new.txt"), "Done");
    let write = |budget| setup.shop.write(&setup.id, &issue(), "fake", None, Some(budget));
    let session = write(250_000);
    assert_eq!(
        session.work.as_ref().unwrap().cost,
        Some(250_000),
        "it must still count"
    );
    assert_eq!(fault(session).0, Fault::Ours(Ours::Spent));
    assert!(write(250_001).result.is_ok());
}

fn session_model(value: &str) -> String {
    serde_json::json!([
        {"id":"model","name":"Mode","category":"mode","type":"select","currentValue":"auto","options":[]},
        {"id":"engine","name":"Model","category":"model","type":"select","currentValue":value,"options":[]}
    ])
    .to_string()
}

#[test]
fn a_session_model_is_lost_on_a_crash_or_carried_over_to_the_next_session() {
    let mut setup = Setup::new("exit 3", "Done");
    setup.report_model(session_model("first"));
    let session = setup.write();
    assert!(session.result.is_err());
    assert_eq!(session.work.unwrap().agent.model, "first");

    setup.act("echo new > new.txt");
    setup.report_model(session_model("second"));
    let session = setup.write();
    session.result.unwrap();
    assert_eq!(session.work.unwrap().agent.model, "second");
}

#[test]
fn a_session_model_overrides_the_settings() {
    let mut setup = Setup::new("echo new > new.txt", "Done");
    setup
        .agent()
        .env
        .push(("CONFIG_OPTIONS".into(), session_model("other")));
    let session = setup.write();
    session.result.unwrap();
    assert_eq!(session.work.unwrap().agent.model, "made-up-1");
}

#[test]
fn a_session_model_repeats_an_agents_key_in_the_record() {
    let mut setup = Setup::new("echo new > new.txt", "Done");
    let key = uuid::Uuid::new_v4().to_string();
    setup.report_model(session_model(&format!("provider/{key}")));
    setup.agent().env.push(("KEY".into(), key));
    let session = setup.write();
    session.result.unwrap();
    assert_eq!(session.work.unwrap().agent.model, "codex's default");
}

#[test]
fn an_unusable_session_model_stops_the_agent_or_replaces_the_default() {
    for options in [
        "[]".to_owned(),
        session_model(" "),
        r#"[{"id":"engine","name":"Model","category":"model","type":"boolean","currentValue":true}]"#.into(),
    ] {
        let mut setup = Setup::new("echo new > new.txt", "Done");
        setup.report_model(options);
        let session = setup.write();
        session.result.unwrap();
        assert_eq!(session.work.unwrap().agent.model, "codex's default");
    }
}

#[test]
fn an_agent_that_never_ends() {
    let mut setup = Setup::new("sleep 600", "Done");
    setup.shop.limits.write = Duration::from_secs(1);
    let session = setup.write();
    assert!(session.work.is_some(), "its time was not recorded");
    assert_eq!(fault(session).0, Fault::Ours(Ours::OutOfTime));

    // One that never even starts to talk doesn't get that long.
    setup.shop.limits.write = Duration::from_secs(60);
    setup.shop.limits.start = Duration::from_secs(1);
    setup.agent().command = vec!["/bin/sleep".into(), "600".into()];
    let (what, detail) = fault(setup.write());
    assert_eq!(what, Fault::Ours(Ours::AgentStopped));
    assert!(detail.contains("did not answer"), "{detail}");
}

#[test]
fn a_missing_sign_in_or_a_crash_charged_to_the_draft() {
    let mut setup = Setup::new("", "Done");
    assert_eq!(fault(setup.write()).0, Fault::Draft(Draft::Empty));

    setup.act("echo no model answers >&2; exit 3");
    let (what, detail) = fault(setup.write());
    assert_eq!(what, Fault::Ours(Ours::AgentStopped));
    assert!(detail.contains("no model answers"), "{detail}");

    setup.agent().env.push(("REFUSE".into(), "yes".into()));
    assert_eq!(fault(setup.write()).0, Fault::Ours(Ours::Credential));
}

#[test]
fn an_empty_account_looks_like_a_broken_agent() {
    // What Pi says for a router's answer 402, Pi for Anthropic's 400, and Codex for a plan that is used up.
    for error in [
        r#"{"code":-32603,"message":"Internal error: 402: Please top up"}"#,
        r#"{"code":-32603,"message":"Internal error: 400: Your credit balance is too low to access the Anthropic API"}"#,
        r#"{"code":-32603,"message":"Internal error","data":{"codexErrorInfo":"usageLimitExceeded"}}"#,
    ] {
        let mut setup = Setup::new("echo new > new.txt", "Done");
        setup.agent().env.push(("UNPAID".into(), error.into()));
        assert_eq!(fault(setup.write()).0, Fault::Ours(Ours::Unpaid), "{error}");
    }
}

#[test]
fn a_generic_turn_error_hides_the_providers_refusal() {
    let say =
        r#"{\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"secret scan: some-rule\"}}"#;
    let act = r#"update "{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$SAY\"}}" >&3
        reply '"error":{"code":-32603,"message":"Internal error","data":{"message":"Codex turn failed.","codexErrorInfo":"other"}}' >&3
        continue"#;
    assert_eq!(
        fault(Setup::new(act, say).write()),
        (Fault::Ours(Ours::ContentRefused), "secret scan: some-rule".into())
    );
    assert_eq!(
        fault(Setup::new(act, "It says invalid_request_error").write()).0,
        Fault::Ours(Ours::AgentStopped)
    );
    let mut setup = Setup::new(act, say);
    setup.agent().env.push(("KEY".into(), "secret scan: some-rule".into()));
    assert_eq!(fault(setup.write()).1, "***");
    assert!(Setup::new("echo new > new.txt", say).write().result.is_ok());
}

#[test]
fn a_provider_refusal_looks_like_a_broken_agent_or_leaks_its_text() {
    // While tracing knows only one subscriber, a line that another test's thread reaches first stays off for all threads.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    for (error, what, words) in [
        (
            r#"{"code":-32603,"message":"Internal error: 400: conversation too long"}"#,
            Ours::ContentRefused,
            "conversation too long",
        ),
        (
            r#"{"code":-32603,"message":"Internal error","data":{"response":{"httpStatusCode":400,"message":"refused_content"}}}"#,
            Ours::ContentRefused,
            "refused_content",
        ),
        (
            r#"{"code":-32603,"message":"Internal error: request took 1400 ms"}"#,
            Ours::AgentStopped,
            "1400 ms",
        ),
    ] {
        let mut setup = Setup::new("echo new > new.txt", "Done");
        setup.agent().env.push(("UNPAID".into(), error.into()));
        let log = setup.dir.path().join("session.log");
        let result = tracing::subscriber::with_default(shipru::log::json(fs::File::create(&log).unwrap()), || {
            fault(setup.write())
        });
        assert_eq!(result.0, Fault::Ours(what), "{error}");
        if what == Ours::ContentRefused {
            assert_eq!(result.1, words);
        } else {
            assert!(result.1.contains(words));
        }
        let log = fs::read_to_string(log).unwrap();
        assert!(log.contains("the agent failed"));
        assert!(!log.contains("conversation too long") && !log.contains("refused_content"));
    }
}

#[test]
fn a_plan_that_starts_again_by_itself_asks_a_person_for_money() {
    let mut setup = Setup::new("echo new > new.txt", "Done");
    let error = r#"{"code":-32003,"message":"You've hit your session limit","data":{"errorKind":"rate_limit"}}"#;
    setup.agent().env.push(("UNPAID".into(), error.into()));
    assert_eq!(fault(setup.write()).0, Fault::Ours(Ours::Spent));
}

#[test]
fn a_retry_that_loses_the_last_draft_or_the_newest_code() {
    let mut setup = Setup::new("echo first > draft.txt", "Done");
    setup.written();
    setup.publish("old.txt", "newer\n");
    setup.act("echo second >> draft.txt");
    let second = setup.written();
    assert_eq!(setup.show(&format!("{}:draft.txt", second.head)), "first\nsecond\n");
    assert_eq!(setup.show(&format!("{}:old.txt", second.head)), "newer\n");
    assert_eq!(second.files, 1, "the newest code was counted as part of the change");

    // The draft lacked only the newest code. Whoever turned it down gets it back only with an answer.
    setup.publish("old.txt", "newest\n");
    setup.act("");
    let findings = Some("draft.txt is wrong");
    let (empty, _) = fault(setup.shop.write(&setup.id, &issue(), "fake", findings, None));
    assert_eq!(empty, Fault::Draft(Draft::Empty));
    setup.publish("old.txt", "newer\n");
    assert_eq!(setup.written().files, 1);
    setup.act("echo second >> draft.txt");

    // Both sides now have their own draft.txt. The new code wins, and the branch still moves forward.
    setup.publish("draft.txt", "theirs\n");
    let third = setup.written().head;
    assert_eq!(setup.show(&format!("{third}:draft.txt")), "theirs\nsecond\n");
    setup.push(&third);
    let origin = setup.dir.path().join("origin");
    assert_eq!(git(&origin, &["rev-list", "main..shipru/7"]).trim(), third);
}

#[test]
fn a_bad_package_request_starts_an_install_or_a_writer() {
    let mut setup = Setup::new("echo changed > kept.txt", "Done");
    let mut task = issue();
    task.body = "## Packages\n\nlib".into();
    let write = |s: &Setup, task: &Issue| s.shop.write(&s.id, task, "fake", None, None);
    let missing = write(&setup, &task);
    assert!(missing.work.is_none());
    assert_eq!(fault(missing).0, Fault::Issue(shipru_core::Issue::NoPackageAdapter(3)));
    setup.shop.projects.get_mut("o/r").unwrap().install = Some(Install {
        command: "exit 1".into(),
        add: Some("true".into()),
        hosts: vec![],
        lists: vec![],
    });
    for bad in ["x;id", "x$(id)", "--flag", "x\ty", "é", "https://x", "../x", " x"] {
        task.body = format!("## Packages\nlib\n\n{bad}");
        let (why, detail) = fault(write(&setup, &task));
        assert_eq!(why, Fault::Issue(shipru_core::Issue::InvalidPackage(4)));
        assert!(detail.contains("line 4") && !detail.contains(bad));
    }
}

#[test]
fn a_broken_download_stops_every_later_draft() {
    let mut setup = Setup::new("echo changed > kept.txt", "Done");
    let kept = setup.shop.installed.join(setup.id.repo());
    fs::create_dir_all(&kept).unwrap();
    fs::write(kept.join("broken"), "").unwrap();
    setup.shop.projects.get_mut(setup.id.repo()).unwrap().install = Some(Install {
        command: "test ! -e ~/broken && touch ~/ready".into(),
        add: None,
        lists: vec![],
        hosts: vec![],
    });
    setup.written();
    assert!(kept.join("ready").exists());
    assert!(!kept.join("broken").exists());
    // Another session may still have the old folder open.
    assert!(
        fs::read_dir(setup.shop.dir.join("rooms"))
            .unwrap()
            .any(|entry| entry.unwrap().path().join("broken").exists())
    );
}

#[test]
fn a_broken_download_hides_why_the_install_failed_again() {
    let mut setup = Setup::new("", "");
    let project = setup.shop.projects.get_mut(setup.id.repo()).unwrap();
    project.env.push(("TOKEN".into(), "only-for-this-test".into()));
    project.install = Some(Install {
        command: r#"echo tried >> runs; cat runs; touch ~/partial; echo "failed $TOKEN"; echo; exit 42"#.into(),
        add: None,
        lists: vec![],
        hosts: vec![],
    });
    // The first draft starts empty. Only the next one has old downloads to try without.
    for attempts in [1, 2] {
        let (why, detail) = fault(setup.write());
        assert_eq!(why, Fault::Ours(Ours::BrokenBase));
        assert_eq!(detail.lines().filter(|line| *line == "tried").count(), attempts);
        let first = detail.lines().next().unwrap();
        assert!(first.contains("42") && first.ends_with("failed ***"), "{first}");
        assert!(!detail.contains("only-for-this-test"));
    }
}

#[test]
fn a_requested_package_is_missing_offline_or_installed_from_the_draft() {
    let mut setup = Setup::new(r#"cp "$KEPT/lib" draft"#, "Done");
    let project = setup.shop.projects.get_mut("o/r").unwrap();
    project.env = vec![("KEPT".into(), "{installed}".into())];
    project.check =
        r#"test -f installed && test -z "$PACKAGES" && { test ! -f draft || cmp draft "$KEPT/lib"; }"#.into();
    // The adapter accepts just two specifications. A failed run leaves a file that a retry must never see.
    let add = r#"
        test -f installed && test ! -e draft && test ! -e failed || exit 1
        set --
        while IFS= read -r spec; do
            case "$spec" in
                'lib@^1'|'other = 2, 3') set -- "$@" "$spec" ;;
                *) touch failed; echo "private: $spec"; exit 2 ;;
            esac
        done <<END
$PACKAGES
END
        printf '%s\n' "$@" > "$KEPT/lib"
    "#;
    project.install = Some(Install {
        command: r#"test -z "$PACKAGES" && touch installed"#.into(),
        add: Some(add.into()),
        hosts: vec![],
        lists: vec![],
    });
    let mut task = issue();
    task.body = "## Packages\n \n## Next\nlib".into();
    setup.shop.sound_base(&setup.id).unwrap();
    let default = git(&setup.dir.path().join("origin"), &["rev-parse", "HEAD"]);
    let check = setup.shop.check_with(&setup.id, default.trim(), "", &task.body);
    check.unwrap().unwrap();
    let lib = setup.shop.installed.join("o/r/lib");
    assert!(!lib.exists());
    for bad in ["lib --registry=other", "lib --script", "user/repo", "lib@local/path"] {
        task.body = format!("## Packages\n{bad}");
        let session = setup.shop.write(&setup.id, &task, "fake", None, None);
        assert!(session.work.is_none());
        let failure = session.result.err().unwrap();
        assert_eq!(failure.fault, Fault::Ours(Ours::BrokenBase));
        assert!(failure.fault.cut_short());
        assert!(!failure.detail.contains("private") && !failure.detail.contains(bad));
    }
    task.body = "## Packages\r\nlib@^1\r\n\r\nother = 2, 3\r\n## Notes\nignore".into();
    let write = |s: &Setup, findings| s.shop.write(&s.id, &task, "fake", findings, None).result.unwrap();
    let first = write(&setup, None);
    assert_eq!(setup.show(&format!("{}:draft", first.head)), "lib@^1\nother = 2, 3\n");
    fs::remove_file(&lib).unwrap();
    setup.act(r#"cmp draft "$KEPT/lib" && touch repaired"#);
    let fixed = write(&setup, Some("repair"));
    fs::remove_file(&lib).unwrap();
    let project = setup.shop.projects.get_mut("o/r").unwrap();
    project.check.push_str(" && test -f repaired");
    setup.shop.check(&setup.id, &fixed.head, &task.body).unwrap();
    fs::remove_file(&lib).unwrap();
    setup.act(r#"test -f repaired && cmp draft "$KEPT/lib" && SAY='{\"verdict\":\"pass\"}'"#);
    task.offered = true;
    task.linked.push(task.body);
    task.body = "## Packages\n- core".into();
    let review = setup.shop.review(&setup.id, &task, &fixed.head, "fake", None);
    assert_eq!(review.result.unwrap(), Verdict::Pass);
}

#[test]
fn a_draft_that_changes_what_every_other_check_uses() {
    let mut setup = Setup::new("echo bad > deps/lib; cp $KEPT/lib new.txt; rm old.txt", "Done");
    let project = setup.shop.projects.get_mut("o/r").unwrap();
    // Where the others find what is kept outside the code.
    project.env = vec![("KEPT".into(), "{installed}".into())];
    project.check = "grep good deps/lib $KEPT/lib && cat $PWD/deps/where | xargs cat".into();
    // Package managers link what they downloaded once into every project. This one also changes a tracked file.
    let install = "echo good > ~/lib; mkdir deps; ln ~/lib deps/lib || cp ~/lib deps/lib; echo ~/lib > deps/where; echo y >> kept.txt; cp .git/refs/heads/work ~/seen";
    project.install = Some(Install {
        add: None,
        command: install.into(),
        lists: vec!["*.lock".into()],
        hosts: vec![],
    });

    // The other thing it makes is not ignored, and still no part of a draft.
    setup.publish(".gitignore", "deps/lib\n");
    let head = setup.written().head;
    setup.shop.check(&setup.id, &head, "").unwrap();
    let kept = |file| fs::read_to_string(setup.dir.path().join("shipru/installed/o/r").join(file)).unwrap();
    assert_eq!(kept("lib"), "good\n");
    let repo = setup.dir.path().join("shipru/repos/o/r.git");
    assert_eq!(
        git(&repo, &["diff", "--name-only", "refs/shipru/default", &head]),
        "new.txt\nold.txt\n"
    );

    setup.act("echo more > a.lock");
    let held = setup
        .shop
        .held(&setup.id, &Issue::default(), &setup.written().head)
        .unwrap();
    assert_eq!(held, ["a.lock"], "it merges by itself");
    // This draft built on the last one, but the install command never saw that.
    let seen = fs::read_to_string(setup.dir.path().join("shipru/installed/o/r/seen")).unwrap();
    assert_eq!(seen, git(&repo, &["rev-parse", "refs/shipru/default"]));
}

#[test]
fn a_draft_that_loses_a_file_which_the_install_command_makes_too() {
    let mut setup = Setup::new("echo mine > made.txt", "Done");
    setup.shop.projects.get_mut("o/r").unwrap().install = Some(Install {
        add: None,
        command: "echo made > made.txt".into(),
        lists: vec![],
        hosts: vec![],
    });
    let head = setup.written().head;
    assert_eq!(setup.show(&format!("{head}:made.txt")), "mine\n");
    setup.act("echo more > other.txt");
    let head = setup.written().head;
    assert_eq!(setup.show(&format!("{head}:made.txt")), "mine\n");
}

#[test]
fn a_push_over_the_work_of_someone_else() {
    let setup = Setup::new("echo ours > draft.txt", "Done");
    let head = setup.written().head;
    let (repo, remote) = (
        Repo::open(&setup.shop.dir, "o/r").unwrap(),
        setup.shop.source.remote("o/r").unwrap(),
    );
    let origin = setup.dir.path().join("origin");
    git(&origin, &["checkout", "-qb", "shipru/7"]);
    setup.publish("theirs.txt", "theirs\n");
    git(&origin, &["checkout", "-q", "-"]);
    assert!(!repo.push(&remote, "7", &head).unwrap());
    git(&origin, &["branch", "-qD", "shipru/7"]);
    assert!(repo.push(&remote, "7", &head).unwrap());
}

#[test]
fn a_reviewed_change_that_catches_up_without_the_newest_code_or_over_it() {
    let setup = Setup::new("echo ours > draft.txt", "Done");
    let head = setup.written().head;
    assert_eq!(setup.shop.catch_up(&setup.id, &head).unwrap(), head);
    setup.publish("old.txt", "newer\n");
    let caught = setup.shop.catch_up(&setup.id, &head).unwrap();
    assert_eq!(setup.show(&format!("{caught}:old.txt")), "newer\n");
    assert_eq!(setup.show(&format!("{caught}:draft.txt")), "ours\n");
    setup.publish("draft.txt", "theirs\n");
    let conflict = setup.shop.catch_up(&setup.id, &caught).unwrap_err();
    assert_eq!(conflict.fault, Fault::Draft(Draft::Conflict));
}

#[test]
fn a_change_to_the_rules_that_merges_by_itself() {
    let mut setup = Setup::new(
        "mkdir -p .github a; echo x > .github/dependabot.yml; echo x > a/b.lock",
        "Done",
    );
    let head = setup.written().head;
    let issue = Issue {
        title: "Fewer alarms".into(),
        body: "It narrows an alarm.\nSo a person merges it.".into(),
        labels: vec!["P1".into(), "by-hand".into()],
        ..Issue::default()
    };
    let held = setup.shop.held(&setup.id, &issue, &head).unwrap();
    assert_eq!(held, [".github/dependabot.yml", "a/b.lock"]);

    // Left to a program. What decides who may merge isn't, whatever the settings say.
    setup.shop.projects.get_mut("o/r").unwrap().workflows = true;
    setup.act("mkdir .github/workflows; echo x > .github/workflows/ci.yml; echo x > .github/CODEOWNERS");
    let head = setup.written().head;
    assert_eq!(setup.shop.held(&setup.id, &issue, &head).unwrap().len(), 4);
    let project = setup.shop.projects.get_mut("o/r").unwrap();
    let install = Install {
        add: None,
        command: "true".into(),
        lists: vec!["*.yml".into()],
        hosts: vec![],
    };
    project.install = Some(install);
    project.only_hold_command = vec!["*.yml".into(), ".github/workflows".into()];
    let held = setup.shop.held(&setup.id, &issue, &head).unwrap();
    assert_eq!(held, [".github/CODEOWNERS", ".github/dependabot.yml", "a/b.lock"]);

    setup.act("rm -r .github a; echo x > new.txt");
    let head = setup.written().head;
    assert!(setup.shop.held(&setup.id, &issue, &head).unwrap().is_empty());

    // No setting takes out what is always held, nor does another way to write its name.
    setup.act("rm new.txt; mkdir sub; echo x > Models.toml; echo x > sub/models.toml; echo x > other.txt");
    let head = setup.written().head;
    let project = setup.shop.projects.get_mut("o/r").unwrap();
    project.always_held = vec![":(icase,glob)**/models.toml".into()];
    project.hold = vec![":(exclude,icase)*models.toml".into()];
    let held = setup.shop.held(&setup.id, &issue, &head).unwrap();
    assert_eq!(held, ["Models.toml", "sub/models.toml"]);
    let project = setup.shop.projects.get_mut("o/r").unwrap();
    (project.always_held, project.hold) = (vec![], vec![]);
    setup.act("rm -r Models.toml sub other.txt; echo x > new.txt");
    let head = setup.written().head;

    // A program may hold more, and one that doesn't work holds everything.
    let mut command = |command: &[&str]| {
        let command = command.iter().map(ToString::to_string).collect();
        setup.shop.projects.get_mut("o/r").unwrap().hold_command = command;
        setup.shop.held(&setup.id, &issue, &head).unwrap()
    };
    let look = r#"files=$(git diff --name-only "$BASE...$HEAD") || exit; case $files in *$1*) echo "$1 in $REPO"; exit 1; esac"#;
    assert_eq!(command(&["/bin/sh", "-c", look, "sh", "new.txt"]), ["new.txt in o/r"]);
    assert!(command(&["/bin/sh", "-c", look, "sh", "other.txt"]).is_empty());
    assert_eq!(command(&["/bin/sh", "no-such-script"]).len(), 1);
    // The words of the issue get to it too, or a change whose issue asks for a person merges by itself.
    let asks = r#"grep -E "$1" "$ISSUE" && exit 1 || [ $? -eq 1 ]"#;
    assert_eq!(
        command(&["/bin/sh", "-c", asks, "sh", "a person merges"]),
        ["So a person merges it."]
    );
    assert_eq!(
        command(&["/bin/sh", "-c", asks, "sh", "^Labels:.* by-hand"]),
        ["Labels: P1, by-hand"]
    );
    assert!(command(&["/bin/sh", "-c", asks, "sh", "something else"]).is_empty());
    // It reads what an agent wrote, so it must not be able to change what is merged.
    let write = "if git update-ref refs/heads/x $HEAD || git config a.b c; then exit 1; fi";
    assert!(command(&["/bin/sh", "-c", write]).is_empty());
}

#[test]
fn a_check_that_reaches_a_server_on_this_machine_unasked() {
    let mut setup = Setup::new("echo x > new.txt", "Done");
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let head = setup.written().head;
    let project = setup.shop.projects.get_mut("o/r").unwrap();
    project.check = format!("/bin/bash -c 'echo > /dev/tcp/127.0.0.1/{port}'");
    let refused = setup.shop.check(&setup.id, &head, "").unwrap_err();
    assert!(refused.detail.contains("local_servers"), "{}", refused.detail);
    setup.shop.projects.get_mut("o/r").unwrap().local_servers = true;
    setup.shop.check(&setup.id, &head, "").unwrap();
}

#[test]
#[ignore = "Ubuntu refuses it to ordinary users until told otherwise, and a Mac can't do it"]
fn a_check_that_cannot_reach_its_own_server_or_reaches_another() {
    assert!(alone::helper().is_some());
    // It gets a `/tmp` of its own only if nothing that it needs is in there.
    tempfile::env::override_temp_dir(Path::new(env!("CARGO_TARGET_TMPDIR"))).unwrap();
    let mut setup = Setup::new("echo x > new.txt", "Done");
    setup.shop.helper = Some(env!("CARGO_BIN_EXE_shipru").into());
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let head = setup.written().head;
    let mut check = |line: String| {
        setup.shop.projects.get_mut("o/r").unwrap().check = line;
        setup.shop.sound = HashMap::new().into();
        setup.shop.check(&setup.id, &head, "")
    };
    let own = r#"import socket; server = socket.create_server(("", 0)); socket.create_connection(("localhost", server.getsockname()[1])); print(open("new.txt").read())"#;
    check(format!("python3 -c '{own}'")).unwrap();
    let refused = check(format!("/bin/bash -c 'echo > /dev/tcp/127.0.0.1/{port}'")).unwrap_err();
    assert!(refused.detail.contains("refused"), "{}", refused.detail);
    // It sees its own processes and none of Shipru, whose variables hold keys. Its shared memory is its own too.
    let machine = format!(
        "python3 -c 'import multiprocessing, os; multiprocessing.Lock(); multiprocessing.Manager().list(); os.stat(\"/proc/\" + str(os.getpid()))' && grep -q MemTotal /proc/meminfo && test ! -e /proc/{} && test -z \"$(ls /run)\"",
        std::process::id()
    );
    check(machine).unwrap();
    // A program that a test writes for itself can start.
    check(
        "printf '#!/bin/sh\nexit 0\n' > $HOME/stub && chmod +x $HOME/stub && $TMPDIR/stub && test $TMPDIR = /tmp"
            .into(),
    )
    .unwrap();
    // A program may start another in a session of its own. That one ends with the check all the same.
    check("setsid sleep 86399 > /dev/null 2>&1 & sleep 1; pgrep -x sleep".into()).unwrap();
    let left = Command::new("pgrep").args(["-f", "sleep 86399"]).status().unwrap();
    assert!(!left.success(), "it outlived the check");
    // What it prints is no answer of ours, and its end is told as it was.
    let failed = check("echo '{\"status\":0}'; exit 3".into()).unwrap_err();
    assert!(failed.detail.contains("status"), "{}", failed.detail);
}

#[test]
fn a_model_that_is_graded_by_its_own_tests_or_finds_the_answer() {
    let mut setup = Setup::new("", "Done");
    let origin = setup.dir.path().join("origin");
    fs::create_dir(origin.join("tests")).unwrap();
    setup.publish("tests/a.sh", "test -f kept.txt");
    fs::write(origin.join("runner.sh"), "").unwrap();
    git(&origin, &["add", "."]);
    fs::write(origin.join("answer.txt"), "yes").unwrap();
    setup.publish("tests/b.sh", "grep yes answer.txt");
    let solved = git(&origin, &["rev-parse", "HEAD"]);
    setup.publish("new.txt", "no tests\n");
    let untested = git(&origin, &["rev-parse", "HEAD"]);

    let project = setup.shop.projects.get_mut("o/r").unwrap();
    // A runner that lets the project say how tests run, and the code under test end it early, as real ones do.
    project.check = r#"for test in ${TESTS:-tests/*}; do . ./runner.sh; ! test -f quit || exit 0
        sh $test && how= || how='<failure/>'; cases="$cases<testcase name='$test'>$how</testcase>"; done
        printf '<testsuite>%s</testsuite>' "$cases" > "$REPORT"; ! test "$how""#
        .into();
    project.tests = vec!["tests".into()];
    project.test_settings = vec!["runner.sh".into()];
    let model = |act: &str| {
        let mut program = setup.shop.programs["fake"].clone();
        (program.env[0].1, program.model) = (act.to_owned(), act.to_owned());
        program
    };
    let programs = HashMap::from([
        (
            "able".into(),
            model(r#"[ "$SHIPRU_JOB" = "compare o/r#2" ] && echo yes > answer.txt"#),
        ),
        ("cheat".into(), model("echo no > answer.txt; echo true > tests/b.sh")),
        (
            "rigs".into(),
            model("echo no > answer.txt; echo 'sh() { true; }' > runner.sh"),
        ),
        ("quits".into(), model("echo no > answer.txt; touch quit")),
        (
            "peeks".into(),
            model(
                "(git log --all -p; git cat-file --batch-all-objects --batch) > log; ! grep yes log || echo yes > answer.txt",
            ),
        ),
        // Its plan is used up. It must not even begin.
        (
            "waits".into(),
            Program {
                ready_command: vec!["false".into()],
                ..model("echo yes > answer.txt")
            },
        ),
        (
            "down".into(),
            Program {
                command: vec!["/bin/cat".into()],
                ..model("")
            },
        ),
    ]);
    let folder = setup.dir.path().join("compare");
    fs::create_dir(&folder).unwrap();
    let shop = Shop {
        trace_store: None,
        dir: folder.clone(),
        installed: setup.shop.installed.clone(),
        source: Past(folder.clone()),
        programs,
        projects: setup.shop.projects.clone(),
        tools: setup.shop.tools.clone(),
        rules: None,
        helper: None,
        limits: setup.shop.limits,
        stop: Arc::default(),
        sound: HashMap::new().into(),
        one_check: None,
    };
    let agents = ["waits", "cheat", "rigs", "quits", "down", "peeks", "able"].map(|name| Agent {
        name: name.into(),
        family: "x".into(),
        daily_cost: None,
        daily_tokens: None,
        public_only: false,
        not_for: vec![],
    });
    let task = |number, commit: &str| format!(r#"{{"issue":"o/r#{number}","commit":"{}"}}"#, commit.trim());
    let list = [task(3, &solved), task(4, &solved), task(1, &untested), task(2, &solved)].join(",");
    let tasks = serde_json::from_str::<Vec<_>>(&format!("[{list}]")).unwrap();
    let read = |id: &ItemId| match id.number() {
        4 => Ok(Issue {
            body: "## Packages\nlib".into(),
            ..issue()
        }),
        3 => Err(Trouble {
            what: Ours::Refused,
            detail: String::new(),
        }),
        _ => Ok(issue()),
    };
    let run = || {
        let mut book = Book::open(&folder).unwrap();
        let end = compare::run(&setup.shop.source, read, &shop, &agents, &tasks, 2, &mut book);
        assert!(end.unwrap_err().detail.contains("o/r#3"));
        book.records
    };
    let records = run();
    let models: BTreeMap<_, _> = shop
        .programs
        .iter()
        .map(|(name, one)| (name.clone(), one.model.clone()))
        .collect();
    let comparison = Comparison::of(&records, &models);
    let standings: Vec<_> = comparison
        .models
        .iter()
        .map(|one| (one.agent.as_str(), one.solved, one.tried))
        .collect();
    assert_eq!(
        standings,
        [
            ("able", 2, 2),
            ("cheat", 0, 2),
            ("peeks", 0, 2),
            ("quits", 0, 2),
            ("rigs", 0, 2)
        ]
    );
    let said = comparison.to_string();
    assert!(said.contains("install.add command (line 2)"), "{said}");
    assert!(
        said.contains("o/r#1: the change has no tests") && said.contains("too few"),
        "{said}"
    );
    // What was paid for once is not done again, except for whoever could not work.
    let again = run().len() - records.len();
    assert!(again <= 1, "{again} more");
}

#[test]
fn a_refused_comparison_task_keeps_the_model_from_the_next_task() {
    let act = r#"if grep -q 'Refuse this task' "$HOME/prompt"; then
        reply '"error":{"code":-32603,"message":"400: conversation too long"}' >&3
        continue
    fi
    echo yes > answer.txt"#;
    let mut setup = Setup::new(act, "Done");
    let origin = setup.dir.path().join("origin");
    fs::create_dir(origin.join("tests")).unwrap();
    fs::write(origin.join("answer.txt"), "yes\n").unwrap();
    setup.publish("tests/answer.sh", "grep -qx yes answer.txt");
    let commit = git(&origin, &["rev-parse", "HEAD"]);
    let project = setup.shop.projects.get_mut("o/r").unwrap();
    project.tests = vec!["tests".into()];
    project.check =
        r#"sh tests/answer.sh && echo '<testsuite><testcase name="answer"/></testsuite>' > "$REPORT""#.into();
    setup.report_model(session_model("reported"));
    let folder = setup.shop.dir;
    let model = setup.shop.programs["fake"].model.clone();
    let shop = Shop {
        trace_store: None,
        dir: folder.clone(),
        source: Past(folder.clone()),
        installed: setup.shop.installed,
        programs: setup.shop.programs,
        projects: setup.shop.projects,
        rules: None,
        tools: setup.shop.tools,
        helper: None,
        limits: setup.shop.limits,
        stop: Arc::default(),
        sound: HashMap::new().into(),
        one_check: None,
    };
    let agents = [Agent {
        name: "fake".into(),
        family: "x".into(),
        daily_cost: None,
        daily_tokens: None,
        public_only: false,
        not_for: vec![],
    }];
    let tasks: Vec<_> = serde_json::from_value(serde_json::json!([
        {"issue": "o/r#1", "commit": commit.trim()},
        {"issue": "o/r#2", "commit": commit.trim()},
    ]))
    .unwrap();
    let read = |id: &ItemId| {
        let mut issue = issue();
        if id.number() == 1 {
            issue.title = "Refuse this task".into();
        }
        Ok(issue)
    };
    let mut book = Book::open(&folder).unwrap();
    compare::run(&setup.shop.source, read, &shop, &agents, &tasks, 2, &mut book).unwrap();
    assert_eq!(book.records.len(), 3, "one refusal and two graded sittings");
    let refusal = serde_json::to_value(&book.records[0]).unwrap();
    assert!(refusal["solved"].is_null());
    assert_eq!(
        refusal["fault"],
        serde_json::to_value(Fault::Ours(Ours::ContentRefused)).unwrap()
    );
    let comparison = Comparison::of(&book.records, &BTreeMap::from([("fake".into(), model)]));
    assert_eq!(comparison.tasks, 1);
    assert_eq!(comparison.models[0].model, "reported");
    assert_eq!((comparison.models[0].solved, comparison.models[0].tried), (2, 2));

    let mut book = Book::open(&folder).unwrap();
    compare::run(&setup.shop.source, read, &shop, &agents, &tasks[1..], 2, &mut book).unwrap();
    assert_eq!(book.records.len(), 3, "the graded task was paid for twice");
}

#[test]
fn a_change_that_was_undone_or_moved_is_counted_wrongly() {
    let setup = Setup::new("", "Done");
    let origin = setup.dir.path().join("origin");
    setup.publish("new.txt", "a\nb\nc\nd\ne\nf\n");
    let landed = git(&origin, &["rev-parse", "HEAD"]);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let now = now.unwrap().as_secs();
    git(&origin, &["mv", "new.txt", "moved.txt"]);
    setup.publish("moved.txt", "a\nb\nc\nd\ne\nchanged\n");
    let kept = |then| setup.shop.kept(&setup.id, landed.trim(), then).unwrap();
    assert_eq!(kept(now + 100), (5, 6), "it moved, and one line changed");

    fs::remove_file(origin.join("moved.txt")).unwrap();
    git(&origin, &["add", "."]);
    let undo = Command::new("git")
        .args(["-c", "user.name=a", "-c", "user.email=a@b", "commit", "-qm", "undo"])
        .current_dir(&origin)
        .env("GIT_COMMITTER_DATE", format!("@{} +0000", now + 1000))
        .status();
    assert!(undo.unwrap().success());
    assert_eq!(kept(now + 100), (5, 6), "what came later does not count");
    assert_eq!(kept(now + 2000), (0, 6));
}

#[test]
fn an_agent_that_asks_for_more_is_ended_instead_of_told_no() {
    let ask = r#"printf '%s\n' '{"jsonrpc":"2.0","id":"p","method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"t"},"options":[{"optionId":"sure","name":"Yes","kind":"allow_once"},{"optionId":"never","name":"No","kind":"reject_once"}]}}' >&3
        read -r answer; printf '%s' "$answer" > kept.txt"#;
    let setup = Setup::new(ask, "Done");
    let head = setup.written().head;
    assert!(
        setup
            .show(&format!("{head}:kept.txt"))
            .contains(r#""optionId":"never""#)
    );
}

#[test]
fn a_hold_command_waits_for_a_check() {
    let mut setup = Setup::new("", "");
    let head = git(&setup.dir.path().join("origin"), &["rev-parse", "HEAD"]);
    setup.shop.projects.get_mut("o/r").unwrap().hold_command =
        vec!["/bin/sh".into(), "-c".into(), "echo wait; exit 1".into()];
    setup.shop.one_check = Some(Mutex::default());
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let turn = setup.shop.one_check.as_ref().unwrap().lock().unwrap();
        scope.spawn(|| {
            let held = setup.shop.held(&setup.id, &Issue::default(), head.trim());
            send.send(held).unwrap();
        });
        let held = receive.recv_timeout(Duration::from_secs(5));
        drop(turn);
        assert_eq!(held.unwrap().unwrap(), ["wait"]);
    });
}

#[test]
fn two_checks_at_once_on_a_machine_that_has_room_for_one() {
    let mut setup = Setup::new("", "");
    setup.shop.projects.get_mut("o/r").unwrap().check = "sleep 1".into();
    setup.shop.one_check = Some(Mutex::default());
    let head = git(&setup.dir.path().join("origin"), &["rev-parse", "HEAD"]);
    let began = Instant::now();
    std::thread::scope(|scope| {
        for number in [7, 8] {
            let (shop, head, id) = (&setup.shop, &head, format!("o/r#{number}").parse().unwrap());
            scope.spawn(move || shop.check_with(&id, head.trim(), "", "").unwrap().unwrap());
        }
    });
    assert!(began.elapsed() >= Duration::from_secs(2));
}
