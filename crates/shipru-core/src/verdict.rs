use serde::{Deserialize, Serialize};
use serde_json::Value;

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

    /// Reads the last verdict in an answer, with the notes beside it. `None` if that one is not in the right form. An object
    /// inside another is no verdict. A note in the wrong form is left out, because the verdict counts without it.
    pub fn find(answer: &str) -> Option<(Self, Vec<Note>)> {
        let (mut rest, mut last) = (answer, None);
        while let Some(start) = rest.find('{') {
            rest = &rest[start..];
            let mut objects = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
            let read = objects.next();
            let Some(Ok(object)) = read else {
                rest = &rest[1..];
                // It is broken or cut off, and may be the verdict itself.
                if rest.trim_start().is_empty() || rest.trim_start().starts_with('"') {
                    return None;
                }
                continue;
            };
            let (text, after) = rest.split_at(objects.byte_offset());
            if object.get("verdict").is_some() {
                last = Some((text, object));
            }
            rest = after;
        }
        let (text, object) = last?;
        let notes = object.get("notes").and_then(Value::as_array).into_iter().flatten();
        let notes = notes.filter_map(|note| Note::deserialize(note).ok()).collect();
        Some((serde_json::from_str(text).ok()?, notes))
    }

    /// The defects it names.
    pub fn findings(&self) -> &[Finding] {
        match self {
            Self::Pass => &[],
            Self::Fail { findings } => findings,
        }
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
            Some((
                Verdict::Fail {
                    findings: vec![finding]
                },
                vec![]
            ))
        );
        assert_eq!(
            Verdict::find("Fine.\n{\"verdict\":\"pass\"}"),
            Some((Verdict::Pass, vec![]))
        );
    }

    #[test]
    fn a_note_lost_or_taken_for_a_defect() {
        let answer = r#"{"verdict":"pass","notes":["unclear",{"file":"a.rs","line":3,"problem":"typed twice, as in {b}","rule":"4a"}]}"#;
        let (verdict, notes) = Verdict::find(answer).unwrap();
        assert_eq!(verdict, Verdict::Pass);
        assert_eq!(notes.len(), 1);
        assert_eq!((notes[0].at.line, notes[0].rule.as_deref()), (3, Some("4a")));
    }

    #[test]
    fn a_refusal_overruled_by_an_object_inside_it() {
        let whole =
            r#"{"verdict":"fail","findings":[{"file":"a.rs","line":3,"problem":"x"}],"notes":[{"verdict":"pass"}]}"#;
        let (verdict, notes) = Verdict::find(whole).unwrap();
        assert_eq!((verdict.findings().len(), notes.len()), (1, 0));
        let broken = whole.replace("\"x\"", "\"an \"x\"\"");
        assert_eq!(Verdict::find(&broken), None);
        let before = r#"Without this it would be {"verdict":"pass"}. But: "#;
        for end in 1..whole.len() {
            assert_eq!(Verdict::find(&format!("{before}{}", &whole[..end])), None, "{end}");
        }
        let later = format!("{whole}\n{{\"verdict\":\"unsure\",\"notes\":[]}}");
        assert_eq!(Verdict::find(&later), None, "notes of one and the verdict of another");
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
