use poc_app::seed::seed_demo_data;
use poc_app::server;
use poc_app::state::AppState;
use poc_app::APP_VERSION;
use poc_storage::Storage;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

fn default_data_dir() -> PathBuf {
    if let Ok(value) = std::env::var("POC_DATA_DIR") {
        return PathBuf::from(value);
    }
    #[cfg(windows)]
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata).join("ProjectOperationsCockpit");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".local/share/project-operations-cockpit");
    }
    PathBuf::from("poc-data")
}

fn open_storage(data_dir: &std::path::Path) -> Result<Storage, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(data_dir)?;
    let storage = Storage::open(data_dir.join("cockpit.sqlite3"))?;
    storage.migrate()?;
    Ok(storage)
}

fn timestamp() -> String {
    chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string()
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

fn selected_agent_project(
    storage: &poc_storage::Storage,
    args: &[String],
) -> Result<poc_core::ids::ProjectId, Box<dyn std::error::Error>> {
    let requested = flag_value(args, "--project")
        .map(poc_core::ids::ProjectId::new)
        .transpose()?;
    match flag_value(args, "--student") {
        Some(student) => Ok(poc_app::launch::project_for_student(
            storage,
            &student,
            requested.as_ref(),
        )?),
        None => Ok(requested.ok_or("Specify --student <id-or-name> or --project <project-id>")?),
    }
}

fn print_help() {
    println!(
        "Project Operations Cockpit {APP_VERSION}

Usage: poc [--data-dir <dir>] <command>

Commands:
  init                     Create the database and apply migrations
  seed                     Load demo records (only when the registry is empty)
  serve [--port <port>] [--host <address>] [--check-interval <seconds>] [--backup-interval <seconds>]
                           Start the local cockpit UI/API (default 127.0.0.1:8787;
                           bind a Tailscale address with --host;
                           background checks every 900s, 0 disables)
  check                    Run a SQLite integrity check
  backup [<path>]          Create and verify a backup
  export [<path>]          Export the operational dataset as JSON
  registry-export [<path>] Export students, projects, repositories, milestones
  registry-import <path> [--dry-run] [--overwrite]
                           Import a registry bundle (merge by default)
  diagnostics [<path>] [--bundle <dir>]
                           Print or write a redacted diagnostic report (or bundle)
  sync --dir <dir> --peer <name>
                           Exchange events with a peer directory
  sync-token               Print this replica's peer synchronization token
  sync-http --url <url> --peer <name> [--token <token>]
                           Exchange events with a peer over HTTP (Tailscale-ready)
  sync-relay --url <ws-url> --peer <name> [--token <token>]
                           Exchange events through a WebSocket relay (Cloudflare-ready)
  identity list            List GitHub identity metadata and credential presence
  identity set-token --ref <credential_ref>
                           Store a GitHub token in the OS credential store
  identity connect --ref <credential_ref> [--client-id <id>]
                           Authorize with GitHub OAuth device flow (needs a client id)
  identity revoke --ref <credential_ref>
                           Remove the stored token and mark the identity revoked
  mcp --project <id> [--agent <name>] [--allow <tool,tool>]
                           Serve project-scoped MCP tools on stdio for an agent
  launch --project <id> | --student <id-or-name> [--project <id>]
         [--agent <client>] [--no-start] [-- <executable> <args>...]
                           Prepare or start an agent in the project workspace
  mcp-config --project <id> | --student <id-or-name> [--project <id>]
             [--agent <client>]
                           Print a ready-to-paste MCP client config snippet
  git-credential <get|store|erase> --operator <id> --student <id> --project <id>
                           --repository <owner/name> --repository-id <id> --owner-account-id <id> [--write]
                           Git credential helper backed by the broker
  readiness                Run the local pilot-readiness gate

Data directory defaults to %APPDATA%\\ProjectOperationsCockpit (or $POC_DATA_DIR).
The UI binds to 127.0.0.1 only."
    );
}

async fn run(args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let mut args = args;
    let mut data_dir = default_data_dir();
    if let Some(index) = args
        .iter()
        .take_while(|arg| arg.as_str() != "--")
        .position(|arg| arg == "--data-dir")
    {
        let value = args
            .get(index + 1)
            .cloned()
            .ok_or("--data-dir requires a value")?;
        data_dir = PathBuf::from(value);
        args.drain(index..=index + 1);
    }

    let command = args.first().cloned().unwrap_or_else(|| "help".to_string());
    match command.as_str() {
        "help" | "--help" | "-h" => print_help(),
        "init" => {
            let storage = open_storage(&data_dir)?;
            println!(
                "Initialized {} at {}",
                data_dir.join("cockpit.sqlite3").display(),
                storage.schema_version()?
            );
        }
        "seed" => {
            let storage = open_storage(&data_dir)?;
            if seed_demo_data(&storage, &data_dir)? {
                println!("Demo data loaded into {}", storage.location());
            } else {
                println!("Registry already has projects; demo data was not loaded.");
            }
        }
        "serve" => {
            let check_interval: u64 = flag_value(&args[1..], "--check-interval")
                .unwrap_or_else(|| "900".to_string())
                .parse()?;
            // Seconds between scheduled backups; 0 disables them.
            let backup_interval: u64 = flag_value(&args[1..], "--backup-interval")
                .unwrap_or_else(|| "86400".to_string())
                .parse()?;
            let storage = Arc::new(open_storage(&data_dir)?);
            // Flags override values configured in Settings (the UI).
            let host = match flag_value(&args[1..], "--host") {
                Some(host) => host,
                None => poc_app::settings_service::get_plain(
                    &storage,
                    poc_app::settings_service::SERVE_HOST,
                )?
                .unwrap_or_else(|| "127.0.0.1".to_string()),
            };
            let port: u16 = match flag_value(&args[1..], "--port") {
                Some(port) => port.parse()?,
                None => poc_app::settings_service::get_plain(
                    &storage,
                    poc_app::settings_service::SERVE_PORT,
                )?
                .and_then(|port| port.parse().ok())
                .unwrap_or(8787),
            };
            let credential_store: Arc<dyn poc_adapters::CredentialStore> =
                Arc::new(poc_app::github_connection::keyring_store());
            let github_clients =
                poc_app::github_connection::load_connections(&storage, credential_store.as_ref())?;
            let github_connected = !github_clients.is_empty();
            let stored_active = poc_app::settings_service::get_plain(
                &storage,
                poc_app::settings_service::ACTIVE_GITHUB_IDENTITY,
            )?;
            let active_github_identity = stored_active
                .filter(|id| github_clients.contains_key(id))
                .or_else(|| github_clients.keys().next().cloned());
            let device_flow = None;
            let _ = storage.recover_running_github_jobs();
            let _ = storage.recover_bulk_runs();
            let state = Arc::new(AppState::new(poc_app::state::AppStateConfig {
                storage,
                data_dir: data_dir.clone(),
                app_version: APP_VERSION.to_string(),
                github_clients,
                active_github_identity,
                device_flow,
                credential_store,
                terminals: Arc::new(poc_app::terminal::TerminalManager::new(
                    data_dir.join("terminals"),
                )),
                opener: Arc::new(poc_app::open_workspace::SystemOpener),
            }));
            if check_interval > 0 {
                poc_app::automation::spawn_scheduler(
                    state.clone(),
                    std::time::Duration::from_secs(check_interval),
                );
            }
            if backup_interval > 0 {
                poc_app::automation::spawn_backup_scheduler(
                    state.clone(),
                    std::time::Duration::from_secs(backup_interval),
                );
            }
            let recovered = state
                .storage
                .flush_dirty_events(&poc_core::actors::Actor::automation("outbox-recovery"), 100)?;
            if recovered > 0 {
                println!("Recovered {recovered} local change(s) into the sync outbox");
            }
            poc_app::github_worker::spawn_github_worker(
                state.clone(),
                std::time::Duration::from_secs(30),
            );
            poc_app::bulk_runner::spawn_bulk_worker(
                state.clone(),
                std::time::Duration::from_secs(15),
            );
            let address: SocketAddr = format!("{host}:{port}").parse()?;
            let listener = tokio::net::TcpListener::bind(address).await?;
            println!("Project Operations Cockpit {APP_VERSION}");
            println!("Data directory: {}", data_dir.display());
            println!(
                "GitHub: {}",
                if github_connected {
                    "connected (read-only client)"
                } else {
                    "not connected (register an identity and run `poc identity set-token`)"
                }
            );
            println!(
                "Background checks: {}",
                if check_interval > 0 {
                    format!("every {check_interval}s")
                } else {
                    "disabled".to_string()
                }
            );
            println!(
                "Listening on http://{address} ({})",
                if address.ip().is_loopback() {
                    "local machine only"
                } else {
                    "network-exposed: use only on a private network such as Tailscale"
                }
            );
            axum::serve(listener, server::router(state)).await?;
        }
        "check" => {
            let storage = open_storage(&data_dir)?;
            println!("Integrity: {}", storage.integrity_check()?);
            println!("Schema version: {}", storage.schema_version()?);
        }
        "backup" => {
            let storage = open_storage(&data_dir)?;
            let path = args.get(1).map(PathBuf::from).unwrap_or_else(|| {
                data_dir
                    .join("backups")
                    .join(format!("backup-{}.sqlite3", timestamp()))
            });
            let report = storage.backup_to(&path)?;
            println!(
                "Backup verified: {} (schema {}, integrity {})",
                report.path, report.schema_version, report.integrity
            );
        }
        "export" => {
            let storage = open_storage(&data_dir)?;
            let path = args.get(1).map(PathBuf::from).unwrap_or_else(|| {
                data_dir
                    .join("exports")
                    .join(format!("export-{}.json", timestamp()))
            });
            storage.export_json_to(&path)?;
            println!("Exported operational dataset to {}", path.display());
        }
        "registry-export" => {
            let storage = open_storage(&data_dir)?;
            let bundle = storage.export_registry()?;
            let json = serde_json::to_string_pretty(&bundle)?;
            match args.get(1) {
                Some(path) => {
                    let path = PathBuf::from(path);
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&path, json)?;
                    println!("Registry exported to {}", path.display());
                }
                None => println!("{json}"),
            }
        }
        "registry-import" => {
            let path = args.get(1).ok_or("registry-import requires <path>")?;
            let text = std::fs::read_to_string(path)?;
            let bundle: poc_storage::RegistryBundle = serde_json::from_str(&text)?;
            let mode = if args.iter().any(|arg| arg == "--overwrite") {
                poc_storage::ImportMode::Overwrite
            } else {
                poc_storage::ImportMode::Merge
            };
            let dry_run = args.iter().any(|arg| arg == "--dry-run");
            let storage = open_storage(&data_dir)?;
            let report = storage.import_registry(&bundle, mode, dry_run)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        "diagnostics" => {
            let storage = open_storage(&data_dir)?;
            if let Some(bundle_dir) = flag_value(&args[1..], "--bundle") {
                let files = storage.write_diagnostic_bundle(&bundle_dir, APP_VERSION)?;
                println!("Diagnostic bundle written to {bundle_dir}:");
                for file in files {
                    println!("  {}", file.display());
                }
            } else {
                let report = storage.diagnostics(APP_VERSION)?;
                let markdown = report.to_markdown();
                match args.get(1) {
                    Some(path) => {
                        let path = PathBuf::from(path);
                        if let Some(parent) = path.parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        std::fs::write(&path, markdown)?;
                        println!("Diagnostics written to {}", path.display());
                    }
                    None => print!("{markdown}"),
                }
            }
        }
        "sync" => {
            let storage = open_storage(&data_dir)?;
            let directory =
                flag_value(&args[1..], "--dir").ok_or("sync requires --dir <peer-directory>")?;
            let peer = flag_value(&args[1..], "--peer").ok_or("sync requires --peer <name>")?;
            let report = storage.sync_with_peer(&directory, &peer)?;
            println!(
                "Sync complete: exported {}, applied {}, duplicates {}, queued {}, conflicts {}",
                report.exported, report.applied, report.duplicates, report.queued, report.conflicts
            );
        }
        "sync-token" => {
            let _storage = open_storage(&data_dir)?;
            let store = poc_app::github_connection::keyring_store();
            let token = match poc_app::settings_service::get_secret(
                &store,
                poc_app::settings_service::PEER_ACCEPT_TOKEN,
            )? {
                Some(secret) => secret.expose().to_string(),
                None => poc_app::settings_service::generate_peer_accept_token(&store)?,
            };
            println!("{token}");
        }
        "sync-http" => {
            let storage = open_storage(&data_dir)?;
            let store = poc_app::github_connection::keyring_store();
            let url = match flag_value(&args[1..], "--url") {
                Some(url) => url,
                None => poc_app::settings_service::get_plain(
                    &storage,
                    poc_app::settings_service::PEER_SYNC_URL,
                )?
                .ok_or("sync-http requires --url or a Peer sync URL configured in Settings")?,
            };
            let peer = flag_value(&args[1..], "--peer").unwrap_or_else(|| "operator".to_string());
            let token = flag_value(&args[1..], "--token")
                .or_else(|| std::env::var("POC_PEER_TOKEN").ok())
                .or_else(|| {
                    poc_app::settings_service::get_secret(
                        &store,
                        poc_app::settings_service::PEER_SYNC_TOKEN,
                    )
                    .ok()
                    .flatten()
                    .map(|secret| secret.expose().to_string())
                })
                .ok_or("sync-http requires --token, POC_PEER_TOKEN, or a stored peer token")?;

            let report =
                poc_app::sync_client::run_http_exchange(&storage, &url, &peer, &token).await?;
            println!(
                "Peer exchange: sent {}, received {}, applied {}, acknowledged {}",
                report.sent, report.received, report.applied, report.acknowledged
            );
        }
        "sync-relay" => {
            let storage = open_storage(&data_dir)?;
            let store = poc_app::github_connection::keyring_store();
            let url = match flag_value(&args[1..], "--url") {
                Some(url) => url,
                None => poc_app::settings_service::get_plain(
                    &storage,
                    poc_app::settings_service::RELAY_URL,
                )?
                .ok_or("sync-relay requires --url or a Relay URL configured in Settings")?,
            };
            let peer = flag_value(&args[1..], "--peer").unwrap_or_else(|| "operator".to_string());
            let token = flag_value(&args[1..], "--token")
                .or_else(|| std::env::var("POC_RELAY_TOKEN").ok())
                .or_else(|| {
                    poc_app::settings_service::get_secret(
                        &store,
                        poc_app::settings_service::RELAY_TOKEN,
                    )
                    .ok()
                    .flatten()
                    .map(|secret| secret.expose().to_string())
                });
            let report =
                poc_app::sync_client::run_relay_exchange(&storage, &url, &peer, token.as_deref())
                    .await?;
            println!(
                "Relay exchange: sent {}, applied {}{}",
                report.sent,
                report.applied,
                if report.idle { " (idle)" } else { "" }
            );
        }
        "launch" => {
            let storage = open_storage(&data_dir)?;
            let command_end = args
                .iter()
                .position(|arg| arg == "--")
                .unwrap_or(args.len());
            let options = &args[1..command_end];
            let custom = args.get(command_end + 1..).unwrap_or_default();
            let project_id = selected_agent_project(&storage, options)?;
            let start = !options.iter().any(|arg| arg == "--no-start");
            let agent = flag_value(options, "--agent");
            if agent.is_some() || command_end != args.len() {
                if command_end != args.len() && custom.is_empty() {
                    return Err("Provide an executable after --".into());
                }
                let plan = poc_app::launch::prepare_client(
                    &storage,
                    &project_id,
                    &data_dir,
                    agent.as_deref().unwrap_or("generic"),
                    custom,
                )?;
                if start {
                    plan.start()?;
                } else {
                    println!("{}", serde_json::to_string_pretty(&plan)?);
                }
                return Ok(());
            }
            let plan = if start {
                poc_app::launch::launch_project(&storage, &project_id, &data_dir)?
            } else {
                poc_app::launch::prepare_launch(&storage, &project_id, &data_dir)?
            };
            println!("Workspace: {}", plan.workspace.display());
            println!("MCP config: {}", plan.config_path.display());
            println!("Command: {}", plan.command);
        }
        "mcp-config" => {
            let agent = flag_value(&args[1..], "--agent").unwrap_or_else(|| "generic".to_string());
            let storage = open_storage(&data_dir)?;
            let project_id = selected_agent_project(&storage, &args[1..])?;
            if storage.get_project(&project_id)?.is_none() {
                return Err(format!("project {project_id} not found").into());
            }
            print!(
                "{}",
                poc_app::mcp_config::render(
                    &agent.to_ascii_lowercase(),
                    &project_id,
                    &data_dir.canonicalize()?
                )?
            );
        }
        "git-credential" => {
            use std::io::Read;

            let action = args.get(1).cloned().unwrap_or_else(|| "get".to_string());
            let flag = |name: &str| flag_value(&args[2..], name);
            let operator = flag("--operator").ok_or("git-credential requires --operator")?;
            let student = flag("--student").ok_or("git-credential requires --student")?;
            let project = flag("--project").ok_or("git-credential requires --project")?;
            let repository = flag("--repository").ok_or("git-credential requires --repository")?;
            let repository_id =
                flag("--repository-id").ok_or("git-credential requires --repository-id")?;
            let owner_account_id =
                flag("--owner-account-id").ok_or("git-credential requires --owner-account-id")?;

            let context = poc_app::git_credential::CredentialContext {
                operator_id: operator,
                student_id: poc_core::ids::StudentId::new(student)?,
                project_id: poc_core::ids::ProjectId::new(project)?,
                repository,
                repository_id,
                owner_account_id,
                write: args[2..].iter().any(|arg| arg == "--write"),
            };
            let storage = open_storage(&data_dir)?;
            let store = poc_app::github_connection::keyring_store();
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            if let Some(output) =
                poc_app::git_credential::run(&action, &storage, &store, &context, &input).await?
            {
                print!("{output}");
            }
        }
        "readiness" => {
            let storage = open_storage(&data_dir)?;
            let report = poc_app::readiness::run_readiness(&storage, &data_dir)?;
            print!("{}", report.to_markdown());
            if report.failures() > 0 {
                return Err("readiness gate has failures".into());
            }
        }
        "mcp" => {
            let storage = Arc::new(open_storage(&data_dir)?);
            let project_id =
                flag_value(&args[1..], "--project").ok_or("mcp requires --project <project-id>")?;
            let project_id = poc_core::ids::ProjectId::new(project_id)?;
            if storage.get_project(&project_id)?.is_none() {
                return Err(format!("project {project_id} not found").into());
            }
            let agent_name =
                flag_value(&args[1..], "--agent").unwrap_or_else(|| "local-agent".to_string());
            let allowed: Vec<String> = match flag_value(&args[1..], "--allow") {
                Some(value) => value
                    .split(',')
                    .map(|item| item.trim().to_string())
                    .filter(|item| !item.is_empty())
                    .collect(),
                None => poc_app::mcp::read_only_tools(),
            };
            let credential_store: Arc<dyn poc_adapters::CredentialStore> =
                Arc::new(poc_app::github_connection::keyring_store());
            let github_clients =
                poc_app::github_connection::load_connections(&storage, credential_store.as_ref())?;
            let active_github_identity = poc_app::settings_service::get_plain(
                &storage,
                poc_app::settings_service::ACTIVE_GITHUB_IDENTITY,
            )?;
            let state = Arc::new(AppState::new(poc_app::state::AppStateConfig {
                storage: storage.clone(),
                data_dir: data_dir.clone(),
                app_version: APP_VERSION.to_string(),
                github_clients,
                active_github_identity,
                device_flow: None,
                credential_store,
                terminals: Arc::new(poc_app::terminal::TerminalManager::new(
                    data_dir.join("terminals"),
                )),
                opener: Arc::new(poc_app::open_workspace::SystemOpener),
            }));
            let session = storage.create_agent_session(&agent_name, &project_id, &allowed)?;
            eprintln!(
                "MCP session {} for agent `{}` on project {} (tools: {})",
                session.id,
                agent_name,
                project_id,
                allowed.join(", ")
            );
            poc_app::mcp::run_stdio(state, session)?;
        }
        "identity" => {
            let storage = open_storage(&data_dir)?;
            let store = poc_app::github_connection::keyring_store();
            match args.get(1).map(String::as_str) {
                Some("list") => {
                    let identities = storage.list_github_identities()?;
                    if identities.is_empty() {
                        println!("No GitHub identities registered. Add one in the cockpit Settings page.");
                    }
                    for identity in identities {
                        let present = poc_app::github_connection::credential_present(
                            &store,
                            &identity.credential_ref,
                        )
                        .unwrap_or(false);
                        println!(
                            "{}  operator={} login={} kind={} credential={} ({})",
                            identity.id,
                            identity.operator_id,
                            identity.login,
                            identity.app_kind,
                            identity.credential_ref,
                            if present { "stored" } else { "missing" }
                        );
                    }
                }
                Some("set-token") => {
                    let reference = flag_value(&args[2..], "--ref")
                        .ok_or("identity set-token requires --ref <credential_ref>")?;
                    let token = rpassword::prompt_password("GitHub token (input hidden): ")?;
                    let token = token.trim();
                    if token.is_empty() {
                        return Err("token must not be empty".into());
                    }
                    poc_app::github_connection::store_token(&store, &reference, token)?;
                    println!("Token stored in the OS credential store under reference {reference}");
                }
                Some("connect") => {
                    let reference = flag_value(&args[2..], "--ref")
                        .ok_or("identity connect requires --ref <credential_ref>")?;
                    let client_id = flag_value(&args[2..], "--client-id")
                        .or_else(|| std::env::var("POC_GITHUB_CLIENT_ID").ok())
                        .ok_or("identity connect requires --client-id or POC_GITHUB_CLIENT_ID")?;
                    let client_secret = std::env::var("POC_GITHUB_CLIENT_SECRET")
                        .ok()
                        .map(poc_adapters::Secret::new);
                    let identity = storage
                        .list_github_identities()?
                        .into_iter()
                        .find(|identity| identity.credential_ref == reference)
                        .ok_or(
                            "No identity metadata uses that credential reference; register it in the cockpit Settings page first",
                        )?;
                    let flow = poc_adapters::DeviceFlowClient::new(client_id, client_secret)?;
                    let code = flow.request_device_code("repo read:user")?;
                    println!(
                        "Open {} and enter code {}",
                        code.verification_uri, code.user_code
                    );
                    let mut interval = code.interval.max(5);
                    let deadline =
                        chrono::Utc::now() + chrono::Duration::seconds(code.expires_in as i64);
                    loop {
                        if chrono::Utc::now() >= deadline {
                            return Err("device code expired".into());
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
                        match flow.poll_once(&code.device_code)? {
                            poc_adapters::PollOutcome::Authorized { token, scope } => {
                                poc_app::github_connection::store_token(
                                    &store,
                                    &reference,
                                    token.expose(),
                                )?;
                                let mut updated = identity.clone();
                                updated.status = "connected".to_string();
                                updated.permissions = serde_json::json!({ "scopes": scope });
                                storage.upsert_github_identity(&updated)?;
                                println!("Connected {} (scopes: {})", identity.login, scope);
                                break;
                            }
                            poc_adapters::PollOutcome::Pending => {}
                            poc_adapters::PollOutcome::SlowDown => interval += 5,
                            poc_adapters::PollOutcome::Denied => {
                                return Err("authorization denied".into())
                            }
                            poc_adapters::PollOutcome::Expired => {
                                return Err("device code expired".into())
                            }
                        }
                    }
                }
                Some("revoke") => {
                    let reference = flag_value(&args[2..], "--ref")
                        .ok_or("identity revoke requires --ref <credential_ref>")?;
                    poc_app::github_connection::delete_token(&store, &reference)?;
                    for mut identity in storage.list_github_identities()? {
                        if identity.credential_ref == reference {
                            identity.status = "revoked".to_string();
                            storage.upsert_github_identity(&identity)?;
                        }
                    }
                    println!(
                        "Credential {reference} removed from the OS credential store; identity marked revoked."
                    );
                }
                _ => println!("Usage: poc identity <list|set-token|connect|revoke>"),
            }
        }
        other => {
            eprintln!("Unknown command: {other}\n");
            print_help();
            return Err("unknown command".into());
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
