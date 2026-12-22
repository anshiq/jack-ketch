use std::time::Duration;

use http::{HeaderMap, Method, header};
use jk_proto::api::{CredentialExtract, CredentialField};
use regex::bytes::Regex;
use serde_json::Value;
use url::Url;

use crate::active::{Active, Escape, body_escape, hostname, join_url};
use crate::cookies::{SetCookie, parse_set_cookie};
use crate::service::KIND_BEARER;

const MAX_RECIPE_BODY: usize = 1 << 20;
const RECIPE_TIMEOUT: Duration = Duration::from_secs(20);

pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap_or_default()
}

pub fn set_cookies(headers: &HeaderMap) -> Vec<SetCookie> {
    headers.get_all(header::SET_COOKIE).iter().filter_map(|value| value.to_str().ok()).filter_map(parse_set_cookie).collect()
}

pub async fn read_limited(mut response: reqwest::Response, limit: usize) -> (Vec<u8>, bool, Option<String>) {
    let mut data = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                data.extend_from_slice(&chunk);
                if data.len() > limit {
                    return (data, true, None);
                }
            }
            Ok(None) => return (data, false, None),
            Err(err) => return (data, false, Some(err.to_string())),
        }
    }
}

pub fn json_path(doc: &Value, path: &str) -> Option<String> {
    let mut current = doc;
    for part in path.strip_prefix("$.").unwrap_or(path).split('.') {
        current = match current {
            Value::Object(map) => map.get(part)?,
            Value::Array(items) => items.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    match current {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn extract_value(
    extract: &CredentialExtract,
    headers: &HeaderMap,
    cookies: &[SetCookie],
    body: &[u8],
    doc: Option<&Value>,
) -> Option<String> {
    let value = match extract.source.as_str() {
        "json" => json_path(doc?, &extract.path),
        "header" => {
            let raw = headers.get(extract.path.as_str())?.to_str().ok()?;
            Some(raw.strip_prefix("Bearer ").unwrap_or(raw).trim().to_owned())
        }
        "cookie" => cookies.iter().find(|c| c.name == extract.path).map(|c| c.value.clone()),
        "regex" => {
            let pattern = Regex::new(&extract.path).ok()?;
            let caps = pattern.captures(body)?;
            let matched = caps.get(1).or_else(|| caps.get(0))?;
            Some(String::from_utf8_lossy(matched.as_bytes()).into_owned())
        }
        _ => None,
    };
    value.filter(|v| !v.is_empty())
}

impl Active {
    pub async fn refresh(&mut self, base: &Url, client: &reqwest::Client) -> Result<(), String> {
        let before = self.loaded.row.last_refresh_at.unwrap_or(0);
        let _guard = self.service.lock_for(self.id()).lock_owned().await;
        let Some(fresh) = self.service.reload(self.id()) else { return Err("the credential profile no longer exists".into()) };
        self.loaded = fresh;
        if self.loaded.recipe.is_none() {
            return Err("this profile has no login recipe".into());
        }
        if self.loaded.row.last_refresh_at.unwrap_or(0) > before {
            return Ok(());
        }
        if let Err(err) = self.run_recipe(base, client).await {
            self.service.persist(&mut self.loaded, false, &err);
            return Err(err);
        }
        Ok(())
    }

    async fn run_recipe(&mut self, base: &Url, client: &reqwest::Client) -> Result<(), String> {
        let recipe = self.loaded.recipe.clone().ok_or("this profile has no login recipe")?;
        let method = match recipe.method.trim().to_uppercase().as_str() {
            "" => Method::POST,
            other => Method::from_bytes(other.as_bytes()).map_err(|err| format!("login recipe method: {err}"))?,
        };
        let raw_url = self.expand(&recipe.url, Escape::Url).map_err(|err| format!("login recipe: {err}"))?;
        let target = join_url(base, &raw_url).map_err(|err| format!("login recipe url: {err}"))?;
        let body = if recipe.body.is_empty() {
            String::new()
        } else {
            self.expand(&recipe.body, body_escape(&recipe.body)).map_err(|err| format!("login recipe body: {err}"))?
        };
        let mut request = client.request(method, target.clone()).timeout(RECIPE_TIMEOUT);
        let mut headers = HeaderMap::new();
        for (name, value) in &recipe.headers {
            let value = self.expand(value, Escape::None).map_err(|err| format!("login recipe header {name}: {err}"))?;
            if let (Ok(name), Ok(value)) = (http::HeaderName::try_from(name.as_str()), http::HeaderValue::try_from(value)) {
                headers.insert(name, value);
            }
        }
        if !body.is_empty() && !headers.contains_key(header::CONTENT_TYPE) {
            let kind = if body_escape(&body) == Escape::Json { "application/json" } else { "application/x-www-form-urlencoded" };
            headers.insert(header::CONTENT_TYPE, http::HeaderValue::from_static(kind));
        }
        headers.insert(header::ACCEPT, http::HeaderValue::from_static("application/json, */*;q=0.5"));
        request = request.headers(headers);
        if !body.is_empty() {
            request = request.body(body);
        }
        let response =
            request.send().await.map_err(|err| format!("login recipe request failed: {}", self.scrubber().scrub(&err.to_string())))?;
        let status = response.status().as_u16();
        let response_headers = response.headers().clone();
        let (data, _, _) = read_limited(response, MAX_RECIPE_BODY).await;
        if !(200..=299).contains(&status) {
            return Err(format!("login recipe returned HTTP {status}; check the username and password stored in this profile"));
        }
        let now = self.service.now();
        let cookies = set_cookies(&response_headers);
        if self.loaded.row.capture_jar {
            self.merge_cookies(&hostname(&target), &cookies);
        }
        let doc = if recipe.extract.iter().any(|e| e.source == "json" || !e.expires_in_path.is_empty()) {
            Some(
                serde_json::from_slice::<Value>(&data)
                    .map_err(|_| "login recipe response is not JSON but a json extract rule is configured".to_owned())?,
            )
        } else {
            None
        };
        for extract in &recipe.extract {
            let value = extract_value(extract, &response_headers, &cookies, &data, doc.as_ref()).ok_or_else(|| {
                format!("login recipe response has no {} {:?} to extract into {:?}", extract.source, extract.path, extract.field)
            })?;
            let mut expires = 0;
            if !extract.expires_in_path.is_empty()
                && let Some(seconds) = doc
                    .as_ref()
                    .and_then(|d| json_path(d, &extract.expires_in_path))
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|s| *s > 0.0)
            {
                expires = now + seconds as i64;
            }
            if expires == 0 && recipe.ttl_seconds > 0 {
                expires = now + recipe.ttl_seconds;
            }
            self.set_field(extract, value, expires, now);
        }
        if recipe.extract.is_empty() && !self.loaded.row.capture_jar {
            return Err("login recipe extracts nothing and cookie capture is off".into());
        }
        self.service.persist(&mut self.loaded, true, "");
        Ok(())
    }

    fn set_field(&mut self, extract: &CredentialExtract, value: String, expires_at: i64, now: i64) {
        if let Some(field) = self.loaded.fields.iter_mut().find(|f| f.name.eq_ignore_ascii_case(&extract.field)) {
            field.value = value;
            field.expires_at = expires_at;
            field.updated_at = now;
            return;
        }
        self.loaded.fields.push(CredentialField {
            name: extract.field.clone(),
            kind: if extract.kind.is_empty() { KIND_BEARER.into() } else { extract.kind.clone() },
            target: extract.target.clone(),
            secret: true,
            value,
            expires_at,
            updated_at: now,
            ..CredentialField::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_paths_walk_objects_and_arrays() {
        let doc: Value =
            serde_json::from_str(r#"{"data":{"token":"t","items":[{"id":7}],"ok":true,"nil":null,"obj":{"a":1}}}"#).expect("json");
        assert_eq!(json_path(&doc, "$.data.token").as_deref(), Some("t"));
        assert_eq!(json_path(&doc, "data.items.0.id").as_deref(), Some("7"));
        assert_eq!(json_path(&doc, "data.ok").as_deref(), Some("true"));
        assert_eq!(json_path(&doc, "data.obj").as_deref(), Some("{\"a\":1}"));
        assert_eq!(json_path(&doc, "data.nil"), None);
        assert_eq!(json_path(&doc, "data.items.3"), None);
    }
}
