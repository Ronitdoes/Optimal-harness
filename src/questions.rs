use crate::tools::{Field, FieldType, ToolDefinition, ValidatedCall};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const ASK_USER: &str = "ask_user";
pub const MAX_ANSWER_LENGTH: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionForm {
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub kind: QuestionKind,
    pub required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<QuestionOption>,
    #[serde(default)]
    pub allow_other: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    SingleSelect,
    MultiSelect,
    FreeText,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionOption {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Answer {
    Selection {
        option_ids: Vec<String>,
        other: Option<String>,
    },
    Text {
        text: String,
    },
    Skipped,
}

pub type Answers = BTreeMap<String, Answer>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionStatus {
    Pending,
    Answered,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionCard {
    pub id: i64,
    pub run_id: i64,
    pub tool_call_id: String,
    pub created_sequence: i64,
    pub created_at_ms: i64,
    pub completed_at_ms: Option<i64>,
    pub form: QuestionForm,
    pub status: QuestionStatus,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub answers: Answers,
}

pub fn definition() -> ToolDefinition {
    use FieldType::{Boolean, Enum, ObjectArray, String as Text};
    const OPTIONS: &[(&str, FieldType, bool)] = &[
        ("id", Text, true),
        ("label", Text, true),
        ("description", Text, false),
        ("recommended", Boolean, false),
    ];
    const QUESTIONS: &[(&str, FieldType, bool)] = &[
        ("id", Text, true),
        ("title", Text, true),
        ("description", Text, false),
        (
            "kind",
            Enum(&["single_select", "multi_select", "free_text"]),
            true,
        ),
        ("required", Boolean, true),
        ("options", ObjectArray(OPTIONS), false),
        ("allow_other", Boolean, false),
    ];
    ToolDefinition {
        name: ASK_USER.into(),
        description: "Ask 1–5 related questions and wait for the user's answers. Use stable unique IDs. Select questions require 2–6 options. Free-text questions take no options. allow_other adds a custom answer to select questions.".into(),
        fields: [("questions".into(), Field { kind: ObjectArray(QUESTIONS), required: true })].into(),
    }
}

impl QuestionForm {
    pub fn from_call(call: &ValidatedCall) -> Result<Self, String> {
        let form: Self =
            serde_json::from_value(serde_json::Value::Object(call.arguments().clone()))
                .map_err(|_| "Invalid question form".to_string())?;
        form.validate()?;
        Ok(form)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(1..=5).contains(&self.questions.len()) {
            return Err("Ask between 1 and 5 questions.".into());
        }
        let mut ids = BTreeSet::new();
        for question in &self.questions {
            if !valid_id(&question.id)
                || !ids.insert(&question.id)
                || !valid_text(&question.title, 160)
                || !question
                    .description
                    .as_ref()
                    .is_none_or(|text| valid_text(text, 400))
            {
                return Err(
                    "Provide unique question IDs and concise titles and descriptions.".into(),
                );
            }
            if question.kind == QuestionKind::FreeText {
                if !question.options.is_empty() || question.allow_other {
                    return Err("Free-text questions cannot specify choices or Other.".into());
                }
                continue;
            }
            if !(2..=6).contains(&question.options.len()) {
                return Err("Select questions require between 2 and 6 options.".into());
            }
            let mut choices = BTreeSet::new();
            for option in &question.options {
                if !valid_id(&option.id)
                    || !choices.insert(&option.id)
                    || !valid_text(&option.label, 120)
                    || !option
                        .description
                        .as_ref()
                        .is_none_or(|text| valid_text(text, 320))
                {
                    return Err("Provide unique option IDs within each question and concise labels and descriptions.".into());
                }
            }
        }
        Ok(())
    }

    pub fn normalize_answers(&self, mut answers: Answers) -> Result<Answers, String> {
        let mut result = Answers::new();
        for question in &self.questions {
            let answer = answers.remove(&question.id).unwrap_or(Answer::Skipped);
            let normalized = match answer {
                Answer::Skipped if !question.required => Answer::Skipped,
                Answer::Text { text }
                    if question.kind == QuestionKind::FreeText
                        && valid_text(&text, MAX_ANSWER_LENGTH) =>
                {
                    Answer::Text {
                        text: text.trim().into(),
                    }
                }
                Answer::Selection { option_ids, other }
                    if question.kind != QuestionKind::FreeText =>
                {
                    let selected: BTreeSet<_> = option_ids.iter().map(String::as_str).collect();
                    let choices: Vec<_> = question
                        .options
                        .iter()
                        .filter(|option| selected.contains(option.id.as_str()))
                        .map(|option| option.id.clone())
                        .collect();
                    let count = choices.len() + usize::from(other.is_some());
                    if choices.len() != option_ids.len()
                        || count == 0
                        || (question.kind == QuestionKind::SingleSelect && count != 1)
                        || other.as_ref().is_some_and(|text| {
                            !question.allow_other || !valid_text(text, MAX_ANSWER_LENGTH)
                        })
                    {
                        return Err(format!("Choose a valid answer for ‘{}’.", question.title));
                    }
                    Answer::Selection {
                        option_ids: choices,
                        other: other.map(|text| text.trim().into()),
                    }
                }
                _ => return Err(format!("Provide a valid answer for ‘{}’.", question.title)),
            };
            result.insert(question.id.clone(), normalized);
        }
        if !answers.is_empty() {
            return Err("The submission contains an unknown question ID.".into());
        }
        Ok(result)
    }
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_text(text: &str, max: usize) -> bool {
    !text.trim().is_empty()
        && text.len() <= max
        && !text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ToolCall;
    use serde_json::json;

    #[test]
    fn ask_user_checks_nested_schema_and_normalizes_structured_answers() {
        let mut args = json!({"questions":[
            {"id":"design","title":"Pick a design","kind":"single_select","required":true,
             "allow_other":true,"options":[{"id":"a","label":"Option A","recommended":true},{"id":"b","label":"Option B"}]},
            {"id":"checks","title":"Pick checks","kind":"multi_select","required":true,
             "options":[{"id":"lint","label":"Lint"},{"id":"test","label":"Test"}]},
            {"id":"notes","title":"Any notes?","kind":"free_text","required":false}
        ]});
        let schema = definition();
        let parse = |args: &serde_json::Value| {
            schema.validate(&ToolCall {
                id: "call".into(),
                name: ASK_USER.into(),
                arguments: args.to_string(),
            })
        };
        let form = QuestionForm::from_call(&parse(&args).unwrap()).unwrap();
        args["questions"][0]["options"][1]["id"] = json!("a");
        assert!(QuestionForm::from_call(&parse(&args).unwrap()).is_err());
        args["questions"][0]["options"][1]["unknown"] = json!(true);
        assert!(parse(&args).is_err());
        assert!(form.normalize_answers(Answers::new()).is_err());
        let answers = Answers::from([
            (
                "design".into(),
                Answer::Selection {
                    option_ids: vec![],
                    other: Some(" A custom choice ".into()),
                },
            ),
            (
                "checks".into(),
                Answer::Selection {
                    option_ids: vec!["test".into(), "lint".into()],
                    other: None,
                },
            ),
        ]);
        let normalized = form.normalize_answers(answers.clone()).unwrap();
        assert_eq!(normalized["notes"], Answer::Skipped);
        assert_eq!(
            normalized["design"],
            Answer::Selection {
                option_ids: vec![],
                other: Some("A custom choice".into())
            }
        );
        assert_eq!(
            normalized["checks"],
            Answer::Selection {
                option_ids: vec!["lint".into(), "test".into()],
                other: None
            }
        );
        let mut duplicate = answers;
        duplicate.insert(
            "checks".into(),
            Answer::Selection {
                option_ids: vec!["test".into(), "test".into()],
                other: None,
            },
        );
        assert!(form.normalize_answers(duplicate).is_err());
    }
}
