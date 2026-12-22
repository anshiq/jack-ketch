use bytes::Bytes;
use futures::StreamExt;
use futures::future::{FutureExt, LocalBoxFuture};
use js_sys::Uint8Array;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Request, RequestInit, Response};

use crate::{ApiError, ByteStream, Transport};

const TOKEN_KEY: &str = "jack-ketch.token";
const TOKEN_FRAGMENT: &str = "#token=";

#[derive(Clone)]
pub struct FetchTransport {
    base: String,
    token: Option<String>,
}

impl FetchTransport {
    pub fn new(base: impl Into<String>, token: Option<String>) -> Self {
        Self { base: base.into(), token }
    }

    pub fn from_location() -> Self {
        Self::new("/api", adopt_token())
    }

    pub fn with_token(token: &str) -> Self {
        if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
            let _ = storage.set_item(TOKEN_KEY, token);
        }
        Self::new("/api", Some(token.to_owned()))
    }

    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }

    fn request(&self, method: &str, body: Vec<u8>) -> Result<Request, ApiError> {
        let init = RequestInit::new();
        init.set_method("POST");
        let payload = String::from_utf8(body).map_err(|err| ApiError::decode("request", err))?;
        init.set_body(&JsValue::from_str(&payload));
        let request = Request::new_with_str_and_init(&format!("{}/{method}", self.base), &init).map_err(|err| js_error(method, err))?;
        let headers = request.headers();
        headers.set("Content-Type", "application/json").map_err(|err| js_error(method, err))?;
        if let Some(token) = &self.token {
            headers.set("Authorization", &format!("Bearer {token}")).map_err(|err| js_error(method, err))?;
        }
        Ok(request)
    }
}

impl Transport for FetchTransport {
    fn unary(&self, method: &'static str, body: Vec<u8>) -> LocalBoxFuture<'static, Result<Bytes, ApiError>> {
        let request = self.request(method, body);
        async move {
            let response = fetch(method, request?).await?;
            let buffer = response.array_buffer().map_err(|err| js_error(method, err))?;
            let buffer = JsFuture::from(buffer).await.map_err(|err| js_error(method, err))?;
            Ok(Bytes::from(Uint8Array::new(&buffer).to_vec()))
        }
        .boxed_local()
    }

    fn stream(&self, method: &'static str, body: Vec<u8>) -> LocalBoxFuture<'static, Result<ByteStream, ApiError>> {
        let request = self.request(method, body);
        async move {
            let response = fetch(method, request?).await?;
            let Some(body) = response.body() else {
                return Err(ApiError::transport(method, "response has no body"));
            };
            let chunks = wasm_streams::ReadableStream::from_raw(body)
                .into_stream()
                .map(move |chunk| chunk.map(|value| Bytes::from(Uint8Array::new(&value).to_vec())).map_err(|err| js_error(method, err)));
            Ok(chunks.boxed_local())
        }
        .boxed_local()
    }
}

async fn fetch(method: &'static str, request: Request) -> Result<Response, ApiError> {
    let window = web_sys::window().ok_or_else(|| ApiError::transport(method, "no window"))?;
    let response = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|err| ApiError::Unreachable { target: request.url(), reason: describe(&err) })?;
    let response: Response = response.dyn_into().map_err(|err| js_error(method, err))?;
    if response.ok() {
        return Ok(response);
    }
    let status = response.status();
    let text = match response.text() {
        Ok(promise) => JsFuture::from(promise).await.ok().and_then(|value| value.as_string()).unwrap_or_default(),
        Err(_) => String::new(),
    };
    Err(ApiError::Status { method: method.to_owned(), status, body: text.trim().to_owned() })
}

fn adopt_token() -> Option<String> {
    let window = web_sys::window()?;
    let storage = window.local_storage().ok().flatten();
    let hash = window.location().hash().unwrap_or_default();
    if let Some(token) = hash.strip_prefix(TOKEN_FRAGMENT).filter(|token| !token.is_empty()) {
        if let Some(storage) = &storage {
            let _ = storage.set_item(TOKEN_KEY, token);
        }
        if let Ok(history) = window.history() {
            let path = window.location().pathname().unwrap_or_else(|_| "/".to_owned());
            let search = window.location().search().unwrap_or_default();
            let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&format!("{path}{search}")));
        }
        return Some(token.to_owned());
    }
    storage.and_then(|storage| storage.get_item(TOKEN_KEY).ok().flatten())
}

fn js_error(method: &str, err: JsValue) -> ApiError {
    ApiError::transport(method, describe(&err))
}

fn describe(value: &JsValue) -> String {
    value
        .as_string()
        .or_else(|| js_sys::JSON::stringify(value).ok().and_then(|text| text.as_string()))
        .unwrap_or_else(|| format!("{value:?}"))
}
