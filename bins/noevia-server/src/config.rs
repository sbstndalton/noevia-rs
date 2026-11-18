//! Environment, read with the same key names and meanings as core server/index.cjs:
//! UI_HOST (default 0.0.0.0), UI_PORT (default 8021), TRUST_PROXY (exactly "true" enables it),
//! STAMP_VERSION (the /api/ready version fallback). New keys: NOEVIA_LEGACY_UPSTREAM (the Node
//! server, loopback http only) and NOEVIA_WEB_DIST (the built web client, default ./dist, which
//! is /app/dist in the web image, the directory Node serves). COWORK_CODE_NET_ADDR as in core
//! code-net-guard.cjs (see code_net.rs; a malformed value stops startup). UI_DATA_DIR and the auth
//! keys (PUBLIC_ORIGIN, ADDITIONAL_TRUSTED_ORIGINS, UI_AUTH_TOKEN, LEGACY_AUTH_COMPAT,
//! NOEVIA_FEATURE_NATIVE_CLIENT_AUTH) as core index.cjs reads them, for identity.rs.
//! Rust always owns sign-in and the account and the tables they write (M3; Node always refuses
//! those writes), and the front read routes (sbstndalton/noevia#1071): their old deployment
//! switch NOEVIA_RUST_AUTH is retired, so UI_DATA_DIR and a valid auth environment are startup
//! requirements, and a leftover NOEVIA_RUST_AUTH value only earns a warning. The same holds for
//! the M4 project routes, the conversation export and the project store: their switch
//! NOEVIA_RUST_PROJECTS is retired too (sbstndalton/noevia#1071).

