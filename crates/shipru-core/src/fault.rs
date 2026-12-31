use serde::{Deserialize, Serialize};

use crate::spec::{heading, section};

/// Whose fault a failure is, which decides what happens next. There is no
/// "unknown": code that can't say whose fault it is doesn't compile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "whose", content = "what", rename_all = "snake_case")]
pub enum Fault {
    /// Usually wait and try the same stage again. Some session failures use up an attempt.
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
    /// The model's provider refused what the job sent, not the agent itself.
    ContentRefused,
    /// The model's provider wants money first, or the plan is used up. It goes on by itself once that changes.
    Unpaid,
    /// The agent has used what it may spend in a day. The operator set that, so nothing is wrong.
    Spent,
    /// The sandbox could not start.
    Sandbox,
    /// Our own copy of the code could not be read or changed.
    Git,
    /// The disk is nearly full.
    Disk,
    /// Installation or the project's check fails on the default branch.
    BrokenBase,
    /// A review said "fail" without naming a file, a line and a defect.
    NoVerdict,
    /// Shipru itself was stopped in the middle of a step.
    Interrupted,
}

impl Fault {
    /// A disk interruption is charged to the draft as a failed check, including in older ledgers.
    pub const DISK_INTERRUPTION: &str = "The last session was ended before it was done, because ";

    pub fn cut_short(self) -> bool {
        match self {
            Self::Ours(why) => !matches!(why, Ours::AgentStopped | Ours::ContentRefused | Ours::NoVerdict),
            _ => false,
        }
    }
}

impl Ours {
    pub fn words(self) -> &'static str {
        match self {
            Self::Unreachable => "it does not answer",
            Self::Credential => "the sign-in is missing or was refused",
            Self::Refused => "GitHub refused a request",
            Self::AgentStopped => "the agent ends without finishing",
            Self::OutOfTime => "the agent takes too long",
            Self::ContentRefused => "the model's provider refused the content of the job",
            Self::Unpaid => "its account is out of money, or its plan is used up",
            Self::Spent => "it has used its money for the day",
            Self::Sandbox => "the sandbox can't start",
            Self::Git => "its copy of the code can't be used",
            Self::Disk => "the disk is nearly full",
            Self::BrokenBase => "installation or the check failed on the default branch",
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
    /// A label asks for a section that is missing or empty.
    NoSection,
    /// Its text changed after someone with write access labelled it.
    ChangedAfterLabel,
    /// Someone without write access labelled it.
    LabelledByStranger,
    /// It lists a file as if it were there, and it isn't. Often another change has to come first.
    FileMissing,
    InvalidPackage(usize),
    NoPackageAdapter(usize),
}

impl Issue {
    pub fn words(self) -> &'static str {
        match self {
            Self::NoAcceptance => "the issue has no \"Acceptance\" section that says how to tell it is done",
            Self::NoSection => {
                "one of the issue's labels asks for a section that is missing or empty. \
                 `sections` in Shipru's settings says which"
            }
            Self::ChangedAfterLabel => "its words were changed after it was labelled",
            Self::LabelledByStranger => "whoever labelled it may not change this repository",
            Self::InvalidPackage(_) => "the package request is invalid",
            Self::NoPackageAdapter(_) => "the issue requests a package but the repository has no install.add command",
            Self::FileMissing => {
                "a file under \"Files\" isn't in the repository. Write \"create\" behind its name if it is a new one, or \
                 wait for the change that brings it"
            }
        }
    }

    pub fn diagnostic(self) -> String {
        match self {
            Self::InvalidPackage(line) | Self::NoPackageAdapter(line) => format!("{} (line {line})", self.words()),
            _ => self.words().to_owned(),
        }
    }

    /// What an issue's text has to have before an agent is paid to work on it.
    pub fn missing_from(body: &str) -> Option<Self> {
        Self::NoAcceptance.missing(body, |title| title.contains("acceptance"))
    }

    pub fn missing_section(body: &str, name: &str) -> Option<Self> {
        let name = heading(name);
        Self::NoSection.missing(body, |title| !name.is_empty() && title == name)
    }

    fn missing(self, body: &str, fits: impl Fn(&str) -> bool) -> Option<Self> {
        let filled = section(body, fits).is_some_and(|mut lines| lines.any(|line| !line.is_empty()));
        (!filled).then_some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_agent_stopped_entry_is_read_as_a_refusal() {
        let old = r#"{"kind":"failed","fault":{"whose":"ours","what":"agent_stopped"},"detail":"400","agent":"one"}"#;
        assert!(matches!(
            serde_json::from_str::<crate::Event>(old).unwrap(),
            crate::Event::Failed {
                fault: Fault::Ours(Ours::AgentStopped),
                ..
            }
        ));
    }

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
}
