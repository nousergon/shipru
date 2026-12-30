use std::{collections::HashMap, sync::Arc};

use serde_json::Value;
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
    let bin = TempDir::new().unwrap();
    for program in ["codex-acp", "pi", "pi-acp"] {
        std::fs::write(bin.path().join(program), "").unwrap();
    }
    let variable = |name: &str| match name {
        "PATH" => Some(bin.path().display().to_string()),
        "EMPTY" => Some(String::new()),
        _ if !has(name) => None,
        _ => Some(format!("the {name}")),
    };
    config.shop(&config.with_a_role(), (), Arc::default(), variable)
}

fn refusal(text: &str) -> String {
    shop(text).err().expect("it was accepted").to_string()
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
        files,
        knows_cost,
        ..
    } = &shop.programs["deepseek"];
    let router = Host {
        name: "localhost".into(),
        port: 4000,
    };
    assert_eq!(*hosts, [router]);
    assert_eq!(*env, [("ROUTER_KEY".into(), "the ROUTER_KEY".into())]);
    assert!(files.iter().all(|(_, text)| !text.contains("the ROUTER_KEY")));
    assert!(!knows_cost, "a cost of zero was believed");
    assert!(shop.projects.contains_key("owner/name"));
}

/// The settings with Codex sent through the router.
fn through(more: &str) -> String {
    WHOLE
        .replace(
            "[agents.codex]",
            &format!("[agents.codex]\nrouter_path = \"/codex\"\n{more}"),
        )
        .replace("[router]", "[router]\nkey_header = \"x-key\"")
}

#[test]
fn an_agent_sent_through_the_router_asks_elsewhere_or_can_not_reach_it() {
    let codex = |text: &str| {
        let program = shop(text).unwrap().programs["codex"].clone();
        (program.hosts, HashMap::<_, _>::from_iter(program.env))
    };
    let address = |env: &HashMap<String, String>| {
        let settings: Value = serde_json::from_str(&env["CODEX_CONFIG"]).unwrap();
        let provider = &settings["model_providers"]["router"];
        assert_eq!(provider["env_http_headers"]["x-key"], "ROUTER_KEY");
        assert_eq!(settings["shell_environment_policy"]["exclude"][0], "ROUTER_KEY");
        provider["base_url"].as_str().unwrap().to_owned()
    };
    assert!(!codex(WHOLE).0.iter().any(|host| host.port == 4000));
    let (hosts, env) = codex(&through(""));
    assert!(hosts.iter().any(|host| host.port == 4000));
    assert_eq!(address(&env), "http://localhost:4000/codex");
    assert_eq!(env["ROUTER_KEY"], "the ROUTER_KEY");
    let router = |url| through("").replace("http://localhost:4000/v1", url);
    let example = Host {
        name: "example.com".into(),
        port: 443,
    };
    let (hosts, env) = codex(&router("https://me:secret@Example.com?key=secret"));
    assert!(hosts.contains(&example));
    assert_eq!(address(&env), "https://example.com:443/codex");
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
fn claude_sent_through_the_router_without_its_key() {
    let claude = "runs = \"claude\"\ncommand = [\"pi\"]";
    let env = shop(&through(claude)).unwrap().programs["codex"].env.clone();
    for (name, value) in [
        ("ANTHROPIC_BASE_URL", "http://localhost:4000/codex"),
        ("ANTHROPIC_CUSTOM_HEADERS", "x-key: the ROUTER_KEY"),
        ("ROUTER_KEY", "the ROUTER_KEY"),
    ] {
        assert!(env.contains(&(name.into(), value.into())), "{env:?}");
    }
}

#[test]
fn a_router_path_that_can_not_work_is_found_only_by_the_agent() {
    let whole = through("");
    for (text, says) in [
        (whole.replace("\"/codex\"", "\"codex\""), "begin with a slash"),
        (
            whole.replace("key_header = \"x-key\"", ""),
            "both key_env and key_header",
        ),
        (
            whole.replace("key_env = \"ROUTER_KEY\"", ""),
            "both key_env and key_header",
        ),
        (whole.replace("ROUTER_KEY", "CODEX_CONFIG"), "sets CODEX_CONFIG already"),
        (through("hosts = [\"router\"]"), "Give the agent a router_path"),
        (whole.replace("x-key", "x-key: a"), "isn't the name of a header"),
        (
            whole.replace("key_env = \"ROUTER_KEY\"", "key_env = \"EMPTY\""),
            "the variable EMPTY",
        ),
        (through("env = [\"CODEX_CONFIG\"]"), "sets CODEX_CONFIG already"),
        (through("runs = \"mine\"\ncommand = [\"pi\"]"), "only claude and codex"),
    ] {
        let said = refusal(&text);
        assert!(said.contains(says), "{said}");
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