use std::net::IpAddr;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Config {
    pub approval_revocation: crate::approval_revocation::Revoker,
    pub host: String,
    pub port: u16,
    pub trust_proxy: bool,
    pub upstream: Upstream,
    /// Deep research (sbstndalton/noevia#2218): the engine address, the bridge to Node and the flag's
    /// environment override, as core index.cjs reads them.
    pub research: std::sync::Arc<crate::research_routes::Research>,
    /// Native project retrieval for research (`NOEVIA_RUST_RETRIEVAL`, off by default; track R4).
    pub retrieval: std::sync::Arc<crate::native_retrieval::Retrieval>,
    pub dist: PathBuf,
    pub stamp_version: Option<String>,
    /// COWORK_CODE_NET_ADDR, parsed as core code-net-guard.cjs does (empty: no guard).
    pub code_net: crate::code_net::CodeNetSpec,
    /// UI_DATA_DIR, where Node keeps cowork.db. Unset: no identity (every extraction is a 503);
    /// Node's own default (server/ui-data next to its code) is not guessed.
    pub data_dir: Option<PathBuf>,
    /// The auth environment, or why it is invalid.
    pub auth: Result<server_auth::AuthConfig, String>,
    /// Rust's ownership of sign-in and the account (M3), permanent since sbstndalton/noevia#1071.
    pub rust_auth: server_store::RustAuth,
    /// Rust's ownership of the M4 project routes and of projects.json / free-chats.json,
    /// permanent since sbstndalton/noevia#1071 (it was NOEVIA_RUST_PROJECTS=1).
    pub rust_projects: server_store::RustProjects,
    /// The permanent front read routes (sbstndalton/noevia#1071): always on, and every prerequisite (UI_DATA_DIR, valid native auth, the
    /// compiled feature, a stats engine the front can read) is a startup requirement. Their old
    /// switches (RETIRED_SWITCHES) are not read.
    pub rust_usage: bool,
    pub rust_storage_reads: bool,
    /// The outbound storage list/read (#1368).
    pub rust_storage_browse: bool,
    pub rust_reasoning_settings: Option<server_store::RustReasoningSettings>,
    pub rust_routing_mode: Option<server_store::RustRoutingMode>,
    pub routing_feature_env: Option<bool>,
    /// Immutable native operator selections, in the canonical full catalog order.
    pub feature_context_env: [Option<bool>; 23],
    /// GET /api/routing-default (M6, #1305).
    pub rust_routing_default: bool,
    /// GET /api/stats (M6, #1650): the engine it reads, configured from the keys core index.cjs
    /// read (MODEL_MANAGER_KIND, MODEL_MANAGER_BASE_URL / LEMONADE_BASE_URL / INFERENCE_BASE_URL,
    /// MODEL_MANAGER_API_KEY / INFERENCE_API_KEY / LEMONADE_API_KEY). Startup is refused where
    /// Node itself would not start (an unknown kind, an invalid llama.cpp router URL), for an
    /// `https` engine (the front has no TLS client) and for the Lemonade kind, whose MTP "last
    /// response" fallback was kept in Node's memory.
    pub rust_stats: Option<std::sync::Arc<server_stats::Engine>>,
    /// GET /api/models/capabilities and /api/models/hardware (sbstndalton/noevia#2187): the engine
    /// kind (the same one /api/stats reads), the preset file and the model management service.
    pub models: crate::model_routes::ModelReads,
    /// GET /api/plugins/directory (sbstndalton/noevia#2190): the fixed directory hosts, or the
    /// synthetic ones a QA run names.
    pub plugin_directory: crate::plugin_directory_routes::Sources,
    /// /api/admin/decision-settings (sbstndalton/noevia#2190): the deployment's
    /// COWORK_DECISION_URL, the view's fallback.
    pub reranker: crate::reranker_settings::Deployment,
    pub decision: crate::decision_settings_routes::Deployment,
    /// The MCP credential broker (sbstndalton/noevia#2202): NOEVIA_QA_ALLOW_LOOPBACK_MCP.
    #[cfg(feature = "rust-storage-reads")]
    pub mcp: crate::mcp_broker::Settings,
    /// The storage test/folder routes and the Nextcloud sign-in (sbstndalton/noevia#2190): a QA
    /// run's extra trusted root (`NOEVIA_QA_STORAGE_CA`, a DER file), for synthetic https
    /// servers; production leaves it unset and trusts the public roots only.
    pub storage_qa_ca: Option<Vec<u8>>,
    /// GET /api/models/estimate and /api/models/preset/suggest (sbstndalton/noevia#2189): the
    /// preset file, the model mounts, the sizing budget keys and the same engine /api/stats reads.
    pub sizing: std::sync::Arc<crate::model_sizing::Sizing>,
    pub model_manager_scan: crate::model_manager_scan::Loader,
    /// The model maintenance routes (sbstndalton/noevia#2210, model_maint): the gate client, the
    /// router, the models.ini store and the state files, as Core's index.cjs reads them.
    pub maint: std::sync::Arc<crate::model_maint::Maint>,
    /// The public calibration worker (`GET`/`POST /api/models/calibration`, `.../cancel`):
    /// llama.cpp with a preset file only, as Core's manager made `createCalibrator` (#2303).
    pub calibration: Option<std::sync::Arc<crate::model_maint::calibration_worker::Worker>>,
    /// The native auto-tune runner (#2516), only with `AUTOTUNE_RUNNER_IMPL=rust`; otherwise the
    /// auto-tune routes ask Node's actor through its bridges, as before.
    pub autotune: Option<std::sync::Arc<crate::autotune_runner::Native>>,
    /// GET /api/export/conversations (M4, sbstndalton/noevia#1315), read from the user's files on
    /// disk: always on (#1071), since free-chats.json on disk is the list (Rust is its only writer,
    /// the owner's 2026-10-12 condition).
    pub rust_export: bool,
    /// The internal store Node writes projects.json and free-chats.json through
    /// (src/project_store.rs, sbstndalton/noevia#1264), on 127.0.0.1 at NOEVIA_PROJECT_STORE_PORT
    /// with the secret NOEVIA_PROJECT_STORE_TOKEN (at least 32 bytes). Permanent: the
    /// NOEVIA_RUST_PROJECT_STORE switch is retired and not read; the store runs whenever the
    /// supervisor hands over a port (it always does, and Node refuses to start without it). Refused
    /// without UI_DATA_DIR or the secret.
    pub project_store: Option<ProjectStoreConfig>,
    /// The code-sandbox egress profile (`CODE_EGRESS_*`, row V; src/code_egress.rs). `None` when
    /// `CODE_EGRESS_PORT` is unset or `0`; an invalid profile refuses startup, as Node's did.
    pub code_egress: Option<crate::code_egress::Settings>,
    /// Code mode's deployment configuration and the executor switch (code_routes.rs).
    pub code: crate::code_routes::Settings,
    /// Browser tasks in the front (browser_routes.rs, `NOEVIA_RUST_BROWSER=1`).
    pub browser: crate::browser_routes::Settings,
    /// The Offline Wikipedia tools in the front (kiwix_tools.rs, `NOEVIA_RUST_KIWIX_TOOLS=1`).
    pub kiwix: crate::kiwix_tools::Settings,
    /// Track R11: the inference budget and idle unload PUTs (`NOEVIA_RUST_MODEL_WRITES`).
    pub model_writes: crate::model_writes_routes::Settings,
    /// Track R11: `/api/embedding`, every method (`NOEVIA_RUST_EMBEDDING_ADMIN`).
    pub embedding_admin: crate::embedding_admin_routes::Settings,
    /// Track R11 (S11): the public hub GET /api/models/mtp-artifact reads (always
    /// `https://huggingface.co`; only a test sets another, through `Hub::for_tests`).
    pub model_pull_hub: crate::model_pull_routes::Hub,
    /// Track R11 (S9b): the `/api/model-manager/*` proxy (`NOEVIA_RUST_MODEL_MANAGER`).
    pub model_manager: crate::model_manager_routes::Settings,
    /// Track R12, NOEVIA_RUST_SETTINGS_ROUTES=1: the front answers PUT /api/routing-default
    /// (routing_default_routes.rs) and GET /api/reasoning-settings (reasoning_settings_routes.rs)
    /// itself. Unset (anything but `1`): those methods stay Node's.
    pub settings_routes: bool,
    /// NOEVIA_RUST_FRAMING_SETTINGS=1: the front answers GET and PUT /api/admin/framing-settings
    /// (framing_settings_routes.rs). Unset (anything but `1`): Node's.
    pub framing_settings: bool,
    /// The default provider row and engine variables GET /api/reasoning-settings reads, from the
    /// same environment core index.cjs and reasoning-effort.cjs read.
    pub reasoning_defaults: server_reasoning_settings::read::Defaults,
    /// Track R12, NOEVIA_RUST_SECRETS_ROTATE=1: the front answers POST /api/admin/secrets/rotate itself
    /// (secrets_rotate_routes.rs). Unset (anything but `1`): Node's rotation, as today.
    pub secrets_rotate: bool,
    /// NOEVIA_START_ID: the id the web supervisor makes for this container start (32 lowercase
    /// hex) and hands Node too, which writes it into a running reply's partial file
    /// (`running: { start }`, core chat-partial.cjs; sbstndalton/noevia#1071). A partial whose
    /// marker is another start's was cut off by a crash or restart
    /// (server_projects::partial). Required whenever the front runs beside Node (the project
    /// store is configured, which the supervisor always does and Node needs): a front that could
    /// not tell a running reply from an interrupted one never starts there.
    pub start_id: Option<String>,
    /// Track R8: which accounts' chat turns the native executor runs (`NOEVIA_CHAT_EXECUTOR`, chat_native.rs);
    /// default: none (every turn relayed to core as before). A value it cannot read refuses startup.
    pub chat_executor: crate::chat_native::Switch,
    /// Track R8 P7a: which accounts' handed-off turns are also prepared natively, in shadow
    /// (`NOEVIA_CHAT_PREPARE`, chat_prepare_shadow.rs); off by default, logs only.
    pub chat_prepare: crate::chat_prepare_shadow::Switch,
    /// Whether a handed-off Automatic turn is also read by the model decider, beside core's pick
    /// (`NOEVIA_RUST_MODEL_DECIDER`, model_decider.rs); off by default, logs only. A value it cannot read
    /// refuses startup.
    pub model_decider: crate::model_decider::Switch,
    /// council p31-1: the native turn's title and usage saves answered by the front
    /// (`NOEVIA_RUST_CHAT_SAVES`, chat_saves.rs); off by default, a bad value refuses the start.
    pub chat_saves: crate::chat_saves::Switch,
    /// Council p21-1: whether the native executor's hand-off names `routed-local`, so core hands off a
    /// routing-modes turn its router kept local (`NOEVIA_RUST_CHAT_ROUTED_LOCAL`, chat_native.rs); off by default.
    /// A value it cannot read refuses startup.
    pub chat_routed_local: crate::chat_native::RoutedLocal,
    /// GET /api/providers/chatgpt (M6, sbstndalton/noevia#1373). An invalid
    /// NOEVIA_FEATURE_CHATGPT_OAUTH refuses startup (Node does not start with one either).
    pub rust_chatgpt_status: Option<ChatgptStatus>,
    /// Sign in with ChatGPT's broker settings (sbstndalton/noevia#2190 round 5): Node's hosts, or
    /// a loopback QA server (NOEVIA_QA_CHATGPT_ISSUER / NOEVIA_QA_CHATGPT_CODEX_BASE), and
    /// NOEVIA_CHATGPT_CODEX_VERSION.
    #[cfg(feature = "rust-chatgpt-status")]
    pub chatgpt_oauth: Option<crate::chatgpt_oauth_routes::Settings>,
    /// Google OAuth for Drive (sbstndalton/noevia#2190 round 7): the client registration and, for a QA
    /// run, loopback endpoints.
    pub google: crate::gdrive::Settings,
    /// The off-site backup's deployment settings; `None` without UI_DATA_DIR.
    pub offsite: Option<crate::offsite_settings::Settings>,
    pub rust_sampling_settings: Option<server_store::RustSamplingSettings>,
    pub usage_clock: Result<server_usage::summary::Clock, server_usage::Fault>,
    /// Retired deployment switches still set in the environment (#1071): reported at startup,
    /// never read for ownership.
    pub retired: Vec<&'static str>,
    /// What the account routes read (PUBLIC_ORIGIN, WEBAUTHN_RP_ID, TRUST_PROXY, COWORK_DAV_PORT,
    /// UI_DATA_DIR); `None` without UI_DATA_DIR.
    pub account: Option<server_account::Settings>,
    /// The Diary sidecar the front speaks to for its Diary routes (sbstndalton/noevia#2185):
    /// DIARY_BASE_URL, DIARY_AUTH_TOKEN, DIARY_TENANT_KEY, DIARY_SOURCE as core index.cjs reads
    /// them. A DIARY_SOURCE other than `sidecar` stops startup, as it stops Node's.
    pub diary: server_diary::DiaryConfig,
    /// The chat edge's environment (chat port S6): LLM_RATE_LIMIT and NOEVIA_FEATURE_CODE_HARNESS, as
    /// core index.cjs and features.cjs read them.
    pub chat_edge: crate::chat_edge::Settings,
}

