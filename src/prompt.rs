//! The list behind the colon: every command that goes with what was typed.

use crate::app::App;
use crate::command::{Command, Spec};
use crate::text::fold;

/// A row of the list.
pub struct Choice {
    /// As it is typed, up to the word that is still to come.
    pub line: String,
    /// A word that could follow. Without one the command is whole.
    pub example: Option<String>,
    pub told: String,
    pub key: Option<String>,
}

/// The commands in their groups, and once something is typed all that go with
/// it in one group without a name, the closest first.
pub fn choices(app: &App, typed: &str) -> Vec<(&'static str, Vec<Choice>)> {
    let typed = fold(typed.trim_start());
    let of = |spec: &Spec| rows(app, spec, &typed);
    let groups = app.command_groups();
    if typed.is_empty() {
        return groups
            .into_iter()
            .map(|(name, specs)| (name, specs.into_iter().flat_map(of).collect::<Vec<_>>()))
            .filter(|(_, group)| !group.is_empty())
            .collect();
    }
    let all = groups.into_iter().flat_map(|(_, specs)| specs.into_iter().flat_map(of));
    let mut near: Vec<(usize, Choice)> = all.filter_map(|row| Some((distance(&row, &typed)?, row))).collect();
    near.sort_by_key(|(distance, _)| *distance);
    vec![("", near.into_iter().map(|(_, row)| row).collect())]
}

fn rows(app: &App, spec: &Spec, typed: &str) -> Vec<Choice> {
    let takes = app.takes(spec);
    // Names there are many of show once it is this command that is typed.
    let is_long = takes.len() > 6 && !typed.starts_with(spec.name);
    if (spec.takes_any() && !typed.starts_with(spec.name))
        || is_long
        || matches!(
            spec.name,
            "seek" | "volume" | "strength" | "bass" | "treble" | "room" | "save" | "playlist-name"
        )
    {
        let example = match spec.name {
            "volume" => Some(format!("{:.0}", app.volume)),
            "theme" => Some(app.theme_name().to_string()),
            "headphones" => Some(app.headphones_name().to_string()),
            "strength" => Some(format!("{:.0}", app.settings.tuning.taste().strength * 100.0)),
            "bass" => Some(app.settings.tuning.taste().bass.to_string()),
            "treble" => Some(app.settings.tuning.taste().treble.to_string()),
            "room" => Some(format!("{:.0}", app.settings.tuning.taste().room * 100.0)),
            "playlist" | "append" => takes.first().cloned(),
            _ => spec.takes.first().map(|s| (*s).to_string()),
        };
        let list = takes[..3.min(takes.len())].join(", ");
        let summary = if takes.len() > 3 { format!("{list} …") } else { list };
        return vec![Choice {
            line: format!("{} ", spec.name),
            example,
            told: spec.told.replace("{}", &summary),
            key: None,
        }];
    }
    let words = takes.iter().map(String::as_str).chain(takes.is_empty().then_some(""));
    // One whose names are all missing cannot be typed.
    let row = |(line, word): (String, &str)| {
        let wanted: Command = line.parse().ok()?;
        Some(Choice {
            line,
            example: None,
            told: match (&wanted, app.context().description(&wanted)) {
                (Command::Move(_), _) if app.editing_playlist() => format!("{word} in playlist"),
                (Command::Move(_), _) => spec.told.replace("{}", word),
                (_, Some(words)) => words.to_string(),
                _ => spec.told.replace("{}", word),
            },
            key: app.key_of(&wanted),
        })
    };
    spec.lines(&takes).zip(words).filter_map(row).collect()
}

/// How far a row is from what was typed: 0 when it begins so. `None` when it has
/// nothing to do with it.
fn distance(row: &Choice, typed: &str) -> Option<usize> {
    let line = fold(&row.line);
    if line.starts_with(typed) || row.example.is_some() && typed.starts_with(&line) {
        return Some(0);
    }
    let has = |text: &str, word: &str| text.split_whitespace().any(|own| own.starts_with(word));
    let told = fold(&row.told);
    let mut words = typed.split_whitespace();
    match words.clone().all(|word| has(&line, word)) {
        true => Some(1),
        false => words.all(|word| has(&line, word) || has(&told, word)).then_some(2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_begins_so_comes_before_what_only_tells_of_it() {
        let row = |line: &str, example: Option<&str>, told: &str| Choice {
            line: line.into(),
            example: example.map(String::from),
            told: told.into(),
            key: None,
        };
        let far = |typed: &str| {
            [
                row("add next", None, "play it right after this song"),
                row("seek ", Some("1:30"), "go to a moment"),
            ]
            .map(|row| distance(&row, typed))
        };
        assert_eq!(far("add"), [Some(0), None]);
        assert_eq!(far("next"), [Some(1), None]);
        assert_eq!(far("song next"), [Some(2), None]);
        // The word that it takes is not known.
        assert_eq!(far("seek 0:4"), [None, Some(0)]);
        assert_eq!(far("dance"), [None, None]);
    }
}
