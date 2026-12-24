use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::{
    protocol::{Action, Reply, Request, WorkspacePage, WorkspaceSection},
    registry::Registry,
    store::{Root, read_json, write_json},
};

fn directory(path: &Path) -> Result<PathBuf> {
    let path = Root::local_path(path)?;
    ensure!(
        path.is_dir(),
        "Expected a local directory: {}",
        path.display()
    );
    Ok(path)
}

fn selection(label: &str) -> Result<PathBuf> {
    ensure!(
        io::stdin().is_terminal(),
        "Select an absolute {label} path explicitly"
    );
    eprint!("{label} (absolute path): ");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    directory(Path::new(line.trim()))
}

fn discover_workspace(registry: &Registry, anchor: &Path) -> Result<Option<PathBuf>> {
    let anchor = anchor.canonicalize()?;
    for path in anchor
        .ancestors()
        .take(5)
        .filter(|path| path.parent().is_some())
    {
        if path.join(".git").exists() {
            continue;
        }
        if registry
            .workspace(path, &[])
            .is_ok_and(|result| !result.repositories.is_empty())
        {
            return Ok(Some(path.to_owned()));
        }
    }
    Ok(None)
}

fn checked(reply: Reply) -> Result<Value> {
    if let Some(error) = reply.error {
        bail!("{}", error.message);
    }
    reply.result.context("Toolchains returned no result")
}

