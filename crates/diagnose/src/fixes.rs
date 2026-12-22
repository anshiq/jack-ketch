use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use jk_proto::api::{Issue, ServiceHint};
use url::Url;

use crate::analyze::{
    ACTOR_AGENT, ACTOR_AGENT_APPROVAL, ACTOR_USER, Analysis, CAT_CODE_ERROR, CAT_MIGRATION, CAT_MISSING_DEP, CAT_MISSING_FILE,
    CAT_MISSING_TOOL, CAT_PERMISSION, CAT_SERVICE_DOWN, CAT_TOOLCHAIN, Hit, env_value, evidence, fix, limit_list, upper_key,
};
use crate::text::{base_name, clean, percent_decode, rel_or_self, truncate, within};

const MAX_READ: u64 = 2 << 20;
const EXAMPLE_NAMES: [&str; 7] =
    [".env.example", ".env.sample", ".env.template", ".env.dist", "example.env", ".env.defaults", "env.example"];

pub(crate) struct ProjectFiles {
    workdir: String,
    project_dir: String,
    cache: RefCell<HashMap<String, Option<PathBuf>>>,
}

pub(crate) struct ExampleEntry {
    pub(crate) value: String,
    pub(crate) hint: String,
}

pub(crate) struct ExampleFile {
    pub(crate) name: String,
    pub(crate) order: Vec<String>,
    pub(crate) entries: HashMap<String, ExampleEntry>,
}

impl ProjectFiles {
    pub(crate) fn new(workdir: &str, project_dir: &str) -> Self {
        let project_dir = if project_dir.is_empty() { workdir } else { project_dir };
        Self { workdir: workdir.to_owned(), project_dir: project_dir.to_owned(), cache: RefCell::new(HashMap::new()) }
    }

    fn dirs(&self) -> Vec<PathBuf> {
        if self.workdir.is_empty() {
            return Vec::new();
        }
        let root = clean(Path::new(&self.project_dir));
        let mut dir = clean(Path::new(&self.workdir));
        let mut out = Vec::new();
        loop {
            out.push(dir.clone());
            if dir == root || !dir.starts_with(&root) {
                break;
            }
            match dir.parent() {
                Some(parent) if parent != dir => dir = parent.to_path_buf(),
                _ => break,
            }
        }
        out
    }

    pub(crate) fn find(&self, name: &str) -> Option<PathBuf> {
        if let Some(found) = self.cache.borrow().get(name) {
            return found.clone();
        }
        let found = self.dirs().into_iter().map(|dir| dir.join(name)).find(|candidate| candidate.exists());
        self.cache.borrow_mut().insert(name.to_owned(), found.clone());
        found
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.find(name).is_some()
    }

    pub(crate) fn rel(&self, name: &str) -> String {
        let absolute = self.find(name).unwrap_or_else(|| Path::new(&self.workdir).join(name));
        within(Path::new(&self.project_dir), &absolute).unwrap_or_else(|| absolute.display().to_string())
    }

    fn dir_of(&self, name: &str) -> String {
        self.find(name).and_then(|found| found.parent().map(|parent| parent.display().to_string())).unwrap_or_else(|| self.workdir.clone())
    }

    fn read(&self, name: &str) -> String {
        let Some(found) = self.find(name) else { return String::new() };
        if std::fs::metadata(&found).map_or(true, |meta| meta.len() > MAX_READ) {
            return String::new();
        }
        std::fs::read_to_string(found).unwrap_or_default()
    }

    fn node_pm(&self) -> &'static str {
        if self.has("pnpm-lock.yaml") {
            "pnpm"
        } else if self.has("yarn.lock") {
            "yarn"
        } else if self.has("bun.lockb") || self.has("bun.lock") {
            "bun"
        } else {
            "npm"
        }
    }

    pub(crate) fn env_examples(&self) -> Vec<ExampleFile> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for dir in self.dirs() {
            for name in EXAMPLE_NAMES {
                let path = dir.join(name);
                if !seen.insert(path.clone()) {
                    continue;
                }
                let Some(mut example) = parse_example(&path) else { continue };
                example.name = within(Path::new(&self.project_dir), &path).unwrap_or_else(|| path.display().to_string());
                out.push(example);
            }
        }
        out
    }
}

fn parse_example(path: &Path) -> Option<ExampleFile> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut example = ExampleFile { name: String::new(), order: Vec::new(), entries: HashMap::new() };
    let mut comment: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            comment.clear();
            continue;
        }
        if line.starts_with('#') {
            let text = line.trim_start_matches('#').trim();
            if !text.is_empty() && !text.contains('=') {
                comment.push(text.to_owned());
            }
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        if !upper_key().is_match(key) && !key.contains('_') {
            continue;
        }
        let mut value = value.trim();
        let mut inline = "";
        if let Some(index) = value.find(" #") {
            inline = value[index + 2..].trim();
            value = value[..index].trim();
        }
        let value = value.trim_matches(|c| c == '"' || c == '\'');
        let mut hint = comment.join(" ");
        if !inline.is_empty() {
            hint = format!("{hint} {inline}").trim().to_owned();
        }
        if !example.entries.contains_key(key) {
            example.order.push(key.to_owned());
        }
        example.entries.insert(key.to_owned(), ExampleEntry { value: value.to_owned(), hint: truncate(&hint, 200) });
        comment.clear();
    }
    (!example.order.is_empty()).then_some(example)
}

