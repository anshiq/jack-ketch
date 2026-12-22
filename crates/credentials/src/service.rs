use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jk_proto::api::{CredentialCookie, CredentialField, CredentialProfile, CredentialRecipe, UpsertCredentialRequest};
use jk_secrets::{Key, KeyManager, SecretError, SettingStore, cookie_aad, field_aad, is_sealed, open, seal};
use jk_store::{CredentialRow, Store, StoreError};
use regex::Regex;

use crate::jwt::jwt_expiry;
use crate::scrub::{Scrubber, Secret};

pub const KIND_BEARER: &str = "bearer";
pub const KIND_BASIC: &str = "basic";
pub const KIND_HEADER: &str = "header";
pub const KIND_COOKIE: &str = "cookie";
pub const KIND_QUERY: &str = "query";
pub const KIND_VARIABLE: &str = "variable";

pub const STATUS_OK: &str = "ok";
pub const STATUS_EXPIRING: &str = "expiring";
pub const STATUS_EXPIRED: &str = "expired";
pub const STATUS_EMPTY: &str = "empty";
pub const STATUS_UNREADABLE: &str = "unreadable";

const EXPIRY_SKEW_SECONDS: i64 = 30;

static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.\-]{0,63}$").expect("valid pattern"));
static SECRETISH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(key|token|secret|passw|pwd|auth|session|credential|signature|jwt|bearer|cookie)").expect("valid pattern")
});
static HEADER_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9!#$%&'*+.^_`|~-]+$").expect("valid pattern"));

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CredentialError {
    #[error("credential profile not found {0:?}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Store(String),
    #[error("{0}")]
    Key(String),
}

impl From<StoreError> for CredentialError {
    fn from(err: StoreError) -> Self {
        Self::Store(err.to_string())
    }
}

impl From<SecretError> for CredentialError {
    fn from(err: SecretError) -> Self {
        Self::Key(err.to_string())
    }
}

pub type Result<T, E = CredentialError> = std::result::Result<T, E>;

fn invalid(message: impl Into<String>) -> CredentialError {
    CredentialError::Invalid(message.into())
}

pub trait KeySource: Send + Sync {
    fn key(&self) -> Result<Key, SecretError>;
}

impl<S: SettingStore> KeySource for KeyManager<S> {
    fn key(&self) -> Result<Key, SecretError> {
        KeyManager::key(self)
    }
}

impl KeySource for Key {
    fn key(&self) -> Result<Key, SecretError> {
        Ok(self.clone())
    }
}

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Loaded {
    pub row: CredentialRow,
    pub fields: Vec<CredentialField>,
    pub jar: Vec<CredentialCookie>,
    pub recipe: Option<CredentialRecipe>,
    pub apps: Vec<String>,
}

#[derive(Clone, Default)]
struct SecretCache {
    generation: u64,
    values: Vec<String>,
    labels: Vec<Secret>,
}

pub struct Service {
    pub(crate) store: Arc<Store>,
    keys: Arc<dyn KeySource>,
    clock: Clock,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    cache: Mutex<HashMap<String, SecretCache>>,
    generation: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn or_default<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.trim().is_empty() { fallback } else { text }
}

pub(crate) fn new_id() -> String {
    let mut bytes = [0u8; 10];
    let _ = getrandom::fill(&mut bytes);
    format!("cred_{}", hex::encode(bytes))
}

pub(crate) fn field_expiry(field: &CredentialField) -> i64 {
    if field.expires_at > 0 {
        return field.expires_at;
    }
    if field.secret && !field.value.is_empty() && [KIND_BEARER, KIND_HEADER, KIND_VARIABLE].contains(&field.kind.as_str()) {
        return jwt_expiry(&field.value).unwrap_or(0);
    }
    0
}

pub fn status_of(loaded: &Loaded, now: i64) -> (&'static str, i64) {
    let mut status = STATUS_OK;
    let mut soonest = 0;
    let (mut secrets, mut filled) = (0, 0);
    for field in &loaded.fields {
        if field.secret {
            secrets += 1;
            if !field.value.is_empty() {
                filled += 1;
            }
        }
        let expiry = field_expiry(field);
        if expiry == 0 || field.value.is_empty() {
            continue;
        }
        if soonest == 0 || expiry < soonest {
            soonest = expiry;
        }
        if expiry <= now {
            status = STATUS_EXPIRED;
        } else if expiry - now <= EXPIRY_SKEW_SECONDS && status != STATUS_EXPIRED {
            status = STATUS_EXPIRING;
        }
    }
    if secrets > 0 && filled == 0 {
        status = STATUS_EMPTY;
    }
    if let Some(recipe) = &loaded.recipe {
        for extract in &recipe.extract {
            if !loaded.fields.iter().any(|f| f.name.eq_ignore_ascii_case(&extract.field) && !f.value.is_empty()) {
                status = STATUS_EMPTY;
            }
        }
    }
    (status, soonest)
}

