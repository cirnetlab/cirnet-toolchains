use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::{
    resolution::registry::Registry,
    service::jobs::WorkspacePreviewChanged,
    service::protocol::{Action, Reply, Request, WorkspacePage, WorkspaceSection},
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
        if error.code == "workspace_preview_changed" {
            return Err(WorkspacePreviewChanged.into());
        }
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

fn wait_for_job(root: &Root, id: u64) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(45 * 60);
    let mut last_phase = String::new();
    loop {
        ensure!(
            Instant::now() < deadline,
            "Stopped waiting for job {id}. Use cnl tools job {id} to inspect or cancel it."
        );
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
            if let Some(pending) = detail["pending"].as_object() {
                for (tool, reason) in pending {
                    println!("  {tool}: {}", reason.as_str().unwrap_or_default());
                }
            }
            return Ok(detail);
        }
        thread::sleep(Duration::from_millis(750));
    }
}

fn bootstrap_git(root: &Root, offline: bool) -> Result<()> {
    use crate::service::protocol::{Operation, Profile};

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
    let plan = checked(crate::call(
        root,
        &Request::new(Action::Preview {
            profile: profile.clone(),
            operation: Operation::Setup,
            offline,
        }),
        true,
    )?)?;
    println!("{}", serde_json::to_string_pretty(&plan["steps"])?);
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
        preview: plan["fingerprint"]
            .as_str()
            .context("Missing Git setup fingerprint")?
            .into(),
        offline,
        allow_installer: cfg!(target_os = "linux"),
    });
    let job = checked(crate::call(root, &request, true)?)?;
    let id = job["id"].as_u64().context("Missing Git bootstrap job ID")?;
    ensure!(
        wait_for_job(root, id)?["phase"] == "succeeded",
        "Git bootstrap did not complete"
    );
    Ok(())
}