type EnvBuilder = fn(Option<&Url>) -> Vec<String>;

struct Service {
    name: &'static str,
    image: &'static str,
    env: Option<EnvBuilder>,
    extra: &'static str,
}

fn url_parts(url: Option<&Url>, user: &str, pass: &str, db: &str) -> (String, String, String) {
    let (mut user, mut pass, mut db) = (user.to_owned(), pass.to_owned(), db.to_owned());
    if let Some(url) = url {
        if !url.username().is_empty() {
            user = percent_decode(url.username());
        }
        if let Some(password) = url.password().filter(|p| !p.is_empty()) {
            pass = percent_decode(password);
        }
        let path = percent_decode(url.path());
        let path = path.trim_matches('/');
        if !path.is_empty() {
            db = path.to_owned();
        }
    }
    (user, pass, db)
}

fn postgres_env(url: Option<&Url>) -> Vec<String> {
    let (user, pass, db) = url_parts(url, "postgres", "postgres", "");
    let mut out = vec![format!("POSTGRES_USER={user}"), format!("POSTGRES_PASSWORD={pass}")];
    if !db.is_empty() {
        out.push(format!("POSTGRES_DB={db}"));
    }
    out
}

fn mysql_env(url: Option<&Url>) -> Vec<String> {
    let (user, pass, db) = url_parts(url, "root", "root", "");
    let mut out = vec![format!("MYSQL_ROOT_PASSWORD={pass}")];
    if user != "root" {
        out.push(format!("MYSQL_USER={user}"));
        out.push(format!("MYSQL_PASSWORD={pass}"));
    }
    if !db.is_empty() {
        out.push(format!("MYSQL_DATABASE={db}"));
    }
    out
}

fn service_for(port: u16) -> Option<Service> {
    let plain = |name, image| Service { name, image, env: None, extra: "" };
    let extra = |name, image, extra| Service { name, image, env: None, extra };
    Some(match port {
        5432 => Service { name: "postgres", image: "postgres:16", env: Some(postgres_env), extra: "" },
        3306 => Service { name: "mysql", image: "mysql:8", env: Some(mysql_env), extra: "" },
        6379 => plain("redis", "redis:7"),
        27017 => plain("mongodb", "mongo:7"),
        5672 => extra("rabbitmq", "rabbitmq:3-management", "-p 15672:15672"),
        9200 => extra(
            "elasticsearch",
            "docker.elastic.co/elasticsearch/elasticsearch:8.13.4",
            "-e discovery.type=single-node -e xpack.security.enabled=false",
        ),
        9092 => plain("kafka", "apache/kafka:3.7.0"),
        11211 => plain("memcached", "memcached:1.6"),
        4566 => plain("localstack", "localstack/localstack"),
        1025 => extra("mailpit", "axllent/mailpit", "-p 8025:8025"),
        9000 => extra("minio", "minio/minio", "-p 9001:9001 server /data --console-address :9001"),
        7700 => plain("meilisearch", "getmeili/meilisearch:v1.8"),
        6333 => plain("qdrant", "qdrant/qdrant"),
        8123 => plain("clickhouse", "clickhouse/clickhouse-server"),
        1433 => extra("mssql", "mcr.microsoft.com/mssql/server:2022-latest", "-e ACCEPT_EULA=Y -e MSSQL_SA_PASSWORD=Passw0rd!dev"),
        4222 => plain("nats", "nats:2"),
        2181 => plain("zookeeper", "zookeeper:3.9"),
        26257 => extra("cockroachdb", "cockroachdb/cockroach", "start-single-node --insecure"),
        _ => return None,
    })
}

fn scheme_port(scheme: &str) -> Option<u16> {
    Some(match scheme {
        "postgres" | "postgresql" => 5432,
        "mysql" | "mariadb" => 3306,
        "redis" | "rediss" => 6379,
        "mongodb" | "mongodb+srv" => 27017,
        "amqp" | "amqps" => 5672,
        "nats" => 4222,
        _ => return None,
    })
}

const NAME_KEYWORDS: [(&str, u16); 12] = [
    ("postgres", 5432),
    ("psycopg", 5432),
    ("pg", 5432),
    ("mysql", 3306),
    ("mariadb", 3306),
    ("redis", 6379),
    ("mongo", 27017),
    ("rabbit", 5672),
    ("amqp", 5672),
    ("elastic", 9200),
    ("kafka", 9092),
    ("memcache", 11211),
];

fn is_local_host(host: &str) -> bool {
    matches!(
        host.trim_matches(|c| c == '[' || c == ']').to_lowercase().as_str(),
        "" | "localhost" | "127.0.0.1" | "::1" | "0.0.0.0" | "host.docker.internal" | "::"
    )
}