/// The native ChatGPT status's startup inputs (#1373). Read once, as Node reads them once.
#[derive(Debug, Clone)]
pub struct ChatgptStatus {
    /// NOEVIA_FEATURE_CHATGPT_OAUTH, parsed as core features.cjs `parseEnv` (it overrides the
    /// admin setting while set).
    pub feature_env: Option<bool>,
    /// SECRETS_KEY_PREVIOUS (secrets.key.previous takes precedence), for the startup key snapshot.
    pub previous_key_env: RedactedEnv,
}

/// An environment value that may be key material: cloned with the config, never printed.
#[derive(Clone, Default)]
pub struct RedactedEnv(pub Option<String>);

impl std::fmt::Debug for RedactedEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "RedactedEnv(set)"
        } else {
            "RedactedEnv(unset)"
        })
    }
}

/// Where Node listens. Only `http://<loopback ip>:<port>` is accepted: the proxy forwards session
/// cookies and CSRF tokens, which must never leave the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    pub ip: IpAddr,
    pub port: u16,
}

impl Upstream {
    pub fn authority(&self) -> String {
        match self.ip {
            IpAddr::V4(v4) => format!("{v4}:{}", self.port),
            IpAddr::V6(v6) => format!("[{v6}]:{}", self.port),
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let rest = raw
            .trim()
            .strip_prefix("http://")
            .ok_or("NOEVIA_LEGACY_UPSTREAM must be http://<loopback ip>:<port>")?;
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let (host, port) = rest
            .rsplit_once(':')
            .ok_or("NOEVIA_LEGACY_UPSTREAM needs a port")?;
        let host = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host);
        let ip: IpAddr = host
            .parse()
            .map_err(|_| "NOEVIA_LEGACY_UPSTREAM host must be a loopback IP address".to_string())?;
        if !ip.is_loopback() {
            return Err("NOEVIA_LEGACY_UPSTREAM must be a loopback address".into());
        }
        let port: u16 = port
            .parse()
            .ok()
            .filter(|p| *p != 0)
            .ok_or("NOEVIA_LEGACY_UPSTREAM port must be 1-65535")?;
        Ok(Upstream { ip, port })
    }
}

fn port_from(raw: Option<String>) -> Result<u16, String> {
    match raw.as_deref().map(str::trim) {
        // Node: Number(process.env.UI_PORT || 8021); an empty value means the default.
        None | Some("") => Ok(8021),
        Some(v) => v
            .parse::<u16>()
            .map_err(|_| format!("UI_PORT {v:?} is not a port number")),
    }
}

#[derive(Clone)]
pub struct ProjectStoreConfig {
    pub port: u16,
    pub token: String,
}

impl std::fmt::Debug for ProjectStoreConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectStoreConfig")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl Config {
    /// The boot recovery of a calibration a restart interrupted (#2303; Core's boot `recover()` is
    /// off): it takes the worker's launch slot before this returns, so call it before the routes
    /// serve. `None` without a worker, or when the slot is already taken.
    pub fn spawn_calibration_recovery(
        &self,
    ) -> Option<tokio::task::JoinHandle<Option<Option<bool>>>> {
        self.calibration.as_ref()?.spawn_recover()
    }
}

