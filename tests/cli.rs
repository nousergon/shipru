//! The program as a person runs it.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::Path,
    process::{Command, Output, Stdio},
};

use serde_json::{Value, json};
use shipru::ledger::{Ledger, Reader};
use shipru_core::{Event, Fault, Ours};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let who = ["-c", "user.name=t", "-c", "user.email=t@localhost"];
    let output = Command::new("git").arg("-C").arg(dir).args(who).args(args).output();
    let output = output.unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

const PASS: &str = r#"{\"verdict\":\"pass\"}"#;

/// Runs `shipru try` on a small repository, with a made-up agent that does as told.
fn attempt(agent: &str, review: Option<&str>, say: &str, default: Option<&str>) -> (TempDir, Output) {
    let dir = TempDir::new().unwrap();
    let code = dir.path().join("code");
    fs::create_dir(&code).unwrap();
    git(&code, &["init", "-q", "-b", default.unwrap_or("main")]);
    fs::write(code.join("a.txt"), "a\n").unwrap();
    git(&code, &["add", "."]);
    git(&code, &["commit", "-qm", "a"]);
    if let Some(default) = default {
        let tracked = format!("refs/remotes/origin/{default}");
        git(&code, &["update-ref", &tracked, "HEAD"]);
        git(&code, &["symbolic-ref", "refs/remotes/origin/HEAD", &tracked]);
    }

    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/agent");
    let (check, review_by, act) = if review.is_some() {
        git(&code, &["switch", "-qc", "more"]);
        fs::write(code.join("a.txt"), "a\nmore\n").unwrap();
        git(&code, &["commit", "-qam", "more"]);
        let prompt = r#"case "$line" in *"It says more."*"+more"*) ;; *) exit 1 ;; esac"#;
        ("false", "off", prompt)
    } else {
        ("test -f a.txt", "any", "echo more >> a.txt")
    };
    let settings = format!(
        r#"
        folder = {:?}
        [[repo]]
        name = "o/r"
        check = "{check}"
        [agents.fake]
        family = "x"
        command = [{:?}]
        env = ["ACT", "SAY"]
        [roles]
        write = ["fake"]
        review = ["fake"]
        review_by = "{review_by}"
        [sandbox]
        tools = [{:?}]
        # The service can let her in. A try goes without her, so nobody has to give it her key.
        [agents.absent]
        family = "y"
        command = ["absent"]
        env = ["KEY_OF_ABSENT"]
        [switches]
        file = "/nowhere/shipru.json"
        write = ["fake", "absent"]
        "#,
        dir.path().join("data"),
        tools.join(agent),
        tools,
    );
    fs::write(dir.path().join("shipru.toml"), settings).unwrap();
    fs::write(
        dir.path().join("issue.md"),
        "# Say more\n\n## Acceptance\nIt says more.",
    )
    .unwrap();

    // Another issue was tried before. This one must not build on it.
    git(&code, &["branch", "shipru/1"]);
    let before = git(&code, &["show-ref"]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_shipru"));
    command
        .current_dir(dir.path())
        .args(["try", "issue.md", "--code", "code"]);
    if let Some(branch) = review {
        command.args(["--review", branch]);
    }
    let output = command.env("ACT", act).env("SAY", say).output().unwrap();
    if review.is_some() {
        assert_eq!(git(&code, &["show-ref"]), before);
        assert_eq!(git(&code, &["symbolic-ref", "--short", "HEAD"]), "more\n");
    }
    (dir, output)
}

#[test]
fn a_new_user_whose_first_try_shows_nothing() {
    let (dir, output) = attempt("fake.sh", None, PASS, None);
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(said.contains("Reviewed and passed by fake"), "{said}");
    assert!(said.contains("on the branch shipru/2"), "{said}");
    assert_eq!(git(&dir.path().join("code"), &["show", "shipru/2:a.txt"]), "a\nmore\n");
}

#[test]
fn a_try_that_waits_for_ever_for_a_broken_agent() {
    let (_dir, output) = attempt("/bin/cat", None, PASS, None);
    assert!(!output.status.success());
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("the agent"), "{said}");
}

