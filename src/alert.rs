//! Tells a person when something needs one, through a web address of their choice.

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use serde_json::json;
use shipru_core::{Ours, StopReason};
use tracing::warn;

use crate::github::web;

pub(crate) const LABEL_FAILED: &str = "label_command_failed";

/// The same trouble is not told again before this.
const QUIET: Duration = Duration::from_secs(6 * 60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// Within this time, trouble that often passes by itself counts together.
const TOGETHER: Duration = Duration::from_secs(60 * 60);

#[derive(Default)]
pub struct Alerts {
    /// `None` tells nobody. The log and the ledger have it all the same.
    address: Option<String>,
    faults: Mutex<HashMap<String, Seen>>,
}

#[derive(Default)]
struct Seen {
    times: Vec<Instant>,
    told: Option<Instant>,
}

impl Alerts {
    pub fn new(address: Option<String>) -> Self {
        Self {
            address,
            faults: Mutex::default(),
        }
    }

    /// The author reads why on the issue. This is for whoever runs Shipru.
    pub fn stopped(&self, item: &str, why: StopReason) {
        let kind = match why {
            StopReason::OutOfAttempts => "stopped_out_of_attempts",
            StopReason::Unwritable => "stopped_unwritable",
            StopReason::UsedUp => "stopped_used_up",
            StopReason::TurnedDown => "stopped_turned_down",
            StopReason::NoAgent => "stopped_no_agent",
            StopReason::NoVerdict => "stopped_no_verdict",
            StopReason::ContentRefused => "stopped_content_refused",
            StopReason::VerdictRefused => "stopped_verdict_refused",
            StopReason::TakenOver => "stopped_taken_over",
            StopReason::Outpaced => "stopped_outpaced",
            StopReason::Unready => "stopped_unready",
            StopReason::Issue(_) => "stopped_issue",
        };
        if self.told(kind, QUIET) {
            return;
        }
        self.send(
            kind,
            kind,
            item,
            &format!(
                "Shipru stopped work on {item}. The issue says why. For the next 6 hours, no other issue that stops for \
                 the same reason is told here. `shipru log` has them all."
            ),
        );
    }

    /// One of our own faults. `who` is the agent or repository that it is about.
    pub fn fault(&self, what: Ours, who: &str) {
        self.fault_at(what, who, Instant::now());
    }

    fn fault_at(&self, what: Ours, who: &str, now: Instant) {
        let (enough, kind, act) = match what {
            Ours::Unreachable => (3, "fault_unreachable", "Check the network and githubstatus.com"),
            Ours::AgentStopped | Ours::OutOfTime => (
                3,
                "fault_agent_stopped",
                "Run `shipru doctor`, and see its last sessions in the ledger",
            ),
            Ours::Credential => (1, "fault_credential", "Sign in again, or replace its key"),
            Ours::Unpaid => (
                1,
                "fault_unpaid",
                "Top up its account, or wait until its plan starts again. Shipru tries about once an hour and goes on by itself",
            ),
            Ours::Refused => (1, "fault_refused", "Check that Shipru has the permissions it needs"),
            Ours::BrokenBase => (
                1,
                "fault_broken_base",
                "See the failure in `shipru log` and check the install commands or the failing tests",
            ),
            Ours::Sandbox => (1, "fault_sandbox", "Run `shipru doctor`"),
            Ours::Git => (1, "fault_git", "Check the disk that Shipru uses"),
            Ours::Disk => (
                1,
                "fault_disk",
                "Make room on it, or lower `free_gb`. It goes on by itself once there is room",
            ),
            // Item failures are told when it stops. An interruption or spend limit is by choice.
            Ours::NoVerdict | Ours::ContentRefused | Ours::Interrupted | Ours::Spent => return,
        };
        let quiet = if what == Ours::Unpaid { DAY * 7 } else { QUIET };
        let mut faults = self.faults.lock().unwrap_or_else(PoisonError::into_inner);
        let key = format!("{kind} {who}");
        let seen = faults.entry(key.clone()).or_default();
        seen.times.retain(|time| now.duration_since(*time) < TOGETHER);
        seen.times.push(now);
        if seen.times.len() < enough || seen.told.is_some_and(|told| now.duration_since(told) < quiet) {
            return;
        }
        seen.told = Some(now);
        drop(faults);
        self.send(
            &key,
            kind,
            who,
            &format!("Shipru can't go on with {who}: {}. {act}.", what.words()),
        );
    }

    /// Fewer issues were finished in a day than the operator wants, and these waited all that time.
    pub fn slow(&self, finished: u32, wanted: u32, waiting: &[String]) {
        if self.told("slow", DAY) {
            return;
        }
        let (count, first) = (waiting.len(), &waiting[..waiting.len().min(5)]);
        self.send(
            "slow",
            "slow",
            &first.join(", "),
            &format!(
                "Shipru finished {finished} issues in the last 24 hours, and you want {wanted}. {count} waited all that \
                 time, such as {}. `shipru log` says what each waits for.",
                first.join(", ")
            ),
        );
    }

    /// GitHub was asked to merge these and does not.
    pub fn unmerged(&self, items: &[String]) {
        if items.is_empty() || self.told("unmerged", QUIET) {
            return;
        }
        let first = items[..items.len().min(5)].join(", ");
        self.send(
            "unmerged",
            "unmerged",
            &first,
            &format!(
                "GitHub was asked to merge {} reviewed changes more than 6 hours ago and has not, such as {first}. See on \
                 the pull request what it waits for.",
                items.len()
            ),
        );
    }

    pub fn look_failed(&self, repo: &str) {
        let kind = "look_failed";
        let key = format!("{kind} {repo}");
        if !self.told(&key, QUIET) {
            let text = format!(
                "Shipru could not check a landed change in {repo}. Check the log and the default branch history. \
                 Shipru will try again."
            );
            self.send(&key, kind, repo, &text);
        }
    }

    pub(crate) fn label_failed(&self, item: &str, words: &[u8; 32]) {
        let key = format!("{LABEL_FAILED} {item} {words:x?}");
        if !self.told(&key, Duration::MAX) {
            let text =
                format!("Shipru could not label {item}. Check label_command. Only unrestricted writers may begin it.");
            self.send(&key, LABEL_FAILED, item, &text);
        }
    }

    pub fn trace_failed(&self) {
        let kind = "trace_failed";
        if !self.told(kind, QUIET) {
            let text = "Shipru could not save an agent trace. Check trace_store and the daily counts.";
            self.send(kind, kind, "traces", text);
        }
    }

    /// Whether this was told within `quiet`. If not, it is now.
    fn told(&self, kind: &str, quiet: Duration) -> bool {
        let now = Instant::now();
        let mut faults = self.faults.lock().unwrap_or_else(PoisonError::into_inner);
        let told = &mut faults.entry(kind.to_owned()).or_default().told;
        let lately = told.is_some_and(|told| now.duration_since(told) < quiet);
        if !lately {
            *told = Some(now);
        }
        lately
    }

    /// `text` is what Slack and others that take the same form show. What could not be sent counts as not told, under `key`.
    fn send(&self, key: &str, kind: &str, about: &str, text: &str) {
        let Some(address) = &self.address else { return };
        let alert = json!({ "text": text, "kind": kind, "about": about });
        // The address may hold a secret, and so may an error about it.
        let answer = web(Duration::from_secs(10)).post(address).send_json(alert);
        if !answer.is_ok_and(|answer| answer.status().is_success()) {
            warn!(kind, about, "an alert could not be sent");
            let mut faults = self.faults.lock().unwrap_or_else(PoisonError::into_inner);
            faults.entry(key.to_owned()).or_default().told = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_look_is_told_twice_or_silences_another_repository() {
        let alerts = Alerts::default();
        let told = |key: &str| alerts.faults.lock().unwrap()[key].told.unwrap();
        alerts.look_failed("one");
        let first = told("look_failed one");
        alerts.look_failed("one");
        alerts.look_failed("two");
        assert_eq!(told("look_failed one"), first);
        assert!(told("look_failed two") >= first);
    }

    #[test]
    fn used_up_credit_is_told_again_after_only_seven_hours() {
        let alerts = Alerts::default();
        let first = Instant::now();
        let later = first + Duration::from_secs(7 * 60 * 60);
        for now in [first, later] {
            alerts.fault_at(Ours::Unpaid, "one", now);
            alerts.fault_at(Ours::Credential, "one", now);
        }
        let told = |key: &str| alerts.faults.lock().unwrap_or_else(PoisonError::into_inner)[key].told;
        assert_eq!(told("fault_unpaid one"), Some(first));
        assert_eq!(told("fault_credential one"), Some(later));

        let next = first + DAY * 7;
        alerts.fault_at(Ours::Unpaid, "one", next - Duration::from_secs(1));
        assert_eq!(told("fault_unpaid one"), Some(first));
        alerts.fault_at(Ours::Unpaid, "one", next);
        assert_eq!(told("fault_unpaid one"), Some(next));
    }
}
