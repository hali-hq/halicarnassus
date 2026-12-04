/// Automatic computer initials derived from a display name. Use the first
/// character of two words, or up to two characters from a single word.
pub fn name_initials(name: &str) -> Option<String> {
    let mut words = name
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '_'))
        .map(|word| word.chars().filter(|c| c.is_alphanumeric()));
    let mut first = words.find(|word| word.clone().next().is_some())?;
    let initial = first.next()?;
    let second = words.find_map(|mut word| word.next()).or_else(|| first.next());
    Some(
        [Some(initial), second]
            .into_iter()
            .flatten()
            .filter_map(|c| c.to_uppercase().next())
            .collect(),
    )
}
