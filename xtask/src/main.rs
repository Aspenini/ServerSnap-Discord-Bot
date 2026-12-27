//! Project automation, run as `cargo xtask <task>`.

use std::env::consts::{ARCH, EXE_SUFFIX, OS};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail, ensure};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

const APP: &str = "serversnap";
/// Shipped next to the executable, relative to the project root.
const DOCS: [&str; 2] = ["README.md", "LICENSE"];

const USAGE: &str = "\
Usage: cargo xtask <task>

Tasks:
  dist    Build the release and put the executable and a portable zip in target/dist";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["dist"] => dist(),
        ["help" | "--help" | "-h"] => {
            println!("{USAGE}");
            Ok(())
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn dist() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .context("xtask has no parent directory")?;
    let target = root.join("target");
    let version = app_version(root)?;

    // Pin where the build goes, whatever the user's environment says, so that we
    // can't pick up a stale executable from an earlier build.
    let status = cargo(root)
        .args(["build", "--release", "--locked", "--package", APP])
        .arg("--target-dir")
        .arg(&target)
        .env_remove("CARGO_BUILD_TARGET")
        .status()
        .context("running cargo build")?;
    ensure!(status.success(), "the release build failed");

    let exe_name = format!("{APP}{EXE_SUFFIX}");
    let built = target.join("release").join(&exe_name);
    check_portable(&built)?;

    // Never clear this folder: running the app from here leaves its saved token
    // and archives behind.
    let dist = target.join("dist");
    fs::create_dir_all(&dist).with_context(|| format!("creating {}", dist.display()))?;
    let exe = dist.join(&exe_name);
    fs::copy(&built, &exe)
        .with_context(|| format!("writing {} (is it still running?)", exe.display()))?;

    // Only these files are packed, so a saved token can't end up in a release.
    let mut files = vec![exe.clone()];
    files.extend(DOCS.map(|doc| root.join(doc)));
    let package = format!("{APP}-{version}-{OS}-{ARCH}");
    let archive = dist.join(format!("{package}.zip"));
    write_zip(&archive, &package, &files)
        .with_context(|| format!("writing {}", archive.display()))?;

    println!("{}", exe.display());
    println!("{}", archive.display());
    Ok(())
}

fn cargo(root: &Path) -> Command {
    let mut command = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command.current_dir(root);
    command
}

/// Reads the app's version from its package id, which ends in `#1.2.3` or
/// `#name@1.2.3`.
fn app_version(root: &Path) -> Result<String> {
    let output = cargo(root)
        .args(["pkgid", "--package", APP])
        .output()
        .context("running cargo pkgid")?;
    ensure!(
        output.status.success(),
        "cargo pkgid failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let id = String::from_utf8(output.stdout)?;
    let version = id.trim().rsplit(['#', '@']).next().unwrap_or_default();
    Ok(version.to_string())
}

/// Makes sure the executable doesn't need the Visual C++ Redistributable. That
/// is configured in `.cargo/config.toml`, which a `RUSTFLAGS` environment
/// variable silently overrides.
fn check_portable(exe: &Path) -> Result<()> {
    let bytes = fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let runtime = b"vcruntime140";
    if bytes
        .windows(runtime.len())
        .any(|w| w.eq_ignore_ascii_case(runtime))
    {
        bail!(
            "{} depends on the Visual C++ runtime, so it isn't portable; \
             is RUSTFLAGS set in your environment?",
            exe.display()
        );
    }
    Ok(())
}

/// Packs `files` into a zip, inside a single top-level folder so that
/// extracting it doesn't scatter them around.
fn write_zip(path: &Path, folder: &str, files: &[PathBuf]) -> Result<()> {
    // Write under another name first: a failed run mustn't leave a broken zip
    // that looks like a finished one.
    let partial = path.with_extension("zip.part");
    let mut zip = ZipWriter::new(File::create(&partial)?);
    for file in files {
        let name = file.file_name().context("not a file")?.to_string_lossy();
        let mut source = File::open(file).with_context(|| format!("opening {}", file.display()))?;
        let modified = chrono::DateTime::<chrono::Local>::from(source.metadata()?.modified()?);
        let executable = file.extension().is_none_or(|e| e == "exe") && name.starts_with(APP);
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(9))
            // Zip timestamps are in local time by convention.
            .last_modified_time(DateTime::try_from(modified.naive_local())?)
            .unix_permissions(if executable { 0o755 } else { 0o644 });
        zip.start_file(format!("{folder}/{name}"), options)?;
        io::copy(&mut source, &mut zip)?;
    }
    zip.finish()?;
    fs::rename(&partial, path)?;
    Ok(())
}