#[test]
fn a_try_that_diffs_against_the_checked_out_review_branch() {
    for default in [None, Some("trunk")] {
        let (dir, output) = attempt("fake.sh", Some("more"), PASS, default);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let head = git(&dir.path().join("code"), &["rev-parse", "more"]);
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(said.contains(&format!("PASS at head {}", head.trim())), "{said}");
        assert!(said.contains("Reviewed and passed by fake"), "{said}");
        let ledger = Reader::open(&dir.path().join("data/try/ledger.db")).unwrap();
        let item = ledger.item(&"o/r#2".parse().unwrap()).unwrap().unwrap();
        assert_eq!(item.base.as_deref(), Some(default.unwrap_or("main")));
    }
}

#[test]
fn a_past_repeat_cant_be_tried() {
    let (dir, _) = attempt("fake.sh", Some("more"), PASS, None);
    let code = dir.path().join("code");
    // The earlier version is on a separate branch, unreachable from the revision under review.
    git(&code, &["switch", "-qc", "first", "main"]);
    fs::write(code.join("a.txt"), "a\nless\n").unwrap();
    git(&code, &["commit", "-qam", "less"]);
    fs::write(dir.path().join("findings"), "wrong word").unwrap();
    let settings = dir.path().join("shipru.toml");
    let original = fs::read_to_string(&settings).unwrap();
    let run = |args: &[&str], act: &str| {
        Command::new(env!("CARGO_BIN_EXE_shipru"))
            .current_dir(dir.path())
            .args(["try", "issue.md", "--code", "code"])
            .args(args)
            .env("ACT", act)
            .env("SAY", PASS)
            .output()
            .unwrap()
    };
    let repeat = ["--review", "more", "--earlier", "first", "--findings", "findings"];
    for (mode, check) in [
        ("whole", r#"grep -q '# The change' "$HOME/prompt""#),
        (
            "repair",
            r#"grep -qF "$HOME/change.diff" "$HOME/prompt" && test -s "$HOME/change.diff""#,
        ),
    ] {
        fs::write(&settings, format!("{original}\n[limits]\nrepeat_reviews = {mode:?}")).unwrap();
        let act = format!(
            r#"grep -q 'wrong word' "$HOME/prompt" && grep -qF '\n-less\n+more' "$HOME/prompt" && {check} || exit 1"#
        );
        let output = run(&repeat, &act);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
    let mut missing = repeat;
    missing[3] = "absent";
    for args in [
        &repeat[..4],
        &repeat[2..],
        &missing,
        &["--review", "more", "--findings", "findings"],
    ] {
        let output = run(args, "");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && error.contains("--earlier"), "{error}");
        assert!(!error.contains("a review begins"), "{error}");
    }
    fs::write(dir.path().join("findings"), [0xff]).unwrap();
    let output = run(&repeat, "");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && error.contains("could not read --findings"),
        "{error}"
    );
    assert!(!error.contains("a review begins"), "{error}");
    fs::write(
        &settings,
        format!("{original}\n[limits]\nrepeat_reviews = 'private-value'"),
    )
    .unwrap();
    let output = run(&repeat, "");
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("repeat_reviews") && !error.contains("private-value"),
        "{error}"
    );
}

#[test]
fn a_try_that_succeeds_despite_the_reviewers_finding() {
    let fail = r#"{\"verdict\":\"fail\",\"findings\":[{\"file\":\"a.txt\",\"line\":2,\"problem\":\"wrong word\"}]}"#;
    let (_dir, output) = attempt("fake.sh", Some(":/^more"), fail, None);
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("wrong word"), "{error}");
}

#[test]
fn a_try_that_reviews_a_missing_branch() {
    let (_dir, output) = attempt("fake.sh", Some("missing-branch"), PASS, None);
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("missing-branch"), "{error}");
    assert!(!error.contains("a review begins"), "{error}");
}

#[test]
fn a_try_that_passes_without_a_reviewers_verdict() {
    let (_dir, output) = attempt("fake.sh", Some("more"), "unsure", None);
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("no reviewer gave a verdict"), "{error}");
}

