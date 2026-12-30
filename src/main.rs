mod mcp;
mod memory;

use clap::{Parser, Subcommand};
use memory::{
    MemoryStore, SaveInput, Scope, capture_runtime,
    capture_store::CaptureStore,
    events,
    model::{MemoryFilter, RelatedRequest, TimelineRequest},
    worker,
};
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    path::PathBuf,
    process::ExitCode,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(
    name = "cdx-mem",
    version,
    about = "Memoria local persistente para Codex."
)]
struct Cli {
    /// Ruta de la base SQLite de memoria.
    #[arg(long, global = true)]
    db: Option<PathBuf>,
    /// Proyecto de esta conexión. Las herramientas MCP no pueden cambiarlo.
    #[arg(long, global = true, default_value = ".")]
    project: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Indexar código y localizar símbolos del proyecto.
    Code {
        #[command(subcommand)]
        action: CodeAction,
    },
    /// Inspect branches, read their history or explicitly promote a memory.
    Branches {
        #[command(subcommand)]
        action: BranchAction,
    },
    /// Controlar mantenimiento, actualización y purga explícita del proyecto.
    Lifecycle {
        #[command(subcommand)]
        action: LifecycleAction,
    },
    /// Administrar extracción automática, presupuestos y aislamiento.
    Observer {
        #[command(subcommand)]
        action: ObserverAction,
    },
    /// Recibir un evento visible de Codex por stdin, sin bloquear su ejecución.
    Hook,
    /// Ensure an allowed worker for a visible hook; never capture or emit context.
    #[command(hide = true)]
    HookBootstrap,
    /// Inspeccionar captura y lotes durables de este proyecto.
    Capture {
        #[command(subcommand)]
        action: CaptureAction,
    },
    /// Administrar el worker local por base de datos.
    Worker {
        #[command(subcommand)]
        action: WorkerAction,
    },
    /// Guardar un SaveInput JSON recibido por stdin.
    Save,
    /// Buscar recuerdos vigentes en el proyecto.
    Search {
        query: String,
        #[arg(long, default_value_t = 5)]
        limit: usize,
        #[arg(long, value_parser = ["decision", "constraint", "solution", "finding", "pending"])]
        kind: Option<String>,
        #[arg(long)]
        file: Option<String>,
        /// Fecha inclusiva de creación, Unix en segundos.
        #[arg(long)]
        since: Option<i64>,
        /// Fecha exclusiva de creación, Unix en segundos.
        #[arg(long)]
        until: Option<i64>,
    },
    /// Consultar recuerdos unidos por relaciones, archivos o conceptos.
    Related {
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        file: Option<String>,
        #[arg(long)]
        concept: Option<String>,
        #[arg(long, default_value_t = 1)]
        depth: usize,
        #[arg(long, default_value_t = 5)]
        limit: usize,
    },
    /// Diagnosticar la selección automática sin inyectar ni registrar entregas.
    Retrieve {
        query: String,
        #[arg(long, default_value_t = 5)]
        limit: usize,
    },
    /// Inspeccionar configuración y metadatos de contexto automático.
    Context {
        #[command(subcommand)]
        action: ContextAction,
    },
    /// Consultar un índice cronológico cercano a una memoria o en un intervalo.
    Timeline {
        #[arg(long)]
        anchor_id: Option<String>,
        #[arg(long)]
        before: Option<usize>,
        #[arg(long)]
        after: Option<usize>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long, value_parser = ["decision", "constraint", "solution", "finding", "pending"])]
        kind: Option<String>,
        #[arg(long)]
        file: Option<String>,
        /// Fecha inclusiva de creación, Unix en segundos.
        #[arg(long)]
        since: Option<i64>,
        /// Fecha exclusiva de creación, Unix en segundos.
        #[arg(long)]
        until: Option<i64>,
    },
    /// Leer una memoria vigente por ID.
    Get { id: String },
    /// Leer juntos entre uno y cinco recuerdos seleccionados, sin salida parcial.
    GetMany {
        #[arg(num_args = 1..=5)]
        ids: Vec<String>,
    },
    /// Sustituir una memoria por el SaveInput JSON de stdin.
    Update { id: String },
    /// Olvidar una memoria y su contenido recuperable.
    Forget { id: String },
    /// Mostrar el estado de la memoria del proyecto.
    Status,
    /// Servir las herramientas MCP de memoria por stdio.
    Serve {
        /// Exigir el proyecto que Codex adjunta mediante sandbox-state.
        #[arg(long)]
        require_codex_project: bool,
    },
}

