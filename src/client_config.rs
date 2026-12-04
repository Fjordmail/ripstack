//! The client's settings file: `$XDG_CONFIG_HOME/ripstack/env`
//! (`~/.config/ripstack/env` by default), in `.env` format:
//!
//! ```text
//! RIPSTACK_URL=https://ripstack.example.com
//! RIPSTACK_TOKEN=rps_…
//! RIPSTACK_TIMEOUT=30s
//! ```
//!
//! Only the `lookup` and `check` commands read it, and only these three keys.
//! Flags and environment variables take precedence over it.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

pub const URL: &str = "RIPSTACK_URL";
pub const TOKEN: &str = "RIPSTACK_TOKEN";
pub const TIMEOUT: &str = "RIPSTACK_TIMEOUT";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct FileConfig {
    pub url: Option<String>,
    pub token: Option<String>,
    pub timeout: Option<String>,
}

/// Where the settings file is, following the XDG base directory specification.
pub fn path() -> Option<PathBuf> {
    config_home(
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    )
    .map(|dir| dir.join("ripstack").join("env"))
}

fn config_home(xdg_config_home: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    // The specification says to ignore a relative XDG_CONFIG_HOME.
    xdg_config_home.filter(|dir| dir.is_absolute()).or_else(|| {
        home.filter(|dir| dir.is_absolute())
            .map(|home| home.join(".config"))
    })
}

/// Reads the settings file. A missing file is not an error.
pub fn load(path: Option<&Path>) -> anyhow::Result<FileConfig> {
    let Some(path) = path else {
        return Ok(FileConfig::default());
    };
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(FileConfig::default()),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", path.display()));
        }
    };
    let config = parse(&text).with_context(|| format!("invalid settings in {}", path.display()))?;
    if config.token.is_some() {
        warn_if_shared(path);
    }
    Ok(config)
}

fn parse(text: &str) -> anyhow::Result<FileConfig> {
    let mut config = FileConfig::default();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else {
            bail!("line {}: expected KEY=value", number + 1);
        };
        let value = unquote(value.trim()).to_owned();
        match key.trim() {
            URL => config.url = Some(value),
            TOKEN => config.token = Some(value),
            TIMEOUT => config.timeout = Some(value),
            // Other keys may be there for other tools: ignore them.
            _ => {}
        }
    }
    Ok(config)
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

/// Warns, like SSH does for keys, when other users can read the token.
#[cfg(unix)]
fn warn_if_shared(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    if let Ok(metadata) = fs::metadata(path)
        && metadata.permissions().mode() & 0o077 != 0
    {
        eprintln!(
            "warning: {} holds a token but other users can read it; run `chmod 600 {}`",
            path.display(),
            path.display()
        );
    }
}

#[cfg(not(unix))]
fn warn_if_shared(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_xdg() {
        let dir = |s: &str| Some(PathBuf::from(s));
        assert_eq!(config_home(dir("/xdg"), dir("/home/u")), dir("/xdg"));
        assert_eq!(config_home(None, dir("/home/u")), dir("/home/u/.config"));
        assert_eq!(
            config_home(dir("relative"), dir("/home/u")),
            dir("/home/u/.config")
        );
        assert_eq!(config_home(None, None), None);
    }

    #[test]
    fn parses_env_files() {
        let text = "\
# ripstack client
export RIPSTACK_URL=https://ripstack.example.com

RIPSTACK_TOKEN = \"rps_abc\"
RIPSTACK_TIMEOUT='5s'
OTHER_TOOL=ignored
";
        assert_eq!(
            parse(text).unwrap(),
            FileConfig {
                url: Some("https://ripstack.example.com".into()),
                token: Some("rps_abc".into()),
                timeout: Some("5s".into()),
            }
        );
    }

    #[test]
    fn rejects_lines_without_a_value() {
        let error = parse("RIPSTACK_URL=x\nnonsense\n").unwrap_err();
        assert_eq!(error.to_string(), "line 2: expected KEY=value");
    }

    #[test]
    fn a_missing_file_is_empty() {
        let missing = Path::new("/nonexistent/ripstack/env");
        assert_eq!(load(Some(missing)).unwrap(), FileConfig::default());
        assert_eq!(load(None).unwrap(), FileConfig::default());
    }
}
