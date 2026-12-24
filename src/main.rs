use std::{env, io::Read, process::ExitCode};

use anyhow::{Context, Result, bail, ensure};
use cirnet_toolchains::{
    Root,
    protocol::{MAX_FRAME, Reply, Request},
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cirnet-toolchains: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [arg] if arg == "--version" => {
            println!("cirnet-toolchains {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        [arg] if arg == "--identity" => {
            println!("{}", cirnet_toolchains::client_identity());
            Ok(())
        }
        [arg] if arg == "serve" => serve(),
        [arg] if arg == "--bootstrap-ready" => bootstrap_ready(),
        [arg, options @ ..] if arg == "workspace-setup" => {
            cirnet_toolchains::workspace_setup::run(options)
        }
        #[cfg(windows)]
        [arg] if arg == "__provider-worker" => cirnet_toolchains::provider_worker(),
        #[cfg(windows)]
        [arg] if arg == "__probe-worker" => std::process::exit(cirnet_toolchains::probe_worker()?),
        #[cfg(target_os = "linux")]
        [arg, child, locks @ ..] if arg == "__provider-worker" => {
            cirnet_toolchains::linux_worker::supervise(child, locks)
        }
        [arg] if arg == "request" => request(false, false),
        [arg, flag] if arg == "request" && flag == "--start" => request(true, false),
        [arg, flag] if arg == "request" && flag == "--local-preview" => request(false, true),
        _ => bail!(
            "Usage: cirnet-toolchains request [--start|--local-preview] | serve | --version | --identity"
        ),
    }
}

fn bootstrap_ready() -> Result<()> {
    use cirnet_toolchains::protocol::{Action, VERSION};
    let root = Root::open()?;
    let request = Request::new(Action::Status {});
    let check = || -> Result<()> {
        let reply = cirnet_toolchains::call(&root, &request, true)?;
        if let Some(error) = reply.error {
            bail!("{}", error.message);
        }
        let service = reply.result.context("Missing service readiness")?;
        ensure!(
            service["client_matches_service"] == true
                && service["stopping"] == false
                && service["service"]["protocol"] == VERSION,
            "The selected Toolchains service did not become ready"
        );
        Ok(())
    };
    if let Err(error) = check() {
        if let Err(restore) = cirnet_toolchains::restore_selected_client(&root) {
            return Err(error.context(format!(
                "Current client selection retained. Service restart: {restore:#}"
            )));
        }
        return Err(error.context("Current client selection retained"));
    }
    Ok(())
}

fn request(start: bool, preview: bool) -> Result<()> {
    let mut input = Vec::new();
    std::io::stdin()
        .take((MAX_FRAME + 1) as u64)
        .read_to_end(&mut input)?;
    ensure!(
        !input.is_empty() && input.len() <= MAX_FRAME,
        "Invalid request size"
    );
    let request: Request = serde_json::from_slice(&input).context("Invalid Toolchains request")?;
    if preview {
        let reply = cirnet_toolchains::preview_request(request);
        println!("{}", serde_json::to_string(&reply)?);
        return Ok(());
    }
    let reply = client(&request, start)
        .unwrap_or_else(|error| Reply::failure("service_unavailable", format!("{error:#}")));
    println!("{}", serde_json::to_string(&reply)?);
    Ok(())
}

fn serve() -> Result<()> {
    use std::{fs::OpenOptions, io::Write};
    let root = Root::open()?;
    let diagnostic = root.path().join("service.log");
    let result = cirnet_toolchains::serve(root);
    if let Err(error) = &result
        && let Ok(mut log) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(diagnostic)
    {
        let _ = writeln!(log, "{error:#}");
    }
    result
}

fn client(request: &Request, start: bool) -> Result<Reply> {
    cirnet_toolchains::call(&Root::open()?, request, start)
}
