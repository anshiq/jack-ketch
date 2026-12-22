pub mod activity;
pub mod apps;
pub mod audit;
pub mod common;
pub mod config;
pub mod credentials;
pub mod integrations;
pub mod logs;
pub mod overview;
pub mod ports;
pub mod process;
pub mod process_tabs;
pub mod processes;
pub mod projects;
pub mod sessions;
pub mod settings;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Overview,
    Processes,
    Process(String),
    Logs,
    Apps,
    Activity,
    Sessions,
    Audit,
    Ports,
    Config,
    Projects,
    Settings,
    Credentials,
    Integrations,
}

impl Route {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "overview" => Self::Overview,
            "processes" => Self::Processes,
            "logs" => Self::Logs,
            "apps" => Self::Apps,
            "activity" => Self::Activity,
            "sessions" => Self::Sessions,
            "audit" => Self::Audit,
            "ports" => Self::Ports,
            "config" => Self::Config,
            "projects" => Self::Projects,
            "settings" => Self::Settings,
            "credentials" => Self::Credentials,
            "integrations" => Self::Integrations,
            _ => return None,
        })
    }
}

pub struct Navigate(pub Route);
