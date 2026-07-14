use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

const TOKEN_FILENAME: &str = "serversnap.token";

/// Path to the token file, which lives next to the executable so the tool is
/// self-contained and portable.
pub fn token_path() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("locating the executable")?;
    let dir = exe
        .parent()
        .context("executable has no parent directory")?;
    Ok(dir.join(TOKEN_FILENAME))
}

/// Reads a previously saved token, if one exists next to the executable.
pub fn read_saved() -> Result<Option<String>> {
    let path = token_path()?;
    match std::fs::read_to_string(&path) {
        Ok(contents) => {
            let token = contents.trim().to_string();
            Ok((!token.is_empty()).then_some(token))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Prompts for a bot token without echoing it to the terminal.
pub fn prompt_token() -> Result<String> {
    let token = rpassword::prompt_password("Paste your Discord bot token: ")
        .context("reading token from terminal")?;
    Ok(token.trim().to_string())
}

/// Writes the token next to the executable, restricting permissions to the
/// current user where the platform allows it.
pub fn save_token(token: &str) -> Result<PathBuf> {
    let path = token_path()?;
    std::fs::write(&path, token).with_context(|| format!("writing {}", path.display()))?;
    harden_permissions(&path)?;
    Ok(path)
}

#[cfg(unix)]
fn harden_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(0o600);
    std::fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
fn harden_permissions(_path: &Path) -> Result<()> {
    Ok(())
}

/// Simple `[Y/n]` / `[y/N]` confirmation prompt.
pub fn ask_yes_no(question: &str, default_yes: bool) -> Result<bool> {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    print!("{question} {hint} ");
    io::stdout().flush().ok();

    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .context("reading from terminal")?;

    Ok(match line.trim().to_ascii_lowercase().as_str() {
        "" => default_yes,
        "y" | "yes" => true,
        "n" | "no" => false,
        _ => default_yes,
    })
}
