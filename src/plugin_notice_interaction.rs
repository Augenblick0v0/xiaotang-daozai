use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Interaction {
    Approval {
        tool: String,
        cwd: String,
        operation: String,
        reason: String,
    },
    Question {
        questions: Vec<Question>,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Question {
    pub id: String,
    pub prompt: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub options: Vec<Choice>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Choice {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub(crate) enum Decision {
    AllowOnce,
    Deny,
    ReturnToClient,
    Answer { answers: Vec<Answer> },
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub(crate) struct Answer {
    pub id: String,
    pub selected: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub custom: String,
}

fn text(value: &str, max: usize, multiline: bool) -> bool {
    value.len() <= max && value.chars().all(|ch| {
        (!ch.is_control() || multiline && matches!(ch, '\r' | '\n' | '\t'))
            && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

impl Interaction {
    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Approval { tool, cwd, operation, reason } => {
                !tool.trim().is_empty() && text(tool, 128, false) && text(cwd, 1024, false)
                    && text(operation, 12000, true) && text(reason, 2400, true)
            }
            Self::Question { questions } => {
                let mut ids = BTreeSet::new();
                (1..=8).contains(&questions.len()) && questions.iter().all(|question| {
                    let mut labels = BTreeSet::new();
                    !question.id.trim().is_empty() && text(&question.id, 128, false) && ids.insert(&question.id)
                        && !question.prompt.trim().is_empty() && text(&question.prompt, 1600, true)
                        && text(&question.detail, 1600, true) && question.options.len() <= 16
                        && question.options.iter().all(|option| {
                            !option.label.trim().is_empty() && text(&option.label, 160, false)
                                && labels.insert(&option.label) && text(&option.description, 400, true)
                        })
                })
            }
        }
    }

    pub(crate) fn accepts(&self, decision: &Decision) -> bool {
        match (self, decision) {
            (_, Decision::ReturnToClient) | (Self::Approval { .. }, Decision::Deny) => true,
            (Self::Approval { cwd, operation, .. }, Decision::AllowOnce) => {
                !cwd.trim().is_empty() && !operation.trim().is_empty()
            }
            (Self::Question { questions }, Decision::Answer { answers }) => {
                answers.len() == questions.len() && questions.iter().zip(answers).all(|(q, a)| {
                    let selected: BTreeSet<_> = a.selected.iter().collect();
                    let count = a.selected.len() + usize::from(!a.custom.trim().is_empty());
                    a.id == q.id && count > 0 && (q.multiple || count == 1)
                        && text(&a.custom, 4000, true) && selected.len() == a.selected.len()
                        && a.selected.iter().all(|value| q.options.iter().any(|option| &option.label == value))
                })
            }
            _ => false,
        }
    }
}