impl Config {
    /// The deployment switches that are on.
    pub fn switches(&self) -> crate::routes::Switches {
        crate::routes::Switches::default()
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let host = get("UI_HOST")
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "0.0.0.0".into());
        let port = port_from(get("UI_PORT"))?;
        let upstream = Upstream::parse(
            &get("NOEVIA_LEGACY_UPSTREAM").ok_or("NOEVIA_LEGACY_UPSTREAM is required")?,
        )?;
        if (upstream.port == port) && is_loopback_or_any(&host) {
            return Err("NOEVIA_LEGACY_UPSTREAM must not be this server's own port".into());
        }
        // sbstndalton/noevia#1071: sign-in, the account and the front read routes are permanent.
        // The front always owns them (Node no longer has them), so everything they need is a
        // startup requirement: a build without one of them, or an environment they cannot serve
        // from, refuses to start instead of leaving the route unanswered.
        let rust_auth = server_store::RustAuth::owned();
        let rust_projects = server_store::RustProjects::owned();
        let retired = retired_flags(&get);
        let rust_usage = true;
        let rust_storage_reads = true;
        let rust_storage_browse = true;
        let rust_sampling_settings =
            server_store::RustSamplingSettings::from_env_value(Some("1"), rust_auth);
        let rust_reasoning_settings =
            server_store::RustReasoningSettings::from_env_value(Some("1"), rust_auth);
        let rust_routing_mode = server_store::RustRoutingMode::from_env_value(Some("1"), rust_auth);
        let rust_routing_default = true;
        let engine =
            server_stats::Engine::from_lookup(&get).map_err(|e| format!("GET /api/stats: {e}"))?;
        if engine.kind() == server_stats::Kind::Lemonade {
            return Err("GET /api/stats is not available with the Lemonade model manager (its MTP last-response fallback was recorded in Node)".into());
        }
        let models = crate::model_routes::ModelReads::from_lookup(engine.kind(), &get);
        let engine = std::sync::Arc::new(engine);
        let sizing = std::sync::Arc::new(crate::model_sizing::Sizing::from_lookup(
            engine.kind(),
            std::sync::Arc::clone(&engine),
            &get,
        ));
        let maint = std::sync::Arc::new(
            crate::model_maint::Maint::from_lookup(
                engine.kind(),
                &engine,
                std::sync::Arc::clone(&sizing),
                &get,
            )
            .map_err(|e| format!("model maintenance: {e}"))?,
        );
        let calibration = (maint.kind == server_stats::Kind::LlamaCpp
            && maint.ini.is_some()
            && maint.router.is_some())
        .then(|| {
            // index.cjs: `Number(LLAMACPP_CALIBRATION_MEMORY_FLOOR_GIB) || 2`.
            let floor = get("LLAMACPP_CALIBRATION_MEMORY_FLOOR_GIB")
                .map(|v| {
                    llamacpp_autoconfig::string_to_number(&v.encode_utf16().collect::<Vec<_>>())
                        .unwrap_or(f64::NAN)
                })
                .filter(|n| *n != 0.0 && !n.is_nan())
                .unwrap_or(2.0);
            crate::model_maint::calibration_worker::Worker::new(
                std::sync::Arc::clone(&maint),
                std::sync::Arc::new(crate::model_maint::calibration_worker::read_mem_available_gib),
                floor,
                crate::model_maint::calibration_worker::Limits::default(),
            )
        });
        let rust_stats = Some(engine);
        // GET /api/export/conversations reads the free-chat list from disk, which Rust alone
        // writes (the owner's 2026-10-12 condition): always the front's (#1071).
        let rust_export = true;
        let project_store = if get("NOEVIA_PROJECT_STORE_PORT").is_some_and(|p| !p.is_empty()) {
            if get("UI_DATA_DIR").filter(|d| !d.is_empty()).is_none() {
                return Err(
                    "NOEVIA_PROJECT_STORE_PORT (the project store) needs UI_DATA_DIR".into(),
                );
            }
            let port = get("NOEVIA_PROJECT_STORE_PORT")
                .and_then(|p| p.parse::<u16>().ok())
                .filter(|p| *p > 0)
                .ok_or("the project store needs NOEVIA_PROJECT_STORE_PORT (1-65535)")?;
            let token = get("NOEVIA_PROJECT_STORE_TOKEN")
                .filter(|t| t.len() >= crate::project_store::TOKEN_MIN && t.bytes().all(|b| b.is_ascii_graphic()))
                .ok_or("the project store needs NOEVIA_PROJECT_STORE_TOKEN (at least 32 visible ASCII characters)")?;
            Some(ProjectStoreConfig { port, token })
        } else {
            None
        };
        let start_id = match get("NOEVIA_START_ID").filter(|v| !v.is_empty()) {
            Some(id) if server_projects::partial::valid_start_id(&id) => Some(id),
            Some(_) => {
                return Err(
                    "NOEVIA_START_ID must be 32 lowercase hex characters (the web supervisor makes it)"
                        .into(),
                )
            }
            None if project_store.is_some() => {
                return Err("NOEVIA_START_ID is required beside Node (the web supervisor makes one per container start, sbstndalton/noevia#1071)".into())
            }
            None => None,
        };
        // Checked after the project switches so their own refusals come first.
        let missing: Vec<String> = FRONT_ROUTE_FEATURES
            .iter()
            .filter(|(_, compiled)| !compiled)
            .map(|(name, _)| format!("the front needs compiled {name}"))
            .collect();
        if !missing.is_empty() {
            return Err(missing.join("\n"));
        }
        if get("UI_DATA_DIR").is_none_or(|v| v.is_empty()) {
            return Err("UI_DATA_DIR is required: the front owns sign-in, the account and the front read routes (#1071)".into());
        }
        let auth = server_auth::AuthConfig::from_lookup(&get);
        if let Err(e) = &auth {
            return Err(format!(
                "invalid native auth environment (the front owns sign-in, #1071): {e}"
            ));
        }
        let chatgpt = server_features::spec(server_features::Feature::ChatgptOAuth);
        let feature_env = server_features::parse_env(get(chatgpt.env).as_deref())
            .map_err(|e| format!("{}: {e}", chatgpt.env))?;
        let rust_chatgpt_status = Some(ChatgptStatus {
            feature_env,
            previous_key_env: RedactedEnv(get("SECRETS_KEY_PREVIOUS")),
        });
        let routing_feature_env = if rust_routing_mode.is_some() {
            let routing = server_features::spec(server_features::Feature::RoutingModes);
            server_features::parse_env(get(routing.env).as_deref()).map_err(str::to_owned)?
        } else {
            None
        };
        let mut feature_context_env = [None; 23];
        for (feature, slot) in server_features::Feature::ALL
            .into_iter()
            .zip(&mut feature_context_env)
        {
            *slot = server_features::parse_env(get(server_features::spec(feature).env).as_deref())
                .map_err(str::to_owned)?;
        }
        let chat_executor =
            crate::chat_native::Switch::parse(get("NOEVIA_CHAT_EXECUTOR").as_deref())?;
        let chat_prepare =
            crate::chat_prepare_shadow::Switch::parse(get("NOEVIA_CHAT_PREPARE").as_deref())?;
        let model_decider =
            crate::model_decider::Switch::parse(get(crate::model_decider::SWITCH).as_deref())?;
        let chat_saves = crate::chat_saves::Switch::parse(
            get(crate::chat_saves::SWITCH).as_deref(),
            get(crate::chat_saves::USAGE_SWITCH).as_deref(),
        )?;
        let chat_routed_local = crate::chat_native::RoutedLocal::parse(
            get("NOEVIA_RUST_CHAT_ROUTED_LOCAL").as_deref(),
        )?;
        let research = std::sync::Arc::new(crate::research_routes::Research::new(
            crate::research_routes::Settings::from_lookup(
                &get,
                format!("http://{}", upstream.authority()),
            )?,
        )?);
        // #2516: off unless AUTOTUNE_RUNNER_IMPL=rust (Core then builds no auto-tuner).
        let autotune = crate::autotune_runner::build(&maint, &research, &get);
        Ok(Config {
            chat_executor,
            chat_prepare,
            model_decider,
            chat_saves,
            chat_routed_local,
            host,
            port,
            trust_proxy: get("TRUST_PROXY").as_deref() == Some("true"),
            retrieval: std::sync::Arc::new(crate::native_retrieval::Retrieval::from_lookup(&get)?),
            research,
            approval_revocation: crate::approval_revocation::Revoker::new(
                format!("http://{}", upstream.authority()),
                get("NOEVIA_PROJECT_STORE_TOKEN"),
            )
            .native(matches!(
                get("NOEVIA_RUST_APPROVAL_REVOKE").as_deref(),
                Some("1" | "true")
            )),
            upstream,
            dist: get("NOEVIA_WEB_DIST")
                .filter(|d| !d.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("dist")),
            stamp_version: get("STAMP_VERSION").filter(|v| !v.is_empty()),
            code_net: crate::code_net::CodeNetSpec::parse(
                &get("COWORK_CODE_NET_ADDR").unwrap_or_default(),
            )?,
            data_dir: get("UI_DATA_DIR")
                .filter(|d| !d.is_empty())
                .map(PathBuf::from),
            account: get("UI_DATA_DIR")
                .filter(|d| !d.is_empty())
                .map(|d| server_account::Settings::from_lookup(&get, PathBuf::from(d))),
            auth,
            rust_auth,
            rust_projects,
            rust_usage,
            rust_storage_reads,
            rust_storage_browse,
            rust_sampling_settings,
            rust_reasoning_settings,
            rust_routing_mode,
            routing_feature_env,
            feature_context_env,
            rust_routing_default,
            rust_stats,
            models,
            plugin_directory: crate::plugin_directory_routes::Sources::from_lookup(&get),
            reranker: [
                "RERANK_BACKEND",
                "RERANK_BASE_URL",
                "RERANK_MODEL",
                "RERANK_API_KEY",
                "RERANK_TEI_MODEL",
                "RERANK_TEI_BASE_URL",
                "RERANK_LLAMACPP_BASE_URL",
                "RERANK_SHARED_ENGINE",
                "NOEVIA_FEATURE_RAG_RERANK",
                "INFERENCE_BASE_URL",
                "MODEL_MANAGER_BASE_URL",
                "LEMONADE_BASE_URL",
            ]
            .into_iter()
            .filter_map(|k| get(k).map(|v| (k.to_owned(), v)))
            .collect(),
            decision: crate::decision_settings_routes::Deployment::from_lookup(&get),
            #[cfg(feature = "rust-storage-reads")]
            mcp: crate::mcp_broker::Settings::from_lookup(&get),
            storage_qa_ca: get("NOEVIA_QA_STORAGE_CA")
                .filter(|p| !p.is_empty())
                .and_then(|p| std::fs::read(p).ok()),
            sizing,
            model_manager_scan: crate::model_manager_scan::Loader::from_lookup(&get)?,
            maint,
            calibration,
            autotune,
            rust_export,
            project_store,
            code_egress: crate::code_egress::Settings::from_lookup(&get)?,
            code: crate::code_routes::Settings::from_lookup(&get),
            browser: crate::browser_routes::Settings::from_lookup(&get),
            kiwix: crate::kiwix_tools::Settings::from_lookup(&get),
            model_writes: crate::model_writes_routes::Settings::from_lookup(&get),
            embedding_admin: crate::embedding_admin_routes::Settings::from_lookup(&get),
            model_pull_hub: crate::model_pull_routes::Hub::default(),
            model_manager: crate::model_manager_routes::Settings::from_lookup(&get),
            settings_routes: get(SETTINGS_ROUTES).as_deref() == Some("1"),
            framing_settings: get(crate::framing_settings_routes::SWITCH).as_deref() == Some("1"),
            reasoning_defaults: server_reasoning_settings::read::Defaults::from_lookup(&get),
            secrets_rotate: get("NOEVIA_RUST_SECRETS_ROTATE").as_deref() == Some("1"),
            start_id,
            rust_chatgpt_status,
            #[cfg(feature = "rust-chatgpt-status")]
            chatgpt_oauth: Some(crate::chatgpt_oauth_routes::Settings::from_lookup(
                &get, None,
            )),
            diary: server_diary::DiaryConfig::from_lookup(&get)?,
            chat_edge: crate::chat_edge::Settings::from_lookup(&get)?,
            google: crate::gdrive::Settings::from_lookup(&get),
            offsite: get("UI_DATA_DIR").filter(|d| !d.is_empty()).map(|d| {
                crate::offsite_settings::Settings::from_lookup(&get, std::path::PathBuf::from(d))
            }),
            usage_clock: server_usage::summary::Clock::system(&get),
            retired,
        })
    }
}

