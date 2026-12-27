use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

const TOKEN_FILENAME: &str = "serversnap.token";

/// Path to the token file, which lives next to the executable so the tool is
/// self-contained and portable.
pub fn token_path() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("locating the executable")?;
    let dir = exe.parent().context("executable has no parent directory")?;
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

/// Writes the token next to the executable, readable only by the current user
/// where the platform allows it.
pub fn save_token(token: &str) -> Result<PathBuf> {
    let path = token_path()?;
    write_private(&path, token).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

#[cfg(unix)]
fn write_private(path: &Path, contents: &str) -> io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    // `mode` only applies to a new file, so tighten an existing one as well
    // before the secret goes in.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(contents.as_bytes())
}

#[cfg(not(unix))]
fn write_private(path: &Path, contents: &str) -> io::Result<()> {
    std::fs::write(path, contents)
}

/// Asks a `[Y/n]` question until it gets a clear answer. Pressing Enter means
/// yes; the input ending means no.
pub fn confirm(question: &str) -> Result<bool> {
    loop {
        print!("{question} [Y/n] ");
        io::stdout().flush().ok();

        let mut line = String::new();
        let read = io::stdin()
            .read_line(&mut line)
            .context("reading from terminal")?;
        if read == 0 {
            return Ok(false);
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "" | "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => println!("Please answer y or n."),
        }
    }
}
