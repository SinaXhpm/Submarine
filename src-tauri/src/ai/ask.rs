//! The `ask_user` tool: one question for the user, asked in the middle of a
//! run. The run waits for the answer the way a call that needs approval
//! waits, and the answer comes back to the model as that call's result.
//!
//! Every chat that sends tools at all gets this one, chats made before it
//! existed included (`with_tool`, at the start of a run). A chat with no
//! tools sends none: there the model asks in its reply text.
//!
//! The question is the model's words, shown to the user: it is cleaned here
//! (no Tag characters, one line per choice) and cut to a size a card can
//! show.

use serde::Deserialize;
use serde_json::{json, Value};

pub const NAME: &str = "ask_user";

/// The most of a question, and of one choice, that is kept.
const MAX_QUESTION: usize = 2000;
const MAX_CHOICE: usize = 200;
/// The most choices a question offers; the rest are dropped.
const MAX_CHOICES: usize = 6;
/// The most of the user's answer that goes back to the model.
pub const MAX_ANSWER: usize = 4000;

/// What the model gets when the user answers nothing.
pub const SKIPPED: &str = "the user didn't answer this question; go on without it, or ask for what you need another way";

pub fn is_tool(name: &str) -> bool {
    name == NAME
}

/// The chat's tool list has `ask_user`.
pub fn in_list(tools: &Value) -> bool {
    tools.as_array().is_some_and(|l| l.iter().any(|t| t["name"] == NAME))
}

/// `tools` with `ask_user` after the rest, when the list lacks it. A chat
/// that sends no tools keeps none: `null` stays `null`.
pub fn with_tool(tools: &Value) -> Value {
    if tools.is_null() || in_list(tools) {
        return tools.clone();
    }
    let mut list = tools.as_array().cloned().unwrap_or_default();
    list.push(definition());
    Value::Array(list)
}

