//! The host itself: making its root, running its node, stopping, wiping.
use crate::node::{Rpc, Target};
use anyhow::{Context, Result, bail, ensure};
use lattice_node::{
    config::{FILE_NAME, Layout, MergedConfig, NEXUS, write_durably},
    identity::load_or_create,
    runtime::lifecycle::wipe_stopped,
};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// `peers` None is the network's own.
pub fn init(layout: &Layout, listen: u16, rpc: u16, peers: Option<&[String]>) -> Result<Value> {
    let mut settings = json!({"listen": listen, "rpc": rpc});
    if let Some(peers) = peers {
        settings["peers"] = json!(peers);
    }
    let bytes = serde_json::to_vec_pretty(&settings)?;
    // Checked as the node checks it, before anything is made.
    let layer = lattice_node::config::Layer::parse(lattice_node::config::BASE_NAME, &bytes)?;
    MergedConfig::merge(&[layer])?;
    let file = layout.root.join(FILE_NAME);
    ensure!(
        !file.try_exists()?,
        "{} is there already; change it, or use `lattice config`",
        file.display()
    );
    // Kept out of a repository the root may be in, before any secret is made.
    for directory in ["identity", "chains", "run", "log"] {
        let ignore = layout.root.join(directory).join(".gitignore");
        if !ignore.try_exists()? {
            write_durably(&ignore, b"*\n!.gitignore\n")?;
        }
    }
    load_or_create(&layout.identity())?;
    write_durably(&file, &bytes)?;
    identity(layout)
}
pub fn identity(layout: &Layout) -> Result<Value> {
    let settings = MergedConfig::load(&layout.root)?.topology;
    let file = layout.identity();
    ensure!(
        file.try_exists()?,
        "{} is missing: restore it, or start the node to make another",
        file.display()
    );
    let key = hex::encode(load_or_create(&file)?.verifying_key().to_bytes());
    let peer = format!("{key}@<this-host>:{}", settings.listen);
    Ok(json!({"publicKey": key, "listen": settings.listen, "peerString": peer}))
}

/// Beside this program, or where it is commonly installed. Not on the PATH.
fn node_binary() -> Result<PathBuf> {
    let own = std::env::current_exe()?.canonicalize()?;
    let name = format!("lattice-node{}", std::env::consts::EXE_SUFFIX);
    [
        own.with_file_name(&name),
        Path::new("/usr/local/bin").join(&name),
    ]
    .into_iter()
    .find(|path| path.is_file())
    .context("lattice-node is not beside this program; name it with --node-binary")
}
/// Becomes the node.
pub fn up(layout: &Layout, binary: Option<PathBuf>) -> Result<()> {
    let binary = binary.map_or_else(node_binary, Ok)?;
    let mut node = std::process::Command::new(&binary);
    node.arg("--root").arg(&layout.root);
    #[cfg(unix)]
    let error = std::os::unix::process::CommandExt::exec(&mut node);
    // Nothing takes a process's place here: this one waits, and ends as it.
    #[cfg(not(unix))]
    let error = match node.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(error) => error,
    };
    Err(error).with_context(|| format!("running {}", binary.display()))
}

pub async fn wipe(target: &Target) -> Result<()> {
    if let Some(rpc) = target.running().await? {
        rpc.restart(target, "/wipe").await?;
        println!("wiped; the node is back, on empty storage");
        return Ok(());
    }
    let layout = &target.layout;
    MergedConfig::load(&layout.root)?;
    wipe_stopped(layout)
}

