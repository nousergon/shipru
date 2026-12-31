//! What an issue's text says in a form that can be checked without a model.

/// The first unindented declaration outside a fenced example. An invalid one still overrides file matching.
pub fn parent(body: &str) -> Option<&str> {
    let mut fence = None;
    for line in body.lines() {
        let text = line.trim_start();
        if let Some((mark, width)) = fence {
            if text.trim_end().len() >= width && text.trim_end().trim_matches(mark).is_empty() {
                fence = None;
            }
        } else if text.starts_with(['`', '~']) {
            let mark = text.as_bytes()[0] as char;
            let width = text.len() - text.trim_start_matches(mark).len();
            if width >= 3 {
                fence = Some((mark, width));
            }
        } else if let Some(value) = line.strip_prefix("Parent:") {
            return Some(value.trim());
        }
    }
    None
}

/// The decision made before an issue's first session.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Lineage {
    pub parent: Option<String>,
    pub inherited_refusals: u32,
    pub inherited_sessions: u32,
    pub lineage_depth: u32,
    pub parent_used_up: bool,
}

impl Lineage {
    pub fn needs_person(&self) -> bool {
        self.parent_used_up && self.lineage_depth > 1
    }
}

/// The exact words under review, with the boundary between title and body unambiguous.
pub fn words(title: &str, body: &str) -> String {
    format!("{}:{title}{body}", title.len())
}

/// How a writer says that it left a listed file as it is, before the file's name and the reason.
pub const UNCHANGED: &str = "UNCHANGED:";

/// The adapter decides which names, versions and options its package manager may use.
pub fn packages(body: &str, enabled: bool) -> Result<Vec<&str>, crate::Issue> {
    let mut packages = Vec::new();
    let lines = numbered_section(body, |title| title == "packages");
    let allowed = |c: u8| c.is_ascii_alphanumeric() || b"@._-/^~= ,".contains(&c);
    for (number, line) in lines.into_iter().flatten().filter(|(_, line)| !line.trim().is_empty()) {
        if !line.starts_with(|c: char| c.is_ascii_alphanumeric()) || !line.bytes().all(allowed) {
            return Err(crate::Issue::InvalidPackage(number));
        }
        if !enabled {
            return Err(crate::Issue::NoPackageAdapter(number));
        }
        packages.push(line);
    }
    Ok(packages)
}

/// The files under the heading "Files": the first name in backquotes on each line, without the line number that may
/// follow it. Skip patterns and names that point out of the repository.
pub fn files(body: &str) -> Vec<&str> {
    listed(body).map(|(_, file)| file).collect()
}

/// The listed files that should be there already: those whose line doesn't call them new.
pub fn existing(body: &str) -> Vec<&str> {
    let called_new = |line: &str| {
        let words = line
            .split('`')
            .step_by(2)
            .flat_map(|text| text.split(|c: char| !c.is_alphanumeric()));
        let mut words = words.map(str::to_lowercase);
        words.any(|word| matches!(word.as_str(), "create" | "created" | "new" | "add" | "added"))
    };
    listed(body)
        .filter(|(line, _)| !called_new(line))
        .map(|(_, file)| file)
        .collect()
}

fn listed(body: &str) -> impl Iterator<Item = (&str, &str)> {
    let lines = section(body, |title| title.starts_with("files")).into_iter().flatten();
    lines
        .filter_map(|line| Some((line, quoted(line).next()?)))
        .map(|(line, name)| match name.rsplit_once(':') {
            Some((file, number)) if number.starts_with(|c: char| c.is_ascii_digit()) => (line, file),
            _ => (line, name),
        })
        .filter(|(_, name)| {
            !name.contains(char::is_whitespace)
                && !name.starts_with(['/', '~', ':'])
                && !name.contains("..")
                && !name.contains(['*', '?', '{'])
        })
}

/// What stands between the words of somebody else's pull request and those of each issue that it closes.
pub const CLOSES: &str = "\n\n## The issue it closes: ";

/// How an issue or a pull request says why its change has to be larger than others: a line with the reason after this.
pub const SIZE: &str = "Size:";

