use std::sync::{Arc, LazyLock};

use http::{HeaderMap, HeaderName, HeaderValue, header};
use jk_proto::api::{CredentialCookie, CredentialField, CredentialProfile, CredentialRecipe};
use regex::{Captures, Regex};
use url::Url;

use crate::cookies::{SetCookie, expired, parse_cookie_header};
use crate::escape::{json_escape, query_escape};
use crate::scrub::Scrubber;
use crate::service::{
    CredentialError, KIND_BASIC, KIND_BEARER, KIND_COOKIE, KIND_HEADER, KIND_QUERY, Loaded, Result, STATUS_EMPTY, STATUS_EXPIRED,
    STATUS_EXPIRING, Service, loaded_secrets, status_of,
};

static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{cred:([A-Za-z0-9_.\-]+)\}").expect("valid pattern"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Escape {
    None,
    Url,
    Json,
}

pub fn body_escape(body: &str) -> Escape {
    let trimmed = body.trim();
    if trimmed.starts_with('{') || trimmed.starts_with('[') { Escape::Json } else { Escape::None }
}

pub fn expand_refs(text: &str) -> Vec<String> {
    PLACEHOLDER.captures_iter(text).map(|caps| caps[1].to_owned()).collect()
}

pub fn is_loopback(host: &str) -> bool {
    host == "localhost" || host == "127.0.0.1" || host == "::1" || host.ends_with(".localhost")
}

pub fn hostname(url: &Url) -> String {
    url.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']').to_owned()
}

fn clean_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

pub fn join_url(base: &Url, reference: &str) -> Result<Url> {
    if reference.starts_with("http://") || reference.starts_with("https://") {
        return Url::parse(reference).map_err(|err| CredentialError::Invalid(err.to_string()));
    }
    let (path, query) = reference.split_once('?').map_or((reference, None), |(p, q)| (p, Some(q)));
    let mut out = base.clone();
    let mut joined = clean_path(&format!("{}/{path}", base.path()));
    if path.ends_with('/') && !joined.ends_with('/') {
        joined.push('/');
    }
    out.set_path(&joined);
    out.set_query(query);
    Ok(out)
}

#[derive(Clone)]
pub struct Scope {
    service: Arc<Service>,
    project_id: String,
}

impl Service {
    pub fn scope(self: &Arc<Self>, project_id: &str) -> Scope {
        Scope { service: Arc::clone(self), project_id: project_id.to_owned() }
    }
}

impl Scope {
    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    pub fn service(&self) -> &Arc<Service> {
        &self.service
    }

    pub fn list(&self) -> Vec<CredentialProfile> {
        self.service.list(&self.project_id).unwrap_or_default()
    }

    pub fn scrubber(&self) -> Scrubber {
        self.service.project_scrubber(&self.project_id)
    }

    pub fn has_profiles(&self) -> bool {
        self.service.has_profiles(&self.project_id)
    }

    fn active(&self, loaded: Loaded, explicit: bool) -> Active {
        Active { service: Arc::clone(&self.service), project_id: self.project_id.clone(), explicit, loaded }
    }

    pub fn resolve(&self, name: &str, app: &str) -> Result<Option<Active>> {
        let name = name.trim();
        if name.eq_ignore_ascii_case("none") {
            return Ok(None);
        }
        let allowed = |loaded: &Loaded| loaded.apps.is_empty() || loaded.apps.iter().any(|a| a == app);
        if name.is_empty() {
            let Some(row) = self.service.store.default_credential(&self.project_id)? else { return Ok(None) };
            let loaded = self.service.decode(row)?;
            return Ok(allowed(&loaded).then(|| self.active(loaded, false)));
        }
        let loaded = match self.service.get(&self.project_id, name) {
            Ok(loaded) => loaded,
            Err(CredentialError::NotFound(_)) => {
                let names = self.service.profile_names(&self.project_id);
                return Err(CredentialError::Invalid(if names.is_empty() {
                    format!(
                        "credential profile {name:?} does not exist and this project has none; ask the user to add one in the web UI (Credentials page)"
                    )
                } else {
                    format!("credential profile {name:?} does not exist (profiles: {})", names.join(", "))
                }));
            }
            Err(err) => return Err(err),
        };
        if !allowed(&loaded) {
            return Err(CredentialError::Invalid(format!("credential profile {name:?} is restricted to apps {}", loaded.apps.join(", "))));
        }
        Ok(Some(self.active(loaded, true)))
    }

