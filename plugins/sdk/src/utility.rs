//! A single background text completion. The host ends the session with
//! `agent.stop` when it receives an answer or reaches its deadline.

use crate::{
    agent::{self, ContentBlock, Event},
    process::{self, Spawn},
};

/// Arguments for `agent.utility`, without access to the conversation's tools or cwd.
pub struct Request<'a> {
    /// The host’s id for this short-lived request.
    pub session: &'a str,
    /// A model offered by the provider (unqualified).
    pub model: &'a str,
    /// Directions for the background job.
    pub instructions: &'a str,
    /// The text the job operates on.
    pub input: &'a str,
    /// For providers that sample a completed turn, its source session id.
    pub source: Option<&'a str>,
}

impl<'a> Request<'a> {
    /// Read the arguments to a host utility call.
    pub fn parse(args: &'a [String]) -> Result<Self, String> {
        let [session, model, instructions, input, source] = args else {
            return Err("Expected session, model, instructions and input.".into());
        };
        if !session.starts_with("utility-") {
            return Err("Expected a utility session.".into());
        }
        Ok(Self {
            session,
            model,
            instructions,
            input,
            source: (!source.is_empty()).then_some(source),
        })
    }

    /// Run a one-shot CLI outside the project. Its output is collected on exit.
    pub fn spawn(&self, command: Vec<String>, cwd: &str, stdin: &str) -> Result<(), String> {
        Spawn::new(command).cwd(cwd).start(self.session)?;
        if let Err(error) = process::write(self.session, stdin) {
            process::kill(self.session);
            return Err(error);
        }
        process::close_stdin(self.session);
        Ok(())
    }
}

/// Return one plain text response to the host, or a failure.
pub fn finish(session: &str, result: Result<String, String>) {
    let reply = match result {
        Ok(text) => Event::Assistant {
            message_id: session.into(),
            parent_tool_use_id: None,
            blocks: vec![ContentBlock::Text { text }],
            cache: None,
        },
        Err(error) => Event::CommandFailed { command: "agent.utility".into(), error },
    };
    if let Err(error) = agent::emit(session, &[reply]) {
        crate::host::log(&format!("Could not deliver utility response for {session}: {error}"));
    }
}

/// Collect a completed CLI's buffered output. Its adapter extracts the text
/// from the CLI's structured response (stderr shares the pipe).
pub fn exited(session: &str, code: Option<i32>, parse: impl FnOnce(&str) -> Option<String>) {
    let result = if code == Some(0) {
        let output = process::Output::new(session).read_string();
        parse(&output).ok_or_else(|| "The provider returned no text.".to_owned())
    } else {
        Err(format!("The provider exited with {code:?}."))
    };
    process::forget(session);
    finish(session, result);
}