/// Whether it gives such a reason.
pub fn may_be_large(body: &str) -> bool {
    let reasons = body.lines().filter_map(|line| line.trim().strip_prefix(SIZE));
    reasons.into_iter().any(|why| why.chars().any(char::is_alphanumeric))
}

/// The rules, each a list entry that begins with a bold number such as `1a`, to which an answer has no line like `1a: why`.
/// The writer is told that form when it is asked.
pub fn unanswered<'a>(rules: &'a str, answer: &str) -> Vec<&'a str> {
    let number = |line: &'a str| {
        let word = line.trim_start().strip_prefix("- **")?.split([' ', '*', ':']).next()?;
        let word = word.trim_end_matches(|c: char| !c.is_alphanumeric());
        word.starts_with(|c: char| c.is_ascii_digit()).then_some(word)
    };
    let said = |number: &str| {
        answer.lines().any(|line| {
            let line = line.trim_start_matches(|c: char| c.is_whitespace() || "-*`\"".contains(c));
            let after = line.strip_prefix(number).unwrap_or_default();
            let words = after.trim_start_matches(['*', '`', '"']).strip_prefix(':');
            words.is_some_and(|words| words.chars().any(char::is_alphanumeric))
        })
    };
    rules
        .lines()
        .filter_map(number)
        .filter(|number| !said(number))
        .collect()
}

/// The listed files that a draft left alone, although its writer's answer doesn't say why.
pub fn left_alone<'a>(listed: &[&'a str], touched: impl Fn(&str) -> bool, answer: &str) -> Vec<&'a str> {
    let ends = |c: char| "`,:;.".contains(c);
    let bare = |word: &'_ str| {
        let word = word
            .trim_end_matches(ends)
            .trim_end_matches("**")
            .trim_start_matches("**")
            .trim_start_matches('`');
        word.trim_end_matches(ends).to_owned()
    };
    let said = |file: &str| {
        answer.lines().any(|line| {
            // Models like to write lists and bold words.
            let line = line.trim_start_matches(|c: char| c.is_whitespace() || "-*`".contains(c));
            let mut words = line.strip_prefix(UNCHANGED).unwrap_or_default().split_whitespace();
            let named = words
                .find(|word| word.chars().any(char::is_alphanumeric))
                .unwrap_or_default();
            bare(named) == bare(file) && words.any(|why| why.chars().any(char::is_alphabetic))
        })
    };
    let left = listed.iter().filter(|file| !touched(file) && !said(file));
    left.copied().collect()
}

fn acceptance_lines(body: &str) -> impl Iterator<Item = &str> {
    section(body, |title| title.contains("acceptance"))
        .into_iter()
        .flatten()
}