fn validate_recipe(recipe: Option<&CredentialRecipe>) -> Result<()> {
    let Some(recipe) = recipe else { return Ok(()) };
    if recipe.url.trim().is_empty() {
        return Err(invalid("login recipe needs a url"));
    }
    if !recipe.url.starts_with('/') && !recipe.url.starts_with("http://") && !recipe.url.starts_with("https://") {
        return Err(invalid("login recipe url must be a path (/auth/login) or an absolute http(s) URL"));
    }
    let method = recipe.method.trim().to_uppercase();
    if !["", "POST", "GET", "PUT", "PATCH"].contains(&method.as_str()) {
        return Err(invalid(format!("login recipe method {:?} is not supported", recipe.method)));
    }
    for extract in &recipe.extract {
        if !["json", "header", "cookie", "regex"].contains(&extract.source.as_str()) {
            return Err(invalid(format!("extract source {:?} must be json, header, cookie or regex", extract.source)));
        }
        if extract.path.trim().is_empty() || extract.field.trim().is_empty() {
            return Err(invalid("every extract rule needs a path and a field"));
        }
        if extract.source == "regex"
            && let Err(err) = Regex::new(&extract.path)
        {
            return Err(invalid(format!("extract regex: {err}")));
        }
        if !NAME.is_match(&extract.field) {
            return Err(invalid(format!("extract field {:?} is not a valid name", extract.field)));
        }
    }
    Ok(())
}

fn validate_fields(fields: &[CredentialField]) -> Result<()> {
    let mut seen = HashSet::new();
    for field in fields {
        if !NAME.is_match(&field.name) {
            return Err(invalid(format!("field name {:?} must be 1-64 letters, digits, dot, dash or underscore", field.name)));
        }
        if !seen.insert(field.name.to_lowercase()) {
            return Err(invalid(format!("duplicate field {:?}", field.name)));
        }
        match field.kind.as_str() {
            KIND_BEARER | KIND_BASIC | KIND_VARIABLE => {}
            KIND_HEADER if !HEADER_NAME.is_match(&field.target) => {
                return Err(invalid(format!("field {:?} needs a valid header name as its target", field.name)));
            }
            KIND_HEADER => {}
            KIND_COOKIE | KIND_QUERY if field.target.trim().is_empty() => {
                return Err(invalid(format!("field {:?} needs a {} name as its target", field.name, field.kind)));
            }
            KIND_COOKIE | KIND_QUERY => {}
            other => return Err(invalid(format!("field {:?} has unknown kind {other:?}", field.name))),
        }
        if (field.kind == KIND_BEARER || field.kind == KIND_BASIC) && !field.target.is_empty() && !HEADER_NAME.is_match(&field.target) {
            return Err(invalid(format!("field {:?} target must be a header name", field.name)));
        }
    }
    Ok(())
}

pub(crate) fn loaded_secrets(loaded: &Loaded) -> Vec<Secret> {
    let mut out = Vec::new();
    for field in loaded.fields.iter().filter(|f| f.secret && !f.value.is_empty()) {
        let label = format!("{}.{}", loaded.row.name, field.name);
        out.push(Secret { label: label.clone(), value: field.value.clone() });
        if field.kind == KIND_BASIC {
            out.push(Secret { label: label.clone(), value: STANDARD.encode(&field.value) });
            if let Some((_, password)) = field.value.split_once(':') {
                out.push(Secret { label, value: password.to_owned() });
            }
        }
    }
    for cookie in loaded.jar.iter().filter(|c| !c.value.is_empty()) {
        out.push(Secret { label: format!("{}.cookie.{}", loaded.row.name, cookie.name), value: cookie.value.clone() });
    }
    out
}

impl Service {
    pub fn new(store: Arc<Store>, keys: Arc<dyn KeySource>) -> Arc<Self> {
        Self::with_clock(store, keys, Arc::new(|| jiff::Timestamp::now().as_second()))
    }

    pub fn with_clock(store: Arc<Store>, keys: Arc<dyn KeySource>, clock: Clock) -> Arc<Self> {
        Arc::new(Self {
            store,
            keys,
            clock,
            locks: Mutex::new(HashMap::new()),
            cache: Mutex::new(HashMap::new()),
            generation: AtomicU64::new(0),
        })
    }

    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    pub(crate) fn lock_for(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(lock(&self.locks).entry(id.to_owned()).or_default())
    }

