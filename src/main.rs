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
        #[cfg(windows)]
        [arg] if arg == "__provider-worker" => cirnet_toolchains::provider_worker(),
        [arg] if arg == "request" => request(false, false),
        [arg, flag] if arg == "request" && flag == "--start" => request(true, false),
        #[cfg(windows)]
        [arg, flag] if arg == "request" && flag == "--local-preview" => request(false, true),
        _ => bail!(
            "Usage: cirnet-toolchains request [--start|--local-preview] | serve | --version | --identity"
        ),
    }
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
    #[cfg(windows)]
    if preview {
        let reply = cirnet_toolchains::preview_request(request);
        println!("{}", serde_json::to_string(&reply)?);
        return Ok(());
    }
    #[cfg(not(windows))]
    let _ = preview;
    let reply = client(&request, start)
        .unwrap_or_else(|error| Reply::failure("service_unavailable", format!("{error:#}")));
    println!("{}", serde_json::to_string(&reply)?);
    Ok(())
}

#[cfg(windows)]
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

#[cfg(not(windows))]
fn serve() -> Result<()> {
    bail!("Toolchains background service requires Windows")
}

#[cfg(windows)]
fn client(request: &Request, start: bool) -> Result<Reply> {
    cirnet_toolchains::call(&Root::open()?, request, start)
}

#[cfg(not(windows))]
fn client(_: &Request, _: bool) -> Result<Reply> {
    let _ = std::marker::PhantomData::<Root>;
    bail!("Toolchains background service requires Windows")
}