fn confirm(question: &str) -> Result<bool> {
    if !io::stdin().is_terminal() {
        return Ok(false);
    }
    eprint!("{question} [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().eq_ignore_ascii_case("y"))
}

fn wait_for_job(root: &Root, id: u64) -> Result<bool> {
    let mut last_phase = String::new();
    loop {
        let detail = checked(crate::call(root, &Request::new(Action::Job { id }), true)?)?;
        let phase = detail["phase"]
            .as_str()
            .context("Invalid workspace job phase")?;
        if last_phase != phase {
            println!("Job {id} · {phase} · {}", detail["profile"]["repository"]);
            last_phase = phase.into();
        }
        if !matches!(phase, "queued" | "running" | "cancelling") {
            if let Some(error) = detail["error"].as_str() {
                println!("  {error}");
            }
            return Ok(phase == "succeeded");
        }
        thread::sleep(Duration::from_millis(750));
    }
}

fn bootstrap_git(root: &Root, offline: bool) -> Result<()> {
    use crate::{
        protocol::{Operation, Profile},
        provision,
    };

    let repository = root.path().join("bootstrap/discovery-prerequisites");
    fs::create_dir_all(&repository)?;
    ensure!(
        repository.canonicalize()? == repository,
        "Bootstrap directory must not redirect"
    );
    let profile = Profile {
        repository,
        revision: None,
        verification: false,
        additional_tools: vec!["git".into()],
    };
    let plan = provision::preview(
        &Registry::open(root.clone())?,
        &profile,
        Operation::Setup,
        offline,
    )?;
    println!("{}", serde_json::to_string_pretty(&plan.steps)?);
    let question = if cfg!(target_os = "linux") {
        "Approve building the reviewed Git source in user storage before workspace discovery?"
    } else {
        "Provision Git before workspace discovery?"
    };
    ensure!(
        confirm(question)?,
        "Verified Git is required for workspace discovery"
    );
    let request = Request::new(Action::Submit {
        profile,
        operation: Operation::Setup,
        preview: plan.fingerprint,
        offline,
        allow_installer: cfg!(target_os = "linux"),
    });
    let job = checked(crate::call(root, &request, true)?)?;
    let id = job["id"].as_u64().context("Missing Git bootstrap job ID")?;
    ensure!(wait_for_job(root, id)?, "Git bootstrap did not complete");
    Ok(())
}

pub fn run(args: &[String]) -> Result<()> {
    ensure!(
        !crate::pipe::current_token_is_elevated()?,
        "Run Toolchains as an ordinary user"
    );
    let mut explicit = None;
    let mut anchor = env::current_dir()?;
    let mut testing = None;
    let mut development = None;
    let mut managed = None;
    let mut existing = None;
    let mut repositories = Vec::new();
    let mut offline = false;
    let mut preview = false;
    let mut locate = false;
    let mut configure = false;
    let mut approved = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .with_context(|| format!("Missing value for {arg}"))
        };
        match arg.as_str() {
            "--workspace-root" => explicit = Some(PathBuf::from(value()?)),
            "--anchor" => anchor = PathBuf::from(value()?),
            "--testing-root" => testing = Some(PathBuf::from(value()?)),
            "--development-root" => development = Some(PathBuf::from(value()?)),
            "--managed-root" => managed = Some(PathBuf::from(value()?)),
            "--existing-root" => existing = Some(PathBuf::from(value()?)),
            "--repository" => repositories.push(PathBuf::from(value()?)),
            "--preview-id" => approved = Some(value()?.to_owned()),
            "--offline" => offline = true,
            "--preview" => preview = true,
            "--locate" => locate = true,
            "--configure" => configure = true,
            _ => bail!("Unknown workspace setup option: {arg}"),
        }
    }
    ensure!(
        !(preview || locate) || !configure && approved.is_none(),
        "Preview and location lookup cannot change configuration or submit jobs"
    );
    let root = Root::existing()?;
    let selection_path = root.path().join("workspace.json");
    let saved: Option<PathBuf> = read_json(&selection_path)?;
    let registry = if configure || locate {
        Registry::discovery(root.clone(), Registry::configuration(&root)?)?
    } else {
        Registry::open(root.clone()).context("Recover tool storage through automatic setup")?
    };
    if !registry.git_available() {
        if configure
            && approved.is_none()
            && io::stdin().is_terminal()
            && Registry::open(root.clone()).is_ok()
        {
            bootstrap_git(&root, offline)?;
        }
        ensure!(
            registry.git_available() || configure,
            "Workspace discovery requires a verified Git executable. On Windows, review Git bootstrap with Setup.ps1 -Auto. On Ubuntu, have the owner provision Git."
        );
    }
    let workspace = match explicit
        .or_else(|| env::var_os("CIRNET_WORKSPACE_ROOT").map(PathBuf::from))
    {
        Some(path) => directory(&path)?,
        None => match saved.as_deref().and_then(|path| directory(path).ok()) {
            Some(path) => path,
            None => match discover_workspace(&registry, &anchor)? {
                Some(path) => path,
                None if !locate && !preview && approved.is_none() => selection("Workspace")?,
                None => bail!(
                    "Could not locate a workspace. Select --workspace-root or set CIRNET_WORKSPACE_ROOT."
                ),
            },
        },
    };
    if locate {
        println!("{}", json!(workspace));
        return Ok(());
    }
    if configure {
        let config = Registry::configuration(&root)?;
        let selected =
            testing.or_else(|| env::var_os("CIRNET_TOOLCHAINS_TESTING_ROOT").map(PathBuf::from));
        let explicitly_selected = selected.is_some();
        let expected_testing = config
            .testing_root
            .as_deref()
            .or(config.managed_root.as_deref());
        let mut testing = match selected {
            Some(path) => Some(Registry::storage_directory(&path)?),
            None => expected_testing
                .and_then(|path| Registry::storage_directory(path).ok())
                .or_else(|| {
                    workspace
                        .ancestors()
                        .take(2)
                        .filter_map(|parent| {
                            Registry::storage_directory(&parent.join("tools-environment")).ok()
                        })
                        .find(|path| expected_testing.is_none_or(|old| retained_at(path, old)))
                }),
        };
        if testing.is_none() && expected_testing.is_some() {
            ensure!(
                approved.is_none(),
                "Recover the selected testing storage and review a fresh plan"
            );
            testing = Some(selection("Relocated testing storage")?);
        } else if testing.is_none() && cfg!(target_os = "linux") {
            let parent = workspace
                .parent()
                .context("Select a workspace below the filesystem root")?;
            let adjacent = parent.join("tools-environment");
            if approved.is_some() {
                bail!("Initialize tools-environment before using a reviewed workspace fingerprint");
            }
            if !io::stdin().is_terminal() {
                bail!(
                    "Select an existing tools-environment with --testing-root, then review the workspace"
                );
            }
            eprint!("Testing tool storage [{}]: ", adjacent.display());
            io::stderr().flush()?;
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            if answer.trim().is_empty() {
                fs::create_dir(&adjacent)?;
                testing = Some(directory(&adjacent)?);
            } else {
                testing = Some(directory(Path::new(answer.trim()))?);
            }
        }
        let repair = |selected: Option<PathBuf>,
                      saved: Option<&Path>,
                      label: &str|
         -> Result<Option<PathBuf>> {
            if let Some(path) = selected {
                let path = Registry::storage_directory(&path)?;
                return Ok(saved
                    .and_then(|old| Registry::storage_directory(old).ok())
                    .filter(|old| *old == path)
                    .is_none()
                    .then_some(path));
            }
            if let Some(old) = saved
                && Registry::storage_directory(old).is_err()
            {
                if let Some(path) = &testing
                    && (retained_at(path, old)
                        || explicitly_selected && Some(old) == expected_testing)
                {
                    return Ok(Some(path.clone()));
                }
                ensure!(
                    approved.is_none(),
                    "Recover {label} and review a fresh plan"
                );
                return Ok(Some(selection(label)?));
            }
            Ok(None)
        };
        development = repair(
            development,
            config.development_root.as_deref(),
            "Development tool storage",
        )?;
        managed = repair(
            managed,
            config.managed_root.as_deref(),
            "Managed tool storage",
        )?;
        existing = repair(
            existing,
            config.existing_root.as_deref(),
            "Legacy tool storage",
        )?;
        let testing = testing.filter(|path| {
            config
                .testing_root
                .as_deref()
                .and_then(|old| Registry::storage_directory(old).ok())
                .as_ref()
                != Some(path)
                && (explicitly_selected
                    || config.managed_root.is_none()
                    || config.testing_root.is_some())
        });
        if testing.is_some() || development.is_some() || managed.is_some() || existing.is_some() {
            ensure!(
                approved.is_none(),
                "Storage changed. Review a fresh plan before submitting"
            );
            checked(crate::call(
                &root,
                &Request::new(Action::ConfigureStorage {
                    development_root: development,
                    testing_root: testing,
                    managed_root: managed,
                    existing_root: existing,
                }),
                true,
            )?)?;
        }
        write_json(&selection_path, &workspace)?;
        let configured = Registry::open(root.clone())?;
        if !configured.git_available() && approved.is_none() && io::stdin().is_terminal() {
            bootstrap_git(&root, offline)?;
        }
        ensure!(
            configured.git_available(),
            "Provide verified Git before workspace discovery"
        );
    }
    let review = |page| {
        checked(crate::preview_request(Request::new(Action::Workspace {
            root: workspace.clone(),
            repositories: repositories.clone(),
            preview: true,
            offline,
            page,
        })))
    };
    let fingerprint = if let Some(fingerprint) = approved {
        fingerprint
    } else {
        let mut report = review(None)?;
        let fingerprint = report["fingerprint"]
            .as_str()
            .context("Missing workspace fingerprint")?
            .to_owned();
        println!("Workspace {} · review {fingerprint}", workspace.display());
        println!(
            "Tool storage {}",
            serde_json::to_string(&Registry::open(root.clone())?.stores())?
        );
        loop {
            if let Some(entries) = report["repositories"].as_array() {
                for entry in entries {
                    println!("{}  {}", entry["repository_id"], entry["repository"]);
                    if let Some(error) = entry["error"].as_str() {
                        println!("  {error}");
                    }
                    if let Some(steps) = entry["preview"]["steps"].as_array() {
                        for step in steps {
                            let version = step["package"]["version"].as_str().unwrap_or("");
                            let action = step["owner_action"].as_str().unwrap_or("");
                            println!(
                                "  {} {} {version} {action}",
                                step["tool"], step["disposition"]
                            );
                        }
                    }
                }
            }
            let Some(offset) = report["page"]["next_offset"].as_u64() else {
                break;
            };
            report = review(Some(WorkspacePage {
                section: WorkspaceSection::Repositories,
                offset: usize::try_from(offset)?,
                fingerprint: Some(fingerprint.clone()),
            }))?;
        }
        let mut offset = 0;
        loop {
            let skipped = review(Some(WorkspacePage {
                section: WorkspaceSection::Skipped,
                offset,
                fingerprint: Some(fingerprint.clone()),
            }))?;
            if let Some(entries) = skipped["skipped"].as_array() {
                for entry in entries {
                    println!("Skipped {}  {}", entry["repository"], entry["reason"]);
                }
            }
            let Some(next) = skipped["page"]["next_offset"].as_u64() else {
                break;
            };
            offset = usize::try_from(next)?;
        }
        if preview || !confirm("Provision the reviewed workspace?")? {
            return Ok(());
        }
        fingerprint
    };
    let submit = Request::new(Action::WorkspaceSubmit {
        root: workspace.clone(),
        repositories,
        preview: fingerprint.clone(),
        offline,
    });
    let submitted = checked(crate::call(&root, &submit, true)?).with_context(|| {
        format!("Query workspace jobs using the reviewed fingerprint {fingerprint} before retrying")
    })?;
    println!("{submitted}");
    write_json(&selection_path, &workspace)?;
    let jobs = submitted["jobs"]
        .as_array()
        .context("No submitted job list")?;
    let mut ready = !jobs.is_empty()
        && submitted["failed_to_queue"] == 0
        && submitted["summary"]["repository_errors"] == 0
        && submitted["summary"]["blocked_discovery"] == 0;
    for job in jobs {
        let id = job["id"].as_u64().context("Invalid workspace job ID")?;
        ready &= wait_for_job(&root, id)?;
    }
    ensure!(
        ready,
        "Workspace has unresolved requirements or incomplete jobs"
    );
    Ok(())
}

fn retained_at(path: &Path, old: &Path) -> bool {
    read_json::<Value>(&Registry::platform_store(path).join("storage.json")).is_ok_and(|marker| {
        marker.is_some_and(|record| {
            let old = crate::store::display_path(old);
            record["schema"] == 1
                && (record["testing_root"] == old || record["previous_testing_root"] == old)
        })
    })
}