    pub(crate) fn bump(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn decode(&self, row: CredentialRow) -> Result<Loaded> {
        let key = self.keys.key()?;
        let mut fields: Vec<CredentialField> = serde_json::from_str(or_default(&row.fields_json, "[]"))
            .map_err(|err| CredentialError::Store(format!("profile {:?} is corrupt: {err}", row.name)))?;
        for field in &mut fields {
            if is_sealed(&field.value) {
                field.value = open(&key, &field_aad(&row.id, &field.name), &field.value)
                    .map_err(|err| CredentialError::Key(format!("profile {:?} field {:?}: {err}", row.name, field.name)))?;
            }
            field.has_value = !field.value.is_empty();
        }
        let mut jar: Vec<CredentialCookie> = Vec::new();
        if !row.jar_json.trim().is_empty() {
            jar = serde_json::from_str(&row.jar_json)
                .map_err(|err| CredentialError::Store(format!("profile {:?} cookie jar is corrupt: {err}", row.name)))?;
            for cookie in &mut jar {
                if is_sealed(&cookie.value) {
                    cookie.value = open(&key, &cookie_aad(&row.id, &cookie.name), &cookie.value)
                        .map_err(|err| CredentialError::Key(format!("profile {:?} cookie {:?}: {err}", row.name, cookie.name)))?;
                }
            }
        }
        let recipe = if row.recipe_json.trim().is_empty() {
            None
        } else {
            serde_json::from_str::<CredentialRecipe>(&row.recipe_json).ok().filter(|recipe| !recipe.url.is_empty())
        };
        let apps = serde_json::from_str(or_default(&row.apps_json, "[]")).unwrap_or_default();
        Ok(Loaded { row, fields, jar, recipe, apps })
    }

    pub(crate) fn encode(&self, loaded: &mut Loaded) -> Result<()> {
        let key = self.keys.key()?;
        let id = loaded.row.id.clone();
        let fields = loaded
            .fields
            .iter()
            .map(|field| {
                let mut stored = CredentialField { keep: false, has_value: false, ..field.clone() };
                if stored.secret {
                    stored.value = seal(&key, &field_aad(&id, &stored.name), &stored.value)?;
                }
                Ok(stored)
            })
            .collect::<Result<Vec<_>, SecretError>>()?;
        loaded.row.fields_json = serde_json::to_string(&fields).map_err(|err| CredentialError::Store(err.to_string()))?;
        let jar = loaded
            .jar
            .iter()
            .map(|cookie| Ok(CredentialCookie { value: seal(&key, &cookie_aad(&id, &cookie.name), &cookie.value)?, ..cookie.clone() }))
            .collect::<Result<Vec<_>, SecretError>>()?;
        loaded.row.jar_json = if jar.is_empty() {
            String::new()
        } else {
            serde_json::to_string(&jar).map_err(|err| CredentialError::Store(err.to_string()))?
        };
        loaded.row.recipe_json = match &loaded.recipe {
            Some(recipe) => serde_json::to_string(recipe).map_err(|err| CredentialError::Store(err.to_string()))?,
            None => String::new(),
        };
        loaded.row.apps_json = serde_json::to_string(&loaded.apps).map_err(|err| CredentialError::Store(err.to_string()))?;
        Ok(())
    }

    pub fn get(&self, project_id: &str, name: &str) -> Result<Loaded> {
        let row = self.store.credential_by_name(project_id, name)?.ok_or_else(|| CredentialError::NotFound(name.to_owned()))?;
        self.decode(row)
    }

    pub fn get_by_id(&self, project_id: &str, id: &str) -> Result<Loaded> {
        let row = self
            .store
            .credential(id)?
            .filter(|row| row.project_id == project_id)
            .ok_or_else(|| CredentialError::NotFound(id.to_owned()))?;
        self.decode(row)
    }

    pub(crate) fn reload(&self, id: &str) -> Option<Loaded> {
        self.store.credential(id).ok().flatten().and_then(|row| self.decode(row).ok())
    }

    pub(crate) fn persist(&self, loaded: &mut Loaded, refreshed: bool, last_error: &str) {
        if self.encode(loaded).is_err() {
            return;
        }
        if self.store.update_credential_state(&loaded.row.id, &loaded.row.fields_json, &loaded.row.jar_json, last_error, refreshed).is_ok()
        {
            self.bump();
        }
    }

    pub fn view(&self, loaded: &Loaded, reveal: bool) -> CredentialProfile {
        let (status, expires_at) = status_of(loaded, self.now());
        let row = &loaded.row;
        CredentialProfile {
            id: row.id.clone(),
            name: row.name.clone(),
            description: row.description.clone(),
            environment: row.environment.clone(),
            default: row.is_default,
            apps: loaded.apps.clone(),
            fields: loaded
                .fields
                .iter()
                .map(|field| CredentialField {
                    has_value: !field.value.is_empty(),
                    value: if field.secret && !reveal { String::new() } else { field.value.clone() },
                    expires_at: field_expiry(field),
                    ..field.clone()
                })
                .collect(),
            recipe: loaded.recipe.clone(),
            cookies: loaded.jar.iter().map(|cookie| CredentialCookie { value: String::new(), ..cookie.clone() }).collect(),
            capture_cookies: row.capture_jar,
            status: status.into(),
            expires_at,
            created_at: row.created_at,
            updated_at: row.updated_at,
            last_used_at: row.last_used_at.unwrap_or(0),
            last_refresh_at: row.last_refresh_at.unwrap_or(0),
            last_error: row.last_error.clone(),
        }
    }

    pub fn list(&self, project_id: &str) -> Result<Vec<CredentialProfile>> {
        Ok(self
            .store
            .credentials(project_id)?
            .into_iter()
            .map(|row| {
                let fallback = CredentialProfile {
                    id: row.id.clone(),
                    name: row.name.clone(),
                    description: row.description.clone(),
                    environment: row.environment.clone(),
                    default: row.is_default,
                    status: STATUS_UNREADABLE.into(),
                    created_at: row.created_at,
                    updated_at: row.updated_at,
                    ..CredentialProfile::default()
                };
                match self.decode(row) {
                    Ok(loaded) => self.view(&loaded, false),
                    Err(err) => CredentialProfile { last_error: err.to_string(), ..fallback },
                }
            })
            .collect())
    }

    pub async fn upsert(&self, project_id: &str, request: UpsertCredentialRequest) -> Result<CredentialProfile> {
        let name = request.name.trim().to_owned();
        if !NAME.is_match(&name) {
            return Err(invalid("profile name must be 1-64 letters, digits, dot, dash or underscore"));
        }
        validate_fields(&request.fields)?;
        validate_recipe(request.recipe.as_ref())?;
        let existing = if request.id.is_empty() { None } else { Some(self.get_by_id(project_id, &request.id)?) };
        let guard = match &existing {
            Some(loaded) => Some(self.lock_for(&loaded.row.id).lock_owned().await),
            None => None,
        };
        let mut loaded = existing.unwrap_or_else(|| Loaded {
            row: CredentialRow { id: new_id(), project_id: project_id.to_owned(), capture_jar: true, ..CredentialRow::default() },
            ..Loaded::default()
        });
        let old: HashMap<String, CredentialField> = loaded.fields.iter().map(|f| (f.name.clone(), f.clone())).collect();
        let now = self.now();
        let mut changed_cookies = HashSet::new();
        let mut fields = Vec::with_capacity(request.fields.len());
        for mut field in request.fields {
            field.name = field.name.trim().to_owned();
            field.target = field.target.trim().to_owned();
            match old.get(&field.name) {
                Some(previous) if field.value.is_empty() && field.keep => {
                    field.value = previous.value.clone();
                    field.expires_at = previous.expires_at;
                    field.updated_at = previous.updated_at;
                }
                previous => {
                    field.expires_at = 0;
                    field.updated_at = now;
                    if let Some(previous) = previous
                        && previous.value != field.value
                        && previous.kind == KIND_COOKIE
                    {
                        changed_cookies.insert(previous.target.clone());
                    }
                }
            }
            field.keep = false;
            field.has_value = false;
            if [KIND_BEARER, KIND_BASIC, KIND_COOKIE].contains(&field.kind.as_str())
                || SECRETISH.is_match(&field.name)
                || SECRETISH.is_match(&field.target)
            {
                field.secret = true;
            }
            fields.push(field);
        }
        for (name, previous) in &old {
            if previous.kind == KIND_COOKIE && !fields.iter().any(|f| &f.name == name) {
                changed_cookies.insert(previous.target.clone());
            }
        }
        loaded.fields = fields;
        loaded.jar.retain(|cookie| !changed_cookies.contains(&cookie.name));
        loaded.row.name = name;
        loaded.row.description = request.description.trim().to_owned();
        loaded.row.environment = request.environment.trim().to_owned();
        loaded.row.is_default = request.default;
        if let Some(capture) = request.capture_cookies {
            loaded.row.capture_jar = capture;
        }
        loaded.apps = request.apps.iter().map(|app| app.trim().to_owned()).filter(|app| !app.is_empty()).collect();
        loaded.recipe = request.recipe.map(|recipe| CredentialRecipe { method: recipe.method.trim().to_uppercase(), ..recipe });
        loaded.row.last_error = String::new();
        self.encode(&mut loaded)?;
        self.store.put_credential(&mut loaded.row).map_err(|err| match err {
            StoreError::Conflict(message) => CredentialError::Invalid(message),
            other => other.into(),
        })?;
        drop(guard);
        self.bump();
        Ok(self.view(&loaded, false))
    }

    pub fn delete(&self, project_id: &str, id: &str) -> Result<()> {
        let loaded = self.get_by_id(project_id, id)?;
        self.store.delete_credential(&loaded.row.id)?;
        self.bump();
        Ok(())
    }

    pub fn reveal(&self, project_id: &str, id: &str, field: &str) -> Result<String> {
        let loaded = self.get_by_id(project_id, id)?;
        if let Some(name) = field.strip_prefix("cookie:") {
            return loaded
                .jar
                .iter()
                .find(|c| c.name == name)
                .map(|c| c.value.clone())
                .ok_or_else(|| invalid(format!("no cookie {name:?} in the jar")));
        }
        loaded
            .fields
            .iter()
            .find(|f| f.name == field)
            .map(|f| f.value.clone())
            .ok_or_else(|| invalid(format!("profile {:?} has no field {field:?}", loaded.row.name)))
    }

    pub async fn clear_jar(&self, project_id: &str, id: &str) -> Result<()> {
        let mut loaded = self.get_by_id(project_id, id)?;
        let _guard = self.lock_for(&loaded.row.id).lock_owned().await;
        loaded.jar.clear();
        self.encode(&mut loaded)?;
        self.store.update_credential_state(&loaded.row.id, &loaded.row.fields_json, "", &loaded.row.last_error, false)?;
        self.bump();
        Ok(())
    }

    pub fn reset_secrets(&self) -> Result<usize> {
        let mut count = 0;
        for project in self.store.projects()? {
            for row in self.store.credentials(&project.id)? {
                let mut fields: Vec<CredentialField> = serde_json::from_str(or_default(&row.fields_json, "[]")).unwrap_or_default();
                for field in fields.iter_mut().filter(|f| f.secret) {
                    field.value.clear();
                    field.expires_at = 0;
                }
                let json = serde_json::to_string(&fields).map_err(|err| CredentialError::Store(err.to_string()))?;
                self.store.update_credential_state(
                    &row.id,
                    &json,
                    "",
                    "secrets were cleared because the credentials key was reset",
                    false,
                )?;
                count += 1;
            }
        }
        self.bump();
        Ok(count)
    }

    fn secrets(&self, project_id: &str) -> SecretCache {
        let generation = self.generation.load(Ordering::SeqCst);
        if let Some(cached) = lock(&self.cache).get(project_id).filter(|c| c.generation == generation) {
            return cached.clone();
        }
        let Ok(rows) = self.store.credentials(project_id) else { return SecretCache::default() };
        let labels: Vec<Secret> =
            rows.into_iter().filter_map(|row| self.decode(row).ok()).flat_map(|loaded| loaded_secrets(&loaded)).collect();
        let values = Scrubber::new(&labels).literals().to_vec();
        let cache = SecretCache { generation, values, labels };
        lock(&self.cache).insert(project_id.to_owned(), cache.clone());
        cache
    }

    pub fn secret_values(&self, project_id: &str) -> Vec<String> {
        if project_id.is_empty() { Vec::new() } else { self.secrets(project_id).values }
    }

    pub(crate) fn secret_labels(&self, project_id: &str) -> Vec<Secret> {
        if project_id.is_empty() { Vec::new() } else { self.secrets(project_id).labels }
    }

    pub fn project_scrubber(&self, project_id: &str) -> Scrubber {
        Scrubber::new(&self.secret_labels(project_id))
    }

    pub fn has_profiles(&self, project_id: &str) -> bool {
        self.store.credentials(project_id).is_ok_and(|rows| !rows.is_empty())
    }

    pub fn profile_names(&self, project_id: &str) -> Vec<String> {
        self.store.credentials(project_id).map(|rows| rows.into_iter().map(|row| row.name).collect()).unwrap_or_default()
    }

    pub fn by_app(&self, project_id: &str) -> BTreeMap<String, Vec<String>> {
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for profile in self.list(project_id).unwrap_or_default() {
            for app in &profile.apps {
                out.entry(app.clone()).or_default().push(profile.name.clone());
            }
        }
        out
    }
}