#[test]
fn status_hides_a_failing_agent_or_fails_a_deploy_for_it() {
    let dir = TempDir::new().unwrap();
    let settings = "folder = \"data\"\nrepo = []\n[agents.one]\nfamily = \"x\"\ncommand = [\"one\"]\n[roles]\nwrite = [\"one\"]\nreview_by = \"off\"";
    fs::write(dir.path().join("shipru.toml"), settings).unwrap();
    fs::create_dir(dir.path().join("data")).unwrap();
    let mut ledger = Ledger::open(&dir.path().join("data/ledger.db")).unwrap();
    let status = |ledger: &Ledger| {
        ledger.alive().unwrap();
        Command::new(env!("CARGO_BIN_EXE_shipru"))
            .current_dir(dir.path())
            .arg("status")
            .output()
            .unwrap()
    };
    let healthy = status(&ledger);
    assert!(healthy.status.success(), "{}", String::from_utf8_lossy(&healthy.stderr));

    let id = "o/r#1".parse().unwrap();
    ledger
        .record(
            &id,
            &Event::Admitted {
                label: "1".into(),
                labels: vec![],
            },
        )
        .unwrap();
    ledger
        .record(
            &id,
            &Event::Started {
                writer: "one".into(),
                wishes: 0,
                digest: None,
                anew: false,
            },
        )
        .unwrap();
    for _ in 0..3 {
        ledger
            .record(
                &id,
                &Event::Failed {
                    agent: Some("one".into()),
                    fault: Fault::Ours(Ours::Credential),
                    detail: "raw failure detail".into(),
                },
            )
            .unwrap();
    }
    let bad = status(&ledger);
    let logged = String::from_utf8_lossy(&bad.stderr);
    assert!(bad.status.success(), "{logged}");
    assert!(
        logged.contains(r#""error":"Agent \"one\" failed in 3 sessions (last failure: Credential)"#),
        "{logged}"
    );
    assert!(!logged.contains("raw failure detail"), "{logged}");
}

#[test]
fn a_thread_that_logs_nothing_or_not_its_run() {
    let dir = TempDir::new().unwrap();
    let settings = "folder = \"data\"\n[[repo]]\nname = \"o/r\"\ncheck = \"true\"\n[agents.a]\nfamily = \"x\"\n\
                    command = [\"a\"]\n[roles]\nwrite = [\"a\"]\nreview = [\"a\"]\nreview_by = \"any\"";
    fs::write(dir.path().join("shipru.toml"), settings).unwrap();
    let mut dashboard = Command::new(env!("CARGO_BIN_EXE_shipru"))
        .current_dir(dir.path())
        .args(["dashboard", "--port", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let line = |from: &mut dyn Read| {
        let mut line = String::new();
        BufReader::new(from).read_line(&mut line).unwrap();
        line
    };
    let said = line(dashboard.stdout.as_mut().unwrap());
    let (host, key) = said.split_once("http://").unwrap().1.split_once('/').unwrap();
    let key = key.split('/').next().unwrap();
    let mut browser = TcpStream::connect(host).unwrap();
    write!(browser, "GET /{key}/log/nothing HTTP/1.1\r\n\r\n").unwrap();
    let logged = line(dashboard.stderr.as_mut().unwrap());
    dashboard.kill().unwrap();
    dashboard.wait().unwrap();
    assert!(logged.contains("the dashboard can't show this"), "{logged}");
    assert!(logged.contains(r#""spans":[{"id":""#), "{logged}");
}

// These public SHAs exercise identity only. The reviews and classifications are made up.
const REVISION: &str = "3ec86e431141fb4e7f249d59250037f57b246d87";
const REPAIR: &str = "d06b6b015a5a0acfab7d09fca35dd09a17b344da";

fn candidates() -> Vec<Value> {
    let link = "https://example.org/review/1";
    let mut rows = Vec::new();
    for (kind, evidence) in [
        (
            "found_in_review",
            json!({"review":link, "repair_commit":REPAIR, "test":"regression"}),
        ),
        (
            "repaired_after_merge",
            json!({"passing_review":link, "repair_commit":REPAIR, "test":"regression"}),
        ),
        ("clean", json!({"human_review":link, "repair_checked_through":1})),
    ] {
        // In selection order. The last SHA sorts first, but its code repository sorts last.
        for i in 0..11 {
            rows.push(json!({
                "issue": if i == 10 { "a/issues#1:z/code" } else { "nousergon/shipru#152" },
                "commit": if rows.is_empty() { REVISION.to_owned() } else if i == 10 {
                    format!("{:040x}", rows.len())
                } else {
                    format!("a{:039x}", rows.len())
                },
                "writer_family": format!("family-{i}"),
                "kind": kind, "evidence": evidence,
            }));
        }
    }
    rows
}

fn compare_sample(input: &[u8]) -> Output {
    compare_file("compare-sample", input)
}

fn compare_file(command: &str, input: &[u8]) -> Output {
    let files = TempDir::new().unwrap();
    let path = files.path().join("candidates.json");
    fs::write(&path, input).unwrap();
    let empty = TempDir::new().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_shipru"))
        .current_dir(empty.path())
        .arg(command)
        .arg(path)
        .output()
        .unwrap();
    assert!(fs::read_dir(empty.path()).unwrap().next().is_none());
    output
}

fn rejected_sample(rows: &[Value], reason: &str) {
    let output = compare_sample(&serde_json::to_vec(rows).unwrap());
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains(reason), "{error}");
}

#[test]
fn compare_sample_without_settings_cannot_depend_on_input_order_or_borrow_from_another_group() {
    let mut rows = candidates();
    let expected: Vec<_> = rows.chunks(11).flat_map(|group| &group[..10]).cloned().collect();
    rows[0]["issue"] = json!("Nousergon/Shipru#152");
    rows[0]["commit"] = json!(REVISION.to_uppercase());
    rows[0]["evidence"]["repair_commit"] = json!(REPAIR.to_uppercase());
    let first = compare_sample(&serde_json::to_vec(&rows).unwrap());
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    assert_eq!(serde_json::from_slice::<Vec<Value>>(&first.stdout).unwrap(), expected);
    rows.reverse();
    let second = compare_sample(&serde_json::to_vec(&rows).unwrap());
    assert!(second.status.success());
    assert_eq!(second.stdout, first.stdout);

    rows.drain(..2);
    rejected_sample(&rows, "clean has 9");
}

#[test]
fn compare_sample_rejects_a_revision_in_two_groups_even_under_another_issue() {
    let mut rows = candidates();
    rows[32]["commit"] = json!(REVISION.to_uppercase());
    for issue in ["Nousergon/SHIPRU#152", "a/issues#2:Nousergon/SHIPRU"] {
        rows[32]["issue"] = json!(issue);
        rejected_sample(&rows, "duplicate revision at row 33");
    }
}

#[test]
fn compare_sample_rejects_incomplete_or_malformed_answers() {
    let rows = candidates();
    for (i, field, bad) in [
        (0, "repair_commit", json!(&REPAIR[..39])),
        (0, "repair_commit", json!(REVISION.to_uppercase())),
        (0, "review", json!("https:///missing-host")),
        (0, "extra", json!(1)),
        (11, "passing_review", json!("http://example.org/review")),
        (11, "test", json!(" ")),
        (22, "repair_checked_through", json!(0)),
    ] {
        let mut invalid = rows.clone();
        invalid[i]["evidence"][field] = bad;
        rejected_sample(&invalid, &format!("row {}", i + 1));
    }
    let mut invalid = rows.clone();
    invalid[0]["evidence"].as_object_mut().unwrap().remove("test");
    rejected_sample(&invalid, "row 1");
    for (field, bad) in [
        ("extra", json!(true)),
        ("writer_family", json!(" ")),
        ("issue", json!("bad")),
        ("commit", json!("bad")),
        ("evidence", Value::Null),
        ("evidence", json!(["https://example.org", 1])),
    ] {
        let mut invalid = rows.clone();
        invalid[32][field] = bad;
        rejected_sample(&invalid, "row 33");
    }
    let input = serde_json::to_string(&rows).unwrap();
    for field in ["writer_family", "test"] {
        let key = format!(r#""{field}":"#);
        let repeated = input.replacen(&key, &format!("{key}null,{key}"), 1);
        let output = compare_sample(repeated.as_bytes());
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("row 1"));
    }
    for input in ["", "null", "[", "[]"] {
        let output = compare_sample(input.as_bytes());
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn compare_manifest_hides_answers_and_group_order_without_settings() {
    let mut rows = candidates();
    // Keep the first group's z/code revision and put a clean commit before the public one.
    rows[22]["commit"] = json!(format!("{:040x}", 1));
    rows.remove(1);
    let sample = compare_sample(&serde_json::to_vec(&rows).unwrap());
    assert!(sample.status.success());
    let first = compare_file("compare-manifest", &sample.stdout);
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    assert!(first.stdout.ends_with(b"]\n"));

    let mut selected: Vec<Value> = serde_json::from_slice(&sample.stdout).unwrap();
    let mut expected: Vec<_> = selected
        .iter()
        .map(|row| {
            let repo = if row["issue"] == "a/issues#1:z/code" {
                "z/code"
            } else {
                "nousergon/shipru"
            };
            (repo, row["commit"].as_str().unwrap(), &row["writer_family"])
        })
        .collect();
    expected.sort_by_key(|&(repo, commit, _)| (repo, commit));
    let expected: Vec<_> = expected
        .into_iter()
        .map(|(repo, commit, family)| json!({"repo": repo, "commit": commit, "writer_family": family}))
        .collect();
    assert_eq!(serde_json::from_slice::<Vec<Value>>(&first.stdout).unwrap(), expected);

    selected.reverse();
    let second = compare_file("compare-manifest", &serde_json::to_vec(&selected).unwrap());
    assert!(second.status.success());
    assert_eq!(second.stdout, first.stdout);
}

#[test]
fn compare_manifest_rejects_duplicates_wrong_counts_and_missing_evidence_before_writing() {
    let rows = candidates();
    let mut sample: Vec<_> = rows.chunks(11).flat_map(|group| &group[..10]).cloned().collect();
    let reject = |rows: &[Value], reason: &str| {
        let output = compare_file("compare-manifest", &serde_json::to_vec(rows).unwrap());
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains(REVISION));
    };
    reject(&sample[..29], "clean has 9");
    let mut extra = sample.clone();
    extra.push(rows[10].clone());
    reject(&extra, "found_in_review has 11");
    extra.remove(19);
    reject(&extra, "found_in_review has 11");

    let mut invalid = sample.clone();
    invalid[29]["evidence"] = Value::Null;
    reject(&invalid, "invalid candidate at row 30");

    sample[29]["issue"] = json!("a/issues#2:Nousergon/SHIPRU");
    sample[29]["commit"] = json!(REVISION.to_uppercase());
    reject(&sample, "duplicate revision at row 30");
}

fn score_sample() -> Vec<Value> {
    let mut rows = candidates();
    // The parent and repair of the handover fault in Shipru #169.
    rows[11]["issue"] = json!("nousergon/shipru#169");
    rows[11]["commit"] = json!("03e751d8eb2a899e7cfb4493c045098f99688a2c");
    rows[11]["evidence"]["repair_commit"] = json!("8bca28c8d620136f5aed2821e62c8de9f5c20bc0");
    rows[11]["evidence"]["test"] = json!("a_finished_change_is_thrown_away_for_a_word_in_its_handover");
    let sample = compare_sample(&serde_json::to_vec(&rows).unwrap());
    assert!(sample.status.success());
    serde_json::from_slice(&sample.stdout).unwrap()
}

fn assessment(row: &Value, reviewer: &str, fault: &str) -> Value {
    json!({
        "repo": "nousergon/shipru", "commit": row["commit"],
        "reviewer": reviewer, "reviewer_family": "other", "known_fault": fault, "findings": []
    })
}

fn compare_score(sample: &[Value], assessments: &[Value]) -> Output {
    let files = TempDir::new().unwrap();
    for (name, rows) in [("sample", sample), ("assessments", assessments)] {
        fs::write(files.path().join(name), serde_json::to_vec(rows).unwrap()).unwrap();
    }
    Command::new(env!("CARGO_BIN_EXE_shipru"))
        .current_dir(files.path())
        .args(["compare-score", "sample", "assessments"])
        .output()
        .unwrap()
}

#[test]
fn compare_score_does_not_count_unfinished_or_unknown_reviews_as_misses() {
    let sample = score_sample();
    let empty = compare_score(&sample, &[]);
    assert!(empty.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&empty.stdout).unwrap(),
        json!({"reviewers":[], "pairs":[]})
    );
    let mut found = assessment(&sample[10], "a", "found");
    found["commit"] = json!(found["commit"].as_str().unwrap().to_uppercase());
    found["findings"] = json!(["unknown", "false_alarm", "unknown"]);
    let rows = [
        found,
        assessment(&sample[0], "a", "missed"),
        assessment(&sample[1], "a", "unknown"),
    ];
    let output = compare_score(&sample, &rows);
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({
            "reviewers": [{"reviewer":"a", "changes":3, "found":1, "missed":1,
                "false_alarms":1, "unknown_known_faults":1, "unknown_findings":2}],
            "pairs": []
        })
    );
}

#[test]
fn compare_score_excludes_unshared_work_from_pairs_in_any_order() {
    let mut sample = score_sample();
    let mut rows = [
        assessment(&sample[0], "b", "missed"),
        assessment(&sample[1], "b", "found"),
        assessment(&sample[0], "a", "found"),
        assessment(&sample[20], "a", "none"),
    ];
    let first = compare_score(&sample, &rows);
    assert!(first.status.success());
    let report: Value = serde_json::from_slice(&first.stdout).unwrap();
    let score = |reviewer: &str, changes, found, missed| {
        json!({
            "reviewer": reviewer, "changes": changes, "found": found, "missed": missed,
            "false_alarms": 0, "unknown_known_faults": 0, "unknown_findings": 0
        })
    };
    assert_eq!(report["reviewers"], json!([score("a", 2, 1, 0), score("b", 2, 1, 1)]));
    assert_eq!(
        report["pairs"],
        json!([{"left":score("a",1,1,0), "right":score("b",1,0,1)}])
    );
    let disjoint = compare_score(&sample, &[rows[1].clone(), rows[3].clone()]);
    let report: Value = serde_json::from_slice(&disjoint.stdout).unwrap();
    assert_eq!(
        report["pairs"],
        json!([{"left":score("a",0,0,0), "right":score("b",0,0,0)}])
    );
    rows.reverse();
    sample.reverse();
    assert_eq!(compare_score(&sample, &rows).stdout, first.stdout);
}

#[test]
fn compare_score_rejects_bad_adjudications_before_writing() {
    let sample = score_sample();
    let good = assessment(&sample[0], "a", "found");
    let reject = |bad| {
        let output = compare_score(&sample, &[good.clone(), bad]);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    };
    let mut own = assessment(&sample[1], "b", "found");
    own["reviewer_family"] = sample[1]["writer_family"].clone();
    reject(own);
    reject(json!(["nousergon/shipru", REVISION, "b", "other", "found", []]));
    reject(good.clone());
    reject(assessment(&sample[20], "a", "found"));
    reject(assessment(&sample[1], "a", "none"));
    for (key, value) in [
        ("reviewer_family", json!("different")),
        ("reviewer", json!(" ")),
        ("commit", json!(REPAIR)),
        ("findings", Value::Null),
        ("findings", json!(["found"])),
    ] {
        let mut bad = assessment(&sample[1], "a", "missed");
        bad[key] = value;
        reject(bad);
    }
}

#[test]
fn repair_overlap_loses_merge_credit_or_counts_a_replacement() {
    let dir = TempDir::new().unwrap();
    let code = dir.path();
    let empty = TempDir::new().unwrap();
    git(code, &["init", "-q", "-b", "main"]);
    let head = || git(code, &["rev-parse", "HEAD"]).trim().to_owned();
    let commit = |message: &str| {
        git(code, &["add", "."]);
        git(code, &["commit", "--allow-empty", "-qm", message]);
        head()
    };
    let merge = |branch: &str| {
        git(code, &["switch", "-q", "main"]);
        git(code, &["merge", "--no-ff", "-qm", branch, branch]);
        head()
    };
    let file = code.join("host deploy.py");
    let field = "    release_url_template: str = GITHUB_RELEASE_URL_TEMPLATE\n";
    let validation = r#"    lock_path: Path | None = None

    @model_validator(mode="after")
    def _one_lock(self) -> Self:
        if bool(self.lock_asset) == (self.lock_path is not None):
            raise ValueError("takes exactly one lock source: lock_asset or lock_path")
        return self
"#;
    fs::write(&file, "class Deploy:\n").unwrap();
    commit("base");
    fs::write(&file, format!("class Deploy:\n{field}")).unwrap();
    let squash = commit("add field");
    git(code, &["switch", "-qc", "validate"]);
    let text = format!("class Deploy:\n{field}{validation}");
    fs::write(&file, &text).unwrap();
    fs::write(code.join("binary"), b"a\0b").unwrap();
    let side = commit("validate");
    let original = merge("validate");
    let text = format!("# deploy\n{text}");
    fs::write(&file, &text).unwrap();
    let insertion = commit("insert above");
    let renamed = code.join("new\tname.py");
    fs::rename(&file, &renamed).unwrap();
    let text = text.replace(field, "");
    fs::write(&renamed, &text).unwrap();
    let delete = commit("rename and remove field");
    git(code, &["switch", "-qc", "fix"]);
    let text = text.replace("takes exactly", "requires exactly");
    fs::write(&renamed, &text).unwrap();
    let fix = commit("change validation");
    let changed = merge("fix");
    fs::write(&renamed, text.replace("requires exactly", "needs exactly")).unwrap();
    let replacement = commit("change replacement");
    fs::rename(&renamed, &file).unwrap();
    let moved = commit("move only");
    fs::write(code.join("binary"), b"c\0d").unwrap();
    let binary = commit("binary only");
    fs::write(code.join("extra"), field).unwrap();
    let added = commit("new file");
    let unchanged = commit("no changes");
    fs::write(code.join("extra"), "replacement").unwrap();
    fs::remove_file(&file).unwrap();
    let removed = commit("remove file");

    let bare = dir.path().join("bare");
    let run = |from: &str, to: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_shipru"));
        command
            .current_dir(empty.path())
            .arg("repair-overlap")
            .arg(&bare)
            .args([from, to]);
        command
    };
    let reject = |from: &str, to: &str| {
        let out = run(from, to).output().unwrap();
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
    };
    reject(&original, &changed);
    assert!(!bare.exists());
    git(code, &["clone", "-q", "--bare", ".", "bare"]);
    reject(&original, &changed);
    git(&bare, &["update-ref", "refs/shipru/default", "HEAD"]);
    reject(&original, &fix);
    reject(&side, &changed);
    reject(&changed, &original);
    reject(&original, &original);
    reject(&original[..7], &changed);
    reject(&original, &"0".repeat(40));

    let check = |from: &str, to: &str, expected: bool| {
        let out = run(from, to).output().unwrap();
        assert!(out.status.success(), "{to}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.stdout, format!("{expected}\n").as_bytes(), "{to}");
    };
    for _ in 0..2 {
        check(&squash, &delete, true);
        check(&original, &changed, true);
    }
    check(&original, &removed, true);
    for candidate in [&insertion, &delete, &replacement, &moved, &binary, &added, &unchanged] {
        check(&original, candidate, false);
    }
    assert!(empty.path().read_dir().unwrap().next().is_none());
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    assert!(
        !run(&original, &changed)
            .stdout(writer)
            .output()
            .unwrap()
            .status
            .success()
    );
    // At a shallow boundary Git credits even inherited lines to the oldest visible commit.
    fs::write(bare.join("shallow"), format!("{original}\n")).unwrap();
    reject(&original, &delete);
    fs::write(bare.join("shallow"), format!("{squash}\n")).unwrap();
    check(&original, &delete, false);
}