#[derive(Subcommand)]
enum CodeAction {
    /// Construir el índice local del árbol Git actual.
    Index,
    /// Consultar la vigencia y los recuentos del índice.
    Status,
    /// Buscar símbolos y rutas sin volver a analizar archivos.
    Context {
        query: String,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Mostrar llamadas entrantes y pruebas próximas a una función.
    Impact {
        file: String,
        #[arg(long)]
        symbol: String,
        #[arg(long, default_value_t = 2)]
        depth: usize,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
}

#[derive(Subcommand)]
enum BranchAction {
    Status,
    History {
        branch: String,
        #[arg(long, default_value_t = 10)]
        limit: usize,
        #[arg(long)]
        before_row: Option<i64>,
    },
    Get {
        id: String,
    },
    Promote {
        id: String,
    },
}

#[derive(Subcommand)]
enum LifecycleAction {
    Status,
    PrepareUpdate,
    Activate {
        #[arg(long)]
        token: String,
    },
    Uninstall,
    Purge {
        #[arg(long)]
        confirm_project_id: String,
    },
    ReenableProject {
        #[arg(long)]
        confirm_project_id: String,
    },
}

#[derive(Subcommand)]
enum ContextAction {
    Status,
}

#[derive(Subcommand)]
enum CaptureAction {
    Events {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    Batches {
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    Inspect {
        id: String,
    },
    Status,
    Flush {
        #[arg(long)]
        session_id: String,
        #[arg(long)]
        agent_id: Option<String>,
    },
    Maintenance,
}

#[derive(Subcommand)]
enum WorkerAction {
    Start,
    Run,
    #[cfg(windows)]
    #[command(hide = true)]
    ChildRun {
        #[arg(long)]
        launch: String,
    },
    #[cfg(windows)]
    #[command(hide = true)]
    ScheduledRun {
        #[arg(long)]
        input: PathBuf,
    },
    Stop,
    Status,
}
#[derive(Subcommand)]
enum ObserverAction {
    Status,
    Jobs {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    Inspect {
        id: String,
    },
    Enable,
    Disable,
    Resume,
    Retry {
        #[arg(num_args=1..=20)]
        ids: Vec<String>,
    },
    Certify,
    RunOnce,
}

fn database_path(cli: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = cli {
        return Ok(path);
    }
    if let Some(path) = memory::env_var_os("CDX_MEM_DB").filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    if let Some(data) = std::env::var_os("PLUGIN_DATA").filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(data).join("memory.sqlite3"));
    }
    let home = std::env::var_os("CODEX_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(".codex")))
        .ok_or("Indica --db o CODEX_HOME para resolver la base de memoria.")?;
    let current = home.join("memory/cdx-mem/memory.sqlite3");
    let legacy = home.join("memory/codex-memory/memory.sqlite3");
    Ok(if !current.exists() && legacy.exists() {
        legacy
    } else {
        current
    })
}

fn read_input() -> Result<SaveInput> {
    let mut bytes = Vec::new();
    io::stdin().take(128 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 128 * 1024 {
        return Err("La entrada supera 128 KiB.".into());
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    serde_json::from_slice(bytes).map_err(|_| "SaveInput JSON no válido.".into())
}

fn memory_filter(
    kind: Option<String>,
    file: Option<String>,
    since: Option<i64>,
    until: Option<i64>,
) -> Result<MemoryFilter> {
    Ok(MemoryFilter {
        kind: kind
            .map(|kind| serde_json::from_value(json!(kind)))
            .transpose()?,
        file,
        since,
        until,
    })
}

fn run(cli: Cli) -> Result<()> {
    let db = database_path(cli.db)?;
    if let Command::Lifecycle { action } = cli.command {
        let scope = Scope::resolve(&cli.project)?;
        let report = match action {
            LifecycleAction::Status => json!(memory::lifecycle::compatibility(&db)?),
            LifecycleAction::PrepareUpdate => json!(memory::lifecycle::prepare_update(&db)?),
            LifecycleAction::Activate { token } => json!(memory::lifecycle::activate(&db, &token)?),
            LifecycleAction::Uninstall => json!(memory::lifecycle::uninstall_assisted(&db)?),
            LifecycleAction::Purge { confirm_project_id } => json!(
                memory::lifecycle::purge_project(&db, &scope, &confirm_project_id)?
            ),
            LifecycleAction::ReenableProject { confirm_project_id } => json!(
                memory::lifecycle::reenable_project(&db, &scope, &confirm_project_id)?
            ),
        };
        println!(
            "{}",
            json!({"lifecycle":report,"project":{"id":scope.id(),"root":scope.root()}})
        );
        return Ok(());
    }
    if let Command::Worker { action } = cli.command {
        let background = matches!(action, WorkerAction::Run)
            && memory::env_var("CDX_MEM_WORKER_BACKGROUND").as_deref() == Ok("1");
        #[cfg(windows)]
        let background = background
            || matches!(
                action,
                WorkerAction::ChildRun { .. } | WorkerAction::ScheduledRun { .. }
            );
        let result = match action {
            WorkerAction::Start => worker::start(&db)?,
            WorkerAction::Run => worker::run(&db)?,
            #[cfg(windows)]
            WorkerAction::ChildRun { launch } => memory::worker_host::child_run(&db, &launch)?,
            #[cfg(windows)]
            WorkerAction::ScheduledRun { input } => {
                memory::worker_host::scheduled_run(&db, &input)?
            }
            WorkerAction::Stop => worker::stop(&db)?,
            WorkerAction::Status => worker::status(&db)?,
        };
        if !background {
            println!("{}", json!({"worker":result}));
        }
        return Ok(());
    }
    let scope = Scope::resolve(&cli.project)?;
    if let Command::Code { action } = cli.command {
        use memory::codebase::CodeRequest;
        let mut codebase = memory::codebase::CodebaseStore::open(&db)?;
        let value = match action {
            CodeAction::Index => codebase.index(&scope)?,
            CodeAction::Status => codebase.query(&scope, &CodeRequest::Status {})?,
            CodeAction::Context { query, limit } => {
                codebase.query(&scope, &CodeRequest::Context { query, limit })?
            }
            CodeAction::Impact {
                file,
                symbol,
                depth,
                limit,
            } => codebase.query(
                &scope,
                &CodeRequest::Impact {
                    file,
                    symbol,
                    depth,
                    limit,
                },
            )?,
        };
        println!("{}", serde_json::to_string(&value)?);
        return Ok(());
    }
    if let Command::Observer { action } = cli.command {
        use memory::{observer, observer_store::ObserverStore};
        let mut store = ObserverStore::open(&db)?;
        let mut policy = observer::load_policy(&scope)?;
        let probe = || memory::provider::ProviderRequest {
            input: json!({"schema_version":1,"events":[],"consolidation_candidates":[]}),
            timeout_ms: 15000,
            model: None,
            provider: None,
            cancel: None,
        };
        if matches!(action, ObserverAction::Enable | ObserverAction::Resume) {
            let options = observer::provider_options(&db)?;
            if options.certificate.is_none()
                || !memory::provider::PreparedProvider::prepare(&options, &probe())
                    .map_err(|e| format!("Observer preflight failed: {}", e.reason))?
                    .isolation()
                    .native_catalog_certified
            {
                return Err(
                    "Run 'observer certify' successfully before enabling or resuming the observer."
                        .into(),
                );
            }
        }
        let value = match action {
            ObserverAction::Status => json!({"observer":store.status(&scope)?}),
            ObserverAction::Jobs { limit } => json!({"jobs":store.jobs(&scope,limit)?}),
            ObserverAction::Inspect { id } => json!({"job":store.inspect(&scope,&id)?}),
            ObserverAction::Enable | ObserverAction::Disable => {
                policy.enabled = matches!(action, ObserverAction::Enable);
                observer::write_policy(&scope, &policy)?;
                store.configure(&scope, policy.enabled, observer::now_ms(), &policy.limits)?;
                if policy.enabled {
                    worker::ensure_background(&db)?;
                }
                json!({"observer":store.status(&scope)?})
            }
            ObserverAction::Resume => {
                store.resume(&scope, observer::now_ms(), &policy.limits)?;
                policy.enabled = true;
                observer::write_policy(&scope, &policy)?;
                worker::ensure_background(&db)?;
                json!({"observer":store.status(&scope)?})
            }
            ObserverAction::Retry { ids } => {
                let retried = store.retry_explicit(&scope, &ids, &policy.limits)?;
                worker::ensure_background(&db)?;
                json!({"retried":retried})
            }
            ObserverAction::RunOnce => {
                observer::run_once(&db, &scope)?;
                json!({"observer":store.status(&scope)?})
            }
            ObserverAction::Certify => {
                let options = observer::provider_options(&db)?;
                let certificate =
                    memory::observer_certify::certify(&options, &probe()).map_err(|e| {
                        format!("Observer isolation certification failed: {}", e.reason)
                    })?;
                let path = memory::env_var_os("CDX_MEM_OBSERVER_CERTIFICATE")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| options.runtime_dir.join("certificate.json"));
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&path, serde_json::to_vec_pretty(&certificate)?)?;
                json!({"certificate":certificate,"path":path})
            }
        };
        println!("{value}");
        return Ok(());
    }
    if matches!(cli.command, Command::Hook | Command::HookBootstrap) {
        let mut bytes = Vec::new();
        io::stdin()
            .take(events::MAX_HOOK_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if matches!(cli.command, Command::HookBootstrap) {
            capture_runtime::hook_bootstrap(&db, &scope, &bytes)?;
            println!("{{}}");
        } else {
            capture_runtime::hook(&db, &scope, &bytes);
        }
        return Ok(());
    }
    if let Command::Capture { action } = cli.command {
        let mut store = CaptureStore::open(&db)?;
        let value = match action {
            CaptureAction::Events { limit } => json!({"events":store.events(&scope,limit)?}),
            CaptureAction::Batches { limit } => json!({"batches":store.batches(&scope,limit)?}),
            CaptureAction::Inspect { id } => json!({"batch":store.inspect(&scope,&id)?}),
            CaptureAction::Status => {
                json!({"capture":store.status_for(&scope)?,"diagnostics":capture_runtime::diagnostics(&db)})
            }
            CaptureAction::Flush {
                session_id,
                agent_id,
            } => json!({"job_id":store.flush_session(&scope,&session_id,agent_id.as_deref())?}),
            CaptureAction::Maintenance => {
                json!({"recovery":store.recover_expired_leases()?,"retention":store.expire_and_retain()?})
            }
        };
        println!("{value}");
        return Ok(());
    }
    let mut store = MemoryStore::open(&db)?;
    if let Command::Serve {
        require_codex_project,
    } = cli.command
    {
        return mcp::serve(&mut store, &scope, require_codex_project, &db);
    }
    let result: Value = match cli.command {
        Command::Branches { action } => {
            use memory::branches::{BranchAction as Action, BranchRequest};
            let mut request = BranchRequest {
                action: Action::Status,
                id: None,
                branch: None,
                limit: None,
                before_row: None,
            };
            match action {
                BranchAction::Status => {}
                BranchAction::History {
                    branch,
                    limit,
                    before_row,
                } => {
                    request.action = Action::History;
                    request.branch = Some(branch);
                    request.limit = Some(limit);
                    request.before_row = before_row;
                }
                BranchAction::Get { id } => {
                    request.action = Action::Get;
                    request.id = Some(id);
                }
                BranchAction::Promote { id } => {
                    request.action = Action::Promote;
                    request.id = Some(id);
                }
            }
            store.branches(&scope, &request, None, 64 * 1024)?
        }
        Command::Save => json!({"memory": store.save(&scope, &read_input()?)?}),
        Command::Retrieve { query, limit } => {
            json!({"memories":memory::retrieval::query(&db,&scope,&query,limit)?})
        }
        Command::Context {
            action: ContextAction::Status,
        } => {
            json!({"context":memory::context::status(&db,&scope)?})
        }
        Command::Search {
            query,
            limit,
            kind,
            file,
            since,
            until,
        } => {
            let filter = memory_filter(kind, file, since, until)?;
            serde_json::to_value(store.search_hybrid_filtered(&scope, &query, limit, &filter)?)?
        }
        Command::Related {
            id,
            file,
            concept,
            depth,
            limit,
        } => serde_json::to_value(store.related(
            &scope,
            &RelatedRequest {
                id,
                file,
                concept,
                depth: Some(depth),
                limit: Some(limit),
            },
        )?)?,
        Command::Timeline {
            anchor_id,
            before,
            after,
            limit,
            cursor,
            kind,
            file,
            since,
            until,
        } => {
            let filter = memory_filter(kind, file, since, until)?;
            let request = TimelineRequest {
                anchor_id,
                before,
                after,
                limit,
                cursor,
                kind: filter.kind,
                file: filter.file,
                since: filter.since,
                until: filter.until,
            };
            json!(store.timeline(&scope, &request)?)
        }
        Command::Get { id } => {
            json!({"memory": store.get(&scope, &id)?.ok_or("Memoria no encontrada en este proyecto.")?})
        }
        Command::GetMany { ids } => json!({"memories":store.get_many(&scope, &ids)?}),
        Command::Update { id } => json!({"memory": store.update(&scope, &id, &read_input()?)?}),
        Command::Forget { id } => json!({"forgotten": store.forget(&scope, &id)?}),
        Command::Status => {
            json!({"status": store.status(&scope)?, "database": db, "project": scope.root(),
                "context":memory::context::status(&db,&scope).unwrap_or_else(|_|json!({"available":false}))})
        }
        Command::Serve { .. } => unreachable!(),
        Command::Hook
        | Command::HookBootstrap
        | Command::Code { .. }
        | Command::Lifecycle { .. }
        | Command::Capture { .. }
        | Command::Worker { .. }
        | Command::Observer { .. } => unreachable!(),
    };
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

fn main() -> ExitCode {
    let background = memory::env_var("CDX_MEM_WORKER_BACKGROUND").as_deref() == Ok("1");
    let cli = Cli::parse();
    let hook = matches!(cli.command, Command::Hook);
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) if hook => {
            eprintln!("cdx-mem: capture unavailable; original operation continues.");
            println!("{{}}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            if !background {
                eprintln!("cdx-mem: {error}");
            }
            ExitCode::FAILURE
        }
    }
}
