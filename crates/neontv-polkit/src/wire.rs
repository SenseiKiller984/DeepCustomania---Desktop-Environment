//! Messages between the agent and its prompt process: one JSON object per
//! line on the prompt's stdin and stdout.

use serde::{Deserialize, Serialize};

/// Agent → prompt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToPrompt {
    /// A new request: what is being authorised and who may answer.
    Show {
        action: String,
        message: String,
        icon: String,
        identities: Vec<String>,
        identity: String,
    },
    /// The helper asks a question (`echo` false: a password).
    Prompt {
        text: String,
        echo: bool,
    },
    Info {
        text: String,
    },
    Error {
        text: String,
    },
    /// The answer is being checked.
    Busy,
    /// Done: the prompt quits.
    Close,
}

/// Prompt → agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromPrompt {
    Answer { text: String },
    Identity { name: String },
    Cancel,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let m = ToPrompt::Prompt { text: "Password:".into(), echo: false };
        let s = serde_json::to_string(&m).unwrap();
        assert_eq!(s, r#"{"type":"prompt","text":"Password:","echo":false}"#);
        assert_eq!(serde_json::from_str::<ToPrompt>(&s).unwrap(), m);
        let a: FromPrompt = serde_json::from_str(r#"{"type":"cancel"}"#).unwrap();
        assert_eq!(a, FromPrompt::Cancel);
    }
}