fn url_port(url: &Url) -> Option<u16> {
    url.port().or_else(|| scheme_port(&url.scheme().to_lowercase()))
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

fn sanitize(text: &str) -> String {
    let mapped: String = text
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    mapped.trim_matches('-').to_owned()
}

fn shell_quote(text: &str) -> String {
    if text.is_empty() {
        return "''".into();
    }
    if text.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c)) {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn where_in(base: &str, dir: &str) -> String {
    match rel_or_self(base, dir).as_str() {
        "." | "" => "the project root".into(),
        other => other.to_owned(),
    }
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|item| item == value) {
        list.push(value.to_owned());
    }
}

fn node_root(module: &str) -> String {
    if module.starts_with('@') {
        let parts: Vec<&str> = module.splitn(3, '/').collect();
        return if parts.len() >= 2 { format!("{}/{}", parts[0], parts[1]) } else { module.to_owned() };
    }
    module.split('/').next().unwrap_or(module).to_owned()
}

const NODE_BUILTINS: [&str; 22] = [
    "fs",
    "path",
    "http",
    "https",
    "os",
    "crypto",
    "util",
    "url",
    "stream",
    "events",
    "child_process",
    "net",
    "zlib",
    "buffer",
    "assert",
    "tls",
    "dns",
    "readline",
    "worker_threads",
    "querystring",
    "module",
    "process",
];

fn py_package(module: &str) -> &str {
    match module {
        "yaml" => "pyyaml",
        "cv2" => "opencv-python",
        "PIL" => "pillow",
        "sklearn" => "scikit-learn",
        "dotenv" => "python-dotenv",
        "bs4" => "beautifulsoup4",
        "jwt" => "pyjwt",
        "psycopg2" => "psycopg2-binary",
        "MySQLdb" => "mysqlclient",
        "attr" => "attrs",
        "dateutil" => "python-dateutil",
        "magic" => "python-magic",
        "Crypto" => "pycryptodome",
        "jose" => "python-jose",
        "multipart" => "python-multipart",
        "google" => "protobuf",
        "docx" => "python-docx",
        "dns" => "dnspython",
        "serial" => "pyserial",
        "OpenSSL" => "pyopenssl",
        "zmq" => "pyzmq",
        "git" => "gitpython",
        "fitz" => "pymupdf",
        "slugify" => "python-slugify",
        other => other,
    }
}

const NODE_BINS: [&str; 31] = [
    "vite",
    "next",
    "tsc",
    "tsx",
    "ts-node",
    "nodemon",
    "jest",
    "vitest",
    "webpack",
    "react-scripts",
    "nuxt",
    "astro",
    "svelte-kit",
    "eslint",
    "prisma",
    "nest",
    "remix",
    "turbo",
    "concurrently",
    "rollup",
    "esbuild",
    "playwright",
    "mocha",
    "parcel",
    "expo",
    "ng",
    "vue-cli-service",
    "gatsby",
    "tailwindcss",
    "drizzle-kit",
    "knex",
];

fn toolchain(binary: &str) -> Option<&'static str> {
    Some(match binary {
        "node" | "npm" | "npx" => "Node.js",
        "pnpm" => "pnpm",
        "yarn" => "Yarn",
        "bun" => "Bun",
        "deno" => "Deno",
        "python" | "python3" | "pip" | "pip3" => "Python",
        "uv" => "uv",
        "poetry" => "Poetry",
        "go" => "Go",
        "java" => "a JDK",
        "mvn" => "Maven",
        "gradle" => "Gradle",
        "cargo" => "Rust",
        "ruby" => "Ruby",
        "bundle" => "Bundler",
        "php" => "PHP",
        "composer" => "Composer",
        "dotnet" => ".NET SDK",
        "docker" => "Docker",
        "make" => "make",
        _ => return None,
    })
}

fn node_add(pm: &str, packages: &str) -> String {
    if pm == "npm" { format!("npm install {packages}") } else { format!("{pm} add {packages}") }
}

fn uses_venv(command: &str, args: &[String]) -> bool {
    let all = format!("{command} {}", args.join(" "));
    let base = base_name(command);
    all.contains(".venv") || all.contains("venv/") || base.starts_with("uv") || base.starts_with("poetry") || base.starts_with("pipenv")
}

