pub(crate) fn compact_model_name(name: &str) -> String {
    let name = name.to_lowercase();
    let model = name
        .strip_prefix("cursor-agent/")
        .or_else(|| name.strip_suffix(" · cursor"))
        .unwrap_or(&name);
    match model {
        "gemini-4-neon" | "gemini 4 neon" | "gemini neon 4" => return "neo4".to_string(),
        "gemini-4-carbon" | "gemini 4 carbon" | "gemini carbon 4" => return "car4".to_string(),
        _ => {}
    }
    let name = name.strip_prefix("gpt-").unwrap_or(&name);
    let family: String = name
        .chars()
        .filter(|ch| ch.is_alphabetic())
        .take(3)
        .collect();
    let version: String = name.chars().filter(char::is_ascii_digit).collect();
    format!("{family}{version}")
}

pub(crate) fn compact_reasoning_label(label: &str) -> String {
    let (effort, suffix) = label
        .split_once('·')
        .map_or((label, None), |(effort, suffix)| (effort, Some(suffix)));
    let effort: String = effort.to_lowercase().chars().take(3).collect();
    match suffix {
        Some(suffix) => format!("{effort}·{suffix}"),
        None => effort,
    }
}
