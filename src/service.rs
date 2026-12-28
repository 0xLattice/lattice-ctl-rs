//! What a service manager needs to run a host, to print: nothing is installed.
use anyhow::{Result, ensure};
use std::path::Path;
fn quoted(path: &Path) -> Result<String> {
    ensure!(path.is_absolute(), "service paths must be absolute");
    let value = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("service paths must be UTF-8"))?;
    ensure!(
        !value.chars().any(char::is_control),
        "service paths cannot contain control characters"
    );
    Ok(format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    ))
}
/// systemd's units for the node and, where the root has one, its miner. The
/// node is started again unless it was stopped, or cannot start from its
/// settings; the miner outlives it, and waits for it.
pub fn systemd(root: &Path, binary: &Path) -> Result<String> {
    let miner = crate::mining::configured(root);
    let (root, binary) = (quoted(root)?, quoted(binary)?);
    let mut units = format!(
        "# lattice-tree.service
[Unit]
Description=Lattice node
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=:{binary} --root {root} up
ExecReload=/bin/kill -HUP $MAINPID
Restart=on-failure
RestartPreventExitStatus=78
TimeoutStopSec=90

[Install]
WantedBy=multi-user.target
"
    );
    if miner {
        units.push_str(&format!(
            "
# lattice-mine.service
[Unit]
Description=Lattice mining loop
Wants=lattice-tree.service
After=lattice-tree.service

[Service]
ExecStart=:{binary} --root {root} mine run
Restart=always
RestartSec=5
TimeoutStopSec=90

[Install]
WantedBy=multi-user.target
"
        ));
    }
    Ok(units)
}
/// A launchd job for the node. It is started again unless it was stopped.
pub fn launchd(root: &Path, binary: &Path, label: &str) -> Result<String> {
    let text = |path: &Path| {
        quoted(path)?;
        Ok::<_, anyhow::Error>(escaped(&path.to_string_lossy()))
    };
    let log = text(&root.join("log/lattice-node.log"))?;
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{}</string>
        <string>--root</string>
        <string>{}</string>
        <string>up</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ExitTimeOut</key>
    <integer>90</integer>
    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
</dict>
</plist>
"#,
        escaped(label),
        text(binary)?,
        text(root)?,
    ))
}
fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths_are_quoted_and_expansion_escaped() {
        assert_eq!(
            quoted(Path::new("/opt/a b/$x%q\\\"z")).unwrap(),
            "\"/opt/a b/$x%%q\\\\\\\"z\""
        );
        assert!(quoted(Path::new("/opt/a\nExecStart=bad")).is_err());
        assert!(quoted(Path::new("relative")).is_err());
    }
}
