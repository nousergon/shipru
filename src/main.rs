use std::{
    error::Error,
    fs,
    io::{self, IsTerminal, Write as _},
    net::TcpListener,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use clap::{Parser, Subcommand};
use shipru::{
    alert::Alerts,
    alone,
    compare::{self, Book, Comparison, Past, Task},
    config::Config,
    dashboard::Dashboard,
    days::{self, Levels},
    engine::{Engine, Hub, Next, ReviewBy, Shutdown},
    git::{Repo, branch, free_number},
    github::{self, Registration},
    init,
    ledger::{Ledger, Reader, Waiting},
    local::Local,
    log,
    metrics::Metrics,
    offers::{Offer, Router},
    sandbox::{Net, Sandbox},
};
use shipru_core::{Event, Review, Stage};
use signal_hook::consts::{SIGINT, SIGTERM};
use tracing::{error, info, info_span, warn};
use uuid::Uuid;

/// Runs any coding agent on your GitHub issues.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// The settings file
    #[arg(long, global = true, default_value = "shipru.toml")]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write the first settings and an example issue for the repository you are in
    Init {
        /// Where to buy models: openrouter or deepinfra. Without `--model`, it lists them with their prices
        #[arg(long)]
        router: Option<String>,
        /// A model that the router offers. It can be given more than once
        #[arg(long = "model", requires = "router")]
        models: Vec<String>,
    },
    /// Check that everything Shipru needs is there and safe, and say how to fix what isn't
    Doctor,
    /// Run each repository's own check in the sandbox, on its newest code. An issue is worked on only where that passes
    Check {
        /// Repositories from the settings, instead of all
        repos: Vec<String>,
    },
    /// Make the GitHub App that Shipru works as, with one click in your browser
    App,
    /// List the labelled issues, and what is wrong with those that can't be worked on
    Scan,
    /// Work on labelled issues until stopped
    Run,
    /// Work on one issue from a file, in a folder of code, without GitHub
    Try {
        /// The issue. Its first line is the title
        issue: PathBuf,
        /// A git repository. The finished change becomes a branch there
        #[arg(long, default_value = ".")]
        code: PathBuf,
        /// Review this revision against the default branch instead of writing a change
        #[arg(long, value_name = "BRANCH")]
        review: Option<String>,
        /// The revision turned down at the last review
        #[arg(long, value_name = "REVISION", requires_all = ["review", "findings"])]
        earlier: Option<String>,
        /// What that review found
        #[arg(long, value_name = "FILE", requires = "earlier")]
        findings: Option<PathBuf>,
    },
    /// Say what Shipru is doing. It fails if Shipru is down or stuck, and only warns of an agent that keeps failing
    Status,
    /// Begin no new issue, but finish those that were begun. It works at once, also on a Shipru that is running
    Pause,
    /// Begin new issues again after a pause
    Resume,
    /// Show everything that happened to one issue
    Log {
        /// Such as owner/name#12
        issue: String,
    },
    /// Show what was done, how well and at what cost
    Metrics {
        /// Only issues taken in the last so many days
        #[arg(long)]
        days: Option<u64>,
        /// Everything, for another program to read
        #[arg(long)]
        json: bool,
        /// The sums in the text format of Prometheus. Its node exporter reads them from a file
        #[arg(long, conflicts_with_all = ["json", "days"])]
        prometheus: bool,
        /// For daily counts, use this file when a round has no unambiguous level:1 to level:5 label.
        /// `{"rows": [{"repo": "owner/name", "number": 12, "level": 3}]}`, with levels from 1 to 5
        #[arg(long, requires = "json")]
        levels: Option<PathBuf>,
    },
    /// Show all of it on a page in your browser. Only who has the address it prints can open it, and it changes nothing
    Dashboard {
        #[arg(long, default_value_t = 4747)]
        port: u16,
    },
    /// Find out which model is best at your code, on issues that were solved before. GitHub sees nothing of it.
    /// What it costs is counted apart from `shipru run`, against the same daily limits
    Compare {
        /// What to try: a JSON list, each with the `issue` and the `commit` that solved it.
        /// Without it, only the results so far are shown
        tasks: Option<PathBuf>,
        /// Agents from the settings, instead of all that write
        #[arg(long, value_delimiter = ',')]
        agents: Vec<String>,
        /// How often each agent gets each task
        #[arg(long, default_value_t = 1)]
        times: usize,
        /// Everything, for another program to read
        #[arg(long)]
        json: bool,
    },
    /// Select a reviewer answer key offline. Commit the JSON only after success.
    ///
    /// Supply a JSON array with issue (owner/name#12 or owner/tracker#12:owner/name),
    /// commit (40 hex digits), nonblank writer_family, kind and an evidence object. The first ten
    /// by code repository then commit are taken for each kind in this order:
    ///
    /// found_in_review needs review, repair_commit and test.
    ///
    /// repaired_after_merge needs passing_review, repair_commit and test.
    ///
    /// clean needs human_review and repair_checked_through (positive UTC epoch
    /// milliseconds through which you checked the same lines for later repairs).
    ///
    /// Verify each HTTPS review link and what it establishes beforehand. Supply a
    /// different full SHA for repair_commit and name the test that fails on commit
    /// and passes on the repair. Shipru checks the fields only.
    CompareSample { candidates: PathBuf },
    /// Export controller input from compare-sample without the answer key.
    ///
    /// Each row gives the code repository, commit and writer family for reviewer eligibility.
    CompareManifest { sample: PathBuf },
    /// Score completed reviews against the fixed sample, including each pair's shared changes.
    ///
    /// Supply a JSON array with repo, commit, reviewer, reviewer_family, known_fault
    /// (found, missed, unknown or none for clean changes) and findings (an array of
    /// false_alarm or unknown for other findings). Omit unfinished reviews.
    CompareScore { sample: PathBuf, assessments: PathBuf },
    /// Print whether the candidate edits lines still credited to the original on the default branch
    RepairOverlap {
        bare_repo: PathBuf,
        /// Full SHA of the earlier commit
        original: String,
        /// Full SHA of the later commit
        candidate: String,
    },
    /// Prove that no item was lost, and count the items in each stage
    Verify,
    /// How Shipru calls itself, to run a check in a network of its own
    #[command(hide = true)]
    Inside,
}

