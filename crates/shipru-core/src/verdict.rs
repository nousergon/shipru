use serde::{Deserialize, Serialize, de::Error};

/// A defect a reviewer found, exact enough to act on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub file: String,
    pub line: u32,
    pub problem: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    #[serde(flatten)]
    pub finding: Finding,
    pub rule: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail { findings: Vec<Finding> },
}

impl Verdict {
    /// The form a reviewer is told to answer in.
    pub const FORM: &str = r#"Describe the form of an example secret. Never write one out in full.
End your answer with exactly one line of JSON, not in a code block, and nothing after it. If the change is good:
{"verdict":"pass","notes":[]}
If it has a defect, name every one with its file and the line in the new code:
{"verdict":"fail","findings":[{"file":"src/a.py","line":12,"problem":"What goes wrong, and when"}],"notes":[]}
In either case, put anything worth fixing later that doesn't turn the change down in notes, each like a finding with the rule id in "rule" when one applies."#;

    /// Only the last nonempty line counts. Earlier words may quote a verdict.
    pub fn read(answer: &str) -> serde_json::Result<(Self, Vec<Note>)> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Line {
            verdict: String,
            #[serde(default)]
            findings: Vec<Finding>,
            #[serde(default)]
            notes: Vec<Note>,
        }

        // Serde also accepts positional arrays for structs.
        let line = answer.trim_end().lines().next_back().unwrap_or_default();
        if !line.trim_start().starts_with('{') {
            return Err(serde_json::Error::custom("expected a verdict object"));
        }
        let line: Line = serde_json::from_str(line)?;
        match (line.verdict.as_str(), line.findings) {
            ("pass", findings) if findings.is_empty() => Ok((Self::Pass, line.notes)),
            ("fail", findings) if !findings.is_empty() => Ok((Self::Fail { findings }, line.notes)),
            _ => Err(serde_json::Error::custom("neither a pass nor a fail with findings")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAIL: &str = r#"{"verdict":"fail","findings":[{"file":"a.rs","line":3,"problem":"drops the last {item}"}]}"#;
    const PASS: &str = r#"{"verdict":"pass"}"#;

    #[test]
    fn a_verdict_missed_because_of_the_words_before_it() {
        let finding = Finding {
            file: "a.rs".into(),
            line: 3,
            problem: "drops the last {item}".into(),
        };
        let words = r#"I read {the} code, as in `{"a": b}`."#;
        let fail = Verdict::Fail {
            findings: vec![finding],
        };
        assert_eq!(
            Verdict::read(&format!("{words} {PASS}\n{FAIL}\n\n")).unwrap(),
            (fail, vec![])
        );
        assert_eq!(
            Verdict::read(&format!("Fine.\n{PASS}")).unwrap(),
            (Verdict::Pass, vec![])
        );
    }

    #[test]
    fn a_note_on_a_refusal_counted_as_a_defect() {
        let answer = r#"{"verdict":"fail","findings":[{"file":"a","line":1,"problem":"broken"}],"notes":[{"file":"b","line":2,"problem":"unclear","rule":"4c"}]}"#;
        let (verdict, notes) = Verdict::read(answer).unwrap();
        let Verdict::Fail { findings } = verdict else {
            panic!("it passed")
        };
        assert_eq!(findings.len(), 1);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].finding.file, "b");
        assert_eq!(notes[0].rule.as_deref(), Some("4c"));
    }

    #[test]
    fn a_pass_quoted_before_a_refusal_that_is_broken_or_cut_off_counts() {
        for end in 1..FAIL.len() {
            let cut = format!("{PASS}\n{}", &FAIL[..end]);
            assert!(Verdict::read(&cut).is_err(), "{cut}");
        }
        for broken in [
            r#"{verdict:"fail","findings":[]}"#,
            "{'verdict':'fail'}",
            r#"{"verdict":"fail","findings":[],"notes":[{"verdict":"pass"}]}"#,
        ] {
            let answer = format!("{PASS}\n{broken}");
            assert!(Verdict::read(&answer).is_err(), "{answer}");
        }
    }

    #[test]
    fn a_vague_answer_taken_for_a_verdict() {
        for vague in [
            "",
            r#"["pass"]"#,
            r#"{"verdict":"pass","notes":[{"file":"a","line":1,"problem":"p","extra":true}]}"#,
            r#"{"verdict":"pass","extra":true}"#,
            r#"{"verdict":"fail","findings":[]}"#,
            &FAIL.replace("fail", "pass"),
            &FAIL.replace(r#""line""#, r#""extra":true,"line""#),
            &format!("{PASS} unless it runs twice"),
            "Looks good to me",
            r#"{"verdict":"maybe"}"#,
            r#"{"verdict":"fail"}"#,
            r#"{"verdict":"fail","findings":[{"problem":"unclear"}]}"#,
        ] {
            assert!(Verdict::read(vague).is_err(), "{vague}");
        }
    }
}
