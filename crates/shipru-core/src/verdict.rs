use serde::{Deserialize, Serialize};

/// A defect a reviewer found, exact enough to act on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub file: String,
    pub line: u32,
    pub problem: String,
}

/// What a reviewer thinks worth fixing later. It turns nothing down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    #[serde(flatten)]
    pub at: Finding,
    /// The id of the rule it is about, if the project's rules have one.
    #[serde(default)]
    pub rule: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail { findings: Vec<Finding> },
}

impl Verdict {
    /// The form a reviewer is told to answer in.
    pub const FORM: &str = r#"End your answer with exactly one line of JSON and nothing after it. If the change passes:
{"verdict":"pass","notes":[]}
If it has a defect, name every one with its file and the line in the new code:
{"verdict":"fail","findings":[{"file":"src/a.py","line":12,"problem":"What goes wrong, and when"}],"notes":[]}
In "notes", put whatever is worth fixing later but doesn't turn the change down, each like a finding, with the id of the rule it is about: {"file":"src/a.py","line":12,"problem":"What, and why","rule":"3a"}."#;

    /// Reads the last verdict in an answer. `None` if there is none in the right form.
    pub fn find(answer: &str) -> Option<Self> {
        let starts = answer.rmatch_indices('{').map(|(at, _)| &answer[at..]);
        starts
            .filter_map(|text| serde_json::Deserializer::from_str(text).into_iter().next())
            .find_map(Result::ok)
    }

    /// What the reviewer noted beside that verdict. A note in the wrong form is left out, because the verdict counts without it.
    pub fn notes(answer: &str) -> Vec<Note> {
        #[derive(Deserialize)]
        struct Beside {
            #[serde(rename = "verdict")]
            _verdict: String,
            #[serde(default)]
            notes: serde_json::Value,
        }
        let mut starts = answer.rmatch_indices('{').map(|(at, _)| &answer[at..]);
        let beside = starts.find_map(|text| {
            serde_json::Deserializer::from_str(text)
                .into_iter::<Beside>()
                .next()?
                .ok()
        });
        let Some(serde_json::Value::Array(notes)) = beside.map(|beside| beside.notes) else {
            return vec![];
        };
        notes
            .into_iter()
            .filter_map(|note| serde_json::from_value(note).ok())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_verdict_missed_because_of_the_words_around_it() {
        let fail = r#"I read {the} code.
```json
{"verdict": "fail", "findings": [
  {"file": "a.rs", "line": 3, "problem": "drops the last {item}"}
]}
```
"#;
        let finding = Finding {
            file: "a.rs".into(),
            line: 3,
            problem: "drops the last {item}".into(),
        };
        assert_eq!(
            Verdict::find(fail),
            Some(Verdict::Fail {
                findings: vec![finding]
            })
        );
        assert_eq!(Verdict::find("Fine.\n{\"verdict\":\"pass\"}"), Some(Verdict::Pass));
    }

    #[test]
    fn a_note_lost_or_taken_for_a_defect() {
        let answer = r#"{"verdict":"pass","notes":["unclear",{"file":"a.rs","line":3,"problem":"typed twice, as in {b}","rule":"4a"}]}"#;
        assert_eq!(Verdict::find(answer), Some(Verdict::Pass));
        let notes = Verdict::notes(answer);
        assert_eq!(notes.len(), 1);
        assert_eq!((notes[0].at.line, notes[0].rule.as_deref()), (3, Some("4a")));
    }

    #[test]
    fn a_vague_answer_taken_for_a_verdict() {
        for vague in [
            "Looks good to me",
            r#"{"verdict":"maybe"}"#,
            r#"{"verdict":"fail"}"#,
            r#"{"verdict":"fail","findings":[{"problem":"unclear"}]}"#,
        ] {
            assert_eq!(Verdict::find(vague), None, "{vague}");
        }
    }
}
