//! The program as a person runs it.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::Path,
    process::{Command, Output, Stdio},
};

use shipru::ledger::Ledger;
use shipru_core::{Event, Fault, Ours};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let who = ["-c", "user.name=t", "-c", "user.email=t@localhost"];
    let output = Command::new("git").arg("-C").arg(dir).args(who).args(args).output();
    String::from_utf8(output.unwrap().stdout).unwrap()
}

const PASS: &str = r#"{\"verdict\":\"pass\"}"#;

/// Runs `shipru try` on a small repository, with a made-up agent that does as told.
fn attempt(agent: &str, review: Option<&str>, say: &str) -> (TempDir, Output) {
    let dir = TempDir::new().unwrap();
    let code = dir.path().join("code");
    fs::create_dir(&code).unwrap();
    git(&code, &["init", "-q", "-b", "main"]);
    fs::write(code.join("a.txt"), "a\n").unwrap();
    git(&code, &["add", "."]);
    git(&code, &["commit", "-qm", "a"]);

    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/agent");
    let (check, review_by, act) = if review.is_some() {
        git(&code, &["switch", "-qc", "more"]);
        fs::write(code.join("a.txt"), "a\nmore\n").unwrap();
        git(&code, &["commit", "-qam", "more"]);
        git(&code, &["switch", "-q", "main"]);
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
    }
    (dir, output)
}

#[test]
fn a_new_user_whose_first_try_shows_nothing() {
    let (dir, output) = attempt("fake.sh", None, PASS);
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
    let (_dir, output) = attempt("/bin/cat", None, PASS);
    assert!(!output.status.success());
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("the agent"), "{said}");
}

#[test]
fn a_try_that_writes_or_skips_the_requested_review() {
    let (dir, output) = attempt("fake.sh", Some("more"), PASS);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let head = git(&dir.path().join("code"), &["rev-parse", "more"]);
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains(&format!("PASS at head {}", head.trim())), "{said}");
    assert!(said.contains("Reviewed and passed by fake"), "{said}");
}

#[test]
fn a_try_that_succeeds_despite_the_reviewers_finding() {
    let fail = r#"{\"verdict\":\"fail\",\"findings\":[{\"file\":\"a.txt\",\"line\":2,\"problem\":\"wrong word\"}]}"#;
    let (_dir, output) = attempt("fake.sh", Some(":/^more"), fail);
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("wrong word"), "{error}");
}

#[test]
fn a_try_that_reviews_a_missing_branch() {
    let (_dir, output) = attempt("fake.sh", Some("missing-branch"), PASS);
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("missing-branch"), "{error}");
    assert!(!error.contains("a review begins"), "{error}");
}

#[test]
fn a_try_that_passes_without_a_reviewers_verdict() {
    let (_dir, output) = attempt("fake.sh", Some("more"), "unsure");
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