/// Track R12's switch for the settings routes Node still answers (see `Config::settings_routes`).
pub const SETTINGS_ROUTES: &str = "NOEVIA_RUST_SETTINGS_ROUTES";

/// sbstndalton/noevia#2641: `node` gives this front's leases on Node's gate Node's own lose-at-margin
/// lifecycle and the settle driver (`model_maint::gate::Coverage`, read by `Maint::from_lookup`);
/// unset or anything else keeps today's coverage rules exactly.
pub const LEASE_COVERAGE: &str = "NOEVIA_RUST_LEASE_COVERAGE";

/// The deployment switches retired by sbstndalton/noevia#1071: the routes they moved are always
/// the front's. A leftover value only earns a warning.
pub const RETIRED_SWITCHES: &[&str] = &[
    "NOEVIA_RUST_PROJECT_WRITES",
    "NOEVIA_RUST_PROJECT_WRITES_CONFIRMED",
    "NOEVIA_RUST_AUTH",
    "NOEVIA_RUST_CHATGPT_STATUS",
    "NOEVIA_RUST_STORAGE_READS",
    "NOEVIA_RUST_STORAGE_BROWSE",
    "NOEVIA_RUST_EXPORT",
    "NOEVIA_RUST_USAGE",
    "NOEVIA_RUST_STATS",
    "NOEVIA_RUST_ROUTING_DEFAULT",
    "NOEVIA_RUST_SAMPLING_SETTINGS",
    "NOEVIA_RUST_REASONING_SETTINGS",
    "NOEVIA_RUST_ROUTING_MODE",
    "NOEVIA_RUST_PROJECTS",
];

/// The cargo features the permanent front routes need, and whether this build has each. The
/// web supervisor checks the same names in `--features` before starting either process.
pub const FRONT_ROUTE_FEATURES: &[(&str, bool)] = &[
    ("rust-project-writes", cfg!(feature = "rust-project-writes")),
    ("rust-chatgpt-status", cfg!(feature = "rust-chatgpt-status")),
    ("rust-storage-reads", cfg!(feature = "rust-storage-reads")),
    ("rust-storage-browse", cfg!(feature = "rust-storage-browse")),
    ("rust-export", cfg!(feature = "rust-export")),
    ("rust-free-chats", cfg!(feature = "rust-free-chats")),
    // The M4 project chat list (#1071): Node no longer answers it either.
    ("rust-project-chats", cfg!(feature = "rust-project-chats")),
    (
        "rust-routing-default",
        cfg!(feature = "rust-routing-default"),
    ),
    ("rust-stats", cfg!(feature = "rust-stats")),
    (
        "rust-reasoning-settings",
        cfg!(feature = "rust-reasoning-settings"),
    ),
    ("rust-routing-mode", cfg!(feature = "rust-routing-mode")),
];

fn retired_flags(get: &impl Fn(&str) -> Option<String>) -> Vec<&'static str> {
    RETIRED_SWITCHES
        .iter()
        .copied()
        .filter(|k| get(k).is_some())
        .collect()
}

