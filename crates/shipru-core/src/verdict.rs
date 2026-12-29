use serde::{Deserialize, Serialize, de::Error};

/// A defect a reviewer found, exact enough to act on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub file: String,
    pub line: u32,
    pub problem: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail { findings: Vec<Finding> },
}

impl Verdict {
    /// The form a reviewer is told to answer in.
    pub const FORM: &str = r#"End your answer with exactly one line of JSON, not in a code block, and nothing after it. If the change is good:
{"verdict":"pass"}
If it has a defect, name every one with its file and the line in the new code:
{"verdict":"fail","findings":[{"file":"src/a.py","line":12,"problem":"What goes wrong, and when"}]}"#;

    /// Reads the last line of an answer, which has to be a verdict in exactly this form. Nothing else in an answer counts,
    /// because it may quote a verdict or break off.
    pub fn read(answer: &str) -> serde_json::Result<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Line {
            verdict: String,
            #[serde(default)]
            findings: Vec<Finding>,
        }
        let line: Line = serde_json::from_str(answer.trim_end().lines().last().unwrap_or_default())?;
        match (line.verdict.as_str(), line.findings) {
            ("pass", findings) if findings.is_empty() => Ok(Self::Pass),
            ("fail", findings) if !findings.is_empty() => Ok(Self::Fail { findings }),
            _ => Err(serde_json::Error::custom("neither a pass nor a fail with findings")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAIL: &str = r#"{"verdict":"fail","findings":[{"file":"a.rs","line":3,"problem":"drops the last {item}"}]}"#;

    #[test]
    fn a_verdict_missed_because_of_the_words_before_it() {
        let finding = Finding {
            file: "a.rs".into(),
            line: 3,
            problem: "drops the last {item}".into(),
        };
        let words = r#"I read {the} code, as in `{"a": b}`. {"verdict":"pass"}"#;
        let fail = Verdict::Fail {
            findings: vec![finding],
        };
        assert_eq!(Verdict::read(&format!("{words}\n{FAIL}\n\n")).unwrap(), fail);
        assert_eq!(Verdict::read("Fine.\n{\"verdict\":\"pass\"}").unwrap(), Verdict::Pass);
    }

    #[test]
    fn a_pass_quoted_before_a_refusal_that_is_broken_or_cut_off_counts() {
        for end in 1..FAIL.len() {
            let cut = format!("{{\"verdict\":\"pass\"}}\n{}", &FAIL[..end]);
            assert!(Verdict::read(&cut).is_err(), "{cut}");
        }
        for broken in [
            r#"{verdict:"fail","findings":[]}"#,
            "{'verdict':'fail'}",
            r#"{"verdict":"fail","findings":[],"notes":[{"verdict":"pass"}]}"#,
        ] {
            let answer = format!("{{\"verdict\":\"pass\"}}\n{broken}");
            assert!(Verdict::read(&answer).is_err(), "{answer}");
        }
    }

    #[test]
    fn a_vague_answer_taken_for_a_verdict() {
        for vague in [
            "",
            "Looks good to me",
            r#"{"verdict":"maybe"}"#,
            r#"{"verdict":"fail"}"#,
            r#"{"verdict":"fail","findings":[{"problem":"unclear"}]}"#,
            r#"{"verdict":"pass"} unless it runs twice"#,
            &FAIL.replace("fail", "pass"),
        ] {
            assert!(Verdict::read(vague).is_err(), "{vague}");
        }
    }
}
