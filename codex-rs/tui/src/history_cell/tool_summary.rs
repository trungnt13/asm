//! Tool identity metadata for optional grouped transcript summaries.

use codex_shell_command::bash::for_each_literal_command_name;
use codex_shell_command::parse_command::extract_shell_command;

#[derive(Clone, Default)]
pub(crate) struct ToolCallSummary {
    pub(crate) count: usize,
    pub(crate) agent_starts: usize,
    pub(crate) agent_completions: usize,
    /// Shared begin/end previews count once within each displayed group.
    pub(crate) count_key: Option<String>,
    pub(crate) running: bool,
    pub(crate) names: Vec<String>,
}

pub(crate) fn command_names(command: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    let add_name = |names: &mut Vec<String>, executable: &str| {
        let name = executable.rsplit(['/', '\\']).next().unwrap_or(executable);
        if !name.is_empty() && !names.iter().any(|existing| existing == name) {
            names.push(name.to_owned());
        }
    };
    if let Some((_, script)) = extract_shell_command(command) {
        for_each_literal_command_name(script, |name| add_name(&mut names, name));
    }
    if names.is_empty()
        && let Some(executable) = command.first()
    {
        add_name(&mut names, executable);
    }
    names
}
