//! Checkboxes written in Markdown (`- [ ] ...`, `* [x] ...`), treated as an Issue's checklist items.

use serde::Serialize;

/// One checkbox parsed from a Markdown body, numbered from 1 in document order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Checkbox {
    pub index: usize,
    pub ticked: bool,
    pub text: String,
}

/// Why a checkbox could not be toggled in a Markdown body.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChecklistError {
    #[error("this issue has no checkboxes")]
    NoCheckboxes,
    #[error("no checkbox matches “{said}”; available: {offered}")]
    NotFound { said: String, offered: String },
    #[error("more than one checkbox matches “{said}”")]
    Ambiguous { said: String },
}

/// Internal match keeping the byte offset of the mark character inside the original body.
struct Found {
    checkbox: Checkbox,
    mark_at: usize,
}

/// Every Markdown task list checkbox in `body`, in order, numbered from 1.
pub fn checkboxes(body: &str) -> Vec<Checkbox> {
    scan(body).into_iter().map(|found| found.checkbox).collect()
}

/// How many checkboxes in `body` are ticked, out of the total: `(ticked, total)`.
pub fn counts(body: &str) -> (usize, usize) {
    let boxes = scan(body);
    let ticked = boxes.iter().filter(|found| found.checkbox.ticked).count();
    (ticked, boxes.len())
}

/// Returns `body` with the matching checkbox toggled to `done`, leaving the rest of the text verbatim.
///
/// `item` matches either a 1-based checkbox number (such as `"2"`) or a case-insensitive substring of its text.
pub fn set_checkbox(body: &str, item: &str, done: bool) -> Result<String, ChecklistError> {
    let found = scan(body);
    if found.is_empty() {
        return Err(ChecklistError::NoCheckboxes);
    }

    let trimmed = item.trim();
    let target = if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let index = trimmed.parse::<usize>().ok();
        match index.and_then(|n| found.iter().find(|entry| entry.checkbox.index == n)) {
            Some(entry) => entry,
            None => {
                return Err(ChecklistError::NotFound {
                    said: item.to_string(),
                    offered: offered_list(&found),
                });
            }
        }
    } else if trimmed.is_empty() {
        return Err(ChecklistError::NotFound {
            said: item.to_string(),
            offered: offered_list(&found),
        });
    } else {
        let needle = trimmed.to_lowercase();
        let matches: Vec<&Found> = found
            .iter()
            .filter(|entry| entry.checkbox.text.to_lowercase().contains(&needle))
            .collect();
        match matches.as_slice() {
            [only] => *only,
            [] => {
                return Err(ChecklistError::NotFound {
                    said: item.to_string(),
                    offered: offered_list(&found),
                });
            }
            _ => {
                return Err(ChecklistError::Ambiguous {
                    said: item.to_string(),
                });
            }
        }
    };

    let mut updated = body.to_string();
    // The existing mark is always a single-byte ASCII char (' ', 'x', or 'X').
    updated.replace_range(
        target.mark_at..target.mark_at + 1,
        if done { "x" } else { " " },
    );
    Ok(updated)
}

fn scan(body: &str) -> Vec<Found> {
    let mut offset = 0;
    let mut found = Vec::new();
    for chunk in body.split_inclusive('\n') {
        if let Some((ticked, mark_rel, text)) = parse_line(chunk) {
            found.push(Found {
                checkbox: Checkbox {
                    index: found.len() + 1,
                    ticked,
                    text: text.to_string(),
                },
                mark_at: offset + mark_rel,
            });
        }
        offset += chunk.len();
    }
    found
}

/// Parses one line as a task list item, returning `(ticked, mark_byte_offset, trimmed_text)`.
fn parse_line(line: &str) -> Option<(bool, usize, &str)> {
    let content = line.strip_suffix('\n').unwrap_or(line);
    let content = content.strip_suffix('\r').unwrap_or(content);
    let indent = content.len() - content.trim_start().len();
    let rest = &content[indent..];
    let rest = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))?;
    let inside = rest.strip_prefix('[')?;
    let mark = inside.chars().next()?;
    let after = inside[mark.len_utf8()..].strip_prefix(']')?;
    if !after.is_empty() && !after.starts_with([' ', '\t']) {
        return None;
    }
    let ticked = match mark {
        ' ' => false,
        'x' | 'X' => true,
        _ => return None,
    };
    // `indent` plus `"- ["` (3 bytes) lands directly on the mark character.
    Some((ticked, indent + 3, after.trim()))
}

