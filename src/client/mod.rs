pub mod workspace_setup;

use crate::{Root, protocol, resolution::registry, store};

pub fn client_identity() -> serde_json::Value {
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": protocol::VERSION,
        "platform": if cfg!(windows) { "windows-x64" } else { "linux-x64" },
        "source_sha256": store::digest(include_bytes!(concat!(env!("OUT_DIR"), "/source.identity"))),
        "revision": option_env!("CIRNET_TOOLCHAINS_BUILD_REVISION"),
        "capabilities": ["workspace_preview", "tiered_storage", "generation_repair", "automatic_workspace"]
    })
}

#[doc(hidden)]
pub fn restore_selected_client(root: &Root) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    let Some(selection) = store::read_json::<serde_json::Value>(&root.path().join("client.json"))?
    else {
        return Ok(());
    };
    let hash = selection["sha256"]
        .as_str()
        .filter(|value| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .context("Invalid previous client checksum")?;
    ensure!(
        selection["schema"] == 1,
        "Invalid previous client selection"
    );
    let executable = root
        .path()
        .join("clients")
        .join(hash)
        .join(registry::exe_name("cirnet-toolchains"));
    ensure!(
        store::file_digest(&executable)? == hash,
        "Previous client failed checksum verification"
    );
    let mut process = std::process::Command::new(executable)
        .args(["request", "--start"])
        .env("CIRNET_TOOLCHAINS_ROOT", root.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    use std::io::Write;
    process
        .stdin
        .take()
        .context("Missing previous client control stream")?
        .write_all(br#"{"version":1,"request":{"action":"status"}}"#)?;
    let output = process.wait_with_output()?;
    let reply: protocol::Reply = serde_json::from_slice(&output.stdout)?;
    ensure!(
        output.status.success()
            && reply.ok
            && reply
                .result
                .is_some_and(|service| service["client_matches_service"] == true
                    && service["service"]["sha256"] == hash),
        "Previous service was not ready"
    );
    Ok(())
}