impl Analysis<'_> {
    fn env_url_for(&self, port: u16) -> Option<(Url, String)> {
        self.input.env.iter().find_map(|kv| {
            let (key, value) = kv.split_once('=')?;
            if !value.contains("://") {
                return None;
            }
            let url = Url::parse(value).ok()?;
            let standard = scheme_port(&url.scheme().to_lowercase())?;
            let actual = url.port().unwrap_or(standard);
            (port == 0 || actual == port || standard == port).then(|| (url, key.to_owned()))
        })
    }

    pub(crate) fn service_issue(&self, hits: &[Hit]) -> (Issue, ServiceHint) {
        let (mut host, mut port) = (String::new(), 0u16);
        let mut not_found = String::new();
        for hit in hits {
            if hit.line.contains("getaddrinfo") && hit.groups.first().is_some_and(|g| !g.is_empty()) {
                not_found = hit.groups[0].clone();
                continue;
            }
            if hit.groups.len() >= 2
                && !hit.groups[1].is_empty()
                && let Ok(p) = hit.groups[1].parse()
            {
                host = hit.groups[0].clone();
                port = p;
                break;
            }
            if hit.groups.len() == 1 && !hit.groups[0].is_empty() && host.is_empty() && hit.line.to_lowercase().contains("mysql") {
                host = hit.groups[0].clone();
                port = 3306;
            }
        }
        let found = self.env_url_for(port);
        if port == 0
            && let Some((url, _)) = &found
        {
            port = url_port(url).unwrap_or(0);
            host = url.host_str().unwrap_or_default().to_owned();
        }
        if port == 0 {
            let lower = evidence(hits).join(" ").to_lowercase();
            if let Some((_, p)) = NAME_KEYWORDS.iter().find(|(keyword, _)| lower.contains(keyword)) {
                port = *p;
            }
        }
        let (url, env_key) = match found {
            Some((url, key)) => (Some(url), key),
            None => (None, String::new()),
        };
        let service = service_for(port);
        let name = match (&service, port) {
            (Some(service), _) => service.name.to_owned(),
            (None, 0) => "the service".to_owned(),
            (None, port) => format!("the service on port {port}"),
        };
        let mut hint = ServiceHint { name: name.clone(), host: host.clone(), port: u32::from(port), ..ServiceHint::default() };
        let mut issue = Issue { category: CAT_SERVICE_DOWN.into(), evidence: evidence(hits), ..Issue::default() };
        let source_step = (!env_key.is_empty()).then(|| format!("The connection comes from {env_key}."));
        if !not_found.is_empty() && host.is_empty() {
            hint.host = not_found.clone();
            issue.actor = ACTOR_AGENT_APPROVAL.into();
            issue.summary = format!("The host {not_found:?} cannot be resolved.");
            issue.steps = vec![
                format!(
                    "{not_found:?} looks like a docker-compose service name or an internal hostname. Outside compose, local services listen on localhost."
                ),
                "Point the connection setting at localhost (ask the user before changing their env files), or start the dependency.".into(),
            ];
            issue.steps.extend(source_step);
            return (issue, hint);
        }
        if !is_local_host(&host) {
            issue.actor = ACTOR_USER.into();
            issue.summary = format!("Cannot reach {name} at {host}:{port} (a remote host).");
            issue.steps = vec![
                "The dependency runs on another machine. Ask the user whether it should be reachable (VPN, firewall, credentials, right environment).".into(),
                "If local development should use a local instance, the user can switch the host to localhost in the env file.".into(),
            ];
            issue.steps.extend(source_step);
            return (issue, hint);
        }
        issue.actor = ACTOR_AGENT_APPROVAL.into();
        issue.summary = if port > 0 {
            format!("{} is not running on localhost:{port}.", capitalize(&name))
        } else {
            "A dependency the app connects to is not running.".into()
        };
        hint.project_app = self
            .input
            .service_apps
            .get(&port.to_string())
            .filter(|app| !app.is_empty())
            .or_else(|| service.as_ref().and_then(|service| self.input.service_apps.get(service.name)))
            .cloned()
            .unwrap_or_default();
        let mut steps = Vec::new();
        if !hint.project_app.is_empty() {
            let app = &hint.project_app;
            steps.push(format!("This project declares app {app:?} for it: start it with start_process(app={app:?}, timeout_ms=60000), then restart_process this one."));
            issue.fixes.push(fix(
                "start_app",
                &format!("Start the project's own {name} app"),
                &format!("start_process(app={app:?})"),
                "",
                false,
            ));
            issue.actor = ACTOR_AGENT.into();
        }
        if let Some(service) = &service {
            hint.image = service.image.into();
            let project = base_name(&self.input.project_dir);
            let project = if matches!(project.as_str(), "." | "/" | "") { "dev".to_owned() } else { project };
            let container = format!("{}-{}", sanitize(&project), service.name);
            let env_args: Vec<String> =
                service.env.map(|env| env(url.as_ref())).unwrap_or_default().iter().map(|e| format!("-e {}", shell_quote(e))).collect();
            let mut run = format!("docker run -d --name {container} -p {port}:{port}");
            if !env_args.is_empty() {
                run.push(' ');
                run.push_str(&env_args.join(" "));
            }
            let trailing = service.extra.contains("server ") || service.extra.contains("start-single-node");
            if !service.extra.is_empty() && !trailing {
                run.push(' ');
                run.push_str(service.extra);
            }
            run.push(' ');
            run.push_str(service.image);
            if trailing {
                run.push(' ');
                run.push_str(service.extra);
            }
            hint.run_hint = run.clone();
            steps.push(format!(
                "Check for an existing {} container to reuse first: docker ps -a --filter publish={port} (docker start <name> if it is stopped).",
                service.name
            ));
            steps.push(format!("Otherwise, with the user's permission, start one: {run}"));
            steps.push("Wait until it accepts connections, then restart_process this app.".into());
            issue.fixes.push(fix("command", "Look for a reusable container", &format!("docker ps -a --filter publish={port}"), "", false));
            issue.fixes.push(fix("container", &format!("Start {} in Docker", service.name), &run, "", true));
        } else {
            steps.push("Start the dependency (ask the user how they normally run it), then restart_process this app.".into());
        }
        if !env_key.is_empty() {
            steps.push(format!("The connection settings come from {env_key}; container credentials above match it."));
        }
        issue.steps = steps;
        (issue, hint)
    }

    pub(crate) fn migration_issue(&self, hits: &[Hit]) -> Issue {
        let mut issue = Issue {
            category: CAT_MIGRATION.into(),
            actor: ACTOR_AGENT_APPROVAL.into(),
            evidence: evidence(hits),
            summary: "The database schema is behind the code: tables are missing or migrations are pending.".into(),
            ..Issue::default()
        };
        let parent = |dir: String| Path::new(&dir).parent().map_or(dir.clone(), |p| p.display().to_string());
        let files = &self.files;
        let found = if files.has("manage.py") {
            Some(("python manage.py migrate", files.dir_of("manage.py")))
        } else if files.has("prisma/schema.prisma") {
            Some(("npx prisma migrate dev", parent(files.dir_of("prisma/schema.prisma"))))
        } else if files.has("alembic.ini") {
            Some(("alembic upgrade head", files.dir_of("alembic.ini")))
        } else if files.has("bin/rails") {
            Some(("bin/rails db:migrate", parent(files.dir_of("bin/rails"))))
        } else if files.has("knexfile.js") || files.has("knexfile.ts") {
            Some(("npx knex migrate:latest", files.workdir.clone()))
        } else if files.has("drizzle.config.ts") || files.has("drizzle.config.js") {
            Some(("npx drizzle-kit migrate", files.workdir.clone()))
        } else if files.has(".sequelizerc") {
            Some(("npx sequelize-cli db:migrate", files.workdir.clone()))
        } else {
            None
        };
        match found {
            Some((command, dir)) => {
                let workdir = rel_or_self(&self.input.project_dir, &dir);
                let program = command.split_whitespace().next().unwrap_or(command);
                issue.steps = vec![
                    "Ask the user before migrating: it changes the database (confirm it is a local/dev database).".into(),
                    format!(
                        "Run it as an app-tied one-shot: start_process(command={program:?}, args=[...], workdir={workdir:?}, timeout_ms=120000) and check wait.exit_code."
                    ),
                    "Then restart_process this app.".into(),
                ];
                issue.fixes = vec![fix("migration", "Apply pending migrations", command, &workdir, true)];
            }
            None => {
                issue.steps = vec!["Find how this project applies migrations (README, package scripts, Makefile), ask the user, run it, then restart_process.".into()];
            }
        }
        issue
    }

    pub(crate) fn dep_issue(&self, hits: &[Hit]) -> Option<Issue> {
        let mut issue =
            Issue { category: CAT_MISSING_DEP.into(), actor: ACTOR_AGENT_APPROVAL.into(), evidence: evidence(hits), ..Issue::default() };
        let (mut node_mods, mut py_mods, mut go_pkgs) = (Vec::new(), Vec::new(), Vec::new());
        let mut kinds: HashSet<&str> = HashSet::new();
        let mut local_import = String::new();
        for hit in hits {
            let group = hit.first_group();
            let line = &hit.line;
            if line.contains("No module named") {
                if !group.is_empty() {
                    push_unique(&mut py_mods, group.split('.').next().unwrap_or(group));
                }
            } else if line.contains("Cannot find module")
                || line.contains("Can't resolve")
                || line.contains("Cannot find package '")
                || line.contains("Failed to resolve import")
            {
                if group.is_empty() {
                    continue;
                }
                if group.starts_with('.') || group.starts_with('/') || group.starts_with('~') {
                    local_import = group.to_owned();
                    continue;
                }
                let root = node_root(group.strip_prefix("node:").unwrap_or(group));
                if NODE_BUILTINS.contains(&root.as_str()) || group.starts_with("node:") {
                    continue;
                }
                push_unique(&mut node_mods, &root);
            } else if line.contains("go.sum")
                || line.contains("no required module provides")
                || line.contains("cannot find package \"")
                || line.contains("updates to go.mod needed")
            {
                if !group.is_empty() {
                    push_unique(&mut go_pkgs, group);
                }
                kinds.insert("go");
            } else if line.contains("gem") || line.contains("Bundler") {
                kinds.insert("ruby");
            } else if line.contains("Could not resolve dependencies") || line.contains("Could not find artifact") {
                kinds.insert("maven");
            } else if line.contains("Could not resolve all") {
                kinds.insert("gradle");
            } else if line.contains("vendor/autoload.php") {
                kinds.insert("composer");
            } else if line.contains("npm install") || line.contains("yarn install") || line.contains("pnpm install") {
                kinds.insert("node");
            }
        }
        if node_mods.is_empty() && py_mods.is_empty() && kinds.is_empty() {
            if local_import.is_empty() {
                return None;
            }
            return Some(Issue {
                category: CAT_CODE_ERROR.into(),
                actor: ACTOR_AGENT.into(),
                evidence: evidence(hits),
                summary: format!("A local import cannot be resolved: {local_import}."),
                steps: vec![
                    "Check the import path and file name (case-sensitive), or whether the file needs to be generated or built first."
                        .into(),
                    "Fix it, then restart_process.".into(),
                ],
                fixes: Vec::new(),
            });
        }
        let project = &self.input.project_dir;
        let mut steps = Vec::new();
        if !node_mods.is_empty() || kinds.contains("node") {
            let pm = self.files.node_pm();
            let dir = self.files.dir_of("package.json");
            let manifest = self.files.read("package.json");
            let command = if self.files.has("node_modules") {
                let not_listed: Vec<String> = node_mods.iter().filter(|m| !manifest.contains(&format!("\"{m}\""))).cloned().collect();
                if not_listed.is_empty() {
                    issue.summary = format!("Installed node_modules is out of date: {} missing.", limit_list(&node_mods, 6).join(", "));
                    format!("{pm} install")
                } else {
                    issue.summary = format!("Package(s) used by the code are not dependencies yet: {}.", not_listed.join(", "));
                    node_add(pm, &not_listed.join(" "))
                }
            } else {
                issue.summary = "Node dependencies are not installed (node_modules is missing).".into();
                format!("{pm} install")
            };
            steps.push(format!("Ask the user, then run in {}: {command}", where_in(project, &dir)));
            issue.fixes.push(fix("install", "Install Node dependencies", &command, &rel_or_self(project, &dir), true));
        } else if !py_mods.is_empty() {
            let packages: Vec<String> = py_mods.iter().map(|m| py_package(m).to_owned()).collect();
            let manifests =
                format!("{}{}{}", self.files.read("requirements.txt"), self.files.read("pyproject.toml"), self.files.read("Pipfile"))
                    .to_lowercase();
            let listed = packages.iter().all(|p| manifests.contains(&p.to_lowercase()));
            let joined = packages.join(" ");
            let (command, dir) = if self.files.has("uv.lock") {
                (if listed { "uv sync".to_owned() } else { format!("uv add {joined}") }, self.files.dir_of("uv.lock"))
            } else if self.files.has("poetry.lock") {
                (if listed { "poetry install".to_owned() } else { format!("poetry add {joined}") }, self.files.dir_of("poetry.lock"))
            } else if self.files.has("Pipfile") {
                (if listed { "pipenv install".to_owned() } else { format!("pipenv install {joined}") }, self.files.dir_of("Pipfile"))
            } else if self.files.has("requirements.txt") && listed {
                ("pip install -r requirements.txt".to_owned(), self.files.dir_of("requirements.txt"))
            } else {
                (format!("pip install {joined}"), self.files.workdir.clone())
            };
            issue.summary = if listed {
                format!("Python package(s) are declared but not installed in the interpreter this process uses: {}.", py_mods.join(", "))
            } else {
                format!("Python module(s) are not installed or declared: {}.", py_mods.join(", "))
            };
            steps.push(format!("Ask the user, then run in {}: {command}", where_in(project, &dir)));
            if let Some(venv) = self.files.find(".venv")
                && !uses_venv(&self.input.command, &self.input.args)
            {
                let venv = venv.display().to_string();
                let python = Path::new(&venv).join("bin").join("python").display().to_string();
                steps.push(format!(
                    "The project has {} but this process runs {} from PATH. Start it with {} (or uv run / poetry run) so it sees the installed packages.",
                    rel_or_self(project, &venv),
                    self.input.command,
                    rel_or_self(project, &python)
                ));
            }
            issue.fixes.push(fix("install", "Install Python dependencies", &command, &rel_or_self(project, &dir), true));
        } else if kinds.contains("go") {
            issue.summary = if go_pkgs.is_empty() {
                "Go module requirements are incomplete (go.mod/go.sum).".into()
            } else {
                format!("Go module(s) are missing from go.mod/go.sum: {}.", limit_list(&go_pkgs, 4).join(", "))
            };
            let dir = self.files.dir_of("go.mod");
            steps.push(format!("Ask the user (it edits go.mod/go.sum), then run in {}: go mod tidy", where_in(project, &dir)));
            issue.fixes.push(fix("install", "Sync Go modules", "go mod tidy", &rel_or_self(project, &dir), true));
        } else if kinds.contains("ruby") {
            issue.summary = "Ruby gems are not installed.".into();
            steps.push("Ask the user, then run: bundle install".into());
            issue.fixes.push(fix("install", "Install gems", "bundle install", "", true));
        } else if kinds.contains("maven") {
            let command = if self.files.has("mvnw") { "./mvnw -U dependency:resolve" } else { "mvn -U dependency:resolve" };
            issue.summary = "Maven could not resolve dependencies.".into();
            steps.push(format!("Ask the user, then run: {command} (check network/proxy and ~/.m2/settings.xml if it keeps failing)"));
            issue.fixes.push(fix("install", "Resolve Maven dependencies", command, "", true));
        } else if kinds.contains("gradle") {
            let command =
                if self.files.has("gradlew") { "./gradlew build --refresh-dependencies" } else { "gradle build --refresh-dependencies" };
            issue.summary = "Gradle could not resolve dependencies.".into();
            steps.push(format!("Ask the user, then run: {command}"));
            issue.fixes.push(fix("install", "Refresh Gradle dependencies", command, "", true));
        } else if kinds.contains("composer") {
            issue.summary = "PHP dependencies are not installed (vendor/ is missing).".into();
            steps.push("Ask the user, then run: composer install".into());
            issue.fixes.push(fix("install", "Install Composer dependencies", "composer install", "", true));
        }
        steps.push(
            "Run installs with your own shell, not start_process. Then restart_process this app and wait_for_log(ready=true).".into(),
        );
        issue.steps = steps;
        Some(issue)
    }

    pub(crate) fn tool_issue(&self, hits: &[Hit]) -> Issue {
        let tool = hits.iter().map(Hit::first_group).find(|group| !group.is_empty()).unwrap_or_default().to_owned();
        let base = base_name(&tool);
        let mut issue = Issue { category: CAT_MISSING_TOOL.into(), evidence: evidence(hits), ..Issue::default() };
        let manifest = self.files.read("package.json");
        let project = &self.input.project_dir;
        if NODE_BINS.contains(&base.as_str()) || (!manifest.is_empty() && manifest.contains(&format!("\"{base}\""))) {
            let pm = self.files.node_pm();
            let dir = self.files.dir_of("package.json");
            issue.category = CAT_MISSING_DEP.into();
            issue.actor = ACTOR_AGENT_APPROVAL.into();
            issue.summary = format!("{base:?} comes from node_modules/.bin, which is not installed.");
            issue.steps =
                vec![format!("Ask the user, then run in {}: {pm} install", where_in(project, &dir)), "Then restart_process.".into()];
            issue.fixes = vec![fix("install", "Install Node dependencies", &format!("{pm} install"), &rel_or_self(project, &dir), true)];
            return issue;
        }
        if tool.starts_with("./") || tool.starts_with('/') {
            issue.actor = ACTOR_AGENT.into();
            issue.summary = format!("The executable {tool} does not exist at that path.");
            issue.steps = vec![
                format!("Check the command path relative to the workdir ({}).", self.input.workdir),
                "If it is a wrapper script (mvnw, gradlew) make sure it exists and is executable (chmod +x, ask the user first).".into(),
            ];
            return issue;
        }
        let path = env_value(&self.input.env, "PATH");
        issue.actor = ACTOR_AGENT_APPROVAL.into();
        let what = toolchain(&base).map_or_else(|| base.clone(), str::to_owned);
        issue.summary = format!("{base:?} is not on the PATH this process runs with.");
        let mut steps = vec![
            format!(
                "If {what} is installed, it is missing from the login-shell PATH jack-ketch captures (version managers like nvm/pyenv/asdf/mise must be initialised in the login shell). Compare: get_process_env(process_id) PATH vs `which {base}` in your shell."
            ),
            format!("If it is not installed, ask the user to install {what} (or approve installing it), then restart_process."),
        ];
        if self.files.has(".nvmrc") && toolchain(&base) == Some("Node.js") {
            steps.push("This project pins Node in .nvmrc: nvm install && nvm alias default $(cat .nvmrc).".into());
        }
        if self.files.has(".tool-versions") {
            steps.push("This project pins tools in .tool-versions: asdf install (or mise install).".into());
        }
        if self.files.has("mise.toml") || self.files.has(".mise.toml") {
            steps.push("This project pins tools with mise: mise install.".into());
        }
        if !path.is_empty() {
            steps.push(format!("PATH for this process: {}", truncate(&path, 300)));
        }
        issue.steps = steps;
        issue
    }

    pub(crate) fn toolchain_issue(&self, hits: &[Hit]) -> Issue {
        let mut issue =
            Issue { category: CAT_TOOLCHAIN.into(), actor: ACTOR_AGENT_APPROVAL.into(), evidence: evidence(hits), ..Issue::default() };
        let hit = &hits[0];
        let g = &hit.groups;
        issue.summary = if hit.line.contains("The engine") && g.len() >= 3 {
            format!("{} {} is required but {} is in use.", g[0], g[1], g[2])
        } else if hit.line.contains("go.mod requires go") && g.len() >= 2 {
            format!("go.mod requires Go {} but Go {} is in use.", g[0], g[1])
        } else if hit.line.contains("requires a different Python") && g.len() >= 2 {
            format!("Python {} is in use but the project requires {}.", g[0], g[1])
        } else if hit.line.contains("UnsupportedClassVersionError") {
            "The Java runtime is older than the version the code was compiled for.".into()
        } else {
            "The installed language runtime version does not match what the project requires.".into()
        };
        let mut steps = vec!["Ask the user before installing or switching toolchains.".to_owned()];
        if self.files.has(".nvmrc") {
            steps.push("Node version is pinned in .nvmrc: nvm install && nvm alias default $(cat .nvmrc)".into());
            issue.fixes.push(fix(
                "toolchain",
                "Install the pinned Node version",
                "nvm install && nvm alias default $(cat .nvmrc)",
                "",
                true,
            ));
        } else if self.files.has(".tool-versions") {
            steps.push("Versions are pinned in .tool-versions: asdf install (or mise install)".into());
            issue.fixes.push(fix("toolchain", "Install pinned tool versions", "asdf install", "", true));
        } else if self.files.has(".python-version") {
            steps.push("Python is pinned in .python-version: pyenv install -s (or uv python install)".into());
            issue.fixes.push(fix("toolchain", "Install the pinned Python", "uv python install", "", true));
        }
        steps.push("jack-ketch processes inherit the login-shell environment, so make the right version the login-shell default (or put its absolute path in the app command), then restart_process.".into());
        issue.steps = steps;
        issue
    }

    pub(crate) fn permission_issue(&self, hits: &[Hit]) -> Issue {
        let mut issue = Issue { category: CAT_PERMISSION.into(), evidence: evidence(hits), ..Issue::default() };
        for hit in hits {
            let group = hit.first_group();
            if hit.line.contains("listen EACCES")
                && let Ok(port) = group.parse::<u16>()
                && port < 1024
            {
                issue.actor = ACTOR_AGENT.into();
                issue.summary = format!("Port {port} is privileged (<1024) and needs root.");
                issue.steps = vec!["Run on a port >= 1024 instead, e.g. start with env PORT=3000.".into()];
                issue.fixes = vec![fix("env", "Use an unprivileged port", "PORT=3000", "", false)];
                return issue;
            }
            if !group.is_empty() && !hit.line.contains("listen") {
                let inside = group.starts_with(self.input.project_dir.as_str()) || !Path::new(group).is_absolute();
                issue.summary = format!("Permission denied on {group}.");
                if inside {
                    issue.actor = ACTOR_AGENT_APPROVAL.into();
                    issue.steps = vec![
                        "The file is inside the project: check its owner and mode (ls -l). Files created by a root/docker run are a common cause.".into(),
                        "Ask the user before changing ownership or permissions, then restart_process.".into(),
                    ];
                } else {
                    issue.actor = ACTOR_USER.into();
                    issue.steps =
                        vec!["The path is outside the project; the user must grant access or point the app at a writable location.".into()];
                }
                return issue;
            }
        }
        issue.actor = ACTOR_USER.into();
        issue.summary = "The process was denied permission for an operation.".into();
        issue.steps =
            vec!["Read the evidence to see which path or resource was denied, then decide with the user how to grant access.".into()];
        issue
    }

    pub(crate) fn file_issue(&self, hits: &[Hit]) -> Issue {
        let path = hits[0].first_group().to_owned();
        let mut issue = Issue { category: CAT_MISSING_FILE.into(), evidence: evidence(hits), ..Issue::default() };
        let base = base_name(&path);
        let extension = Path::new(&path).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default();
        let project = &self.input.project_dir;
        if base.starts_with(".env") {
            issue.actor = ACTOR_USER.into();
            issue.summary = format!("The env file {path} does not exist.");
            let mut steps = vec!["The user has to create it with real values.".to_owned()];
            if let Some(example) = self.files.env_examples().first() {
                let target = rel_or_self(project, &path);
                steps.push(format!(
                    "Start from the example: cp {} {target} (with the user's OK), then the user fills in the values.",
                    example.name
                ));
                issue.fixes =
                    vec![fix("command", "Create the env file from the example", &format!("cp {} {target}", example.name), "", true)];
            }
            issue.steps = steps;
        } else if [".pem", ".key", ".crt", ".p12", ".jks"].contains(&extension.as_str()) || base.to_lowercase().contains("credential") {
            issue.actor = ACTOR_USER.into();
            issue.summary = format!("A key or certificate file is missing: {path}.");
            issue.steps = vec!["Only the user can provide keys and certificates. Ask them where it should come from; for local dev a self-signed certificate may be acceptable (ask first).".into()];
        } else if path.contains("/dist/")
            || path.contains("/build/")
            || path.starts_with("dist/")
            || path.starts_with("build/")
            || path.contains("/target/")
        {
            issue.actor = ACTOR_AGENT.into();
            issue.summary = format!("A build output is missing: {path}.");
            issue.steps = vec!["Run the project's build first as a one-shot: start_process(command=..., timeout_ms=300000), check exit code 0, then restart_process.".into()];
        } else {
            issue.actor = ACTOR_AGENT.into();
            issue.summary = format!("A file the app needs does not exist: {path}.");
            issue.steps = vec![
                format!(
                    "Check whether the path is right relative to the workdir ({}) or whether a setup step generates it.",
                    self.input.workdir
                ),
                "Fix it, then restart_process.".into(),
            ];
        }
        issue
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_and_names_match_go() {
        assert_eq!(shell_quote("POSTGRES_USER=app"), "POSTGRES_USER=app");
        assert_eq!(shell_quote("P=it's"), r"'P=it'\''s'");
        assert_eq!(sanitize("My Shop!"), "my-shop");
        assert_eq!(node_root("@scope/pkg/sub"), "@scope/pkg");
        assert_eq!(node_root("lodash/fp"), "lodash");
        assert_eq!(capitalize("postgres"), "Postgres");
    }
}