/// Number the outer list in reading order, even if every marker says "1.".
pub fn acceptance(body: &str) -> Vec<(usize, &str)> {
    let entry = |line: &str| {
        let (mark, _) = line.trim_start().split_once(char::is_whitespace)?;
        let number = mark.strip_suffix(['.', ')']);
        (matches!(mark, "-" | "*" | "+")
            || number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
        .then_some(line.len() - line.trim_start().len())
    };
    let outer = acceptance_lines(body).filter_map(entry).min();
    let mut start = true;
    let entries = acceptance_lines(body).filter(|line| {
        if let Some(indent) = outer {
            return entry(line) == Some(indent);
        }
        // A prose section has paragraphs instead of list items.
        let first = start && !line.is_empty();
        start = line.is_empty();
        first
    });
    (1..).zip(entries.map(str::trim_start)).collect()
}

/// The tests that "Acceptance" names as `file::test`: each one's file, and its own name.
pub fn tests(body: &str) -> Vec<(&str, &str)> {
    acceptance_lines(body)
        .flat_map(quoted)
        .flat_map(str::split_whitespace)
        .filter_map(|word| {
            let (file, name) = word.split_once("::")?;
            // A test's parameters follow its name in brackets.
            let name = name.split('[').next()?.rsplit("::").next()?;
            (file.contains('.') && !name.is_empty()).then_some((file, name))
        })
        .collect()
}

pub(crate) fn heading(line: &str) -> String {
    line.trim().trim_matches(['#', ' ', ':']).to_lowercase()
}

/// The lines after the first heading that fits, up to the next one.
pub(crate) fn section(body: &str, fits: impl Fn(&str) -> bool) -> Option<impl Iterator<Item = &str>> {
    Some(numbered_section(body, fits)?.map(|(_, line)| line.trim_end()))
}

fn numbered_section(body: &str, fits: impl Fn(&str) -> bool) -> Option<impl Iterator<Item = (usize, &str)>> {
    let mut lines = body.lines().enumerate().map(|(i, line)| (i + 1, line));
    lines.find(|(_, line)| line.trim_start().starts_with('#') && fits(&heading(line)))?;
    Some(lines.take_while(|(_, line)| !line.trim_start().starts_with('#')))
}

fn quoted(line: &str) -> impl Iterator<Item = &str> {
    line.split('`').skip(1).step_by(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUE: &str = "Do it in `src/z.py`\n\n## Files\n- `src/a.py` with `b`\n- `src/ab.py`\n- `src/c d`\n- `/etc/x`\n- `../x`\n- `src/n.py:12-20`\n\n\
        ### Acceptance\n1. `pytest -q tests/test_a.py::Kind::test_one[x-1] tests/test_b.py` passes, not `std::fs`\n";

    #[test]
    fn a_nested_example_or_another_section_gets_an_acceptance_number() {
        let body = "## Acceptance criteria\n  1) one\n    * example\n    more\n  1) two\n  - last\n## Notes\n- three";
        assert_eq!(acceptance(body), [(1, "1) one"), (2, "1) two"), (3, "- last")]);
        assert_eq!(acceptance(ISSUE).len(), 1);
        assert_eq!(acceptance("## Acceptance\nIt works\non two lines."), [(1, "It works")]);
        assert!(acceptance("## Files\n- one").is_empty());
    }

    #[test]
    fn a_draft_that_does_half_of_the_issue_passes() {
        let listed = files(ISSUE);
        assert_eq!(listed, ["src/a.py", "src/ab.py", "src/n.py"]);
        let listed = &listed[..2];
        let left = |touched: &str, answer: &str| left_alone(listed, |file| file == touched, answer);
        assert_eq!(left("src/a.py", "Done"), ["src/ab.py"]);
        assert_eq!(left("", "x\nUNCHANGED: `src/ab.py`, it does so already"), ["src/a.py"]);
        assert!(left("src/a.py", "- **UNCHANGED:** `src/ab.py`: done before").is_empty());
        assert_eq!(left("src/a.py", "UNCHANGED: src/ab.py"), ["src/ab.py"], "no reason");
        for form in ["src/ab.py.", "**`src/ab.py`**:", "`src/ab.py`,", "- src/ab.py:"] {
            let answer = format!("UNCHANGED: {form} it does so");
            assert!(left("src/a.py", &answer).is_empty(), "{form}");
        }
        assert!(left_alone(&["*.lock"], |_| false, "UNCHANGED: `*.lock`, it does so").is_empty());
        for longer in [
            "src/ab.py.old",
            "src/ab.py_old",
            "src/ab.py::old",
            "src/ab.pyc",
            ".src/ab.py",
        ] {
            let answer = format!("UNCHANGED: {longer}, it does so");
            assert_eq!(left("src/a.py", &answer), ["src/ab.py"], "{longer}");
        }
        assert!(files("Please").is_empty());
    }

    #[test]
    fn a_pattern_under_files_is_taken_for_one_file() {
        let body = "## Files\n- `checks/*.yaml`\n- `src/a.py`\n- `src/?.py`\n- `src/{a,b}.py`";
        assert_eq!(files(body), ["src/a.py"]);
        assert_eq!(existing(body), ["src/a.py"]);
    }

    #[test]
    fn a_new_file_is_looked_for_in_the_code() {
        let body =
            "## Files\n- `src/new.py`\n- `src/b.py` (create), with its tests\n- Newest in `src/c.py`\n- New: `d.py`";
        assert_eq!(existing(body), ["src/new.py", "src/c.py"]);
    }

    #[test]
    fn a_test_that_the_issue_asks_for_was_never_written() {
        assert_eq!(tests(ISSUE), [("tests/test_a.py", "test_one")]);
    }
}
