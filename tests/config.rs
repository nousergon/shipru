use std::{sync::Arc, time::Duration};

use shipru::{
    config::{Config, Error},
    sandbox::Host,
    workshop::{Program, Shop},
};
use tempfile::TempDir;

const WHOLE: &str = include_str!("../shipru.example.toml");

fn shop(text: &str) -> Result<Shop<()>, Error> {
    shop_with(text, |name| name != "MISSING")
}

fn shop_with(text: &str, has: impl Fn(&str) -> bool) -> Result<Shop<()>, Error> {
    shop_of(&Config::read(text)?, has)
}

fn shop_of(config: &Config, has: impl Fn(&str) -> bool) -> Result<Shop<()>, Error> {
    shop_with_env(config, |name| has(name).then(|| format!("the {name}")))
}

fn shop_with_env(config: &Config, value: impl Fn(&str) -> Option<String>) -> Result<Shop<()>, Error> {
    let bin = TempDir::new().unwrap();
    for program in ["codex-acp", "pi", "pi-acp"] {
        std::fs::write(bin.path().join(program), "").unwrap();
    }
    let variable = |name: &str| match name {
        "PATH" => Some(bin.path().display().to_string()),
        _ => value(name),
    };
    config.shop(&config.with_a_role(), (), Arc::default(), variable)
}

fn refusal(text: &str) -> String {
    shop(text).err().expect("it was accepted").to_string()
}

#[test]
fn sampling_changes_unconfigured_reviews() {
    let frequency = |text: &str| Config::read(text).unwrap().settings().unwrap().second_review_one_in;
    assert_eq!(frequency(WHOLE), None);
    let with = |value: &str| {
        WHOLE.replace(
            "# second_review_one_in = 10",
            &format!("second_review_one_in = {value}"),
        )
    };
    assert_eq!(frequency(&with("10")).unwrap().get(), 10);
    for bad in ["0", "-1", "1.5", "'private-value'"] {
        let said = refusal(&with(bad));
        assert!(said.contains("second_review_one_in") && !said.contains("private-value"));
    }
}

