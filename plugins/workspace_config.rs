//! Vendor formats live at the CLI adapter boundary, not in the protocol or daemon.
use super::{Client, Delivery, PATH, Result, Role};
use serde_json::json;
use std::path::Path;

pub fn literal(path: &Path) -> Result<&str> {
    let s = path.to_str().ok_or(PATH)?;
    if !path.is_absolute()
        || s.len() > 4096
        || s.contains("\u{24}{")
        || s.chars().any(char::is_control)
    {
        return Err(PATH);
    }
    Ok(s)
}

// The manifest is the last file published and the first removed.
pub fn layout(delivery: Delivery, role: Role) -> &'static [&'static str] {
    match (delivery, role) {
        (Delivery::Codex, _) => &[".codex/config.toml"],
        (Delivery::Export, _) => &["mcp_config.json", "plugin.json"],
        (Delivery::Plugin, Role::Read) => &[
            ".agents/plugins/mnem-r/mcp_config.json",
            ".agents/plugins/mnem-r/plugin.json",
        ],
        (Delivery::Plugin, Role::Write) => &[
            ".agents/plugins/mnem-w/mcp_config.json",
            ".agents/plugins/mnem-w/plugin.json",
        ],
    }
}

pub fn render(client: Client, role: Role, command: &str, args: &[&str]) -> Result<Vec<String>> {
    let suffix = if role == Role::Read { "r" } else { "w" };
    let files = match client {
        Client::Codex => {
            let mut tools = vec![
                "project_list",
                "project_context",
                "memory_get",
                "memory_search",
                "memory_list",
                "memory_history",
            ];
            if role == Role::Write {
                tools.extend(["memory_write", "session_checkpoint"]);
            }
            // Validated strings exclude control characters; JSON encoding then
            // uses only literal Unicode, escaped quotes and escaped backslashes.
            vec![format!(
                "[mcp_servers.mnemosyne_{suffix}]\ncommand = {}\nargs = {}\nrequired = true\ndefault_tools_approval_mode = \"prompt\"\nenabled_tools = {}\n",
                json!(command),
                json!(args),
                json!(tools)
            )]
        }
        Client::Antigravity => {
            let name = format!("mnem-{suffix}");
            let key = format!("mem-{suffix}");
            vec![json!({"mcpServers":{(key):{"command":command,"args":args}}}).to_string(),
              json!({"name":name,"version":"0.1.0","displayName":"Mnemosyne","description":"Connect one project via the local Mnemosyne bridge."}).to_string()]
        }
    };
    if files.iter().any(|s| s.len() > 16384) {
        return Err("configuration exceeds 16 KiB");
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_encoded_argv() {
        let command = "C:\\项目 🧪\\app.exe";
        let args = [
            "--data-dir",
            "/data/测 试/\"quoted\"/a\\b",
            "--agent-credential",
            "selector",
        ];
        let codex = render(Client::Codex, Role::Read, command, &args).unwrap();
        assert!(codex[0].contains(r#"default_tools_approval_mode = "prompt""#));
        assert!(!codex[0].contains("memory_write"));
        let a = codex[0]
            .lines()
            .nth(2)
            .unwrap()
            .strip_prefix("args = ")
            .unwrap();
        assert_eq!(serde_json::from_str::<Vec<String>>(a).unwrap(), args);
        let plugin = render(Client::Antigravity, Role::Write, command, &args).unwrap();
        let mcp: serde_json::Value = serde_json::from_str(&plugin[0]).unwrap();
        assert_eq!(
            mcp["mcpServers"]["mem-w"],
            json!({"command":command,"args":args})
        );
        assert!(render(Client::Codex, Role::Read, command, &[&"a".repeat(16384)]).is_err());
        let p = std::env::temp_dir();
        assert!(literal(&p.join("$".to_owned() + "{PLUGIN_ROOT}")).is_err());
        assert!(literal(&p.join("bad\npath")).is_err());
    }
}