/// The tool in its neutral form (as `tools::definitions`). Its wording never
/// changes for a chat that has it: a different list would make the provider
/// re-read the whole chat.
///
/// It takes no `server` in a chat with several: the question is for the user,
/// not for a machine, so `with_tool` adds it after that list is made.
pub fn definition() -> Value {
    json!({
        "name": NAME,
        "description": "Ask the user one question and wait for their answer, without ending your turn. Use it when only the user can tell you something: which of several ways they want, a name, a value or a path you can't find out yourself, or a decision before a step that is hard to undo. Asking in your reply text instead ends your turn, and nothing goes on until the user writes again. Ask one short question at a time, in the user's language, and go on as soon as it is answered. Don't ask what a tool can find out, and don't ask for permission to run a call: Submarine already shows every call to the user and asks when its rules say so. The user may answer in their own words, pick one of your choices, or answer nothing.",
        "input_schema": {"type": "object", "additionalProperties": false,
          "properties": {
            "question": {"type": "string", "description": "The question, in the user's language. A few lines at most; plain text, no Markdown."},
            "choices": {"type": "array", "items": {"type": "string"},
              "description": "Up to 6 short answers to pick from, when there are a few sensible ones. The user may still write their own answer."}},
          "required": ["question"]}
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AskIn {
    question: String,
    #[serde(default)]
    choices: Option<Vec<String>>,
}

/// A question for the user, cleaned for its card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Question {
    pub text: String,
    pub choices: Vec<String>,
}

/// Checks a question's input. The error is what the model gets back.
pub fn parse(input: &Value) -> Result<Question, String> {
    use super::shape::{cut, one_line, strip_tags};
    if let Some(raw) = input.get("INVALID_JSON") {
        let raw = raw.as_str().unwrap_or("");
        return Err(format!("INVALID_JSON: the input wasn't valid JSON: {}", cut(raw, 2000)));
    }
    let i: AskIn = serde_json::from_value(input.clone()).map_err(|e| format!("invalid input for {NAME}: {e}"))?;
    let text = strip_tags(i.question.trim()).trim().to_string();
    if text.is_empty() {
        return Err("question must not be empty".into());
    }
    let choices: Vec<String> = i
        .choices
        .unwrap_or_default()
        .iter()
        .map(|c| one_line(c.trim()).trim().to_string())
        .filter(|c| !c.is_empty())
        .map(|c| cut(&c, MAX_CHOICE).to_string())
        .take(MAX_CHOICES)
        .collect();
    Ok(Question { text: cut(&text, MAX_QUESTION).to_string(), choices })
}

/// The question as the card shows it: the cleaned text and choices, in the
/// place of the model's own input. A reload reads it back from here.
pub fn card_input(q: &Question) -> Value {
    json!({"question": q.text, "choices": q.choices})
}

/// The answer as the model gets it, and the line the card keeps as its
/// summary: the user's own words, without what can't be seen in them.
pub fn answer_text(text: &str) -> String {
    use super::shape::{cut, strip_tags};
    cut(strip_tags(text).trim(), MAX_ANSWER).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tool_is_added_once_and_only_where_there_are_tools() {
        // A chat that sends no tools keeps none.
        assert!(with_tool(&Value::Null).is_null());
        let one = with_tool(&super::super::tools::definitions());
        let names: Vec<&str> = one.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["run_command", "list_directory", "read_file", "write_file", "edit_file", NAME]);
        assert!(in_list(&one) && !in_list(&super::super::tools::definitions()));
        // Already there: the list stays byte for byte as it was.
        assert_eq!(with_tool(&one).to_string(), one.to_string());
        assert_eq!(definition().to_string(), definition().to_string());
        assert_eq!(definition()["input_schema"]["additionalProperties"], false);
        // In a chat with several servers the question takes no server.
        let multi = with_tool(&super::super::tools::multi_definitions());
        let last = multi.as_array().unwrap().last().unwrap();
        assert_eq!(last["name"], NAME);
        assert!(last["input_schema"]["properties"].get("server").is_none(), "{last}");
    }

    #[test]
    fn a_question_is_checked_and_cleaned() {
        let q = parse(&json!({"question": "  Which disk?  ", "choices": ["  /dev/sda\nx  ", "", "/dev/sdb"]})).unwrap();
        assert_eq!(q.text, "Which disk?");
        assert_eq!(q.choices, ["/dev/sda\\nx", "/dev/sdb"]);
        // Hidden characters, out of the question and of a choice.
        let hidden = format!("Go on?{}", "\u{E0041}");
        let q = parse(&json!({"question": hidden, "choices": [format!("yes{}", "\u{E0042}")]})).unwrap();
        assert_eq!((q.text.as_str(), q.choices[0].as_str()), ("Go on?", "yes"));
        // At most six choices, each at most 200 bytes.
        let many: Vec<String> = (0..9).map(|i| format!("{i}{}", "x".repeat(400))).collect();
        let q = parse(&json!({"question": "?", "choices": many})).unwrap();
        assert_eq!(q.choices.len(), MAX_CHOICES);
        assert!(q.choices.iter().all(|c| c.len() == MAX_CHOICE));
        assert_eq!(parse(&json!({"question": "x".repeat(MAX_QUESTION + 50)})).unwrap().text.len(), MAX_QUESTION);
        for bad in [json!({"question": "   "}), json!({"question": 7}), json!({"question": "?", "timeout": 5}), json!({"choices": ["a"]}), json!(["not", "an", "object"])] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
        assert!(parse(&json!({"INVALID_JSON": "{\"question\": \"Wh"})).unwrap_err().starts_with("INVALID_JSON"));
        // The answer: cleaned and cut, as the question is.
        assert_eq!(answer_text(" the second one \u{E0043}"), "the second one");
        assert_eq!(answer_text(&"y".repeat(MAX_ANSWER + 10)).len(), MAX_ANSWER);
    }
}
