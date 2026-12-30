//! What an agent has to be told to find Tmee's read-only MCP server (`Tmee mcp`, design §6.9):
//! the command that adds it to Claude Code, and the configuration other agents read.

use std::path::{Component, Path, PathBuf};

/// Where Tmee is after the usual installation.
pub const INSTALLED: &str = "/Applications/Tmee.app/Contents/MacOS/Tmee";

/// The name agents know the server by.
pub const SERVER: &str = "tmee";

/// The program agents start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub path: PathBuf,
    /// False: Tmee runs from a place that is gone later, and `path` is where it is after the
    /// usual installation.
    pub running: bool,
}

/// The program that runs now, unless it is in a place that does not last: an agent set up with
/// such a path finds nothing there later.
pub fn program(running: Option<&Path>) -> Program {
    match running {
        Some(path) if lasts(path) => Program { path: path.to_owned(), running: true },
        _ => Program { path: INSTALLED.into(), running: false },
    }
}

/// Not the disk image Tmee comes on, and not the random read-only place macOS runs an app from
/// that was opened without having been moved (App Translocation).
fn lasts(path: &Path) -> bool {
    let parts: Vec<&str> = path.components().filter_map(|c| if let Component::Normal(part) = c { part.to_str() } else { None }).collect();
    let translocated = parts.contains(&"AppTranslocation");
    // A second image of the same name is mounted as "Tmee 1".
    let on_disk_image = matches!(parts.as_slice(), ["Volumes", volume, ..] if *volume == "Tmee" || volume.starts_with("Tmee "));
    !translocated && !on_disk_image
}

/// What adds the server to Claude Code, for a terminal. For all projects of the user: meetings
/// are not one project's.
pub fn claude_code_command(program: &Path) -> String {
    format!("claude mcp add --scope user {SERVER} -- {} mcp", shell_word(&program.to_string_lossy()))
}

/// What agents that keep their servers in a JSON file need in it.
pub fn json_config(program: &Path) -> String {
    let command = serde_json::Value::from(program.to_string_lossy().into_owned());
    format!("{{\n  \"mcpServers\": {{\n    \"{SERVER}\": {{\n      \"command\": {command},\n      \"args\": [\"mcp\"]\n    }}\n  }}\n}}")
}

/// `text` as one word of a shell command.
fn shell_word(text: &str) -> String {
    let plain = !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if plain { text.to_owned() } else { format!("'{}'", text.replace('\'', r"'\''")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(path: &str) -> Program {
        program(Some(Path::new(path)))
    }

    #[test]
    fn agents_are_sent_to_the_tmee_that_runs() {
        for path in [INSTALLED, "/Users/ada/Applications/Tmee.app/Contents/MacOS/Tmee", "/Volumes/Work/Apps/Tmee.app/Contents/MacOS/Tmee", "/Volumes/Tmeeting/Tmee.app/Contents/MacOS/Tmee"] {
            assert_eq!(at(path), Program { path: path.into(), running: true }, "{path}");
        }
    }

    #[test]
    fn a_place_that_does_not_last_is_not_given_to_agents() {
        let installed = Program { path: INSTALLED.into(), running: false };
        // Opened from the disk image, also a second one of the same name.
        assert_eq!(at("/Volumes/Tmee/Tmee.app/Contents/MacOS/Tmee"), installed);
        assert_eq!(at("/Volumes/Tmee 1/Tmee.app/Contents/MacOS/Tmee"), installed);
        // Opened without having been moved: macOS runs a copy somewhere else each time.
        assert_eq!(at("/private/var/folders/4k/x1/T/AppTranslocation/0A1B2C3D/d/Tmee.app/Contents/MacOS/Tmee"), installed);
        // macOS did not say where Tmee is.
        assert_eq!(program(None), installed);
    }

    #[test]
    fn claude_code_gets_the_server_for_all_projects() {
        assert_eq!(claude_code_command(Path::new(INSTALLED)), "claude mcp add --scope user tmee -- /Applications/Tmee.app/Contents/MacOS/Tmee mcp");
    }

    #[test]
    fn a_path_the_shell_would_take_apart_is_quoted() {
        assert_eq!(
            claude_code_command(Path::new("/Users/ada/My Apps/Tmee.app/Contents/MacOS/Tmee")),
            "claude mcp add --scope user tmee -- '/Users/ada/My Apps/Tmee.app/Contents/MacOS/Tmee' mcp"
        );
        assert_eq!(shell_word("/Users/o'neil/Tmee"), r"'/Users/o'\''neil/Tmee'");
        assert_eq!(shell_word("/a/$HOME/b"), "'/a/$HOME/b'");
        assert_eq!(shell_word("/a/b_c-d.e+f@g%h=i:j,k"), "/a/b_c-d.e+f@g%h=i:j,k");
        assert_eq!(shell_word(""), "''");
        assert_eq!(shell_word("/a/é"), "'/a/é'");
    }

    #[test]
    fn other_agents_get_json_that_starts_the_same_program() {
        assert_eq!(
            json_config(Path::new(INSTALLED)),
            "{\n  \"mcpServers\": {\n    \"tmee\": {\n      \"command\": \"/Applications/Tmee.app/Contents/MacOS/Tmee\",\n      \"args\": [\"mcp\"]\n    }\n  }\n}"
        );
        // Whatever the path is made of, it is JSON, and it says the same.
        let odd = "/Users/ada/My \"Apps\"\\Tmee";
        let read: serde_json::Value = serde_json::from_str(&json_config(Path::new(odd))).unwrap();
        assert_eq!(read, serde_json::json!({ "mcpServers": { "tmee": { "command": odd, "args": ["mcp"] } } }));
    }
}