/// What the node says of each chain it hosts, and of its settings.
pub async fn status(target: &Target) -> Result<Value> {
    let config = target.config().await;
    let Some(rpc) = target.running().await? else {
        return Ok(json!({"running": false, "chains": {}, "config": config?["status"]}));
    };
    let hosted = rpc.get("/hosted-chains").await?;
    let mut chains = Map::new();
    let children = hosted["chains"].as_array().into_iter().flatten();
    for chain in [NEXUS]
        .into_iter()
        .chain(children.filter_map(Value::as_str))
    {
        chains.insert(chain.into(), chain_status(&rpc, chain).await);
    }
    // A token may not reach the settings.
    let config = config.map_or(Value::Null, |mut config| config["status"].take());
    Ok(json!({"running": true, "chains": chains, "config": config}))
}
/// Its status, or its health where the token does not reach that.
async fn chain_status(rpc: &Rpc, chain: &str) -> Value {
    let path = json!(chain.split('/').collect::<Vec<_>>());
    for route in ["/status", "/health"] {
        match rpc.of_chain(route, chain).await {
            Ok(status) if status["chainPath"] == path => return status,
            _ => {}
        }
    }
    Value::Null
}
/// `status` as lines to read.
pub fn table(status: &Value) -> String {
    let mut lines = vec![];
    let config = &status["config"];
    if status["running"] == false {
        lines.push("the node is not running".to_owned());
    }
    for (chain, status) in status["chains"].as_object().into_iter().flatten() {
        if status.is_null() {
            lines.push(format!("{chain}: does not answer"));
            continue;
        }
        let text = |key: &str| status[key].as_str().unwrap_or("-").to_owned();
        let tip: String = text("tipCID").chars().take(20).collect();
        lines.push(format!(
            "{chain}: {} height={} best={} tip={tip}… mempool={}",
            text("phase"),
            text("height"),
            text("bestHeaderHeight"),
            status["mempoolCount"].as_u64().unwrap_or(0)
        ));
        if let Some(waiting) = status["waiting"].as_str() {
            lines.push(format!("  waiting: {waiting}"));
        }
        let sync = status["sync"].as_object().into_iter().flatten();
        let held: Vec<_> = sync
            .filter(|(_, count)| count.as_u64().is_some_and(|count| count > 0))
            .map(|(what, count)| format!("{what}={count}"))
            .collect();
        if !held.is_empty() {
            lines.push(format!("  sync: {}", held.join(" ")));
        }
    }
    for chain in config["chains"].as_array().into_iter().flatten() {
        let path = chain["path"].as_str().unwrap_or("?");
        if let Some(error) = chain["error"].as_str() {
            lines.push(format!("{path}: not hosted: {error}"));
        } else if status["running"] == false {
            lines.push(format!("{path}: hosted once it runs"));
        }
        if let Some(below) = names(&chain["impliedBy"]) {
            lines.push(format!("{path}: hosted for {below}"));
        }
    }
    lines.extend(notes(config));
    lines.iter().map(|line| printable(line) + "\n").collect()
}
/// What a change of the settings left to do or without effect.
pub fn notes(config: &Value) -> Vec<String> {
    let each = |key: &str| {
        let notes = config[key].as_array().into_iter().flatten();
        notes
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let mut lines = each("errors");
    if let Some(keys) = names(&config["pendingRestart"]) {
        lines.push(format!("waiting for a restart (`lattice restart`): {keys}"));
    }
    lines.extend(
        each("inert")
            .iter()
            .map(|note| format!("no effect: {note}")),
    );
    lines
}
fn names(value: &Value) -> Option<String> {
    let names: Vec<_> = value.as_array()?.iter().filter_map(Value::as_str).collect();
    (!names.is_empty()).then(|| names.join(", "))
}
/// Characters that turn the direction of what is written after them.
fn turns(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}
/// A node may be anyone's; its words do not steer the terminal.
pub fn printable(text: &str) -> String {
    let steers = |c: char| (c.is_control() && !"\n\t".contains(c)) || turns(c);
    text.replace(steers, "?")
}
/// JSON to print: what it leaves of the control characters is escaped too.
pub fn printable_json(text: &str) -> String {
    let coded = |c: char| match c {
        c if ('\u{7f}'..='\u{9f}').contains(&c) || turns(c) => format!("\\u{:04x}", c as u32),
        c => c.to_string(),
    };
    text.chars().map(coded).collect()
}
/// Fails where `chain` is wanted and does not run.
pub fn report(config: &Value, chain: Option<&str>) -> Result<()> {
    for note in notes(&config["status"]) {
        println!("{}", printable(&note));
    }
    for row in config["status"]["chains"].as_array().into_iter().flatten() {
        let (path, Some(error)) = (row["path"].as_str(), row["error"].as_str()) else {
            continue;
        };
        let line = printable(&format!("{}: {error}", path.unwrap_or("?")));
        if chain.is_some() && chain == path {
            bail!(line);
        }
        println!("{line}");
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_node_does_not_steer_the_terminal() {
        let status = json!({"running":true,"chains":{"Nexus":{"phase":"active\u{1b}[2J","height":"18446744073709551615"}}});
        let table = table(&status);
        assert!(table.contains("height=18446744073709551615"));
        assert!(!table.contains('\u{1b}'));
        let json = json!("a\u{9b}2J\u{1b}b").to_string();
        assert_eq!(printable_json(&json), r#""a\u009b2J\u001bb""#);
    }
}