#[test]
fn a_label_command_is_lost_or_has_no_program() {
    let command = |text: &str| Config::read(text).unwrap().settings().unwrap().label_command;
    assert_eq!(command(WHOLE), None);
    let text = WHOLE.replace("# label_command", "label_command");
    assert_eq!(command(&text), Some(vec!["./size.sh".into()]));
    for bad in ["[]", r#"[" "]"#, "['private-value', 1]"] {
        let said = refusal(&text.replace(r#"["./size.sh"]"#, bad));
        assert!(said.contains("label_command") && !said.contains("private-value"));
    }
}

#[test]
fn a_label_excuses_every_writer_or_an_agent_that_only_reviews() {
    let writers = |text: &str| Config::read(text).unwrap().settings().unwrap().unreviewed_writers;
    assert_eq!(writers(WHOLE), None);
    let text = WHOLE.replace("# unreviewed_writers", "unreviewed_writers");
    assert_eq!(writers(&text), Some(vec!["codex".into()]));
    let only_reviews = text.replace(r#"write = ["deepseek", "codex"]"#, r#"write = ["deepseek"]"#);
    assert!(refusal(&only_reviews).contains("unreviewed_writers"));
}

#[test]
fn a_switch_reaches_further_than_the_settings_say() {
    let with = |lines: &str| WHOLE.replace("# [limits]", &format!("[switches]\n{lines}\n# [limits]"));
    let file = "file = \"/var/lib/console/shipru.json\"";
    let config = Config::read(&with(file)).unwrap();
    let report = config.who_works().unwrap().unwrap();
    assert_eq!(report.allowed.write, ["deepseek", "codex"]);
    assert_eq!((report.allowed.parallel, report.chosen), (2, false));
    for (lines, why) in [
        ("file = \"shipru.json\"".to_owned(), "whole path"),
        (format!("{file}\nwrite = [\"codex\"]"), "everyone in roles.write"),
        (
            format!("{file}\nreview = [\"codex\", \"deepseek\", \"nobody\"]"),
            "nobody",
        ),
        (format!("{file}\nparallel = 1"), "less than"),
    ] {
        let refused = refusal(&with(&lines));
        assert!(refused.contains(why), "{refused}");
    }
}

#[test]
fn a_console_cant_tell_who_orders_the_writers() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("shipru.json");
    let text = WHOLE.replace("# [limits]", &format!("[switches]\nfile = {file:?}\n# [limits]"));
    let config = Config::read(&text).unwrap();
    let orders = |choice: &str| {
        std::fs::write(&file, choice).unwrap();
        let report = config.who_works().unwrap().unwrap();
        assert!(report.chosen);
        (report.now.write, report.best_first)
    };
    let writers = vec!["deepseek".to_owned(), "codex".to_owned()];
    assert_eq!(orders(r#"{"parallel": 1}"#), (writers.clone(), true));
    assert_eq!(orders(r#"{"write": ["deepseek", "codex"]}"#), (writers, false));
}

#[test]
fn public_only_is_lost_when_an_agent_gets_a_role() {
    let text = WHOLE.replace("[agents.codex]", "[agents.codex]\npublic_only = true");
    let config = Config::read(&text).unwrap();
    let settings = config.settings().unwrap();
    for agent in settings.writers.iter().chain(&settings.reviewers) {
        assert_eq!(agent.public_only, agent.name == "codex");
    }
    assert!(config.writers(&["codex".into()]).unwrap()[0].public_only);
}

#[test]
fn the_family_of_an_agent_without_a_role_is_forgotten() {
    let text = WHOLE
        .replace(r#"write = ["deepseek", "codex"]"#, r#"write = ["codex"]"#)
        .replace(r#"review = ["codex", "deepseek"]"#, r#"review = ["codex"]"#);
    let settings = Config::read(&text).unwrap().settings().unwrap();
    assert!(
        settings
            .writers
            .iter()
            .chain(&settings.reviewers)
            .all(|agent| agent.name == "codex")
    );
    assert_eq!(settings.families["deepseek"], "deepseek");
}

#[test]
fn shutdown_waits_by_default_or_ignores_the_configured_minutes() {
    assert_eq!(Config::read(WHOLE).unwrap().drain(), Duration::ZERO);
    let text = WHOLE
        .replace("# [limits]", "[limits]")
        .replace("# drain_minutes = 0", "drain_minutes = 2");
    assert_eq!(Config::read(&text).unwrap().drain(), Duration::from_secs(120));
    assert!(Config::read(&text.replace("minutes = 2", "minutes = -1")).is_err());
}

#[test]
fn lifetime_limits_are_ignored_or_missing_from_old_settings() {
    let limits = |text: &str| {
        let settings = Config::read(text).unwrap().settings().unwrap();
        (settings.life_refusals, settings.life_sessions)
    };
    assert_eq!(limits(WHOLE), (4, 40));
    let changed = WHOLE
        .replace("# [limits]", "[limits]")
        .replace("# life_refusals = 4", "life_refusals = 6")
        .replace("# life_sessions = 40", "life_sessions = 12");
    assert_eq!(limits(&changed), (6, 12));
    let zero = changed
        .replace("life_refusals = 6", "life_refusals = 0")
        .replace("life_sessions = 12", "life_sessions = 0");
    assert_eq!(limits(&zero), (0, 0));
}

#[test]
fn a_rejected_trace_command_appears_in_the_error() {
    let said = refusal(&format!("trace_store = ['private-value', 1]\n{WHOLE}"));
    assert!(said.contains("trace_store") && !said.contains("private-value"));
}

#[test]
fn a_setting_that_is_misspelled_or_can_not_work() {
    shop(WHOLE).unwrap();
    for (from, to, says) in [
        ("level =", "levle =", "unknown field `levle`"),
        ("[roles]", "[roles]\nreview_bye = \"any\"", "unknown field `review_bye`"),
        ("write = [\"deepseek\"", "write = [\"deepsek\"", "no [agents.deepsek]"),
        ("\"Owner/Name\"", "\"Name\"", "not owner/name"),
        ("\"Owner/Name\"", "\"/tmp/..\"", "not owner/name"),
        (
            "[repo.install]",
            "[[repo]]\nname = \"owner/name\"\nlevel = \"land\"\ncheck = \"true\"\n[repo.install]",
            "more than one [[repo]]",
        ),
        ("[agents.codex]", "[agents.codex]\nruns = \"x\"", "codex runs \"x\""),
        ("[agents.codex]", "[agents.codex]\nruns = \"claude\"", "npm install -g"),
        ("price = {", "# price = {", "its cost can't be counted"),
        ("ROUTER_KEY", "MISSING", "needs the variable MISSING"),
        ("review = [\"codex\", \"deepseek\"]", "", "roles.review names no agent"),
        (
            "[router]",
            "[linear]\nkey_env = \"K\"\npeople = []\nteams = { ENG = \"o/r\" }\n[router]",
            "linear.teams.ENG: o/r has no [[repo]]",
        ),
        (
            "# only_hold_command = [\"package.json\"",
            "only_hold_command = [\"package.json\"",
            "needs a hold_command",
        ),
        (
            "# only_hold_command = [\"package.json\"",
            "only_hold_command = [\"CODEOWNERS\"",
            "not \"CODEOWNERS\"",
        ),
    ] {
        let text = WHOLE.replace(from, to);
        assert!(refusal(&text).contains(says), "{}", refusal(&text));
    }
    let unasked = WHOLE.replace("# review_label", "review_label");
    let unasked = unasked.replace("[roles]", "[roles]\nreview_by = \"off\"");
    assert!(refusal(&unasked).contains("review_label needs a review"));
}

#[test]
fn a_model_that_can_reach_more_than_its_router() {
    let unpriced = WHOLE
        .replace("price = {", "# price = {")
        .replace("daily_usd", "# daily_usd");
    let shop = shop(&unpriced).unwrap();
    let Program {
        hosts,
        env,
        pi,
        knows_cost,
        ..
    } = &shop.programs["deepseek"];
    let router = Host {
        name: "localhost".into(),
        port: 4000,
    };
    assert_eq!(*hosts, [router]);
    assert_eq!(*env, [("ROUTER_KEY".into(), "the ROUTER_KEY".into())]);
    let (router, price) = pi.as_ref().unwrap();
    let files = shipru::pi::files(router, "deepseek", "m", *price, None);
    assert!(files.iter().all(|(_, text)| !text.contains("the ROUTER_KEY")));
    assert!(!knows_cost, "a cost of zero was believed");
    assert!(shop.projects.contains_key("owner/name"));
}

#[test]
fn an_agent_that_uses_the_router_too_can_not_reach_it_or_every_agent_can() {
    let hosts = |text: &str| shop(text).unwrap().programs["codex"].hosts.clone();
    let named = WHOLE.replace("[agents.codex]", "[agents.codex]\nhosts = [\"router\"]");
    let router = |url| named.replace("http://localhost:4000/v1", url);
    assert!(!hosts(WHOLE).iter().any(|host| host.port == 4000));
    assert!(hosts(&named).iter().any(|host| host.port == 4000));
    let example = Host {
        name: "example.com".into(),
        port: 443,
    };
    assert!(hosts(&router("https://me:secret@Example.com?key=secret")).contains(&example));
    for wrong in [
        "example.com?key=secret",
        "://me:secret@example.com:443",
        "x://me:secret@example.com",
        "https://me:secret@example.com:99999",
    ] {
        let said = refusal(&router(wrong));
        assert!(said.contains("url of [router]") && !said.contains("secret"), "{said}");
    }
}

#[test]
fn a_host_in_a_list_that_opens_another_one() {
    for wrong in [
        "secret.example@other.example:443",
        "secret:99999",
        "secret:",
        ":443",
        "https://secret",
    ] {
        let of_an_agent = WHOLE.replace("[agents.codex]", &format!("[agents.codex]\nhosts = [{wrong:?}]"));
        let of_an_install = WHOLE.replace("registry.npmjs.org", wrong);
        for text in [of_an_agent, of_an_install] {
            let said = refusal(&text);
            assert!(said.contains("a list of hosts") && !said.contains("secret"), "{said}");
        }
    }
}

fn codex_config(settings: &str, value: Option<&str>) -> Result<String, Error> {
    let text = WHOLE.replace("[agents.codex]", &format!("[agents.codex]\nruns = 'codex'\n{settings}"));
    let shop = shop_with_env(&Config::read(&text)?, |name| match name {
        "CODEX_CONFIG" => value.map(str::to_owned),
        _ => Some(format!("the {name}")),
    })?;
    let env = &shop.programs["codex"].env;
    assert_eq!(env.len(), 1);
    assert_eq!(env[0].0, "CODEX_CONFIG");
    Ok(env[0].1.clone())
}

#[test]
fn an_agent_with_its_own_command_loses_its_session_modes() {
    let text = WHOLE.replace(
        "[agents.codex]",
        "[agents.codex]\nruns = 'custom'\ncommand = ['pi']\nwrite_mode = 'edit'\nreview_mode = 'read-only'",
    );
    let shop = shop(&text).unwrap();
    let agent = &shop.programs["codex"];
    assert_eq!(agent.write_mode.as_deref(), Some("edit"));
    assert_eq!(agent.review_mode.as_deref(), Some("read-only"));
}

#[test]
fn setting_one_session_mode_loses_the_other_or_keeps_both_defaults() {
    let text = WHOLE.replace("[agents.codex]", "[agents.codex]\nreview_mode = 'read-only'");
    let shop = shop(&text).unwrap();
    let agent = &shop.programs["codex"];
    assert_eq!(agent.write_mode.as_deref(), Some("agent-full-access"));
    assert_eq!(agent.review_mode.as_deref(), Some("read-only"));
}

#[test]
fn a_bad_session_mode_is_accepted_or_shown_at_startup() {
    for setting in [
        "write_mode = ''",
        "review_mode = '  '",
        "write_mode = ['private-value']",
    ] {
        let text = format!("{WHOLE}\n[agents.spare]\nfamily = 'x'\n{setting}");
        let error = Config::read(&text).err().unwrap().to_string();
        assert!(error.contains("needs a mode name") && !error.contains("private-value"));
    }
}

#[test]
fn codex_ignores_the_model_or_loses_its_provider() {
    let settings = "model = 'chosen'\nenv = ['CODEX_CONFIG']";
    let value = r#"{"model":"old","model_provider":"local","model_providers":{"local":{}}}"#;
    let config = codex_config(settings, Some(value)).unwrap();
    let config: serde_json::Value = serde_json::from_str(&config).unwrap();
    assert_eq!(config["model"], "chosen");
    assert_eq!(config["model_provider"], "local");
    let provider = &config["model_providers"]["local"];
    assert_eq!(provider["env_http_headers"]["traceparent"], "TRACEPARENT");
    for text in [settings, "model = 'chosen'"] {
        let config = codex_config(text, None).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&config).unwrap(),
            serde_json::json!({"model": "chosen"})
        );
    }
}

#[test]
fn codex_gets_a_model_when_it_should_choose_its_own() {
    let value = "{\n  \"model_provider\": \"local\"\n}";
    let config = codex_config("env = ['CODEX_CONFIG']", Some(value)).unwrap();
    assert_eq!(config, value);
}

#[test]
fn a_model_hides_a_broken_codex_config() {
    for value in ["private-value", "[]"] {
        let error = codex_config("model = 'chosen'\nenv = ['CODEX_CONFIG']", Some(value)).unwrap_err();
        assert!(error.to_string().contains("invalid CODEX_CONFIG"));
        assert!(!error.to_string().contains(value));
    }
}

#[test]
fn a_plan_is_counted_as_money_or_an_api_key_as_none() {
    let text = WHOLE.replace(
        "[agents.codex]\nfamily = \"openai\"",
        "[agents.codex]\nruns = \"claude\"\ncommand = [\"pi\"]\nfamily = \"anthropic\"",
    );
    for (given, counts) in [("CLAUDE_CODE_OAUTH_TOKEN", false), ("ANTHROPIC_API_KEY", true)] {
        let shop = shop_with(&text, |name| name == given || name == "ROUTER_KEY");
        assert_eq!(shop.unwrap().programs["codex"].knows_cost, counts, "{given}");
    }
}

#[test]
fn an_agent_without_a_role_that_needs_a_sign_in() {
    let text = WHOLE.replace("[router]", "[agents.claude]\nfamily = \"anthropic\"\n[router]");
    let without = |name: &str| !name.starts_with("CLAUDE") && !name.starts_with("ANTHROPIC");
    assert!(!shop_with(&text, without).unwrap().programs.contains_key("claude"));
    let asked = text.replace("review = [\"codex\"", "review = [\"claude\"");
    let refused = shop_with(&asked, without).err().unwrap().to_string();
    assert!(refused.contains("claude needs a sign-in"), "{refused}");
}

#[test]
fn a_check_that_can_not_run_its_program_because_of_where_it_is_installed() {
    let text = WHOLE.replace("\"make check\"", "\"cd src && pi test\"");
    let tools = &shop(&text).unwrap().projects["owner/name"].tools;
    assert!(tools.iter().any(|tool| tool.ends_with("pi")), "{tools:?}");
}

#[test]
fn shipru_merges_in_a_repository_that_is_only_to_be_watched() {
    let more = "[[repo]]\nname = \"Owner/Lands\"\nlevel = \"land\"\ncheck = \"true\"\n[[repo]]\nname = \"Owner/Default\"\ncheck = \"true\"\n";
    let watched = WHOLE.replace("# level = \"land\"", "level = \"observe\"");
    let config = Config::read(&format!("{watched}\n{more}")).unwrap();
    let settings = config.settings().unwrap();
    assert_eq!(settings.repos, ["owner/lands", "owner/default"]);
    assert_eq!(settings.land, ["owner/lands"]);
    let refusal = config.github(|_| Some("token".into())).err().unwrap();
    assert!(refusal.to_string().contains("needs a GitHub app"));
}

#[test]
fn an_update_that_starts_an_empty_record_because_it_looks_in_another_folder() {
    let example = include_str!("../shipru.example.toml").replace("folder = ", "# ");
    let refused = Config::read(&example).unwrap_err().to_string();
    assert!(refused.contains("missing field `folder`"), "{refused}");
}

#[test]
fn a_file_of_models_that_is_ignored_or_changes_something_else() {
    let folder = TempDir::new().unwrap();
    let start = WHOLE.find("# For each agent with a `model`").unwrap();
    let main = folder.path().join("shipru.toml");
    let open = |rest: &str, models: &str| {
        std::fs::write(&main, format!("models_file = \"models.toml\"\n{rest}")).unwrap();
        std::fs::write(folder.path().join("models.toml"), models).unwrap();
        let config = Config::open(&main).map_err(|error| error.to_string());
        config.map(|config| config.with_a_role())
    };
    let (rest, models) = WHOLE.split_at(start);
    assert_eq!(open(rest, models).unwrap(), ["codex", "deepseek"]);
    let shop = shop_of(&Config::open(&main).unwrap(), |_| true).unwrap();
    let held = &shop.projects.values().next().unwrap().always_held;
    assert!(held.contains(&":(icase,glob)**/models.toml".into()), "{held:?}");
    // A table on one line stands at the top of its own file, not in the last table of the other.
    let one_line = toml::from_str::<toml::Table>(models).unwrap();
    let one_line: String = one_line
        .iter()
        .map(|(name, value)| format!("{name} = {value}\n"))
        .collect();
    assert_eq!(open(rest, &one_line).unwrap(), ["codex", "deepseek"]);
    let others = format!("{models}\n[x-usage-line]\npercent = 98\n");
    assert_eq!(open(rest, &others).unwrap(), ["codex", "deepseek"]);
    for (rest, models, says) in [
        (WHOLE, models, "stands in both files"),
        (rest, "level = \"land\"", "models.toml: level belongs"),
        (rest, "[agents]", "missing field `roles`"),
    ] {
        let error = open(rest, models).expect_err(says);
        assert!(error.contains(says), "{error}");
    }
    let named = |name: &str| WHOLE.replacen("folder =", &format!("models_file = {name:?}\nfolder ="), 1);
    let refused = Config::read(&named("models.toml")).err().unwrap().to_string();
    assert!(refused.contains("names a second file"), "{refused}");
    std::os::unix::fs::symlink("models.toml", folder.path().join("link.toml")).unwrap();
    for name in [":!shipru.toml", "../models.toml", "*.toml", "link.toml", ""] {
        std::fs::write(&main, named(name)).unwrap();
        let refused = Config::open(&main).err().unwrap().to_string();
        assert!(refused.contains("no link"), "{name}: {refused}");
    }
    std::fs::write(&main, format!("models_file = \"models.toml\"\n{rest}")).unwrap();
    std::fs::remove_file(folder.path().join("models.toml")).unwrap();
    let error = Config::open(&main).err().unwrap().to_string();
    assert!(error.contains("models.toml can't be read"), "{error}");
}

#[test]
fn answers_are_asked_for_and_there_is_nothing_to_answer() {
    let folder = TempDir::new().unwrap();
    let file = folder.path().join("rules.md");
    for (rules, good) in [
        (None, false),
        (Some("Do little."), false),
        (Some("- **1a** Do little."), true),
    ] {
        let mut text = WHOLE.replace("# [limits]", "[limits]\nrules_answered = true");
        if let Some(rules) = rules {
            std::fs::write(&file, rules).unwrap();
            text = text.replace("[roles]", &format!("[roles]\nrules_file = {file:?}"));
        }
        assert_eq!(shop_with(&text, |_| true).is_ok(), good, "{rules:?}");
    }
}

#[test]
fn an_agent_changes_the_rules_that_its_own_work_is_judged_by() {
    let folder = TempDir::new().unwrap();
    std::fs::write(folder.path().join("rules.md"), "- **1a** Do little.").unwrap();
    // On a Mac, the folder for such files is behind a link of its own.
    let folder = folder.path().canonicalize().unwrap();
    std::fs::create_dir(folder.join("old")).unwrap();
    std::fs::write(folder.join("old/rules.md"), "Do anything.").unwrap();
    std::os::unix::fs::symlink("rules.md", folder.join("link.md")).unwrap();
    std::os::unix::fs::symlink("old", folder.join("now")).unwrap();
    std::os::unix::fs::symlink(folder.join("now"), folder.join("next")).unwrap();
    std::os::unix::fs::symlink(folder.join("old"), folder.join("old/same")).unwrap();
    std::os::unix::fs::symlink("old", folder.join("n*w")).unwrap();
    let shop = |name: &str| {
        let file = folder.join(name);
        let text = WHOLE.replace("[roles]", &format!("[roles]\nrules_file = {file:?}"));
        shop_with(&text, |_| true).map_err(|error| error.to_string())
    };
    // Whoever turns a link gives Shipru other rules, so each one on the way is held like the file itself.
    for (name, rules, names) in [
        ("rules.md", "- **1a** Do little.", vec!["rules.md"]),
        ("link.md", "- **1a** Do little.", vec!["link.md", "rules.md"]),
        ("next/rules.md", "Do anything.", vec!["next", "now", "rules.md"]),
        ("now/same/rules.md", "Do anything.", vec!["now", "same", "rules.md"]),
    ] {
        let good = shop(name).unwrap();
        assert_eq!(good.rules.unwrap(), rules);
        let held = &good.projects.values().next().unwrap().always_held;
        for name in names {
            assert!(held.contains(&format!(":(icase,glob)**/{name}")), "{name}: {held:?}");
        }
    }
    for (name, says) in [("n*w/same/rules.md", "plain name"), ("none.md", "can't be read")] {
        let refused = shop(name).err().unwrap();
        assert!(refused.contains(says), "{refused}");
    }
}
