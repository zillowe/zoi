use mlua::{self, Lua, LuaSerdeExt, Table};

/// Exposes data parsing utilities to the Lua environment.
///
/// These helpers allow package scripts to easily consume structured data
/// commonly found in upstream projects:
/// - `json`/`yaml`/`toml`: Parsers for structured configuration files.
/// - `checksumFile`: A specialized parser for standard checksum files (e.g.
///   `sha256sums`).
///
/// These utilities return native Lua tables, allowing for idiomatic
/// manipulation of complex data within the package script.
/// Adds data parsing utilities (JSON, YAML, TOML, checksum files) to the
/// `UTILS.PARSE` table.
///
/// # Errors
///
/// Returns an error if the `UTILS` table cannot be found or if setting the
/// `PARSE` table fails.
pub fn add_parse_util(lua: &Lua) -> Result<(), mlua::Error> {
    let parse_table = lua.create_table()?;

    let json_fn = lua.create_function(|lua, json_str: String| {
        let value: serde_json::Value = serde_json::from_str(&json_str)
            .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
        lua.to_value(&value)
    })?;
    parse_table.set("json", json_fn)?;

    let yaml_fn = lua.create_function(|lua, yaml_str: String| {
        let value: serde_yaml::Value = serde_yaml::from_str(&yaml_str)
            .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
        lua.to_value(&value)
    })?;
    parse_table.set("yaml", yaml_fn)?;

    let toml_fn = lua.create_function(|lua, toml_str: String| {
        let value: toml::Value = toml::from_str(&toml_str)
            .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
        lua.to_value(&value)
    })?;
    parse_table.set("toml", toml_fn)?;

    let checksum_fn =
        lua.create_function(|_, (content, file_name): (String, String)| {
            Ok(find_checksum(&content, &file_name))
        })?;
    parse_table.set("checksumFile", checksum_fn)?;

    let utils_table: Table = lua.globals().get("UTILS")?;
    utils_table.set("PARSE", parse_table)?;

    Ok(())
}

/// Strips the decorations checksum tools put on file names: a leading `*`
/// (binary mode in GNU coreutils) and `./`.
fn bare_file_name(name: &str) -> &str {
    let name = name.strip_prefix('*').unwrap_or(name);
    name.strip_prefix("./").unwrap_or(name)
}

/// Finds the checksum of `file_name` in the contents of a checksum file.
///
/// Understands GNU coreutils lines (`<hash>  <file>`, `<hash> *<file>` for
/// binary mode, either with `./<file>`) and BSD/`--tag` lines
/// (`SHA256 (<file>) = <hash>`). Returns `None` when no line names the
/// file.
#[must_use]
pub fn find_checksum(content: &str, file_name: &str) -> Option<String> {
    let wanted = bare_file_name(file_name.trim());
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // BSD style: `ALGO (file) = hash`.
        if let Some((left, hash)) = line.rsplit_once(" = ")
            && let Some(open) = left.find(" (")
            && let Some(name) =
                left.get(open + 2..).and_then(|rest| rest.strip_suffix(')'))
        {
            if bare_file_name(name) == wanted {
                return Some(hash.trim().to_string());
            }
            continue;
        }
        // GNU style: `hash  file` or `hash *file`.
        let mut parts = line.splitn(2, char::is_whitespace);
        let (Some(hash), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        if bare_file_name(name.trim_start()) == wanted {
            return Some(hash.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::find_checksum;

    /// The plain two-column form.
    #[test]
    fn gnu_text_mode() {
        let sums = "abc123  foo.tar.gz\ndef456  bar.tar.gz\n";
        assert_eq!(
            find_checksum(sums, "bar.tar.gz").as_deref(),
            Some("def456")
        );
    }

    /// `sha256sum -b` marks the file name with `*`.
    #[test]
    fn gnu_binary_mode() {
        let sums = "abc123 *foo.tar.gz\n";
        assert_eq!(
            find_checksum(sums, "foo.tar.gz").as_deref(),
            Some("abc123")
        );
    }

    /// Checksums made with `sha256sum ./*` name files with `./`.
    #[test]
    fn dot_slash_prefix() {
        let sums = "abc123  ./foo.tar.gz\n";
        assert_eq!(
            find_checksum(sums, "foo.tar.gz").as_deref(),
            Some("abc123")
        );
    }

    /// BSD (`sha256 -r` less) and `--tag` output.
    #[test]
    fn bsd_style() {
        let sums = "SHA256 (foo.tar.gz) = abc123\nSHA256 (bar) = def456\n";
        assert_eq!(find_checksum(sums, "bar").as_deref(), Some("def456"));
        assert_eq!(
            find_checksum(sums, "foo.tar.gz").as_deref(),
            Some("abc123")
        );
    }

    /// File names with spaces are kept whole.
    #[test]
    fn names_with_spaces() {
        let sums = "abc123  my file.zip\n";
        assert_eq!(
            find_checksum(sums, "my file.zip").as_deref(),
            Some("abc123")
        );
        assert_eq!(find_checksum(sums, "file.zip"), None);
    }
}
