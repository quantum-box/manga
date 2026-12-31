//! Small helpers shared by the routes that keep a signed-in reader.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use worker::*;

const TIMEOUT_MS: u32 = 10_000;

pub fn base64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}
pub fn from_base64url(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text).ok()
}
pub fn sha256(text: &str) -> String {
    base64url(&Sha256::digest(text.as_bytes()))
}
pub fn random_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|_| Error::from("No randomness"))?;
    Ok(base64url(&bytes))
}
pub fn now() -> i64 {
    Date::now().as_millis() as i64
}
/// D1 takes numbers as f64, which holds every timestamp exactly.
pub fn num(value: i64) -> wasm_bindgen::JsValue {
    wasm_bindgen::JsValue::from_f64(value as f64)
}
pub fn setting(env: &Env, name: &str) -> Option<String> {
    let value = env.var(name).ok()?.to_string();
    (!value.trim().is_empty()).then_some(value)
}
pub fn cookie(req: &Request, name: &str) -> Result<Option<String>> {
    let header = req.headers().get("Cookie")?.unwrap_or_default();
    Ok(header
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, value)| *key == name && !value.is_empty())
        .map(|(_, value)| value.to_owned()))
}
pub fn set_cookie(name: &str, value: &str, seconds: i64) -> String {
    format!("{name}={value}; Max-Age={seconds}; Path=/; Secure; HttpOnly; SameSite=Lax")
}
pub fn redirect(location: &str, cookies: &[String]) -> Result<Response> {
    let headers = Headers::new();
    headers.set("Location", location)?;
    headers.set("Cache-Control", "no-store")?;
    for value in cookies {
        headers.append("Set-Cookie", value)?;
    }
    Ok(Response::empty()?.with_status(303).with_headers(headers))
}
/// Calls TACHYON. It never follows a redirect, which could carry a secret away.
pub async fn call(
    method: Method,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
) -> Result<Response> {
    let mut init = RequestInit::new();
    init.with_method(method)
        .with_redirect(RequestRedirect::Manual)
        .with_body(body.map(Into::into));
    for (name, value) in headers {
        init.headers.set(name, value)?;
    }
    // Not `worker::Delay`: racing it against a fetch traps in this version.
    let signal = AbortSignal::from(web_sys::AbortSignal::timeout_with_u32(TIMEOUT_MS));
    Fetch::Request(Request::new_with_init(url, &init)?)
        .send_with_signal(&signal)
        .await
}