/// Its errors are in our own words, because `main` logs them.
fn run(cli: &Cli) -> Result<(), Box<dyn Error>> {
    if matches!(cli.command, Command::Inside) {
        return alone::inside().map_err(|trouble| trouble.detail.into());
    }
    if let Command::Init { router, models } = &cli.command {
        return init(&cli.config, router.as_deref(), models);
    }
    if let Command::CompareSample { candidates } = &cli.command {
        let sample = compare::sample(candidates)?;
        io::stdout()
            .lock()
            .write_all(&sample)
            .map_err(|_| "can't write sample")?;
        return Ok(());
    }
    if let Command::CompareManifest { sample } = &cli.command {
        let manifest = compare::manifest(sample)?;
        io::stdout()
            .lock()
            .write_all(&manifest)
            .map_err(|_| "can't write manifest")?;
        return Ok(());
    }
    if let Command::CompareScore { sample, assessments } = &cli.command {
        let report = compare::score(sample, assessments)?;
        io::stdout()
            .lock()
            .write_all(&report)
            .map_err(|_| "can't write scores")?;
        return Ok(());
    }
    if let Command::RepairOverlap {
        bare_repo,
        original,
        candidate,
    } = &cli.command
    {
        let overlaps = Repo::repair_overlap(bare_repo, original, candidate).map_err(|trouble| trouble.detail)?;
        writeln!(io::stdout().lock(), "{overlaps}").map_err(|_| "can't write repair overlap")?;
        return Ok(());
    }
    let config = Config::open(&cli.config)?;
    let ledger = config.folder.join("ledger.db");
    match &cli.command {
        Command::Try {
            issue,
            code,
            review,
            earlier,
            findings,
        } => attempt(
            &config,
            issue,
            code,
            review.as_deref(),
            earlier.as_deref().zip(findings.as_deref()),
        )?,
        Command::Doctor => doctor(&config)?,
        Command::Check { repos } => check(&config, repos)?,
        Command::App => app(&config)?,
        Command::Inside
        | Command::Init { .. }
        | Command::CompareSample { .. }
        | Command::CompareManifest { .. }
        | Command::CompareScore { .. }
        | Command::RepairOverlap { .. } => {}
        Command::Scan => scan(&config)?,
        Command::Run => work(&config, &ledger)?,
        Command::Status => status(&ledger, &config.pause_file())?,
        Command::Pause => {
            fs::create_dir_all(&config.folder)?;
            fs::write(config.pause_file(), "")?;
            println!("Paused. What was begun is finished. `shipru resume` ends the pause.");
        }
        Command::Resume => {
            if config.pause_file().exists() {
                fs::remove_file(config.pause_file())?;
            }
            println!("Not paused.");
        }
        Command::Log { issue } => log(&ledger, issue)?,
        Command::Metrics {
            days,
            json,
            prometheus,
            levels,
        } => {
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            let since = days.map_or(0, |days| now.saturating_sub(days.saturating_mul(86_400)));
            let mut metrics = Metrics::of(&Reader::open(&ledger)?.entries()?, since * 1000, now * 1000);
            metrics.switches = config.who_works()?;
            if *json {
                let levels = match levels {
                    Some(file) => {
                        Levels::parse(&fs::read_to_string(file)?).ok_or("the file of levels holds no list of rows")?
                    }
                    None => Levels::default(),
                };
                metrics.github_limit = github::GithubLimit::read(&config.folder);
                metrics.days = days::days(&metrics.rounds, &levels, &chrono::Local);
                println!("{}", serde_json::to_string(&metrics)?);
            } else if *prometheus {
                print!("{}", metrics.prometheus());
            } else {
                print!("{metrics}");
            }
        }
        Command::Compare {
            tasks,
            agents,
            times,
            json,
        } => {
            let folder = config.comparisons();
            fs::create_dir_all(&folder)?;
            let mut book = Book::open(&folder)?;
            if let Some(tasks) = tasks {
                compare(&config, &folder, tasks, agents, *times, &mut book)?;
            }
            let models = config.models();
            let comparison = Comparison::of(&book.records, &models);
            if *json {
                println!("{}", serde_json::to_string(&comparison)?);
            } else {
                print!("{comparison}");
            }
        }
        Command::Dashboard { port } => {
            // One that never ran has nothing to show yet, but its page can wait for it.
            fs::create_dir_all(&config.folder)?;
            let listener = TcpListener::bind(("127.0.0.1", *port))?;
            let key = Uuid::new_v4().simple().to_string();
            println!(
                "Open http://{}/{key}/ in a browser on this machine.",
                listener.local_addr()?
            );
            let stuck = STUCK;
            Dashboard {
                key,
                config,
                ledger,
                stuck,
            }
            .serve(&listener);
        }
        Command::Verify => {
            let reader = Reader::open(&ledger)?;
            let balance = reader.verify()?;
            for (stage, items) in &balance {
                println!("{:<10} {items}", stage.name());
            }
            println!("{:<10} {}", "total", balance.values().sum::<u64>());
            if !reader.newer().is_empty() {
                println!("Not counted, because a newer release wrote what this one can't read:");
            }
            for id in reader.newer() {
                println!("{id}");
            }
            info!(items = balance.values().sum::<u64>(), "ledger balances");
        }
    }
    Ok(())
}