fn offered_list(found: &[Found]) -> String {
    found
        .iter()
        .map(|entry| format!("{}. {}", entry.checkbox.index, entry.checkbox.text))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::{Checkbox, ChecklistError, checkboxes, counts, set_checkbox};

    #[test]
    fn checkboxes_are_parsed_across_markers_indents_and_cases() {
        let body = "\
## Criteria
- [ ] First item
- [x] Second item
  * [X] Third item
\t* [ ] Fourth item
- plain bullet
- [?] not a checkbox
- [x]no space after bracket
- [ ]
";
        assert_eq!(
            checkboxes(body),
            vec![
                Checkbox {
                    index: 1,
                    ticked: false,
                    text: "First item".into(),
                },
                Checkbox {
                    index: 2,
                    ticked: true,
                    text: "Second item".into(),
                },
                Checkbox {
                    index: 3,
                    ticked: true,
                    text: "Third item".into(),
                },
                Checkbox {
                    index: 4,
                    ticked: false,
                    text: "Fourth item".into(),
                },
                Checkbox {
                    index: 5,
                    ticked: false,
                    text: "".into(),
                },
            ]
        );
        assert_eq!(counts(body), (2, 5));
        assert_eq!(counts("no tasks here"), (0, 0));
    }

    #[test]
    fn set_checkbox_matches_by_one_based_index_and_preserves_body() {
        let body = "Intro\r\n- [ ] Alpha\r\n  * [X] Beta\r\nOutro";
        let ticked = set_checkbox(body, "1", true).expect("tick 1");
        assert_eq!(ticked, "Intro\r\n- [x] Alpha\r\n  * [X] Beta\r\nOutro");

        let unticked = set_checkbox(&ticked, "2", false).expect("untick 2");
        assert_eq!(unticked, "Intro\r\n- [x] Alpha\r\n  * [ ] Beta\r\nOutro");

        let with_trailing_nl = "- [ ] Only one\n";
        assert_eq!(
            set_checkbox(with_trailing_nl, " 1 ", true).expect("trimmed index"),
            "- [x] Only one\n"
        );
    }

    #[test]
    fn set_checkbox_matches_case_insensitive_substring() {
        let body = "- [ ] Write unit tests\n- [x] Update documentation\n";
        assert_eq!(
            set_checkbox(body, "UNIT TESTS", true).expect("substring tick"),
            "- [x] Write unit tests\n- [x] Update documentation\n"
        );
        assert_eq!(
            set_checkbox(body, "doc", false).expect("substring untick"),
            "- [ ] Write unit tests\n- [ ] Update documentation\n"
        );
    }

    #[test]
    fn set_checkbox_normalizes_uppercase_x_when_ticked() {
        let body = "- [X] Already done\n";
        assert_eq!(
            set_checkbox(body, "1", true).expect("set true"),
            "- [x] Already done\n"
        );
    }

    #[test]
    fn set_checkbox_reports_no_checkboxes_not_found_and_ambiguous() {
        assert_eq!(
            set_checkbox("plain text", "1", true),
            Err(ChecklistError::NoCheckboxes)
        );

        let body = "- [ ] Add parser\n- [ ] Add tests\n";
        assert_eq!(
            set_checkbox(body, "0", true),
            Err(ChecklistError::NotFound {
                said: "0".into(),
                offered: "1. Add parser, 2. Add tests".into(),
            })
        );
        assert_eq!(
            set_checkbox(body, "3", true),
            Err(ChecklistError::NotFound {
                said: "3".into(),
                offered: "1. Add parser, 2. Add tests".into(),
            })
        );
        assert_eq!(
            set_checkbox(body, "missing", true),
            Err(ChecklistError::NotFound {
                said: "missing".into(),
                offered: "1. Add parser, 2. Add tests".into(),
            })
        );
        assert_eq!(
            set_checkbox(body, "", true),
            Err(ChecklistError::NotFound {
                said: "".into(),
                offered: "1. Add parser, 2. Add tests".into(),
            })
        );
        assert_eq!(
            set_checkbox(body, "add", true),
            Err(ChecklistError::Ambiguous { said: "add".into() })
        );
    }

    #[test]
    fn checkboxes_serialize_with_expected_fields() {
        let box_item = Checkbox {
            index: 1,
            ticked: true,
            text: "Ship it".into(),
        };
        let json = serde_json::to_value(&box_item).expect("serialize");
        assert_eq!(
            json,
            serde_json::json!({
                "index": 1,
                "ticked": true,
                "text": "Ship it",
            })
        );
    }
}
