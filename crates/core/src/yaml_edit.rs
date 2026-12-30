//! Changing a YAML file somebody wrote by hand: only the lines of the keys
//! that changed are written again, so comments, order and the way the rest is
//! written stay.

use serde_yaml::{Mapping, Value};

/// `text`, which says `old`, changed to say `new`. What cannot be changed in
/// place, such as `{a: 1}` on one line, is written anew.
///
/// # Errors
///
/// Returns an error if `new` cannot be written as YAML.
pub fn update(
    text: &str,
    old: &Mapping,
    new: &Mapping
) -> Result<String, serde_yaml::Error> {
    let edited = edit(text, old, new)?;
    // Whatever way the file was written in: it must say `new`.
    let is_right = match serde_yaml::from_str(&edited) {
        Ok(Value::Mapping(said)) => said == *new,
        Ok(Value::Null) => new.is_empty(),
        _ => false
    };
    if is_right {
        Ok(edited)
    } else {
        serde_yaml::to_string(new)
    }
}

/// Does what [`update`] says, without looking at the result.
fn edit(
    text: &str,
    old: &Mapping,
    new: &Mapping
) -> Result<String, serde_yaml::Error> {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    for (key, value) in old {
        let after = new.get(key);
        if after == Some(value) {
            continue;
        }
        let Some((start, end)) = block(&lines, key) else {
            continue;
        };
        let with = match after {
            Some(after) => {
                let own = lines.get(start..end).unwrap_or_default();
                changed(own, key, value, after)?
            }
            None => Vec::new()
        };
        lines.splice(start..end, with);
    }
    for (key, value) in new {
        if !old.contains_key(key) {
            lines.extend(written(key, value)?);
        }
    }
    let mut text = lines.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    Ok(text)
}

/// The lines `key: value` takes.
fn written(
    key: &Value,
    value: &Value
) -> Result<Vec<String>, serde_yaml::Error> {
    let map = Mapping::from_iter([(key.clone(), value.clone())]);
    let text = serde_yaml::to_string(&map)?;
    Ok(text.lines().map(str::to_string).collect())
}

/// Where the lines of `key` are among `lines`, which begin without a space.
/// Comments and empty lines after them belong to what follows.
fn block(lines: &[String], key: &Value) -> Option<(usize, usize)> {
    let key = key.as_str()?;
    let is_key = |line: &str| {
        [key.to_string(), format!("'{key}'"), format!("\"{key}\"")]
            .iter()
            .filter_map(|key| line.strip_prefix(key.as_str()))
            .any(|rest| rest.trim_start().starts_with(':'))
    };
    let start = lines.iter().position(|line| is_key(line))?;
    let is_inside = |line: &String| {
        line.starts_with([' ', '\t', '-', ']', '}', '#'])
            || line.trim().is_empty()
    };
    let inside = lines.iter().skip(start + 1).take_while(|l| is_inside(l));
    let mut end = start + 1 + inside.count();
    while end > start + 1
        && lines
            .get(end - 1)
            .is_some_and(|line| line.trim().is_empty() || line.starts_with('#'))
    {
        end -= 1;
    }
    Some((start, end))
}

/// The lines `own` of `key`, changed from `old` to `new`.
fn changed(
    own: &[String],
    key: &Value,
    old: &Value,
    new: &Value
) -> Result<Vec<String>, serde_yaml::Error> {
    let Some((first, inside)) = own.split_first() else {
        return written(key, new);
    };
    if !inside.is_empty() {
        let in_place = match (old, new) {
            (Value::Sequence(old), Value::Sequence(new)) => {
                changed_list(inside, old, new)?
            }
            (Value::Mapping(old), Value::Mapping(new)) => {
                changed_table(inside, old, new)?
            }
            _ => None
        };
        if let Some(inside) = in_place {
            return Ok(std::iter::once(first.clone()).chain(inside).collect());
        }
    }
    let mut lines = written(key, new)?;
    // The comment behind a value on the same line.
    if inside.is_empty()
        && let Some((said, comment)) = first.rsplit_once(" #")
        && let Ok(Value::Mapping(said)) = serde_yaml::from_str(said)
        && said.get(key) == Some(old)
        && let Some(line) = lines.first_mut()
    {
        line.push_str(" #");
        line.push_str(comment);
    }
    Ok(lines)
}