/// The loop looks around every minute, but a slow GitHub can take it a few.
const STUCK: Duration = Duration::from_secs(10 * 60);

fn log(ledger: &Path, issue: &str) -> Result<(), Box<dyn Error>> {
    let id = issue.parse()?;
    let entries = Reader::open(ledger)?.log(&id)?;
    if entries.is_empty() {
        return Err(format!("{id} was never taken").into());
    }
    for (at, stage, event) in entries {
        let mut event: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&event)?;
        let mut text = |name| event.remove(name).and_then(|value| value.as_str().map(str::to_owned));
        let (kind, detail) = (text("kind").unwrap_or_default(), text("detail").unwrap_or_default());
        println!("{at}  {stage:<12} {kind:<14} {}", serde_json::Value::Object(event));
        // What an agent or a check said has many lines.
        detail.lines().for_each(|line| println!("    {line}"));
    }
    Ok(())
}

fn status(ledger: &Path, pause_file: &Path) -> Result<(), Box<dyn Error>> {
    let reader = Reader::open(ledger)?;
    for Waiting { id, .. } in reader.unfinished()? {
        let Some(item) = reader.item(&id)? else { continue };
        let writer = item
            .writer
            .map(|writer| format!(", written by {writer}"))
            .unwrap_or_default();
        println!(
            "{id}  {}{writer}, {} failed drafts",
            item.stage.name(),
            item.failed_drafts
        );
    }
    if pause_file.exists() {
        println!("Paused. No new issue is begun until `shipru resume`.");
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let agents = reader
        .failing_agents(now)
        .map_err(|_| "ledger::Error in Reader::failing_agents")?;
    // Not a failure of Shipru, whose other agents work on. A deploy that asks for one would undo the very release
    // that repairs the agent.
    for (agent, count, what) in agents {
        let error = format!("Agent {agent:?} failed in {count} sessions (last failure: {what:?})");
        warn!(error, "an agent keeps failing");
    }
    match Reader::seen(ledger)? {
        None => Err("Shipru is not running".into()),
        Some(ago) if ago > STUCK => Err(format!(
            "Shipru is stuck: it has not listed its issues in the last {} minutes. Its log says why",
            STUCK.as_secs() / 60
        )
        .into()),
        Some(ago) => {
            println!("Running. It last looked around {} seconds ago.", ago.as_secs());
            Ok(())
        }
    }
}

fn init(file: &Path, router: Option<&str>, models: &[String]) -> Result<(), Box<dyn Error>> {
    let router = router.map(Router::named).transpose()?;
    let mut offers = router.map(Router::offers).transpose()?.unwrap_or_default();
    if router.is_some() && models.is_empty() {
        println!(
            "{:<60} {:>9} {:>9}",
            "US dollars for a million tokens", "read", "written"
        );
        for Offer {
            model, input, output, ..
        } in offers
        {
            println!("{model:<60} {input:>9.3} {output:>9.3}");
        }
        return Ok(());
    }
    if let Some(model) = models
        .iter()
        .find(|model| !offers.iter().any(|offer| offer.model == **model))
    {
        return Err(format!("the router offers no {model}. Without `--model`, this lists what it offers").into());
    }
    offers.retain(|offer| models.contains(&offer.model));
    let text = init::settings(Path::new("."), variable, router.map(|router| (router, &offers[..])))?;
    let issue = file.with_file_name("issue.md");
    if file == issue || file.try_exists().map_err(|_| "could not check the settings path")? || file.is_symlink() {
        return Err("choose a new settings file distinct from issue.md".into());
    }
    // A failed example must leave init free to try again.
    let new = init::stage(file, &text).map_err(|_| "could not write the settings")?;
    init::example(&issue).map_err(|_| "could not write the example issue")?;
    new.persist_noclobber(file)
        .map_err(|_| "could not write the settings")?;
    println!("{text}");
    println!(
        "Correct the settings in {}, then run `shipru doctor`, `shipru check` and `shipru try {}`.",
        file.display(),
        issue.display()
    );
    Ok(())
}

fn doctor(config: &Config) -> Result<(), Box<dyn Error>> {
    let mut healthy = true;
    let mut say = |what: &str, problems: &[String]| {
        healthy &= problems.is_empty();
        println!("{} {what}", if problems.is_empty() { "ok " } else { "BAD" });
        problems.iter().for_each(|problem| println!("      {problem}"));
    };
    let shop = config
        .shop(&config.with_a_role(), (), Arc::default(), variable)
        .map_err(|error| error.to_string());
    say("agents", shop.as_ref().err().map_or(&[], std::slice::from_ref));
    let tools = shop.map(|shop| shop.tools).unwrap_or_default();

    let room = config.folder.join("doctor");
    fs::create_dir_all(&room)?;
    let room = room.canonicalize()?;
    let sandbox = Sandbox {
        code: &room,
        may_write: false,
        home: &room,
        tools: &tools,
        net: Net::Nothing,
        env: &[],
    };
    let ran = sandbox.run(std::process::Command::new("true"), Duration::from_secs(10));
    say("sandbox", ran.map_err(|trouble| trouble.detail).err().as_slice());

    // Nothing is wrong without it, so it is only told. Where it is there, checks run in it, so it has to work.
    if let Some(helper) = alone::helper() {
        let ran = alone::run(&helper, &sandbox, "true", Duration::from_secs(10));
        say(
            "servers in checks",
            ran.map_err(|trouble| trouble.detail).err().as_slice(),
        );
    } else {
        println!("no  servers in checks: see `local_servers` in shipru.example.toml");
    }

    match config.github(variable) {
        Err(error) => say("GitHub", &[error.to_string()]),
        Ok(github) => {
            for repo in config.repos() {
                // The rules for merging matter only if Shipru may ask for one.
                let problems = if config.lands().any(|lands| lands == repo) {
                    github.unsafe_to_land(repo, config.reviews())
                } else {
                    github.default_branch(repo).map(|_| vec![])
                };
                say(repo, &problems.unwrap_or_else(|trouble| vec![trouble.detail]));
            }
            if let Some(problems) = github.linear_problems() {
                say("Linear", &problems.unwrap_or_else(|trouble| vec![trouble.detail]));
            }
        }
    }
    if config.lands().next().is_some() {
        println!(
            "Check by hand that your Shipru app is on no bypass list of GitHub's rules. Only an administrator can see that."
        );
    }
    if healthy {
        Ok(())
    } else {
        Err("not ready, for the reasons above".into())
    }
}

fn check(config: &Config, named: &[String]) -> Result<(), Box<dyn Error>> {
    let github = &config.github(variable)?;
    let mut shop = config.shop(&[], github, stopped_by_signals(config)?, variable)?;
    // A Shipru that runs uses the folder itself.
    shop.dir = config.folder.join("check");
    fs::create_dir_all(&shop.dir)?;
    shop.dir = shop.dir.canonicalize()?;
    shop.drop_rooms()?;
    let known: Vec<_> = config.repos().collect();
    if let Some(name) = named.iter().find(|name| !known.contains(&name.as_str())) {
        return Err(format!("{name} is not in the settings").into());
    }
    let mut healthy = true;
    for repo in known
        .into_iter()
        .filter(|repo| named.is_empty() || named.iter().any(|name| name == repo))
    {
        let began = Instant::now();
        let failure = shop.sound_base(&format!("{repo}#1").parse()?).err();
        healthy &= failure.is_none();
        let seconds = began.elapsed().as_secs();
        println!(
            "{} {repo}  ({seconds} s)",
            if failure.is_none() { "ok " } else { "BAD" }
        );
        for line in failure.iter().flat_map(|failure| failure.detail.lines()) {
            println!("      {line}");
        }
    }
    if healthy {
        Ok(())
    } else {
        Err("not every repository passes its own check here".into())
    }
}

fn app(config: &Config) -> Result<(), Box<dyn Error>> {
    let repos: Vec<_> = config.repos().collect();
    let registration = Registration::open(github::API, "https://github.com", &repos, &config.folder)
        .map_err(|trouble| trouble.detail)?;
    let address = registration.address().map_err(|trouble| trouble.detail)?;
    println!("Open this in a browser on this machine, and press the button:\n\n  {address}\n");
    let app = registration.wait().map_err(|trouble| trouble.detail)?;
    println!("Put this in your settings:\n");
    println!(
        "  [github]\n  app_id = \"{}\"\n  key_file = {:?}\n",
        app.id, app.key_file
    );
    println!(
        "Then choose its repositories here, and run `shipru doctor`:\n\n  {}",
        app.install
    );
    Ok(())
}

fn scan(config: &Config) -> Result<(), Box<dyn Error>> {
    let github = &config.github(variable)?;
    let mut ready = vec![];
    for place in github.places() {
        ready.extend(github.ready(&place).map_err(|trouble| trouble.detail)?);
    }
    for (id, _) in ready {
        let issue = github.issue(&id).map_err(|trouble| trouble.detail)?;
        let ready = if issue.blocked {
            "waits for another issue"
        } else {
            "ready"
        };
        let state = issue.problem.map_or(ready, shipru_core::Issue::words);
        println!("{id}  {}  ({state})", issue.title);
    }
    Ok(())
}

fn work(config: &Config, ledger: &Path) -> Result<(), Box<dyn Error>> {
    if config.works_on().next().is_none() {
        return Err("level = \"observe\" changes nothing. Use `shipru scan`, or set another level".into());
    }
    let stop = stopped_by_signals(config)?;
    let mut github = config.github(variable)?;
    fs::create_dir_all(&config.folder)?;
    // Opening it shows that no other Shipru works here.
    let ledger = Ledger::open(ledger)?;
    github.record_limits();
    let github = &github;
    for repo in config.lands() {
        let problems = github
            .unsafe_to_land(repo, config.reviews())
            .map_err(|trouble| trouble.detail)?;
        if let Some(problem) = problems.first().and_then(|problem| problem.lines().next()) {
            return Err(format!("{repo} is not safe to merge into: {problem}. `shipru doctor` says more").into());
        }
    }
    let shop = config.shop(&config.with_a_role(), github, Arc::clone(&stop), variable)?;
    let engine = Engine::new(ledger, github, shop, config.settings()?, config.alerts(variable)?);
    info!("working");
    engine.run(&stop)?;
    Ok(())
}

fn stopped_by_signals(config: &Config) -> io::Result<Arc<Shutdown>> {
    let stop = Arc::new(Shutdown::new(config.drain()));
    for signal in [SIGINT, SIGTERM] {
        // The first one lets every step end cleanly. The second ends Shipru at once, which is safe too.
        signal_hook::flag::register_conditional_shutdown(signal, 1, Arc::clone(&stop.requested))?;
        signal_hook::flag::register(signal, Arc::clone(&stop.requested))?;
    }
    Ok(stop)
}

fn compare(
    config: &Config,
    folder: &Path,
    tasks: &Path,
    agents: &[String],
    times: usize,
    book: &mut Book,
) -> Result<(), Box<dyn Error>> {
    let text = fs::read_to_string(tasks).map_err(|error| format!("{} can't be read: {error}", tasks.display()))?;
    let tasks: Vec<Task> = serde_json::from_str(&text).map_err(|error| format!("{}: {error}", tasks.display()))?;
    let folder = folder.canonicalize()?;
    let agents = config.writers(agents)?;
    let names: Vec<_> = agents.iter().map(|agent| agent.name.clone()).collect();
    let mut shop = config.shop(&names, Past(folder.clone()), stopped_by_signals(config)?, variable)?;
    shop.dir = folder;
    shop.drop_rooms()?;
    let github = &config.github(variable)?;
    let result = compare::run(&github, |id| github.issue(id), &shop, &agents, &tasks, times, book);
    if shop.stopping() {
        shop.stop.log_summary();
    }
    result.map_err(|failure| failure.detail.into())
}

fn attempt(
    config: &Config,
    issue: &Path,
    code: &Path,
    review: Option<&str>,
    earlier: Option<(&str, &Path)>,
) -> Result<(), Box<dyn Error>> {
    let text = fs::read_to_string(issue).map_err(|error| format!("{} can't be read: {error}", issue.display()))?;
    let folder = config.folder.join("try");
    // The ledger's own lock lives inside the folder that each try replaces.
    fs::create_dir_all(&config.folder)?;
    let lock = fs::File::open(&config.folder)?;
    lock.lock()?;
    let id = config.first(free_number(code).map_err(|trouble| trouble.detail)?)?;
    let mut local = Local::new(code.canonicalize()?, folder.clone(), &text);
    local.prepare(&id, review, earlier)?;
    let mut settings = config.settings()?;
    // They are for the service. This tries what the settings say.
    settings.switches = None;
    let agents: Vec<_> = if review.is_some() {
        settings.review_by = ReviewBy::Any;
        settings.reviewers.iter().map(|agent| agent.name.clone()).collect()
    } else {
        let agents = settings.writers.iter().chain(&settings.reviewers);
        agents.map(|agent| agent.name.clone()).collect()
    };
    let local = &local;
    let mut shop = config.shop(&agents, local, Arc::default(), variable)?;
    shop.dir.clone_from(&folder);
    // Nobody has reviewed the code here, so nothing else may run what it installs.
    shop.installed = folder.join("installed");
    let records = folder.join("ledger.db");
    let mut ledger = Ledger::open(&records)?;
    if review.is_none() {
        let label = local.issue.label.clone().unwrap_or_default();
        ledger.record(&id, &Event::Admitted { label, labels: vec![] })?;
    }
    let engine = Engine::new(ledger, local, shop, settings, Alerts::default());
    if review.is_some() {
        engine.admit()?;
    }
    loop {
        match engine.step(&id)? {
            Next::Again => {}
            Next::Finished => break,
            // Whoever tries it is watching: end now, instead of waiting for an agent to recover.
            Next::Later => break,
        }
    }
    let reader = Reader::open(&records)?;
    let item = reader.item(&id)?;
    if review.is_some() {
        let Some(item) =
            item.filter(|item| item.stage == Stage::Reviewed && matches!(item.review, Some(Review::By(_))))
        else {
            return Err("no reviewer gave a verdict".into());
        };
        return match item.findings {
            Some(findings) => Err(findings.into()),
            None => Ok(()),
        };
    }
    if item.is_some_and(|item| item.stage == Stage::AlreadyDone) {
        return Ok(());
    }
    if !engine.waits_to_land(&id)? {
        if let Some(why) = reader.last_failure(&id)? {
            println!("{why}");
        }
        return Err("there is no finished change".into());
    }
    println!(
        "The change is on the branch {} in {}.",
        branch(&id.key()),
        code.display()
    );
    Ok(())
}

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn start(cli: &Cli) -> ExitCode {
    let _run = info_span!("run", id = %*log::RUN).entered();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(name: log::COMMAND_FAILED, %error, "failed");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // Answers go to standard output, so the log goes to standard error.
    let installed = if io::stderr().is_terminal() {
        tracing::subscriber::set_global_default(log::terminal(io::stderr))
    } else {
        tracing::subscriber::set_global_default(log::json(io::stderr))
    };
    if let Err(error) = installed {
        eprintln!("there is no log: {error}");
        return ExitCode::FAILURE;
    }
    start(&cli)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn missing_settings_leave_a_person_without_a_next_step() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("missing\nshipru.toml");
        let cli = Cli::parse_from(["shipru", "doctor", "--config", path.to_str().unwrap()]);
        let (reader, writer) = io::pipe().unwrap();
        let _ = tracing::subscriber::with_default(log::terminal(Arc::new(writer)), || start(&cli));

        let line = io::read_to_string(reader).unwrap();
        assert_eq!(line.lines().count(), 1);
        assert!(line.starts_with("shipru: the settings "), "{line}");
        assert!(line.contains("shipru init") && line.contains("--config"), "{line}");
    }

    #[test]
    fn an_error_during_a_run_loses_its_fields_on_a_terminal() {
        let (reader, writer) = io::pipe().unwrap();
        tracing::subscriber::with_default(log::terminal(Arc::new(writer)), || {
            error!(items = 3, "left alone");
        });

        let line = io::read_to_string(reader).unwrap();
        let (time, words) = line.split_once(" ERROR ").unwrap();
        assert!(!time.is_empty());
        assert_eq!(words, "left alone items=3\n");
    }

    #[test]
    fn a_log_line_that_cannot_be_traced_to_its_run() {
        let (reader, writer) = io::pipe().unwrap();
        let cli = Cli::parse_from(["shipru", "verify", "--config", "/nowhere/shipru.toml"]);
        let _ = tracing::subscriber::with_default(log::json(Arc::new(writer)), || start(&cli));

        let lines = io::read_to_string(reader).unwrap();
        assert!(
            lines.contains(r#""error":"the settings /nowhere/shipru.toml can't be read"#),
            "{lines}"
        );
        assert!(lines.contains(r#""spans":[{"id":""#), "{lines}");
    }
}
