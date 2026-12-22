use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::Command;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EspansoMatch {
    pub trigger: String,
    pub replace: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub word: bool,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct MatchFile {
    #[serde(default)]
    matches: Vec<EspansoMatch>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

pub fn match_file() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("espanso").join("match").join("nerve.yml"))
}

fn executable() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("Programs").join("Espanso").join("espansod.exe"))
}

pub fn available() -> bool {
    match_file().is_some_and(|path| path.exists()) && executable().is_some_and(|path| path.exists())
}

pub fn load() -> Result<Vec<EspansoMatch>> {
    let Some(path) = match_file() else {
        return Ok(Vec::new());
    };
    if !path.exists() {
        return Ok(Vec::new());
    }

    let source = std::fs::read_to_string(&path)
        .with_context(|| format!("read Espanso matches from {}", path.display()))?;
    let file: MatchFile = serde_yaml::from_str(&source)
        .with_context(|| format!("parse Espanso matches from {}", path.display()))?;
    Ok(file.matches)
}

pub fn save(matches: &[EspansoMatch]) -> Result<()> {
    let path = match_file().context("Windows configuration folder is unavailable")?;
    let parent = path
        .parent()
        .context("Espanso match folder has no parent")?;
    std::fs::create_dir_all(parent)?;

    if path.exists() {
        let backup = path.with_extension("yml.bak");
        std::fs::copy(&path, &backup).with_context(|| {
            format!(
                "back up Espanso matches from {} to {}",
                path.display(),
                backup.display()
            )
        })?;
    }

    let mut rendered = String::from(
        "# Managed by Nerve. A backup is written to nerve.yml.bak before every change.\n",
    );
    rendered.push_str(&serde_yaml::to_string(&MatchFile {
        matches: matches.to_vec(),
    })?);
    std::fs::write(&path, rendered)
        .with_context(|| format!("write Espanso matches to {}", path.display()))?;
    restart()
}

fn restart() -> Result<()> {
    let exe = executable().context("Espanso executable path is unavailable")?;
    if !exe.exists() {
        anyhow::bail!("Espanso executable not found at {}", exe.display());
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        Command::new(&exe)
            .arg("restart")
            .creation_flags(CREATE_NO_WINDOW.0)
            .status()
            .with_context(|| format!("restart Espanso with {}", exe.display()))?;
    }

    #[cfg(not(windows))]
    Command::new(&exe).arg("restart").status()?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_file_round_trips_options() {
        let file = MatchFile {
            matches: vec![EspansoMatch {
                trigger: "ABC".into(),
                replace: "expanded".into(),
                word: false,
            }],
        };
        let yaml = serde_yaml::to_string(&file).unwrap();
        let decoded: MatchFile = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(decoded.matches[0].trigger, "ABC");
        assert!(!decoded.matches[0].word);
    }
}