fn is_loopback_or_any(host: &str) -> bool {
    match host.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback() || ip.is_unspecified(),
        Err(_) => host == "localhost",
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn cfg(pairs: &[(&str, &str)]) -> Result<Config, String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_lookup(|k| m.get(k).cloned())
    }

    const DATA: (&str, &str) = ("UI_DATA_DIR", "/data");

    #[test]
    fn node_defaults_and_names() {
        let c = cfg(&[("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9021"), DATA]).unwrap();
        assert_eq!(
            (c.host.as_str(), c.port, c.trust_proxy),
            ("0.0.0.0", 8021, false)
        );
        let c = cfg(&[
            ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9021/"),
            ("UI_HOST", "127.0.0.1"),
            ("UI_PORT", "18021"),
            ("TRUST_PROXY", "true"),
            DATA,
        ])
        .unwrap();
        assert_eq!(
            (c.host.as_str(), c.port, c.trust_proxy),
            ("127.0.0.1", 18021, true)
        );
        // Only the exact string "true" turns it on, as in Node.
        let c = cfg(&[
            ("NOEVIA_LEGACY_UPSTREAM", "http://[::1]:9021"),
            ("TRUST_PROXY", "TRUE"),
            DATA,
        ])
        .unwrap();
        assert!(!c.trust_proxy);
        assert_eq!(c.upstream.authority(), "[::1]:9021");
    }

    /// council p31-1: NOEVIA_RUST_CHAT_SAVES is strict. Unset, empty or 0 is off; 1 is on (the usage
    /// half only with core's NOEVIA_RUST_USAGE_WRITES=1 beside it); anything else refuses the start.
    #[test]
    fn chat_saves_is_off_by_default_and_a_bad_value_refuses_the_start() {
        let up = ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9021");
        let c = cfg(&[up, DATA]).unwrap();
        assert!(!c.chat_saves.titles() && !c.chat_saves.usage());
        let c = cfg(&[up, DATA, ("NOEVIA_RUST_USAGE_WRITES", "1")]).unwrap();
        assert!(!c.chat_saves.titles() && !c.chat_saves.usage());
        for off in ["", "0"] {
            let c = cfg(&[up, DATA, ("NOEVIA_RUST_CHAT_SAVES", off)]).unwrap();
            assert!(!c.chat_saves.titles(), "{off:?}");
        }
        let c = cfg(&[up, DATA, ("NOEVIA_RUST_CHAT_SAVES", "1")]).unwrap();
        assert!(c.chat_saves.titles() && !c.chat_saves.usage());
        let c = cfg(&[
            up,
            DATA,
            ("NOEVIA_RUST_CHAT_SAVES", "1"),
            ("NOEVIA_RUST_USAGE_WRITES", "1"),
        ])
        .unwrap();
        assert!(c.chat_saves.titles() && c.chat_saves.usage());
        for bad in ["true", "on", "2"] {
            let err = cfg(&[up, DATA, ("NOEVIA_RUST_CHAT_SAVES", bad)]).unwrap_err();
            assert!(
                err.contains("NOEVIA_RUST_CHAT_SAVES must be"),
                "{bad:?}: {err}"
            );
        }
    }

    /// sbstndalton/noevia#1071: Rust always owns sign-in and the account. NOEVIA_RUST_AUTH is
    /// retired: whatever it says (or when it is unset) the ownership is the same, and a leftover
    /// value is only reported.
    #[test]
    fn rust_auth_is_unconditional_and_its_old_switch_is_retired() {
        for v in [None, Some("1"), Some("0"), Some(""), Some("true")] {
            let mut pairs = vec![("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9021"), DATA];
            if let Some(v) = v {
                pairs.push(("NOEVIA_RUST_AUTH", v));
            }
            let c = cfg(&pairs).unwrap();
            assert_eq!(c.rust_auth, server_store::RustAuth::owned(), "{v:?}");
            assert!(c.auth.is_ok());
            assert_eq!(
                c.retired.contains(&"NOEVIA_RUST_AUTH"),
                v.is_some(),
                "{v:?}"
            );
            assert!(crate::FEATURES.contains(&"rust-auth"));
        }
    }

    #[test]
    fn rust_auth_refuses_to_start_without_a_data_dir_or_valid_auth() {
        let up = ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9021");
        for pairs in [
            vec![up],
            vec![up, ("UI_DATA_DIR", "")],
            vec![up, ("NOEVIA_RUST_AUTH", "1")],
        ] {
            let err = cfg(&pairs).unwrap_err();
            assert!(err.contains("UI_DATA_DIR is required"), "{err}");
        }
        let err = cfg(&[up, DATA, ("NOEVIA_FEATURE_NATIVE_CLIENT_AUTH", "maybe")]).unwrap_err();
        assert!(err.contains("invalid native auth environment"), "{err}");
    }

    /// sbstndalton/noevia#1071: Rust always owns the M4 project routes, the export and the
    /// project files. NOEVIA_RUST_PROJECTS is retired: whatever it says (or when it is unset) the
    /// ownership is the same, the front starts, and a leftover value is only reported.
    #[test]
    fn rust_projects_is_unconditional_and_its_old_switch_is_retired() {
        let up = ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9021");
        for v in [None, Some("1"), Some("0"), Some(""), Some("true")] {
            let mut pairs = vec![up, DATA];
            if let Some(v) = v {
                pairs.push(("NOEVIA_RUST_PROJECTS", v));
            }
            let c = cfg(&pairs).unwrap();
            assert_eq!(
                c.rust_projects,
                server_store::RustProjects::owned(),
                "{v:?}"
            );
            assert!(c.rust_export, "{v:?}");
            assert_eq!(c.switches(), crate::routes::Switches::default(), "{v:?}");
            assert_eq!(
                c.retired.contains(&"NOEVIA_RUST_PROJECTS"),
                v.is_some(),
                "{v:?}"
            );
            assert!(crate::FEATURES.contains(&"rust-projects"));
        }
    }

    #[test]
    fn refuses_bad_upstreams() {
        for bad in [
            "http://10.0.0.5:9021",
            "https://127.0.0.1:9021",
            "http://localhost:9021",
            "http://127.0.0.1",
            "http://127.0.0.1:0",
            "127.0.0.1:9021",
        ] {
            assert!(
                cfg(&[("NOEVIA_LEGACY_UPSTREAM", bad), DATA]).is_err(),
                "{bad}"
            );
        }
        assert!(cfg(&[DATA]).is_err());
        assert!(cfg(&[("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:8021"), DATA]).is_err());
        assert!(cfg(&[
            ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9021"),
            ("UI_PORT", "x"),
            DATA
        ])
        .is_err());
    }
}

