use serde::{Deserialize, Serialize};

use crate::spec::section;

/// Whose fault a failure is, which decides what happens next. There is no
/// "unknown": code that can't say whose fault it is doesn't compile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "whose", content = "what", rename_all = "snake_case")]
pub enum Fault {
    /// Wait and try the same stage again. The item loses nothing.
    Ours(Ours),
    /// Back to the start with the findings. Counts as an attempt.
    Draft(Draft),
    /// Stop, and say what to change in the issue.
    Issue(Issue),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ours {
    /// The network, a model or GitHub did not answer.
    Unreachable,
    /// A sign-in or token was missing or refused.
    Credential,
    /// GitHub understood the request and said no.
    Refused,
    /// The agent ended without finishing.
    AgentStopped,
    /// The agent was still working at the end of its time.
    OutOfTime,
    /// The model's provider wants money first, or the plan is used up. It goes on by itself once that changes.
    Unpaid,
    /// The agent has used what it may spend in a day. The operator set that, so nothing is wrong.
    Spent,
    /// The model reached its provider's limit. The reset, if known, is Unix milliseconds. It is not recorded, so that the
    /// ledger and the metrics have one word for it, as for every other fault.
    RateLimited(#[serde(skip)] Option<u64>),
    /// The sandbox could not start.
    Sandbox,
    /// Our own copy of the code could not be read or changed.
    Git,
    /// The disk is nearly full.
    Disk,
    /// The project's check fails before anyone changed anything.
    BrokenBase,
    /// A review said "fail" without naming a file, a line and a defect.
    NoVerdict,
    /// Shipru itself was stopped in the middle of a step.
    Interrupted,
}

impl Ours {
    pub fn words(self) -> &'static str {
        match self {
            Self::Unreachable => "it does not answer",
            Self::Credential => "the sign-in is missing or was refused",
            Self::Refused => "GitHub refused a request",
            Self::AgentStopped => "the agent ends without finishing",
            Self::OutOfTime => "the agent takes too long",
            Self::Unpaid => "its account is out of money, or its plan is used up",
            Self::Spent => "it has used its money for the day",
            Self::RateLimited(_) => "the model reached its limit",
            Self::Sandbox => "the sandbox can't start",
            Self::Git => "its copy of the code can't be used",
            Self::Disk => "the disk is nearly full",
            Self::BrokenBase => "the check fails without any change",
            Self::NoVerdict => "the review gave no verdict",
            Self::Interrupted => "Shipru was stopped",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Draft {
    /// The agent finished and changed nothing, and didn't say that nothing has to change.
    Empty,
    /// The project's own check failed.
    CheckFailed,
    /// The reviewer found a defect.
    ReviewFindings,
    /// A person who may change the repository wants it otherwise.
    ChangesAsked,
    /// It holds something that must never be pushed.
    Forbidden,
    /// It no longer merges cleanly.
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Issue {
    /// It does not say how to tell that it is done.
    NoAcceptance,
    /// Its text changed after someone with write access labelled it.
    ChangedAfterLabel,
    /// Someone without write access labelled it.
    LabelledByStranger,
    /// It lists a file as if it were there, and it isn't. Often another change has to come first.
    FileMissing,
    /// The agent rejected the request as invalid.
    InvalidRequest,
}

impl Issue {
    pub fn words(self) -> &'static str {
        match self {
            Self::InvalidRequest => "the agent rejected the request as invalid",
            Self::NoAcceptance => "the issue has no \"Acceptance\" section that says how to tell it is done",
            Self::ChangedAfterLabel => "its words were changed after it was labelled",
            Self::LabelledByStranger => "whoever labelled it may not change this repository",
            Self::FileMissing => {
                "a file under \"Files\" isn't in the repository. Write \"create\" behind its name if it is a new one, or \
                 wait for the change that brings it"
            }
        }
    }

    /// What an issue's text has to have before an agent is paid to work on it.
    pub fn missing_from(body: &str) -> Option<Self> {
        let filled = section(body, |title| title.contains("acceptance"))
            .is_some_and(|mut lines| lines.any(|line| !line.is_empty()));
        (!filled).then_some(Self::NoAcceptance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_issue_that_never_says_when_it_is_done() {
        let missing = Some(Issue::NoAcceptance);
        assert_eq!(Issue::missing_from("Please fix it"), missing);
        assert_eq!(Issue::missing_from("## Acceptance\n\n## Notes\nlater"), missing);
        assert_eq!(
            Issue::missing_from("## Why\nx\n### Acceptance criteria\r\n\r\n- it works"),
            None
        );
    }

    #[test]
    fn a_limit_is_recorded_as_an_object_where_every_other_fault_is_a_word() {
        let recorded = serde_json::to_value(Fault::Ours(Ours::RateLimited(Some(1)))).unwrap();
        assert_eq!(recorded, serde_json::json!({ "whose": "ours", "what": "rate_limited" }));
        let read: Fault = serde_json::from_value(recorded).unwrap();
        assert_eq!(read, Fault::Ours(Ours::RateLimited(None)));
    }
}