/// The lines `inside` of a list, one for each of `old`, changed to have the
/// ones in `new`. `None` when they are not written like that.
fn changed_list(
    inside: &[String],
    old: &[Value],
    new: &[Value]
) -> Result<Option<Vec<String>>, serde_yaml::Error> {
    let is_item = |line: &&String| line.trim_start().starts_with("- ");
    let Some(like) = inside.iter().find(is_item) else {
        return Ok(None);
    };
    if inside.iter().filter(is_item).count() != old.len() {
        return Ok(None);
    }
    let indent = like.len() - like.trim_start().len();
    let mut items = old.iter();
    let mut lines: Vec<String> = inside
        .iter()
        .filter(|line| {
            !is_item(line) || items.next().is_some_and(|i| new.contains(i))
        })
        .cloned()
        .collect();
    for item in new.iter().filter(|item| !old.contains(item)) {
        let text = serde_yaml::to_string(&[item])?;
        lines.extend(
            text.lines()
                .map(|line| format!("{}{line}", " ".repeat(indent)))
        );
    }
    Ok(Some(lines))
}

/// The lines `inside` of a table, changed from `old` to `new`. `None` when
/// they are not one key after the other.
fn changed_table(
    inside: &[String],
    old: &Mapping,
    new: &Mapping
) -> Result<Option<Vec<String>>, serde_yaml::Error> {
    let indent = |line: &String| line.len() - line.trim_start().len();
    let Some(first) = inside.iter().find(|line| {
        !line.trim().is_empty() && !line.trim_start().starts_with('#')
    }) else {
        return Ok(None);
    };
    let by = indent(first);
    let without: Vec<&str> = inside
        .iter()
        .map(|line| {
            if indent(line) >= by {
                line.get(by..).unwrap_or_default()
            } else {
                line.trim_start()
            }
        })
        .collect();
    let edited = edit(&without.join("\n"), old, new)?;
    Ok(Some(
        edited
            .lines()
            .map(|line| {
                if line.is_empty() {
                    String::new()
                } else {
                    format!("{}{line}", " ".repeat(by))
                }
            })
            .collect()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` after `change` was made to what it says.
    fn after(text: &str, change: impl FnOnce(&mut Mapping)) -> String {
        let old: Mapping = serde_yaml::from_str(text).expect("yaml");
        let mut new = old.clone();
        change(&mut new);
        let edited = update(text, &old, &new).expect("an edit");
        let said: Option<Mapping> =
            serde_yaml::from_str(&edited).expect("yaml");
        assert_eq!(said.unwrap_or_default(), new, "{edited}");
        edited
    }

    /// Sets `key` to the YAML `value`.
    fn set(map: &mut Mapping, key: &str, value: &str) {
        map.insert(key.into(), serde_yaml::from_str(value).expect("value"));
    }

    #[test]
    fn only_the_changed_lines_are_others() {
        let text = "# Mine.\n\njobs: 4 # not more\n\n# Never \
                    remove.\nprotected_packages:\n  # remote\n  - \
                    '@core/openssh' # x\n  - \"@core/vim\"\n\n# \
                    Last.\nsnapshots: off\n";
        assert_eq!(
            after(text, |map| {
                set(map, "protected_packages", "['@core/openssh', '@a/b']");
            }),
            text.replace("\"@core/vim\"", "'@a/b'")
        );
        assert_eq!(
            after(text, |map| set(map, "jobs", "8")),
            text.replace("4 #", "8 #")
        );
        let without = after(text, |map| {
            map.remove("protected_packages");
        });
        assert_eq!(
            without,
            "# Mine.\n\njobs: 4 # not more\n\n# Never remove.\n\n# \
             Last.\nsnapshots: off\n"
        );
        let more = after(text, |map| set(map, "new", "[a]"));
        assert_eq!(more, format!("{text}new:\n- a\n"));
    }

    #[test]
    fn a_table_keeps_its_comments_too() {
        let text =
            "policy:\n    # Lawyers.\n    denied_licenses:\n    - X\n    \
             allow: true\njobs: 1\n";
        let edited = after(text, |map| {
            set(map, "policy", "{denied_licenses: [X], allow: false}");
        });
        assert_eq!(edited, text.replace("true", "false"));
    }

    #[test]
    fn every_other_way_to_write_it_works_as_well() {
        for text in [
            "{a: [x], b: 2}\n",
            "a: [x,\n  y\n]\nb: 1\n",
            "a: [x] # why\nb: 1\n",
            "\"a\": |\n  # no comment\n  text\nb: 1\n",
            "a:\n- x\n- y:\n    z\nb: 1\n",
            "---\na:\nb: 1\n",
            "a: &l [x]\nb: *l\n"
        ] {
            let edited = after(text, |map| set(map, "a", "[y, 'x: # z']"));
            assert!(!edited.is_empty(), "{text}");
            after(text, |map| {
                map.remove("a");
            });
        }
        assert_eq!(after("a: 1\n", Mapping::clear), "");
    }
}
