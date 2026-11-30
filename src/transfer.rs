// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 nicococo

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command as ProcessCommand, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use serde::Deserialize;
use toml_edit::{DocumentMut, Item, Table};

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Copy config, credentials, and Markdown notes to a saved Herdr machine.
    Send {
        /// The Herdr machine label or profile ID.
        machine: String,
        /// Replace the destination's existing Docket data.
        #[arg(long)]
        overwrite: bool,
    },
}

#[derive(Deserialize)]
pub struct Machine {
    pub id: String,
    pub label: String,
    target: String,
    pub enabled: bool,
}

pub fn machines() -> Vec<Machine> {
    ProcessCommand::new(std::env::var_os("HERDR_BIN_PATH").unwrap_or_else(|| "herdr".into()))
        .args(["machine", "list", "--json"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| serde_json::from_slice(&output.stdout).ok())
        .unwrap_or_default()
}

pub fn run(command: Command, config_path: Option<&Path>) -> Result<()> {
    match command {
        Command::Send { machine, overwrite } => send(&machine, config_path, overwrite),
    }
}

fn send(selector: &str, config_path: Option<&Path>, overwrite: bool) -> Result<()> {
    let machines = machines();
    let matches: Vec<_> = machines
        .iter()
        .filter(|m| m.enabled && (m.label == selector || m.id == selector))
        .collect();
    let machine = match matches.as_slice() {
        [machine] => *machine,
        [] => bail!("No enabled Herdr machine matches {selector:?}"),
        _ => bail!("More than one Herdr machine matches {selector:?}; use its profile ID"),
    };
    if machine.target.starts_with("ssh://") {
        bail!("This Herdr machine uses an ssh:// URL; use its SSH config host label instead");
    }

    #[cfg(feature = "widget-notes")]
    let config = crate::config::load(config_path)?;
    let root = crate::config::config_dir()?;
    let config_file = config_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.join("config.toml"));
    let stage = Stage::new()?;
    prepare(&stage.0, &root, &config_file)?;
    #[cfg(feature = "widget-notes")]
    {
        let (notes, _) =
            crate::widgets::notes::store::resolve_root(config.notes.notes_dir.as_deref())?;
        copy_markdown(&notes, &stage.0.join("notes"))?;
    }

    let mut remote = ProcessCommand::new("ssh")
        .args([
            "-T",
            &machine.target,
            &format!("set -e; umask 077; p=\"${{XDG_CONFIG_HOME:-$HOME/.config}}\"; mkdir -p \"$p\"; d=\"$p/docket\"; t=\"$p/.docket-transfer-$$\"; b=\"$p/.docket-backup-$$\"; o={overwrite}; if [ -e \"$d\" ] && [ \"$o\" != true ]; then echo 'Docket data already exists; refusing to overwrite' >&2; exit 73; fi; test ! -e \"$b\" || {{ echo 'A previous Docket transfer backup exists; refusing to overwrite' >&2; exit 1; }}; mkdir \"$t\"; trap 'rm -rf \"$t\"' EXIT; tar -xf - -C \"$t\"; chmod 700 \"$t/credentials\" 2>/dev/null || :; find \"$t/credentials\" -type f -exec chmod 600 {{}} + 2>/dev/null || :; if [ -e \"$d\" ]; then mv \"$d\" \"$b\"; if mv \"$t\" \"$d\"; then rm -rf \"$b\"; else mv \"$b\" \"$d\"; exit 1; fi; else mv \"$t\" \"$d\"; fi")
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not start SSH")?;
    let mut tar = ProcessCommand::new("tar")
        .args([
            "-C",
            stage.0.to_str().context("Invalid staging path")?,
            "-cf",
            "-",
            ".",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .context("Could not start tar")?;
    io::copy(
        &mut tar.stdout.take().context("tar output unavailable")?,
        &mut remote.stdin.as_ref().context("SSH input unavailable")?,
    )?;
    drop(remote.stdin.take());
    let tar_status = tar.wait()?;
    let output = remote.wait_with_output()?;
    if !tar_status.success() {
        bail!("Could not package Docket files");
    }
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        bail!(
            "Transfer to {} failed: {}",
            machine.label,
            if message.is_empty() {
                output.status.to_string()
            } else {
                message
            }
        );
    }
    println!(
        "Copied Docket setup to {}. Open Docket there to load it.",
        machine.label
    );
    Ok(())
}

struct Stage(PathBuf);

impl Stage {
    fn new() -> Result<Self> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("docket-transfer-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).context("Could not create transfer staging directory")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self(path))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn prepare(stage: &Path, root: &Path, config_file: &Path) -> Result<()> {
    let text = fs::read_to_string(config_file)
        .with_context(|| format!("Could not read {}", config_file.display()))?;
    let mut doc: DocumentMut = text.parse().context("Invalid Docket config")?;
    if doc.get("notes").is_none() {
        doc["notes"] = Item::Table(Table::new());
    }
    doc["notes"]["notes_dir"] = toml_edit::value("");
    fs::write(stage.join("config.toml"), doc.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(stage.join("config.toml"), fs::Permissions::from_mode(0o600))?;
    }
    fs::create_dir(stage.join("credentials"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(stage.join("credentials"), fs::Permissions::from_mode(0o700))?;
    }
    copy_selected(
        &root.join("credentials"),
        &stage.join("credentials"),
        Some("toml"),
    )?;
    copy_selected(
        &root.join("calendar.ics"),
        &stage.join("calendar.ics"),
        None,
    )?;
    Ok(())
}

fn copy_selected(source: &Path, target: &Path, extension: Option<&str>) -> Result<()> {
    if source.is_file() {
        fs::copy(source, target)?;
        return Ok(());
    }
    if !source.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(target)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(target, fs::Permissions::from_mode(0o700))?;
    }
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if !kind.is_file()
            || extension
                .is_some_and(|e| entry.path().extension().and_then(|x| x.to_str()) != Some(e))
        {
            continue;
        }
        let destination = target.join(entry.file_name());
        fs::copy(entry.path(), &destination)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(destination, fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(())
}

#[cfg(feature = "widget-notes")]
fn copy_markdown(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_markdown(&path, &target.join(entry.file_name()))?;
        } else if kind.is_file() && path.extension().and_then(|x| x.to_str()) == Some("md") {
            fs::copy(path, target.join(entry.file_name()))?;
        }
    }
    Ok(())
}
