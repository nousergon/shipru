//! What a program of the operator, such as a console, may change while Shipru runs: who works, in which order, and on how
//! many issues at once. It chooses among what the settings allow, and never adds to it.

use std::{fs, io::ErrorKind, path::PathBuf, time::SystemTime};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::engine::Agent;

/// Who works, in this order, and on how many issues at once.
#[derive(Debug, Clone)]
pub struct Roster {
    pub write: Vec<Agent>,
    pub review: Vec<Agent>,
    pub parallel: usize,
}

/// The file with the choice, and what it may choose from.
#[derive(Debug, Clone)]
pub struct Switches {
    pub file: PathBuf,
    pub allowed: Roster,
}

/// What the file says. What is missing stays as the settings have it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    write: Option<Vec<String>>,
    review: Option<Vec<String>>,
    parallel: Option<usize>,
    /// From then on the settings decide again.
    until: Option<String>,
    /// For whoever reads the file.
    #[serde(rename = "by")]
    _by: Option<String>,
    #[serde(rename = "at")]
    _at: Option<String>,
}

/// For a console: what it may offer, what holds without a choice, and what holds now.
#[derive(Debug, Serialize)]
pub struct Report {
    pub allowed: Names,
    pub settings: Names,
    pub now: Names,
    pub chosen: bool,
    /// Why the file's choice doesn't count.
    pub wrong: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Names {
    pub write: Vec<String>,
    pub review: Vec<String>,
    pub parallel: usize,
}

impl Switches {
    /// The settings' roster with the choice in place of each part that it names. `None` without a choice.
    pub fn choose(&self, settings: &Roster, now: SystemTime) -> Result<Option<Roster>, String> {
        let text = match fs::read_to_string(&self.file) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            other => other.map_err(|error| format!("it can't be read: {error}"))?,
        };
        let choice: Choice = serde_json::from_str(&text).map_err(|error| error.to_string())?;
        if let Some(until) = choice.until {
            let until =
                DateTime::parse_from_rfc3339(&until).map_err(|_| "until is no time such as 2027-01-31T08:00:00Z")?;
            if until <= DateTime::<Utc>::from(now) {
                return Ok(None);
            }
        }
        let parallel = choice.parallel.unwrap_or(settings.parallel);
        if parallel == 0 || parallel > self.allowed.parallel {
            return Err(format!("parallel has to be from 1 to {}", self.allowed.parallel));
        }
        Ok(Some(Roster {
            write: pick("write", choice.write, &self.allowed.write, &settings.write)?,
            review: pick("review", choice.review, &self.allowed.review, &settings.review)?,
            parallel,
        }))
    }

    pub fn report(&self, settings: &Roster, now: SystemTime) -> Report {
        let (chosen, wrong) = match self.choose(settings, now) {
            Ok(chosen) => (chosen, None),
            Err(why) => (None, Some(why)),
        };
        Report {
            allowed: self.allowed.names(),
            settings: settings.names(),
            now: chosen.as_ref().unwrap_or(settings).names(),
            chosen: chosen.is_some(),
            wrong,
        }
    }
}

fn pick(part: &str, names: Option<Vec<String>>, allowed: &[Agent], settings: &[Agent]) -> Result<Vec<Agent>, String> {
    let Some(names) = names else {
        return Ok(settings.to_vec());
    };
    let mut picked: Vec<Agent> = vec![];
    for name in names {
        let known = allowed.iter().find(|agent| agent.name == name);
        let agent = known.ok_or_else(|| format!("{part} names an agent that the settings don't allow there"))?;
        if picked.iter().any(|other| other.name == name) {
            return Err(format!("{part} names {name} twice"));
        }
        picked.push(agent.clone());
    }
    if picked.is_empty() {
        return Err(format!("{part} names nobody"));
    }
    Ok(picked)
}

impl Roster {
    pub fn names(&self) -> Names {
        let names = |agents: &[Agent]| agents.iter().map(|agent| agent.name.clone()).collect();
        Names {
            write: names(&self.write),
            review: names(&self.review),
            parallel: self.parallel,
        }
    }
}