    pub fn resolve_for(&self, name: &str) -> Result<Active> {
        Ok(self.active(self.service.get(&self.project_id, name)?, true))
    }

    pub async fn refresh(&self, name: &str, base: &Url) -> Result<()> {
        let mut active = self.resolve_for(name)?;
        let client = crate::recipe::client();
        active.refresh(base, &client).await.map_err(CredentialError::Invalid)
    }
}

pub struct Active {
    pub(crate) service: Arc<Service>,
    pub(crate) project_id: String,
    explicit: bool,
    pub(crate) loaded: Loaded,
}

fn set_header(headers: &mut HeaderMap, name: &str, value: &str) {
    if let (Ok(name), Ok(value)) = (HeaderName::try_from(name), HeaderValue::try_from(value)) {
        headers.insert(name, value);
    }
}

impl Active {
    pub fn name(&self) -> &str {
        &self.loaded.row.name
    }

    pub fn id(&self) -> &str {
        &self.loaded.row.id
    }

    pub fn explicit(&self) -> bool {
        self.explicit
    }

    pub fn has_recipe(&self) -> bool {
        self.loaded.recipe.is_some()
    }

    pub fn capture_jar(&self) -> bool {
        self.loaded.row.capture_jar
    }

    pub fn recipe(&self) -> Option<&CredentialRecipe> {
        self.loaded.recipe.as_ref()
    }

    pub fn environment(&self) -> &str {
        &self.loaded.row.environment
    }

    pub fn status(&self) -> (&'static str, i64) {
        status_of(&self.loaded, self.service.now())
    }

    pub fn needs_refresh(&self) -> bool {
        self.has_recipe() && matches!(self.status().0, STATUS_EXPIRED | STATUS_EXPIRING | STATUS_EMPTY)
    }

    pub fn scrubber(&self) -> Scrubber {
        let mut secrets = loaded_secrets(&self.loaded);
        secrets.extend(self.service.secret_labels(&self.project_id));
        Scrubber::new(&secrets)
    }

    fn field(&self, name: &str) -> Option<&CredentialField> {
        self.loaded.fields.iter().find(|field| field.name.eq_ignore_ascii_case(name))
    }

