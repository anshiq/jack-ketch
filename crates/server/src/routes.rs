use std::sync::Arc;

use serde_json::Value;

use crate::http::{ApiError, Body, Ctx, error_response};
use crate::realtime::spawn_stream;
use crate::server::Server;
use crate::{assist, config, credentials, integration, logs, process, projects, realtime, system};

macro_rules! unary {
    ($server:expr, $ctx:expr, $body:expr, $handler:path) => {
        $server.unary(&$ctx, $handler(&$server, &$ctx, $body)).await
    };
}

pub async fn dispatch(server: Arc<Server>, ctx: Arc<Ctx>, method: &str, body: Value) -> http::Response<Body> {
    match method {
        "SystemService/GetVersion" => unary!(server, ctx, body, system::version),
        "SystemService/GetUpdateStatus" => unary!(server, ctx, body, system::update_status),
        "SystemService/ListPorts" => unary!(server, ctx, body, system::ports),
        "SystemService/KillPortHolder" => unary!(server, ctx, body, system::kill_port_holder),
        "SystemService/Health" => unary!(server, ctx, body, system::health),
        "SystemService/GetStats" => unary!(server, ctx, body, system::stats),
        "SystemService/GetRuntimeStats" => unary!(server, ctx, body, system::runtime_stats),
        "SystemService/EnableTCP" => unary!(server, ctx, body, system::enable_tcp),
        "SystemService/GetSettings" => unary!(server, ctx, body, system::get_settings),
        "SystemService/UpdateSettings" => unary!(server, ctx, body, system::update_settings),
        "SystemService/ListDirectory" => unary!(server, ctx, body, system::list_directory),
        "SystemService/Shutdown" => unary!(server, ctx, body, system::shutdown),
        "ProjectService/Resolve" => unary!(server, ctx, body, projects::resolve),
        "ProjectService/ListProjects" => unary!(server, ctx, body, projects::list),
        "ProjectService/GetProject" => unary!(server, ctx, body, projects::get),
        "ProjectService/UpdateProject" => unary!(server, ctx, body, projects::update),
        "ProjectService/ListWorkspaces" => unary!(server, ctx, body, projects::workspaces),
        "ProjectService/LinkWorkspace" => unary!(server, ctx, body, projects::link),
        "ProjectService/ForgetProject" => unary!(server, ctx, body, projects::forget),
        "ProjectService/GC" => unary!(server, ctx, body, projects::gc),
        "ProjectService/ListNestedProjects" => unary!(server, ctx, body, projects::nested),
        "ProjectService/MergeNestedProject" => unary!(server, ctx, body, projects::merge_nested),
        "ProcessService/Start" => unary!(server, ctx, body, process::start),
        "ProcessService/Stop" => unary!(server, ctx, body, process::stop),
        "ProcessService/Restart" => unary!(server, ctx, body, process::restart),
        "ProcessService/Signal" => unary!(server, ctx, body, process::signal),
        "ProcessService/SendStdin" => unary!(server, ctx, body, process::send_stdin),
        "ProcessService/Remove" => unary!(server, ctx, body, process::remove),
        "ProcessService/Get" => unary!(server, ctx, body, process::get),
        "ProcessService/List" => unary!(server, ctx, body, process::list),
        "ProcessService/WaitForExit" => unary!(server, ctx, body, process::wait_for_exit),
        "ProcessService/SetRestartPolicy" => unary!(server, ctx, body, process::set_restart_policy),
        "ProcessService/GetEnv" => unary!(server, ctx, body, process::get_env),
        "ProcessService/OpenShell" => unary!(server, ctx, body, process::open_shell),
        "ProcessService/GetResourceUsage" => unary!(server, ctx, body, process::resource_usage),
        "ProcessService/Diagnose" => unary!(server, ctx, body, assist::diagnose),
        "ProcessService/GetErrors" => unary!(server, ctx, body, assist::errors),
        "ProcessService/Probe" => unary!(server, ctx, body, assist::probe),
        "ProcessService/RunChecks" => unary!(server, ctx, body, assist::run_checks),
        "ProcessService/SaveSuggestion" => unary!(server, ctx, body, assist::save_suggestion),
        "ProcessService/Outcome" => unary!(server, ctx, body, assist::outcome),
        "ProcessService/WatchProcesses" => {
            let params = crate::http::normalize_casing(body);
            spawn_stream(server, "processes", params)
        }
        "ProcessService/Attach" => {
            let params = serde_json::json!({"processId": crate::http::normalize_casing(body.clone())["processId"], "backlog": process::backlog(&body)});
            spawn_stream(server, "attach", params)
        }
        "ProcessService/WatchResourceUsage" => {
            let id = crate::http::normalize_casing(body)["processId"].clone();
            spawn_stream(server, "resources", serde_json::json!({"processIds": [id], "intervalMs": 2000}))
        }
        "ConfigService/GetConfig" => unary!(server, ctx, body, config::get),
        "ConfigService/GetSchema" => unary!(server, ctx, body, config::schema),
        "ConfigService/Validate" => unary!(server, ctx, body, config::validate),
        "ConfigService/Plan" => unary!(server, ctx, body, config::plan),
        "ConfigService/Apply" => unary!(server, ctx, body, config::apply),
        "ConfigService/ListRevisions" => unary!(server, ctx, body, config::revisions),
        "ConfigService/GetRevision" => unary!(server, ctx, body, config::revision),
        "ConfigService/Rollback" => unary!(server, ctx, body, config::rollback),
        "ConfigService/ResolveProposal" => unary!(server, ctx, body, config::resolve_proposal),
        "ConfigService/SaveRun" => unary!(server, ctx, body, assist::save_run),
        "ConfigService/GitignoreStatus" => unary!(server, ctx, body, assist::gitignore_status),
        "ConfigService/UpdateGitignore" => unary!(server, ctx, body, assist::update_gitignore),
        "ConfigService/WatchConfig" => config::watch(server, &body),
        "LogService/GetLogs" => unary!(server, ctx, body, logs::get),
        "LogService/SearchLogs" => unary!(server, ctx, body, logs::search),
        "LogService/WaitForLog" => unary!(server, ctx, body, logs::wait),
        "LogService/ClearLogs" => unary!(server, ctx, body, logs::clear),
        "LogService/GetLogStats" => unary!(server, ctx, body, logs::stats),
        "LogService/ErrorRate" => unary!(server, ctx, body, projects::error_rate),
        "LogService/TailLogs" => logs::tail(server, &body),
        "LogService/ExportLogs" => logs::export(server, &body).await,
        "EventService/ListEvents" => unary!(server, ctx, body, projects::list_events),
        "EventService/Subscribe" => unary!(server, ctx, body, projects::subscribe_events),
        "EventService/Drain" => unary!(server, ctx, body, projects::drain_events),
        "EventService/Unsubscribe" => unary!(server, ctx, body, projects::unsubscribe_events),
        "EventService/WatchEvents" => projects::watch_events(server, &body),
        "SessionService/Register" => unary!(server, ctx, body, projects::register),
        "SessionService/Update" => unary!(server, ctx, body, projects::update_session),
        "SessionService/Ping" => unary!(server, ctx, body, projects::ping),
        "SessionService/ListSessions" => unary!(server, ctx, body, projects::list_sessions),
        "SessionService/GetSession" => unary!(server, ctx, body, projects::get_session),
        "SessionService/Close" => unary!(server, ctx, body, projects::close),
        "SessionService/Heartbeat" => projects::heartbeat(server, &body),
        "AuditService/ListAudit" => unary!(server, ctx, body, projects::list_audit),
        "CredentialService/List" => unary!(server, ctx, body, credentials::list),
        "CredentialService/Upsert" => unary!(server, ctx, body, credentials::upsert),
        "CredentialService/Delete" => unary!(server, ctx, body, credentials::delete),
        "CredentialService/Reveal" => unary!(server, ctx, body, credentials::reveal),
        "CredentialService/ClearJar" => unary!(server, ctx, body, credentials::clear_jar),
        "CredentialService/Refresh" => unary!(server, ctx, body, credentials::refresh),
        "CredentialService/ListProxies" => unary!(server, ctx, body, credentials::list_proxies),
        "CredentialService/StartProxy" => unary!(server, ctx, body, credentials::start_proxy),
        "CredentialService/StopProxy" => unary!(server, ctx, body, credentials::stop_proxy),
        "CredentialService/GetKeystore" => unary!(server, ctx, body, credentials::get_keystore),
        "CredentialService/SetKeystore" => unary!(server, ctx, body, credentials::set_keystore),
        "CredentialService/ResetKey" => unary!(server, ctx, body, credentials::reset_key),
        "IntegrationService/ListHarnesses" => unary!(server, ctx, body, integration::list),
        "IntegrationService/PreviewInstall" => unary!(server, ctx, body, integration::preview),
        "IntegrationService/InstallMCP" => unary!(server, ctx, body, integration::install),
        "IntegrationService/RemoveMCP" => unary!(server, ctx, body, integration::remove),
        "IntegrationService/GetSnippet" => unary!(server, ctx, body, integration::snippet),
        "IntegrationService/Verify" => unary!(server, ctx, body, integration::verify),
        "RealtimeService/Connect" => realtime::connect(server, &ctx, body).await,
        "RealtimeService/Subscribe" => unary!(server, ctx, body, realtime::subscribe),
        "RealtimeService/Unsubscribe" => unary!(server, ctx, body, realtime::unsubscribe),
        other => error_response(&ApiError::coded("not_found", format!("not_found: unknown method {other:?}"))),
    }
}
