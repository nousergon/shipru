//! Whether GitHub's own rules hold back a change that Shipru asks it to merge.
//! Shipru could have a fault too, so it may only ask where GitHub checks as well.

use serde_json::{Value, json};

use super::{Check, Github, SignIn, VERDICT, incomplete_checks, sign_in::Purpose};
use crate::engine::Trouble;

/// What a branch requires before a merge.
pub(super) struct Rules {
    /// Each required check, and the app it has to come from, if that is set.
    checks: Vec<(String, Option<u64>)>,
    /// A required workflow is a check too.
    workflows: bool,
    pub(super) queue: bool,
}

impl Github {
    /// The branch that changes go into. Asking for it also shows that we can see the repository.
    pub fn default_branch(&self, repo: &str) -> Result<String, Trouble> {
        let about = self
            .http
            .get(&self.token(repo, Purpose::Read)?, &format!("/repos/{repo}"))?;
        about["default_branch"]
            .as_str()
            .filter(|branch| !branch.is_empty())
            .map(str::to_owned)
            .ok_or_else(incomplete_checks)
    }

    /// The branch that changes go into, and what it requires.
    pub(super) fn rules(&self, repo: &str) -> Result<(String, Rules), Trouble> {
        let token = self.token(repo, Purpose::Read)?;
        let branch = self.default_branch(repo)?;
        // Rulesets are in one place and the older branch protection in another.
        let rules = self
            .http
            .get(&token, &format!("/repos/{repo}/rules/branches/{branch}?per_page=100"))?;
        let older = self.http.get(&token, &format!("/repos/{repo}/branches/{branch}"))?;
        Ok((branch, Rules::read(&rules, &older)?))
    }

    /// What has to change on GitHub before Shipru may merge here. Nothing means it may.
    pub fn unsafe_to_land(&self, repo: &str, reviewed: bool) -> Result<Vec<String>, Trouble> {
        let (branch, rules) = self.rules(repo)?;
        let mut problems = vec![];
        if !rules.workflows && rules.required().next().is_none() {
            problems.push(format!(
                "GitHub requires no check of your own on {branch}. Require at least one"
            ));
        }
        let app = match &self.sign_in {
            SignIn::App(app) => Some(app.number(&self.http)?),
            SignIn::Token(_) => None,
        };
        let ours = |(name, from): &(String, Option<u64>)| name == VERDICT && from.is_some() && *from == app;
        if rules.queue {
            // A queue tests a commit of its own, which carries no verdict. So every change of anyone would wait there.
            if rules.checks.iter().any(|(name, _)| name == VERDICT) {
                problems.push(format!(
                    "GitHub requires the check \"{VERDICT}\" on {branch}, and nothing passes its merge queue that way. \
                     Remove that rule. Shipru puts only what it reviewed into the queue"
                ));
            }
        } else if reviewed && !rules.checks.iter().any(ours) {
            problems.push(format!(
                "GitHub does not require the check \"{VERDICT}\" on {branch} from your Shipru app only.{}",
                app.map(|app| own_rule(repo, app)).unwrap_or_default()
            ));
        }
        Ok(problems)
    }
}

/// How an administrator adds the rule for Shipru's review. Nobody else's change has one, so it binds Shipru alone.
fn own_rule(repo: &str, app: u64) -> String {
    let role = |id: u8| json!({ "actor_type": "RepositoryRole", "actor_id": id, "bypass_mode": "always" });
    let rule = json!({
        "name": VERDICT,
        "target": "branch",
        "enforcement": "active",
        "conditions": { "ref_name": { "include": ["~DEFAULT_BRANCH"], "exclude": [] } },
        // GitHub's numbers for whoever may write, maintain and administer.
        "bypass_actors": [role(4), role(2), role(5)],
        "rules": [{ "type": "required_status_checks", "parameters": {
            "strict_required_status_checks_policy": false,
            "required_status_checks": [{ "context": VERDICT, "integration_id": app }],
        } }],
    });
    format!(
        " An administrator adds it with this command. It holds back Shipru and no person. Any other app that merges here \
         has to be added to its bypass list:\n\
         echo '{rule}' | gh api repos/{repo}/rulesets --input -"
    )
}

impl Rules {
    /// A workflow may itself wait for the review, as does our verdict.
    fn required(&self) -> impl Iterator<Item = &str> {
        self.checks
            .iter()
            .map(|(name, _)| name.as_str())
            .filter(|name| *name != VERDICT)
    }

    /// GitHub only lists checks it knows about already. The branch may require others.
    pub(super) fn passed(&self, checks: &[Check]) -> bool {
        let mut required = checks.iter().map(|check| check.name.as_str()).chain(self.required());
        required.all(|name| checks.iter().any(|check| check.name == name && check.passed()))
    }

    fn read(rules: &Value, older: &Value) -> Result<Self, Trouble> {
        let rules = rules.as_array().ok_or_else(incomplete_checks)?;
        if rules.iter().any(|rule| !rule["type"].is_string()) {
            return Err(incomplete_checks());
        }
        let has = |kind: &str| rules.iter().any(|rule| rule["type"] == kind);
        let newer = rules.iter().filter(|rule| rule["type"] == "required_status_checks");
        let newer = newer.map(|rule| (&rule["parameters"]["required_status_checks"], "integration_id"));
        let older = &older["protection"]["required_status_checks"]["checks"];
        let mut checks = vec![];
        for (list, app) in newer.chain([(older, "app_id")]) {
            for check in list.as_array().ok_or_else(incomplete_checks)? {
                let name = check["context"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .ok_or_else(incomplete_checks)?;
                checks.push((name.to_owned(), check[app].as_u64()));
            }
        }
        Ok(Self {
            checks,
            workflows: has("workflows"),
            queue: has("merge_queue"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_branch_checks() -> Value {
        json!({ "protection": { "required_status_checks": { "checks": [] } } })
    }

    #[test]
    fn incomplete_rules_look_like_a_branch_that_requires_nothing() {
        let partial = json!([{ "type": "required_status_checks", "parameters": {} }]);
        for rules in [json!({}), partial] {
            assert!(Rules::read(&rules, &no_branch_checks()).is_err());
        }
    }

    #[test]
    fn incomplete_branch_protection_looks_like_no_required_checks() {
        for older in [
            json!({}),
            json!({ "protection": false }),
            json!({ "protection": {} }),
            json!({ "protection": { "required_status_checks": null } }),
            json!({ "protection": { "required_status_checks": { "contexts": ["lint"] } } }),
            json!({ "protection": { "required_status_checks": { "checks": {} } } }),
        ] {
            assert!(Rules::read(&json!([]), &older).is_err());
        }
    }

    #[test]
    fn a_missing_running_or_cancelled_check_lets_a_review_begin() {
        let older = json!({ "protection": { "required_status_checks": { "checks": [{ "context": "lint" }] } } });
        let rules = Rules::read(&json!([]), &older).unwrap();
        assert!(!rules.passed(&[]));
        let check = |conclusion: Option<&str>| {
            serde_json::from_value(json!({ "name": "lint", "required": true, "conclusion": conclusion })).unwrap()
        };
        for conclusion in [None, Some("CANCELLED")] {
            assert!(!rules.passed(&[check(conclusion)]));
        }
        let no_rules = Rules::read(&json!([]), &no_branch_checks()).unwrap();
        assert!(no_rules.passed(&[]));
        assert!(!no_rules.passed(&[check(None)]));
        assert!(rules.passed(&[check(None), check(Some("SUCCESS"))]));
    }
}