/// sbstndalton/noevia#1071: the front read routes and the export have no switch of their own.
/// They are always the front's, and everything they need is a startup requirement.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod front_routes_tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> Result<Config, String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_lookup(|k| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()))
    }

    const UP: (&str, &str) = ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9");
    const DATA: (&str, &str) = ("UI_DATA_DIR", "/data");

    fn all_compiled() -> bool {
        FRONT_ROUTE_FEATURES.iter().all(|(_, on)| *on)
    }

    fn owned(c: &Config) -> [bool; 10] {
        [
            c.rust_usage,
            c.rust_storage_reads,
            c.rust_storage_browse,
            c.rust_sampling_settings.is_some(),
            c.rust_reasoning_settings.is_some(),
            c.rust_routing_mode.is_some(),
            c.rust_routing_default,
            c.rust_stats.is_some(),
            c.rust_export,
            c.rust_chatgpt_status.is_some(),
        ]
    }

    /// `NOEVIA_RUST_MODEL_DECIDER` is off unless it says 1, and a value it cannot read refuses startup; it changes
    /// no other switch.
    #[test]
    fn model_decider_is_off_by_default_and_a_bad_value_refuses_startup() {
        use crate::model_decider::Switch;
        let off = lookup(&[UP, DATA]).unwrap();
        assert_eq!(off.model_decider, Switch::Off);
        for (v, want) in [
            ("", Switch::Off),
            ("0", Switch::Off),
            ("1", Switch::Observe),
        ] {
            let c = lookup(&[UP, DATA, ("NOEVIA_RUST_MODEL_DECIDER", v)]).unwrap();
            assert_eq!(c.model_decider, want, "{v:?}");
            assert_eq!(c.chat_executor, off.chat_executor, "{v:?}");
            assert_eq!(c.chat_prepare, off.chat_prepare, "{v:?}");
            assert_eq!(c.switches(), off.switches(), "{v:?}");
        }
        for v in ["true", "on", "shadow"] {
            let err = lookup(&[UP, DATA, ("NOEVIA_RUST_MODEL_DECIDER", v)]).unwrap_err();
            assert!(err.contains("NOEVIA_RUST_MODEL_DECIDER"), "{v:?}: {err}");
        }
    }

    /// Council p21-1: `NOEVIA_RUST_CHAT_ROUTED_LOCAL` is off unless it says 1, and a value it cannot read refuses
    /// startup; it changes no other switch.
    #[test]
    fn routed_local_is_off_by_default_and_a_bad_value_refuses_startup() {
        use crate::chat_native::RoutedLocal;
        let off = lookup(&[UP, DATA]).unwrap();
        assert_eq!(off.chat_routed_local, RoutedLocal::Off);
        for (v, want) in [
            ("", RoutedLocal::Off),
            ("0", RoutedLocal::Off),
            ("1", RoutedLocal::On),
        ] {
            let c = lookup(&[UP, DATA, ("NOEVIA_RUST_CHAT_ROUTED_LOCAL", v)]).unwrap();
            assert_eq!(c.chat_routed_local, want, "{v:?}");
            assert_eq!(c.chat_executor, off.chat_executor, "{v:?}");
            assert_eq!(c.switches(), off.switches(), "{v:?}");
        }
        for v in ["true", "on", "native"] {
            let err = lookup(&[UP, DATA, ("NOEVIA_RUST_CHAT_ROUTED_LOCAL", v)]).unwrap_err();
            assert!(
                err.contains("NOEVIA_RUST_CHAT_ROUTED_LOCAL"),
                "{v:?}: {err}"
            );
        }
    }

    #[test]
    fn the_default_build_lists_every_front_route_feature() {
        for (name, compiled) in FRONT_ROUTE_FEATURES {
            assert_eq!(crate::FEATURES.contains(name), *compiled, "{name}");
        }
        // rust-auth, rust-usage and rust-sampling-settings are in every build.
        assert!(crate::FEATURES.contains(&"rust-auth"));
        assert!(crate::FEATURES.contains(&"rust-usage"));
        assert!(crate::FEATURES.contains(&"rust-sampling-settings"));
    }

    #[test]
    fn the_front_owns_every_read_route_without_any_switch() {
        let enabled = lookup(&[UP, DATA]);
        if !all_compiled() {
            let err = enabled.unwrap_err();
            for (name, compiled) in FRONT_ROUTE_FEATURES {
                assert_eq!(
                    err.contains(&format!("needs compiled {name}")),
                    !compiled,
                    "{err}"
                );
            }
            return;
        }
        let c = enabled.unwrap();
        assert_eq!(owned(&c), [true; 10]);
        assert!(c.retired.is_empty());
        assert_eq!(
            c.rust_stats.as_ref().unwrap().kind(),
            server_stats::Kind::None
        );
    }

    #[test]
    fn a_leftover_retired_switch_never_changes_ownership() {
        if !all_compiled() {
            return;
        }
        for value in ["0", "1", "", "true"] {
            let mut on = vec![UP, DATA];
            for name in RETIRED_SWITCHES {
                on.push((name, value));
            }
            let c = lookup(&on).unwrap();
            assert_eq!(owned(&c), [true; 10], "{value:?}");
            assert_eq!(c.retired, RETIRED_SWITCHES.to_vec());
        }
    }

    #[test]
    fn the_front_refuses_to_start_without_a_data_dir_or_valid_auth() {
        if !all_compiled() {
            return;
        }
        for pairs in [vec![UP], vec![UP, ("UI_DATA_DIR", "")]] {
            let err = lookup(&pairs).unwrap_err();
            assert!(err.contains("UI_DATA_DIR is required"), "{err}");
        }
        let err = lookup(&[UP, DATA, ("NOEVIA_FEATURE_NATIVE_CLIENT_AUTH", "maybe")]).unwrap_err();
        assert!(err.contains("invalid native auth environment"), "{err}");
    }

    #[test]
    fn stats_engine_problems_refuse_startup() {
        let bad: [(Vec<(&str, &str)>, &str); 5] = [
            (
                vec![("MODEL_MANAGER_KIND", "ollama")],
                "unsupported MODEL_MANAGER_KIND",
            ),
            (
                vec![
                    ("MODEL_MANAGER_KIND", "llamacpp"),
                    ("MODEL_MANAGER_BASE_URL", "http://u:p@r:1"),
                ],
                "Invalid llama.cpp router URL",
            ),
            (
                vec![
                    ("MODEL_MANAGER_KIND", "llamacpp"),
                    ("MODEL_MANAGER_BASE_URL", "https://r:1"),
                ],
                "plain http",
            ),
            (
                vec![("LEMONADE_BASE_URL", "http://lemonade:8000")],
                "Lemonade",
            ),
            (
                vec![
                    ("MODEL_MANAGER_KIND", "Lemonade"),
                    ("MODEL_MANAGER_BASE_URL", "http://l:1"),
                ],
                "Lemonade",
            ),
        ];
        for (pairs, words) in bad {
            let mut on = vec![UP, DATA];
            on.extend(pairs);
            let err = lookup(&on).unwrap_err();
            assert!(err.contains(words), "{err}");
            assert!(err.contains("/api/stats"), "{err}");
        }
        if all_compiled() {
            let c = lookup(&[
                UP,
                DATA,
                ("MODEL_MANAGER_KIND", "llamacpp"),
                ("MODEL_MANAGER_BASE_URL", "http://router:8080/v1"),
            ])
            .unwrap();
            assert_eq!(
                c.rust_stats.as_ref().unwrap().kind(),
                server_stats::Kind::LlamaCpp
            );
        }
    }

    #[test]
    fn product_flags_are_validated_at_startup() {
        for (key, words) in [
            (
                "NOEVIA_FEATURE_CHATGPT_OAUTH",
                "NOEVIA_FEATURE_CHATGPT_OAUTH",
            ),
            ("NOEVIA_FEATURE_ROUTING_MODES", ""),
        ] {
            if all_compiled() {
                let err = lookup(&[UP, DATA, (key, "maybe")]).unwrap_err();
                assert!(err.contains(words), "{key}: {err}");
            }
        }
        if all_compiled() {
            let c = lookup(&[UP, DATA, ("NOEVIA_FEATURE_CHATGPT_OAUTH", " Off ")]).unwrap();
            assert_eq!(
                c.rust_chatgpt_status.as_ref().unwrap().feature_env,
                Some(false)
            );
            // The previous key never reaches Debug output.
            let c =
                lookup(&[UP, DATA, ("SECRETS_KEY_PREVIOUS", "synthetic-previous-key")]).unwrap();
            assert!(!format!("{c:?}").contains("synthetic-previous-key"));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod export_tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> Result<Config, String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_lookup(|k| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()))
    }

    const UP: (&str, &str) = ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9");
    const DATA: (&str, &str) = ("UI_DATA_DIR", "/data");
    const STORE_PORT: (&str, &str) = ("NOEVIA_PROJECT_STORE_PORT", "19021");
    const STORE_TOKEN: (&str, &str) = (
        "NOEVIA_PROJECT_STORE_TOKEN",
        "synthetic-store-token-0123456789abcdef",
    );
    const START: (&str, &str) = ("NOEVIA_START_ID", "0123456789abcdef0123456789abcdef");

    #[test]
    fn the_start_id_is_required_beside_node_and_checked_whenever_set() {
        // Beside Node (the store is configured): refused without one.
        let err = lookup(&[UP, DATA, STORE_PORT, STORE_TOKEN]).unwrap_err();
        assert!(err.contains("NOEVIA_START_ID is required"), "{err}");
        for bad in [
            "short",
            "0123456789ABCDEF0123456789ABCDEF",
            "0123456789abcdef0123456789abcdef0",
            " 0123456789abcdef0123456789abcdef",
            "../../0123456789abcdef0123456789ab",
        ] {
            for pairs in [
                vec![UP, DATA, STORE_PORT, STORE_TOKEN, ("NOEVIA_START_ID", bad)],
                vec![UP, DATA, ("NOEVIA_START_ID", bad)],
            ] {
                let err = lookup(&pairs).unwrap_err();
                assert!(err.contains("32 lowercase hex"), "{bad}: {err}");
            }
        }
        if FRONT_ROUTE_FEATURES.iter().all(|(_, on)| *on) {
            let c = lookup(&[UP, DATA, STORE_PORT, STORE_TOKEN, START]).unwrap();
            assert_eq!(c.start_id.as_deref(), Some(START.1));
            // Without the store (a front run alone, as the replay tools do) it may be absent.
            assert_eq!(lookup(&[UP, DATA]).unwrap().start_id, None);
        }
    }

    #[test]
    fn project_store_runs_with_a_port_and_never_reads_the_retired_switch() {
        // No port: no store, whatever the retired switch says.
        for v in [None, Some("1"), Some("0")] {
            let mut pairs = vec![UP, DATA, STORE_TOKEN];
            if let Some(v) = v {
                pairs.push(("NOEVIA_RUST_PROJECT_STORE", v));
            }
            assert!(lookup(&pairs).unwrap().project_store.is_none(), "{v:?}");
        }
        for extra in [None, Some(("NOEVIA_RUST_PROJECT_STORE", "0"))] {
            let mut pairs = vec![UP, DATA, STORE_PORT, STORE_TOKEN, START];
            pairs.extend(extra);
            let c = lookup(&pairs).unwrap();
            assert_eq!(c.project_store.as_ref().unwrap().port, 19021);
            assert!(
                !format!("{:?}", c.project_store).contains("synthetic-store-token"),
                "the secret is never printed"
            );
        }
        // #1071: the retired projects switch is not needed (nor read) for the store.
        for v in ["0", "", "true"] {
            let c = lookup(&[
                UP,
                DATA,
                STORE_PORT,
                STORE_TOKEN,
                START,
                ("NOEVIA_RUST_PROJECTS", v),
            ])
            .unwrap();
            assert_eq!(c.project_store.as_ref().unwrap().port, 19021, "{v:?}");
        }
        for (missing, pairs) in [
            ("UI_DATA_DIR", vec![UP, STORE_PORT, STORE_TOKEN]),
            (
                "NOEVIA_PROJECT_STORE_PORT",
                vec![UP, DATA, STORE_TOKEN, ("NOEVIA_PROJECT_STORE_PORT", "0")],
            ),
            ("NOEVIA_PROJECT_STORE_TOKEN", vec![UP, DATA, STORE_PORT]),
            (
                "NOEVIA_PROJECT_STORE_TOKEN",
                vec![
                    UP,
                    DATA,
                    STORE_PORT,
                    ("NOEVIA_PROJECT_STORE_TOKEN", "short"),
                ],
            ),
        ] {
            let err = lookup(&pairs).unwrap_err();
            assert!(err.contains(missing), "{missing}: {err}");
        }
    }

    #[test]
    fn context_ownership_ignores_retired_values() {
        for value in ["", "0", "1", "true", " 1", "1 ", "hostile"] {
            let result = lookup(&[
                UP,
                DATA,
                ("NOEVIA_RUST_PROJECT_WRITES", value),
                ("NOEVIA_RUST_PROJECT_WRITES_CONFIRMED", value),
            ]);
            if !FRONT_ROUTE_FEATURES.iter().all(|(_, on)| *on) {
                let error = result.unwrap_err();
                assert!(error.contains("compiled"), "{error}");
                continue;
            }
            let c = result.unwrap();
            assert!(!c.switches().on("NOEVIA_RUST_PROJECT_WRITES"));
            assert!(c.retired.contains(&"NOEVIA_RUST_PROJECT_WRITES"));
            assert!(c.retired.contains(&"NOEVIA_RUST_PROJECT_WRITES_CONFIRMED"));
            for method in ["GET", "POST"] {
                assert_eq!(
                    crate::routes::dispatch_under(method, "/api/chats/c1/context", c.switches()),
                    Some(crate::routes::Native::Projects)
                );
            }
        }
    }
}