    pub fn expand(&self, text: &str, escape: Escape) -> Result<String> {
        if !text.contains("${cred:") {
            return Ok(text.to_owned());
        }
        let mut missing: Vec<String> = Vec::new();
        let out = PLACEHOLDER.replace_all(text, |caps: &Captures<'_>| match self.field(&caps[1]).filter(|f| !f.value.is_empty()) {
            Some(field) => match escape {
                Escape::Url => query_escape(&field.value),
                Escape::Json => json_escape(&field.value),
                Escape::None => field.value.clone(),
            },
            None => {
                if !missing.contains(&caps[1].to_owned()) {
                    missing.push(caps[1].to_owned());
                }
                caps[0].to_owned()
            }
        });
        if !missing.is_empty() {
            return Err(CredentialError::Invalid(format!("credential profile {:?} has no value for {}", self.name(), missing.join(", "))));
        }
        Ok(out.into_owned())
    }

    fn jar_for(&self, url: &Url, now: i64) -> Vec<&CredentialCookie> {
        let host = hostname(url);
        self.loaded
            .jar
            .iter()
            .filter(|cookie| cookie.expires == 0 || cookie.expires > now)
            .filter(|cookie| cookie.host.is_empty() || cookie.host.eq_ignore_ascii_case(&host))
            .filter(|cookie| cookie.path.is_empty() || cookie.path == "/" || url.path().starts_with(cookie.path.trim_end_matches('/')))
            .filter(|cookie| !cookie.secure || url.scheme() == "https" || is_loopback(&host))
            .collect()
    }

    pub fn apply(&self, url: &mut Url, headers: &mut HeaderMap) {
        let now = self.service.now();
        let mut managed: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
        let mut query: Vec<(String, String)> = url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
        let mut query_changed = false;
        for field in self.loaded.fields.iter().filter(|f| !f.value.is_empty()) {
            let target = if field.target.is_empty() { "Authorization" } else { field.target.as_str() };
            match field.kind.as_str() {
                KIND_BEARER => set_header(headers, target, &format!("Bearer {}", field.value)),
                KIND_BASIC => {
                    use base64::Engine;
                    set_header(headers, target, &format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(&field.value)));
                }
                KIND_HEADER => set_header(headers, &field.target, &field.value),
                KIND_COOKIE => {
                    managed.insert(field.target.clone(), field.value.clone());
                }
                KIND_QUERY => {
                    query.retain(|(key, _)| key != &field.target);
                    query.push((field.target.clone(), field.value.clone()));
                    query_changed = true;
                }
                _ => {}
            }
        }
        for cookie in self.jar_for(url, now) {
            managed.insert(cookie.name.clone(), cookie.value.clone());
        }
        if query_changed {
            query.sort_by(|a, b| a.0.cmp(&b.0));
            let encoded = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(&query).finish();
            url.set_query(Some(&encoded));
        }
        if managed.is_empty() {
            return;
        }
        let existing =
            headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(parse_cookie_header).collect::<Vec<_>>();
        let mut kept: Vec<String> =
            existing.into_iter().filter(|(name, _)| !managed.contains_key(name)).map(|(name, value)| format!("{name}={value}")).collect();
        kept.extend(managed.iter().map(|(name, value)| format!("{name}={value}")));
        set_header(headers, "Cookie", &kept.join("; "));
    }

    pub(crate) fn merge_cookies(&mut self, host: &str, cookies: &[SetCookie]) {
        let now = jiff::Timestamp::from_second(self.service.now()).unwrap_or_else(|_| jiff::Timestamp::now());
        for cookie in cookies.iter().filter(|c| !c.name.is_empty()) {
            let index = self.loaded.jar.iter().rposition(|entry| entry.name == cookie.name && entry.host.eq_ignore_ascii_case(host));
            if expired(cookie, now) {
                if let Some(index) = index {
                    self.loaded.jar.remove(index);
                }
                continue;
            }
            let expires = if cookie.max_age > 0 { now.as_second() + cookie.max_age } else { cookie.expires.unwrap_or(0) };
            let entry = CredentialCookie {
                name: cookie.name.clone(),
                value: cookie.value.clone(),
                host: host.to_lowercase(),
                path: cookie.path.clone(),
                expires,
                secure: cookie.secure,
            };
            match index {
                Some(index) => self.loaded.jar[index] = entry,
                None => self.loaded.jar.push(entry),
            }
        }
    }

    pub async fn capture(&mut self, host: &str, cookies: &[SetCookie]) {
        if !self.loaded.row.capture_jar || cookies.is_empty() {
            return;
        }
        let _guard = self.service.lock_for(self.id()).lock_owned().await;
        let Some(fresh) = self.service.reload(self.id()) else { return };
        self.loaded = fresh;
        let before = self.loaded.jar.clone();
        self.merge_cookies(host, cookies);
        if before == self.loaded.jar {
            return;
        }
        let last_error = self.loaded.row.last_error.clone();
        self.service.persist(&mut self.loaded, false, &last_error);
    }

    pub fn touch(&self) {
        let _ = self.service.store.touch_credential(self.id());
    }

    pub fn note_error(&self, message: &str) {
        let _ = self.service.store.set_credential_error(self.id(), message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_like_go() {
        let base = Url::parse("http://127.0.0.1:3000/api").expect("url");
        assert_eq!(join_url(&base, "/auth/login?x=1").expect("join").as_str(), "http://127.0.0.1:3000/api/auth/login?x=1");
        assert_eq!(join_url(&base, "../v2/").expect("join").as_str(), "http://127.0.0.1:3000/v2/");
        assert_eq!(join_url(&base, "https://id.example/token").expect("join").as_str(), "https://id.example/token");
        assert_eq!(expand_refs("a ${cred:token} ${cred:user.id}"), ["token", "user.id"]);
        assert_eq!(body_escape(" {\"a\":1}"), Escape::Json);
    }
}