pub fn run(args: &[String]) -> Result<()> {
    ensure!(
        !crate::service::transport::current_token_is_elevated()?,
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
    let workspace = match explicit.or_else(|| {
        env::var_os("CIRNET_WORKSPACE_ROOT")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }) {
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
        let selected = testing.or_else(|| {
            env::var_os("CIRNET_TOOLCHAINS_TESTING_ROOT")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        });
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
        let request = Request::new(Action::Workspace {
            root: workspace.clone(),
            repositories: repositories.clone(),
            preview: true,
            offline,
            page,
        });
        // A plan intended for submission must use the same tool discovery context as the queue.
        checked(if preview {
            crate::preview_request(request)
        } else {
            crate::call(&root, &request, true)?
        })
    };
    let mut refreshes = 0;
    let submitted = loop {
        let fingerprint = if let Some(fingerprint) = &approved {
            fingerprint.clone()
        } else {
            match show_workspace_review(&workspace, review) {
                Ok(fingerprint) => {
                    if preview || !confirm("Provision the reviewed workspace?")? {
                        return Ok(());
                    }
                    fingerprint
                }
                Err(error) if error.is::<WorkspacePreviewChanged>() && refreshes < 2 => {
                    refreshes += 1;
                    eprintln!(
                        "Workspace changed while reviewing its pages. Refreshing the preview."
                    );
                    continue;
                }
                Err(error) => return Err(error),
            }
        };
        let submit = Request::new(Action::WorkspaceSubmit {
            root: workspace.clone(),
            repositories: repositories.clone(),
            preview: fingerprint.clone(),
            offline,
        });
        let reply = crate::call(&root, &submit, true).with_context(|| {
            format!("Could not confirm submission. Query workspace jobs for fingerprint {fingerprint} before retrying")
        })?;
        match checked(reply) {
            Ok(submitted) => break submitted,
            Err(error)
                if error.is::<WorkspacePreviewChanged>() && approved.is_none() && refreshes < 2 =>
            {
                refreshes += 1;
                eprintln!(
                    "Workspace changed before jobs were queued. Review the refreshed plan and confirm again."
                );
            }
            Err(error) => return Err(error),
        }
    };
    println!("{submitted}");
    write_json(&selection_path, &workspace)?;
    let jobs = submitted["jobs"]
        .as_array()
        .context("No submitted job list")?;
    let mut tools = BTreeSet::new();
    for job in jobs {
        let id = job["id"].as_u64().context("Invalid workspace job ID")?;
        let detail = wait_for_job(&root, id)?;
        if detail["environment_lock"].is_string() {
            let path = root.path().join("environments").join(format!("{id}.json"));
            let env: crate::Environment =
                read_json(&path)?.context("Missing final environment lock")?;
            ensure!(
                detail["environment_fingerprint"] == env.fingerprint,
                "Final environment fingerprint changed"
            );
            tools.extend(
                env.tools
                    .into_iter()
                    .map(|tool| (tool.tool, tool.version, tool.executable)),
            );
        }
    }
    if !tools.is_empty() {
        println!("Verified tools selected by workspace jobs");
        for (tool, version, executable) in tools {
            println!(
                "  {tool} {version}  {}",
                crate::store::display_path(&executable)
            );
        }
    }
    let status = if jobs.is_empty() {
        let mut summary = submitted["summary"].clone();
        summary["provisioning_succeeded"] = json!(false);
        summary["ready"] = json!(false);
        summary
    } else {
        let fingerprint = submitted["fingerprint"]
            .as_str()
            .context("Missing workspace fingerprint")?;
        checked(crate::call(
            &root,
            &Request::new(Action::WorkspaceJobs {
                fingerprint: fingerprint.into(),
                after: 0,
            }),
            true,
        )?)?["outcome"]
            .clone()
    };
    println!("Workspace outcome {status}");
    ensure!(
        status["provisioning_succeeded"] == true && submitted["failed_to_queue"] == 0,
        "Workspace provisioning did not complete. Review discovery errors, unsupported requirements, and unfinished jobs."
    );
    if status["ready"] == false {
        println!(
            "Provisioning completed for {} configured checkout(s). Workspace readiness is incomplete because {} checkout(s) have no declared or detectable requirements. Review the workspace preview for their names.",
            status["ready_repositories"], status["unconfigured_repositories"]
        );
    }
    Ok(())
}

fn show_workspace_review(
    workspace: &Path,
    review: impl Fn(Option<WorkspacePage>) -> Result<Value>,
) -> Result<String> {
    let mut report = review(None)?;
    let fingerprint = report["fingerprint"]
        .as_str()
        .context("Missing workspace fingerprint")?
        .to_owned();
    println!(
        "Workspace {} · review {fingerprint}",
        crate::store::display_path(workspace)
    );
    if let Some(stores) = report["stores"].as_array() {
        for (label, path) in ["Legacy storage", "Development tools", "Testing tools"]
            .into_iter()
            .zip(stores)
        {
            if let Some(path) = path.as_str() {
                println!("  {label}  {}", crate::store::display_path(Path::new(path)));
            }
        }
    }
    let paged_skips = report["summary"]["skipped"].as_u64().unwrap_or_default();
    let skipped = report.get_mut("skipped").map(Value::take);
    let next_page = |section, offset| {
        review(Some(WorkspacePage {
            section,
            offset,
            fingerprint: Some(fingerprint.clone()),
        }))
    };
    loop {
        if let Some(entries) = report["repositories"].as_array() {
            for entry in entries {
                let identity = entry["repository_id"].as_str().unwrap_or_default();
                let path = entry["repository"].as_str().unwrap_or_default();
                println!(
                    "{identity}  {}",
                    crate::store::display_path(Path::new(path))
                );
                if entry["unconfigured"].is_string() {
                    println!("  Not provisioned · no declared or detectable tool requirements");
                }
                if let Some(error) = entry["error"].as_str() {
                    let status = match entry["status"].as_str() {
                        Some("unsupported") => "Unsupported",
                        Some("failed") => "Failed",
                        Some("unconfigured") => "Unconfigured",
                        _ => "Blocked",
                    };
                    println!("  {status}. {error}");
                }
                if let Some(steps) = entry["preview"]["steps"].as_array() {
                    for step in steps {
                        let name = step["tool"].as_str().unwrap_or_default();
                        let action = step["disposition"].as_str().unwrap_or_default();
                        let version = step["package"]["version"]
                            .as_str()
                            .or_else(|| {
                                entry["preview"]["environment"]["tools"]
                                    .as_array()?
                                    .iter()
                                    .find(|tool| tool["tool"] == name)?["version"]
                                    .as_str()
                            })
                            .unwrap_or_default();
                        let instruction = step["owner_action"].as_str().unwrap_or_default();
                        println!("  {name}  {action}  {version} {instruction}");
                    }
                }
            }
        }
        let Some(offset) = report["page"]["next_offset"].as_u64() else {
            break;
        };
        report = next_page(WorkspaceSection::Repositories, usize::try_from(offset)?)?;
    }
    let print_skipped = |entries: &Value| {
        if let Some(entries) = entries.as_array() {
            for entry in entries {
                let path = entry["repository"].as_str().unwrap_or_default();
                let reason = entry["reason"].as_str().unwrap_or_default();
                let status = if entry["blocked"] == true {
                    "Blocked"
                } else {
                    "Skipped"
                };
                println!(
                    "{status} {}  {reason}",
                    crate::store::display_path(Path::new(path))
                );
            }
        }
    };
    if let Some(skipped) = skipped {
        print_skipped(&skipped);
    } else if paged_skips > 0 {
        let mut offset = 0;
        loop {
            let page = next_page(WorkspaceSection::Skipped, offset)?;
            print_skipped(&page["skipped"]);
            let Some(next) = page["page"]["next_offset"].as_u64() else {
                break;
            };
            offset = usize::try_from(next)?;
        }
    }
    Ok(fingerprint)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn complete_workspace_review_needs_only_one_scan() -> Result<()> {
        let scans = Cell::new(0);
        let fingerprint = show_workspace_review(Path::new("workspace"), |page| {
            assert!(page.is_none());
            scans.set(scans.get() + 1);
            Ok(json!({
                "fingerprint": "review",
                "repositories": [],
                "skipped": [{ "repository": "foreign", "reason": "Foreign origin", "blocked": false }]
            }))
        })?;
        assert_eq!(fingerprint, "review");
        assert_eq!(scans.get(), 1);
        Ok(())
    }
}
