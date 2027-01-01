//! "Continue with ChatGPT": requests on the user's own ChatGPT plan, instead
//! of an API key.
//!
//! OpenAI offers this to open-source apps that run on the user's computer
//! (https://developers.openai.com/siwc/token-sharing-open-source). The sign-in
//! runs in the user's browser and comes back to a port this app listens on for
//! that moment, on this machine only. OpenAI then issues a client id for this
//! user and app, and three tokens: an access token that lasts an hour and goes
//! with each request, a refresh token that gets the next one, and an ID token
//! that says whose account it is.
//!
//! All of it is kept in the profile's encrypted store and stays in the
//! backend: the page sees the account's address and whether it is signed in.
//! No token is ever written to a log, or put in an address, but for the ID
//! token, which OpenAI's own sign-in page takes to know the account again.

use super::net::{self, Route, Via};
use super::provider::{Kind, ProviderError};
use super::store::{self, ChatGptAccount, ProviderView};
use super::{open_generation, profile_keys, run, shared, with_store, with_store_at};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::Mutex as StdMutex;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use zeroize::Zeroizing;

/// Where the plan's requests go: OpenAI's API, the same as with a key.
pub const API: &str = "https://api.openai.com/v1";
const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE: &str = "/api/accounts/authorize";
const TOKEN: &str = "/api/accounts/oauth/token";
const REVOKE: &str = "/api/accounts/oauth/revoke";
const KEYS: &str = "/.well-known/jwks.json";
/// The client id a first sign-in goes out with; OpenAI answers with the one
/// it issued, which every later request uses.
const NEW_CLIENT: &str = "dynamic_agent_client";
const SCOPES: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// The scope without which the plan can't be used.
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const CALLBACK: &str = "/auth/callback";

/// How long the browser's part may take.
const SIGN_IN_WAIT: Duration = Duration::from_secs(10 * 60);
/// How long OpenAI's sign-in service may take to answer.
const ANSWER: Duration = Duration::from_secs(30);
/// An access token with less than this left is renewed first. If that fails,
/// the old one still works for a while.
const RENEW_BEFORE: i64 = 5 * 60;
const MAX_ANSWER: usize = 256 * 1024;
const MAX_REQUEST: usize = 32 * 1024;

pub const SIGN_IN: &str = "[AI] CHATGPT_SIGN_IN: you're signed out of ChatGPT here; sign in again to go on";
const NO_PLAN: &str = "[AI] CHATGPT_NO_PLAN: you're signed in, but Submarine isn't allowed to use your ChatGPT plan; sign in again and allow it, or use a provider with an API key";
const CANCELLED: &str = "[AI] CHATGPT_CANCELLED: the sign-in was cancelled";

/// The refresh errors after which only a new sign-in helps.
const ENDED: [&str; 6] = ["invalid_grant", "invalid_refresh_token", "token_expired", "refresh_token_expired", "refresh_token_invalidated", "refresh_token_reused"];

/// One at a time: a refresh token works once, so two renewals at once would
/// end the session. Signing in and out take their turn here too.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The sign-in the browser is open for.
struct Pending {
    id: u64,
    url: String,
    cancel: tokio::sync::watch::Sender<bool>,
}

static PENDING: StdMutex<Option<Pending>> = StdMutex::new(None);

/// OpenAI's sign-in service, and how to reach it: the provider's own route.
#[derive(Clone)]
pub struct Auth {
    client: reqwest::Client,
    base: String,
}

impl Auth {
    pub fn new(via: &Via) -> Result<Auth, String> {
        Ok(Auth { client: net::client(ISSUER, via)?, base: ISSUER.to_string() })
    }
}

/// What the sign-in service answered instead of what was asked for.
struct Refused {
    /// Its error code, when it gave one.
    code: String,
    text: String,
}

impl Refused {
    fn ours(text: impl Into<String>) -> Self {
        Refused { code: String::new(), text: text.into() }
    }

    fn told(self, doing: &str) -> String {
        format!("[AI] CHATGPT_FAILED: {doing}: {}", self.text)
    }
}

/// An error answer's code and words. Both shapes are in use: OAuth's
/// (`error`, `error_description`) and OpenAI's own (`error: {code, message}`).
fn refusal(status: u16, body: &[u8]) -> Refused {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let e = &v["error"];
    let code = e.as_str().or_else(|| e["code"].as_str()).or_else(|| v["code"].as_str()).unwrap_or("").to_string();
    let words = v["error_description"].as_str().or_else(|| e["message"].as_str()).or_else(|| v["detail"].as_str()).or_else(|| v["message"].as_str()).unwrap_or("");
    let text = match (code.is_empty(), words.is_empty()) {
        (true, true) => format!("OpenAI answered with status {status}"),
        (false, true) => format!("OpenAI answered \"{}\" (status {status})", tidy(&code)),
        _ => format!("OpenAI said: {} (status {status})", tidy(words)),
    };
    Refused { code, text }
}

/// Somebody else's words, for a message: one line, and not a long one.
fn tidy(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(200).collect::<String>().trim().to_string()
}

async fn answer_of(sent: impl std::future::Future<Output = Result<reqwest::Response, reqwest::Error>>) -> Result<Vec<u8>, Refused> {
    let whole = async {
        let resp = sent.await.map_err(|e| Refused::ours(crate::cloud::describe_send_error(&e)))?;
        let status = resp.status();
        let body = run::read_capped(resp, MAX_ANSWER).await.map_err(|e: ProviderError| Refused::ours(e.message))?;
        if status.is_success() {
            Ok(body)
        } else {
            Err(refusal(status.as_u16(), &body))
        }
    };
    match tokio::time::timeout(ANSWER, whole).await {
        Ok(r) => r,
        Err(_) => Err(Refused::ours(format!("OpenAI didn't answer in {} seconds", ANSWER.as_secs()))),
    }
}

/// A form sent to the sign-in service. An error answer that repeats one of
/// the values sent has it taken out.
async fn post(auth: &Auth, path: &str, form: &[(&str, &str)]) -> Result<Vec<u8>, Refused> {
    answer_of(auth.client.post(format!("{}{path}", auth.base)).form(form).send()).await.map_err(|mut e| {
        for (_, v) in form.iter().filter(|(k, _)| matches!(*k, "code" | "code_verifier" | "refresh_token" | "token")) {
            e.text = e.text.replace(*v, "[hidden]");
        }
        e
    })
}

struct Tokens {
    access: Zeroizing<String>,
    refresh: Option<Zeroizing<String>>,
    id: Option<Zeroizing<String>>,
    scopes: Option<String>,
    expires_at: i64,
}

fn tokens_from(body: &[u8], now: i64) -> Result<Tokens, Refused> {
    let v: Value = serde_json::from_slice(body).map_err(|_| Refused::ours("OpenAI's answer isn't JSON"))?;
    let secret = |k: &str| v[k].as_str().filter(|t| !t.is_empty()).map(|t| Zeroizing::new(t.to_string()));
    Ok(Tokens {
        access: secret("access_token").ok_or_else(|| Refused::ours("OpenAI's answer has no access token"))?,
        refresh: secret("refresh_token"),
        id: secret("id_token"),
        scopes: v["scope"].as_str().map(str::to_string),
        expires_at: now + v["expires_in"].as_i64().unwrap_or(3600).clamp(0, 30 * 86_400),
    })
}

/// Whether these scopes let Submarine use the plan.
pub fn plan_in(scopes: &str) -> bool {
    scopes.split_whitespace().any(|s| s == PLAN_SCOPE)
}

fn random_text() -> String {
    use rand::Rng;
    let mut b = [0u8; 32];
    rand::rng().fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

/// A new id for this installation, as OpenAI wants one per computer an app
/// runs on: random, and it says nothing about the computer or the user.
pub fn new_host_id() -> String {
    use rand::Rng;
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40; // a version 4 UUID
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!("urn:uuid:{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

// --- the browser's part -------------------------------------------------------

/// What one sign-in is recognized by, made new for each.
struct Attempt {
    state: String,
    nonce: String,
    verifier: Zeroizing<String>,
    redirect: String,
}

impl Attempt {
    fn new(port: u16) -> Self {
        Attempt { state: random_text(), nonce: random_text(), verifier: Zeroizing::new(random_text()), redirect: format!("http://127.0.0.1:{port}{CALLBACK}") }
    }
}

/// The page the browser opens. An account that signed in here before keeps
/// the client id it was given; one that is signed in without the plan is
/// asked for its permission again. Past `longest` characters the ID token is
/// left out: the email address says as well whose sign-in it is.
fn authorize_url(base: &str, a: &Attempt, host_id: &str, saved: Option<&ChatGptAccount>, longest: usize) -> Result<String, String> {
    let url = address(base, a, host_id, saved, true)?;
    if url.len() > longest { address(base, a, host_id, saved, false) } else { Ok(url) }
}

/// The longest address this system hands a browser. Windows takes 2,081
/// characters and fails on a longer one, and an ID token alone can be that.
const LONGEST: usize = if cfg!(windows) { 2_000 } else { usize::MAX };

fn address(base: &str, a: &Attempt, host_id: &str, saved: Option<&ChatGptAccount>, id_token: bool) -> Result<String, String> {
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(a.verifier.as_bytes()));
    let mut url = reqwest::Url::parse(&format!("{base}{AUTHORIZE}")).map_err(|e| e.to_string())?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", saved.map_or(NEW_CLIENT, |s| &s.client_id));
        match saved {
            None => {
                q.append_pair("agent_name_hint", "Submarine");
            }
            Some(s) => {
                if let Some(id) = s.id_token.as_ref().filter(|_| id_token) {
                    q.append_pair("id_token_hint", id);
                }
                if let Some(email) = &s.email {
                    q.append_pair("login_hint", email);
                }
                if s.refresh_token.is_some() && !plan_in(&s.scopes) {
                    q.append_pair("prompt", "consent");
                }
            }
        }
        q.append_pair("ext_agent_host_id", host_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &a.redirect)
            .append_pair("scope", SCOPES)
            .append_pair("resource", API)
            .append_pair("state", &a.state)
            .append_pair("nonce", &a.nonce)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge);
    }
    Ok(url.into())
}

/// What the browser came back with.
#[derive(Debug, PartialEq)]
struct Came {
    code: String,
    client_id: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Visit {
    /// Not the address the sign-in comes back to (a favicon, say).
    Elsewhere,
    /// That address, but not from this sign-in: it is ignored.
    Stranger,
    Back(Result<Came, String>),
}

/// Reads the address the browser asked this app for.
fn visit(target: &str, state: &str) -> Visit {
    let Ok(url) = reqwest::Url::parse(&format!("http://127.0.0.1{target}")) else { return Visit::Elsewhere };
    if url.path() != CALLBACK {
        return Visit::Elsewhere;
    }
    let get = |k: &str| url.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned()).filter(|v| !v.is_empty());
    if get("state").as_deref() != Some(state) || get("iss").is_some_and(|i| i.trim_end_matches('/') != ISSUER) {
        return Visit::Stranger;
    }
    if let Some(e) = get("error") {
        return Visit::Back(Err(if e == "access_denied" {
            "[AI] CHATGPT_DECLINED: the sign-in was declined in the browser, so nothing was connected".into()
        } else {
            format!("[AI] CHATGPT_FAILED: OpenAI ended the sign-in: {}", tidy(&get("error_description").unwrap_or(e)))
        }));
    }
    match get("code") {
        Some(code) => Visit::Back(Ok(Came { code, client_id: get("client_id") })),
        None => Visit::Back(Err("[AI] CHATGPT_FAILED: OpenAI ended the sign-in without a code; try again".into())),
    }
}

/// The page the browser shows once it is back. It loads nothing.
fn page(title: &str, text: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>Submarine</title>\
         <style>body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#0c0c0e;color:#e4e4e7;font:15px/1.5 system-ui,sans-serif}}\
         main{{max-width:26rem;padding:2rem;text-align:center}}h1{{font-size:1.25rem;margin:0 0 .5rem}}p{{margin:0;color:#a1a1aa}}</style>\
         <main><h1>{title}</h1><p>{text}</p></main></html>"
    )
}

/// Answers one connection, and says what it brought.
async fn serve(mut c: TcpStream, state: &str) -> Option<Result<Came, String>> {
    let mut got = Vec::new();
    let head = async {
        while !got.windows(4).any(|w| w == b"\r\n\r\n") {
            if got.len() > MAX_REQUEST || c.read_buf(&mut got).await.ok()? == 0 {
                return None;
            }
        }
        Some(())
    };
    tokio::time::timeout(Duration::from_secs(10), head).await.ok()??;
    let line = String::from_utf8_lossy(&got).lines().next().unwrap_or("").to_string();
    let mut words = line.split(' ');
    let seen = match (words.next(), words.next()) {
        (Some("GET"), Some(target)) => visit(target, state),
        _ => Visit::Elsewhere,
    };
    let (status, body) = match &seen {
        Visit::Elsewhere => ("404 Not Found", page("Nothing here", "")),
        Visit::Stranger => ("400 Bad Request", page("This isn't the sign-in Submarine is waiting for", "Start again from the app.")),
        Visit::Back(Ok(_)) => ("200 OK", page("You can close this tab", "Go back to Submarine: it finishes the sign-in.")),
        Visit::Back(Err(_)) => ("200 OK", page("Nothing was connected", "You can close this tab and go back to Submarine.")),
    };
    let answer = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\ncache-control: no-store\r\nreferrer-policy: no-referrer\r\n\
         content-security-policy: default-src 'none'; style-src 'unsafe-inline'\r\nx-content-type-options: nosniff\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = c.write_all(answer.as_bytes()).await;
    let _ = c.shutdown().await;
    match seen {
        Visit::Back(r) => Some(r),
        _ => None,
    }
}

/// Waits for the browser. Browsers open connections they send nothing on, so
/// each one is served by itself.
async fn wait_for_browser(listener: TcpListener, state: &str) -> Result<Came, String> {
    let mut open = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            c = listener.accept() => {
                let Ok((c, _)) = c else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                if open.len() < 32 {
                    let state = state.to_string();
                    open.spawn(async move { serve(c, &state).await });
                }
            }
            Some(done) = open.join_next() => {
                if let Ok(Some(back)) = done {
                    return back;
                }
            }
        }
    }
}

// --- the ID token ---------------------------------------------------------------

#[derive(Debug, PartialEq)]
struct Identity {
    subject: String,
    email: Option<String>,
}

fn part(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text).ok()
}

/// Whether one of OpenAI's published keys signed this token (RS256), and what
/// it says.
fn signed_claims(token: &str, keys: &Value) -> Option<Value> {
    let (signed, signature) = token.rsplit_once('.')?;
    let (header, claims) = signed.split_once('.')?;
    let header: Value = serde_json::from_slice(&part(header)?).ok()?;
    let kid = header["kid"].as_str().filter(|k| !k.is_empty())?;
    if header["alg"] != "RS256" {
        return None;
    }
    let is = |k: &Value, name: &str, want: &str| k[name].as_str().is_none_or(|v| v == want);
    let key = keys["keys"].as_array()?.iter().find(|k| k["kid"] == kid && k["kty"] == "RSA" && is(k, "alg", "RS256") && is(k, "use", "sig"))?;
    let number = |name: &str| part(key[name].as_str()?).map(|b| b.into_iter().skip_while(|x| *x == 0).collect::<Vec<u8>>());
    let key = ring::signature::RsaPublicKeyComponents { n: number("n")?, e: number("e")? };
    key.verify(&ring::signature::RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &part(signature)?).ok()?;
    serde_json::from_slice(&part(claims)?).ok()
}

/// Whose account it is, from a token meant for this client and this sign-in.
fn identity(claims: &Value, client_id: &str, nonce: &str, now: i64) -> Option<Identity> {
    let ours = match &claims["aud"] {
        Value::String(a) => a == client_id,
        Value::Array(list) => list.iter().any(|a| a == client_id),
        _ => false,
    };
    // Computers' clocks are off by a few minutes at times.
    let fresh = claims["exp"].as_i64().is_some_and(|exp| exp > now - 300);
    let subject = claims["sub"].as_str().filter(|s| !s.trim().is_empty())?;
    (ours && fresh && claims["iss"] == ISSUER && claims["nonce"] == nonce)
        .then(|| Identity { subject: subject.to_string(), email: claims["email"].as_str().filter(|e| !e.is_empty()).map(str::to_string) })
}

// --- signing in -------------------------------------------------------------------

/// The whole sign-in. `again` is the provider that signs in again, with the
/// account it has; without one, a provider is added. Gives the provider, and
/// whether the plan is in use for the first time in this profile.
async fn sign_in(auth: &Auth, generation: u64, again: Option<i64>, route: Route, open: impl FnOnce(&str) -> Result<(), String>) -> Result<(i64, bool), String> {
    let (host_id, saved) = with_store_at(generation, move |s| {
        let account = match again {
            Some(id) => Some(s.chatgpt_account(id)?.ok_or("[AI] NO_PROVIDER: that provider has no ChatGPT account")?),
            None => None,
        };
        let host = s.chatgpt_host_id()?;
        // Kept before the first sign-in: OpenAI knows this computer by it.
        s.save()?;
        Ok((host, account))
    })
    .await?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| format!("[AI] CHATGPT_FAILED: can't listen for the browser on this computer: {e}"))?;
    let port = listener.local_addr().map_err(|e| format!("[AI] CHATGPT_FAILED: {e}"))?.port();
    let attempt = Attempt::new(port);
    open(&authorize_url(&auth.base, &attempt, &host_id, saved.as_ref(), LONGEST)?)?;
    let came = match tokio::time::timeout(SIGN_IN_WAIT, wait_for_browser(listener, &attempt.state)).await {
        Ok(r) => r?,
        Err(_) => return Err("[AI] CHATGPT_TIMEOUT: the sign-in wasn't finished in the browser within 10 minutes; try again".into()),
    };
    let client_id = match (&saved, came.client_id) {
        (Some(s), Some(c)) if c != s.client_id => return Err("[AI] CHATGPT_FAILED: OpenAI answered for another connection than this provider's; try again".into()),
        (Some(s), _) => s.client_id.clone(),
        (None, Some(c)) if c != NEW_CLIENT && c.len() <= 200 => c,
        (None, _) => return Err("[AI] CHATGPT_FAILED: OpenAI didn't finish connecting Submarine; try again".into()),
    };
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", &client_id),
        ("code", &came.code),
        ("code_verifier", &attempt.verifier),
        ("redirect_uri", &attempt.redirect),
        ("resource", API),
    ];
    let failed = |e: Refused| e.told("the sign-in couldn't be finished");
    let got = tokens_from(&post(auth, TOKEN, &form).await.map_err(failed)?, store::now()).map_err(failed)?;
    let keys = answer_of(auth.client.get(format!("{}{KEYS}", auth.base)).send()).await.map_err(failed)?;
    let keys: Value = serde_json::from_slice(&keys).unwrap_or(Value::Null);
    let who = got
        .id
        .as_ref()
        .and_then(|id| signed_claims(id, &keys))
        .and_then(|c| identity(&c, &client_id, &attempt.nonce, store::now()))
        .ok_or("[AI] CHATGPT_FAILED: OpenAI's answer couldn't be verified, so it wasn't used; check this computer's clock, then try again")?;
    if saved.as_ref().is_some_and(|s| s.subject != who.subject) {
        return Err("[AI] CHATGPT_OTHER_ACCOUNT: that's another ChatGPT account than this provider's; add another ChatGPT provider for it".into());
    }
    let account = ChatGptAccount {
        client_id,
        subject: who.subject,
        email: who.email,
        // OAuth leaves the scope out when it is just what was asked for.
        scopes: got.scopes.unwrap_or_else(|| SCOPES.to_string()),
        id_token: got.id,
        access_token: Some(got.access),
        refresh_token: got.refresh,
        expires_at: got.expires_at,
    };
    let _turn = TURN.lock().await;
    with_store_at(generation, move |s| {
        let id = match again {
            Some(id) => {
                s.set_chatgpt_account(id, &account)?;
                id
            }
            None => s.add_chatgpt(&account, &route)?,
        };
        let welcome = plan_in(&account.scopes) && s.meta("chatgpt_welcomed")?.is_none();
        if welcome {
            s.set_meta("chatgpt_welcomed", "1")?;
        }
        s.save()?;
        Ok((id, welcome))
    })
    .await
}

// --- the tokens in use --------------------------------------------------------------

/// The access token for a request, renewed first when it is about to end, or
/// when it is the one OpenAI just refused.
pub async fn access_token(auth: &Auth, generation: u64, provider: i64, refused: Option<&Zeroizing<String>>) -> Result<Zeroizing<String>, String> {
    let (auth, refused) = (auth.clone(), refused.cloned());
    // On its own, so it runs to its end even when the answer it is for is
    // stopped: once OpenAI has answered, the old refresh token is spent, and
    // the new one has to be kept.
    tokio::spawn(async move { renewed(&auth, generation, provider, refused).await }).await.map_err(|e| format!("[AI] TASK: {e}"))?
}

async fn renewed(auth: &Auth, generation: u64, provider: i64, refused: Option<Zeroizing<String>>) -> Result<Zeroizing<String>, String> {
    let _turn = TURN.lock().await;
    let account = with_store_at(generation, move |s| s.chatgpt_account(provider)).await?.ok_or(SIGN_IN)?;
    let (Some(access), Some(refresh)) = (account.access_token.clone(), account.refresh_token.clone()) else { return Err(SIGN_IN.into()) };
    if !plan_in(&account.scopes) {
        return Err(NO_PLAN.into());
    }
    let usable = refused.is_none_or(|r| r != access);
    let left = account.expires_at - store::now();
    if usable && left > RENEW_BEFORE {
        return Ok(access);
    }
    let form = [("grant_type", "refresh_token"), ("client_id", &*account.client_id), ("refresh_token", &*refresh), ("resource", API)];
    let answer = post(auth, TOKEN, &form).await.and_then(|b| tokens_from(&b, store::now()));
    match answer {
        Ok(t) => {
            let access = t.access.clone();
            let next = ChatGptAccount {
                access_token: Some(t.access),
                refresh_token: Some(t.refresh.unwrap_or(refresh)),
                scopes: t.scopes.unwrap_or(account.scopes),
                expires_at: t.expires_at,
                ..account
            };
            let allowed = plan_in(&next.scopes);
            with_store_at(generation, move |s| {
                s.set_chatgpt_account(provider, &next)?;
                // A file that can't be written now is written by the next
                // save; the store in memory has the new tokens either way.
                let _ = s.save();
                Ok(())
            })
            .await?;
            if allowed { Ok(access) } else { Err(NO_PLAN.into()) }
        }
        Err(e) if ENDED.contains(&e.code.as_str()) => {
            with_store_at(generation, move |s| {
                // The ID token stays: the next sign-in knows the account by it.
                s.set_chatgpt_account(provider, &ChatGptAccount { access_token: None, refresh_token: None, expires_at: 0, ..account })?;
                let _ = s.save();
                Ok(())
            })
            .await?;
            Err(SIGN_IN.into())
        }
        Err(_) if usable && left > 30 => Ok(access),
        Err(e) => Err(e.told("the ChatGPT sign-in couldn't be renewed")),
    }
}

/// Ends the session at OpenAI, then forgets its tokens here. False when
/// OpenAI didn't confirm it.
async fn sign_out(auth: Option<&Auth>, generation: u64, provider: i64) -> Result<bool, String> {
    let _turn = TURN.lock().await;
    let Some(account) = with_store_at(generation, move |s| s.chatgpt_account(provider)).await? else { return Ok(true) };
    let mut confirmed = account.refresh_token.is_none();
    if let (Some(auth), Some(refresh)) = (auth, &account.refresh_token) {
        let form = [("token", refresh.as_str()), ("token_type_hint", "refresh_token"), ("client_id", account.client_id.as_str())];
        for wait in [0, 1, 3] {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            confirmed = post(auth, REVOKE, &form).await.is_ok();
            if confirmed {
                break;
            }
        }
    }
    with_store_at(generation, move |s| {
        s.set_chatgpt_account(provider, &ChatGptAccount { id_token: None, access_token: None, refresh_token: None, expires_at: 0, ..account })?;
        s.save()
    })
    .await?;
    Ok(confirmed)
}

/// The profile is closing: a sign-in that waits for the browser ends, and a
/// renewal under way gets a moment to keep the token it is given.
pub async fn profile_closing() {
    cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), TURN.lock()).await;
}

fn cancel() {
    if let Ok(p) = PENDING.lock() {
        if let Some(p) = p.as_ref() {
            let _ = p.cancel.send(true);
        }
    }
}

// --- what the user is told ------------------------------------------------------------

/// The plan's own refusals, by OpenAI's code for them.
pub fn plan_error(code: &str) -> Option<&'static str> {
    Some(match code {
        "subscription_sharing_usage_limit_exceeded" => "[AI] CHATGPT_LIMIT: you've reached a usage limit: your ChatGPT plan's, or the one set for Submarine in ChatGPT's settings",
        "subscription_sharing_user_not_eligible" => "[AI] CHATGPT_NOT_ELIGIBLE: this ChatGPT account can't use its plan in other apps; it takes ChatGPT Plus or Pro, and a workspace can turn it off",
        "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable" => "[AI] CHATGPT_BUSY: OpenAI couldn't check your ChatGPT plan just now; try again in a moment",
        "subscription_sharing_invalid_user" => SIGN_IN,
        "chatpass_v2_scope_not_authorized" | "chatpass_v2_invalid_authorization_context" => NO_PLAN,
        _ => return None,
    })
}

/// A request's error, in this provider's words: there is no API key here for
/// OpenAI to refuse.
pub fn told(kind: Kind, error: String) -> String {
    if kind == Kind::ChatGpt && error.starts_with("[AI] KEY_REJECTED") {
        SIGN_IN.into()
    } else {
        error
    }
}

// --- commands -------------------------------------------------------------------------

#[derive(Serialize)]
pub struct SignedIn {
    provider: ProviderView,
    /// The first time the plan is used here: the page says so, once.
    welcome: bool,
}

/// Opens the browser to sign in with ChatGPT, and waits for it. `id` is the
/// provider to sign in again; without one, a provider is added, which goes
/// out through `route`.
#[tauri::command]
pub async fn ai_chatgpt_sign_in(app: tauri::AppHandle, db: tauri::State<'_, crate::DbState>, id: Option<i64>, route: Option<Route>) -> Result<SignedIn, String> {
    if cfg!(any(target_os = "android", target_os = "ios")) {
        return Err("[AI] CHATGPT_DESKTOP: signing in with ChatGPT works on a computer".into());
    }
    let keys = profile_keys(&db)?;
    let generation = keys.generation;
    let route = with_store(keys, move |s| match id {
        Some(id) => Ok(s.provider(id)?.view.route),
        None => net::normalize_route(&route.unwrap_or_default()),
    })
    .await?;

    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let ticket = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (cancel_now, mut cancelled) = tokio::sync::watch::channel(false);
    // One at a time: a second sign-in takes the first one's place.
    cancel();
    // Kept before the way out is worked out, or Cancel did nothing until then.
    if let Ok(mut p) = PENDING.lock() {
        *p = Some(Pending { id: ticket, url: String::new(), cancel: cancel_now });
    }
    let opener = app.clone();
    let open = move |url: &str| {
        if let Ok(mut p) = PENDING.lock() {
            if let Some(p) = p.as_mut().filter(|p| p.id == ticket) {
                p.url = url.to_string();
            }
        }
        crate::about::open_external_url(opener, url.to_string())
    };
    let work = async {
        let auth = Auth::new(&run::via_route(&app, &db, &route, None).await?)?;
        sign_in(&auth, generation, id, route.clone(), open).await
    };
    let done = tokio::select! {
        r = work => r,
        _ = async { while !*cancelled.borrow_and_update() { if cancelled.changed().await.is_err() { std::future::pending::<()>().await } } } => Err(CANCELLED.into()),
    };
    if let Ok(mut p) = PENDING.lock() {
        if p.as_ref().is_some_and(|p| p.id == ticket) {
            *p = None;
        }
    }
    to_front(&app);
    let (id, welcome) = done?;
    shared().provider_edited();
    // A model to start with: the first one OpenAI offers this account. When
    // the list can't be read, the user picks one later.
    let row = with_store_at(generation, move |s| s.provider(id)).await?;
    if row.view.model.is_empty() && row.view.has_key {
        if let Some(m) = run::list_models(&app, &db, row).await.ok().and_then(|l| l.into_iter().next()) {
            with_store_at(generation, move |s| {
                s.set_provider_model(id, &m.id)?;
                s.save()
            })
            .await?;
        }
    }
    let view = with_store_at(generation, move |s| Ok(s.provider(id)?.view)).await?;
    Ok(SignedIn { provider: store::for_page(view), welcome })
}

/// The app's window, back in front of the browser.
fn to_front(app: &tauri::AppHandle) {
    #[cfg(desktop)]
    if let Some(w) = tauri::Manager::get_webview_window(app, "main") {
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    #[cfg(not(desktop))]
    let _ = app;
}

/// Opens the browser again for the sign-in under way.
#[tauri::command]
pub fn ai_chatgpt_reopen(app: tauri::AppHandle) -> Result<(), String> {
    let url = PENDING.lock().ok().and_then(|p| p.as_ref().map(|p| p.url.clone())).filter(|url| !url.is_empty()).ok_or("[AI] CHATGPT_CANCELLED: no sign-in is under way")?;
    crate::about::open_external_url(app, url)
}

#[tauri::command]
pub fn ai_chatgpt_cancel() {
    cancel();
}

/// Signs a provider out of ChatGPT. False when OpenAI didn't confirm that the
/// session ended: the user can end it in ChatGPT's settings.
#[tauri::command]
pub async fn ai_chatgpt_sign_out(app: tauri::AppHandle, db: tauri::State<'_, crate::DbState>, id: i64) -> Result<bool, String> {
    let row = with_store(profile_keys(&db)?, move |s| s.provider(id)).await?;
    let generation = open_generation(&db).ok_or("[STATE] DB_NOT_OPEN")?;
    // Without a way out (its route's server isn't connected) it still signs
    // out here.
    let auth = run::via_route(&app, &db, &row.view.route, None).await.and_then(|via| Auth::new(&via)).ok();
    let out = sign_out(auth.as_ref(), generation, id).await;
    // An answer under way on this account ends.
    shared().provider_edited();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::store::Store;
    use russh::keys::ssh_key::private::RsaKeypair;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    fn account() -> ChatGptAccount {
        ChatGptAccount {
            client_id: "oaiapp_1".into(),
            subject: "user-1".into(),
            email: Some("a+b@example.com".into()),
            scopes: SCOPES.into(),
            id_token: Some(Zeroizing::new("old-id".into())),
            access_token: Some(Zeroizing::new("at-1".into())),
            refresh_token: Some(Zeroizing::new("rt-1".into())),
            expires_at: 0,
        }
    }

    fn query(url: &str) -> std::collections::HashMap<String, String> {
        reqwest::Url::parse(url).unwrap().query_pairs().into_owned().collect()
    }

    #[test]
    fn the_sign_in_page_gets_what_openai_asks_for() {
        let a = Attempt::new(54321);
        let q = query(&authorize_url(ISSUER, &a, "urn:uuid:x", None, 2_000).unwrap());
        for (k, v) in [
            ("client_id", NEW_CLIENT),
            ("agent_name_hint", "Submarine"),
            ("ext_agent_host_id", "urn:uuid:x"),
            ("response_type", "code"),
            ("redirect_uri", "http://127.0.0.1:54321/auth/callback"),
            ("scope", SCOPES),
            ("resource", "https://api.openai.com/v1"),
            ("code_challenge_method", "S256"),
        ] {
            assert_eq!(q[k], v, "{k}");
        }
        assert_eq!(q["code_challenge"], URL_SAFE_NO_PAD.encode(Sha256::digest(a.verifier.as_bytes())));
        assert!(!q.values().any(|v| *v == *a.verifier), "the verifier stays here");
        assert!(!q.contains_key("id_token_hint") && !q.contains_key("prompt"));

        // An account that was here before: its own client id, no name.
        let again = Attempt::new(1);
        let q = query(&authorize_url(ISSUER, &again, "h", Some(&account()), 2_000).unwrap());
        assert_eq!((q["client_id"].as_str(), q["id_token_hint"].as_str(), q["login_hint"].as_str()), ("oaiapp_1", "old-id", "a+b@example.com"));
        assert!(!q.contains_key("agent_name_hint") && !q.contains_key("prompt"));
        assert!(a.state != again.state && a.nonce != again.nonce && *a.verifier != *again.verifier);
        // Signed in without the plan: asked again.
        let q = query(&authorize_url(ISSUER, &again, "h", Some(&ChatGptAccount { scopes: "openid email".into(), ..account() }), 2_000).unwrap());
        assert_eq!(q["prompt"], "consent");
        // One that makes the address too long for Windows is left out.
        let long = ChatGptAccount { id_token: Some("x".repeat(1_500).into()), ..account() };
        let url = authorize_url(ISSUER, &again, "h", Some(&long), 2_000).unwrap();
        let q = query(&url);
        assert!(url.len() <= 2_000 && !q.contains_key("id_token_hint"), "{}", url.len());
        assert_eq!((q["client_id"].as_str(), q["login_hint"].as_str()), ("oaiapp_1", "a+b@example.com"));
        assert!(query(&authorize_url(ISSUER, &again, "h", Some(&long), usize::MAX).unwrap()).contains_key("id_token_hint"));
        // Signed out: no hint of an ID token.
        let q = query(&authorize_url(ISSUER, &again, "h", Some(&ChatGptAccount { id_token: None, access_token: None, refresh_token: None, ..account() }), 2_000).unwrap());
        assert!(!q.contains_key("id_token_hint") && !q.contains_key("prompt"));
    }

    #[test]
    fn only_this_sign_ins_answer_counts() {
        let back = |t: &str| visit(t, "st");
        assert_eq!(back("/auth/callback?code=c&state=st&client_id=oaiapp_1"), Visit::Back(Ok(Came { code: "c".into(), client_id: Some("oaiapp_1".into()) })));
        assert_eq!(back("/auth/callback?code=c&state=st&iss=https%3A%2F%2Fauth.openai.com"), Visit::Back(Ok(Came { code: "c".into(), client_id: None })));
        for stranger in ["/auth/callback?code=c&state=other", "/auth/callback?code=c", "/auth/callback?error=access_denied", "/auth/callback?code=c&state=st&iss=https%3A%2F%2Fevil.example"] {
            assert_eq!(back(stranger), Visit::Stranger, "{stranger}");
        }
        for elsewhere in ["/favicon.ico", "/callback?code=c&state=st", "/", "//evil/auth/callback?state=st"] {
            assert_eq!(back(elsewhere), Visit::Elsewhere, "{elsewhere}");
        }
        assert!(matches!(back("/auth/callback?error=access_denied&state=st"), Visit::Back(Err(e)) if e.starts_with("[AI] CHATGPT_DECLINED")));
        assert!(matches!(back("/auth/callback?state=st"), Visit::Back(Err(_))));
    }

    #[test]
    fn a_host_id_is_a_version_4_uuid() {
        let id = new_host_id();
        let u = id.strip_prefix("urn:uuid:").unwrap();
        let parts: Vec<usize> = u.split('-').map(str::len).collect();
        assert_eq!(parts, [8, 4, 4, 4, 12]);
        assert_eq!(&u[14..15], "4");
        assert!("89ab".contains(&u[19..20]), "{u}");
        assert_ne!(id, new_host_id());
    }

    #[test]
    fn what_isnt_a_signed_token_is_refused() {
        let keys = json!({"keys": [{"kty": "RSA", "kid": "", "n": "AQ", "e": "AQAB"}, {"kty": "RSA", "kid": "k1", "n": "AQ", "e": "AQAB"}]});
        let with = |header: Value| format!("{}.e30.AA", URL_SAFE_NO_PAD.encode(header.to_string()));
        let tokens = [with(json!({"alg": "RS256"})), with(json!({"alg": "RS256", "kid": ""})), with(json!({"alg": "none", "kid": "k1"})), with(json!({"alg": "HS256", "kid": "k1"})), with(json!({"alg": "RS256", "kid": "k1"}))];
        for t in tokens.iter().map(String::as_str).chain(["", ".", "..", "a.b", "a.b.c", "e30.e30.e30"]) {
            assert!(signed_claims(t, &keys).is_none(), "{t}");
        }
    }

    #[test]
    fn an_id_token_is_for_this_client_and_this_sign_in() {
        let good = json!({"iss": ISSUER, "aud": "oaiapp_1", "sub": "user-1", "exp": 2000, "nonce": "n", "email": "a@example.com"});
        let ask = |c: &Value| identity(c, "oaiapp_1", "n", 1000);
        assert_eq!(ask(&good), Some(Identity { subject: "user-1".into(), email: Some("a@example.com".into()) }));
        let with = |k: &str, v: Value| {
            let mut c = good.clone();
            c[k] = v;
            c
        };
        assert!(ask(&with("aud", json!(["x", "oaiapp_1"]))).is_some());
        for (k, v) in [("iss", json!("https://evil.example")), ("aud", json!("oaiapp_2")), ("aud", json!([])), ("exp", json!(600)), ("exp", Value::Null), ("nonce", json!("other")), ("nonce", Value::Null), ("sub", json!(" "))] {
            assert_eq!(ask(&with(k, v.clone())), None, "{k} {v}");
        }
    }

    #[test]
    fn refusals_of_both_shapes_and_the_plans_own() {
        assert_eq!(refusal(400, br#"{"error":"invalid_grant","error_description":"gone"}"#).code, "invalid_grant");
        let r = refusal(400, br#"{"error":{"code":"refresh_token_reused","message":"used"}}"#);
        assert_eq!((r.code.as_str(), r.text.as_str()), ("refresh_token_reused", "OpenAI said: used (status 400)"));
        assert_eq!(refusal(503, b"<html>").text, "OpenAI answered with status 503");
        assert!(plan_error("subscription_sharing_usage_limit_exceeded").unwrap().starts_with("[AI] CHATGPT_LIMIT"));
        assert!(plan_error("rate_limit_exceeded").is_none());
        assert_eq!(told(Kind::ChatGpt, "[AI] KEY_REJECTED: the provider rejected the API key".into()), SIGN_IN);
        assert!(told(Kind::OpenAi, "[AI] KEY_REJECTED: x".into()).starts_with("[AI] KEY_REJECTED"));
    }

    /// OpenAI's sign-in service, as far as these tests need it: it answers
    /// each path from `answers`, and keeps the forms it got.
    struct Service {
        base: String,
        forms: Arc<Mutex<Vec<(String, std::collections::HashMap<String, String>)>>>,
        answers: Arc<Mutex<std::collections::HashMap<String, (u16, Value)>>>,
    }

    impl Service {
        async fn start() -> Service {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let s = Service { base, forms: Arc::default(), answers: Arc::default() };
            let (forms, answers) = (s.forms.clone(), s.answers.clone());
            tokio::spawn(async move {
                while let Ok((mut c, _)) = listener.accept().await {
                    let (forms, answers) = (forms.clone(), answers.clone());
                    tokio::spawn(async move {
                        let mut got = Vec::new();
                        let body = loop {
                            if c.read_buf(&mut got).await.unwrap_or(0) == 0 {
                                return;
                            }
                            let text = String::from_utf8_lossy(&got).to_string();
                            let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                            let len = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap())).unwrap_or(0);
                            if body.len() >= len {
                                break body.to_string();
                            }
                        };
                        let path = String::from_utf8_lossy(&got).split(' ').nth(1).unwrap().to_string();
                        forms.lock().unwrap().push((path.clone(), query(&format!("http://x/?{body}"))));
                        let (status, v) = answers.lock().unwrap().get(&path).cloned().unwrap_or((404, json!({})));
                        let v = v.to_string();
                        let _ = c.write_all(format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{v}", v.len()).as_bytes()).await;
                    });
                }
            });
            s
        }

        fn auth(&self) -> Auth {
            Auth { client: net::client(&self.base, &Via::Direct).unwrap(), base: self.base.clone() }
        }

        fn answer(&self, path: &str, status: u16, v: Value) {
            self.answers.lock().unwrap().insert(path.into(), (status, v));
        }

        fn asked(&self, path: &str) -> usize {
            self.forms.lock().unwrap().iter().filter(|(p, _)| p == path).count()
        }

        fn last(&self, path: &str) -> std::collections::HashMap<String, String> {
            self.forms.lock().unwrap().iter().rev().find(|(p, _)| p == path).unwrap().1.clone()
        }
    }

    fn id_token(key: &RsaKeypair, claims: &Value) -> String {
        use russh::keys::ssh_key::{HashAlg, Signature};
        use russh::keys::signature::Signer;
        let part = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
        let signed = format!("{}.{}", part(&json!({"alg": "RS256", "kid": "k1"})), part(claims));
        let signature: Signature = Signer::try_sign(&(key, Some(HashAlg::Sha256)), signed.as_bytes()).unwrap();
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature.as_bytes()))
    }

    /// The browser: goes back to the app as OpenAI sends it.
    fn go_back(redirect: String, with: String) {
        tokio::spawn(async move {
            let to = reqwest::Url::parse(&redirect).unwrap();
            // A connection a browser opens ahead and never uses.
            let _idle = TcpStream::connect(("127.0.0.1", to.port().unwrap())).await.unwrap();
            let mut c = TcpStream::connect(("127.0.0.1", to.port().unwrap())).await.unwrap();
            c.write_all(format!("GET {}?{with} HTTP/1.1\r\nhost: x\r\n\r\n", to.path()).as_bytes()).await.unwrap();
            let mut got = String::new();
            c.read_to_string(&mut got).await.unwrap();
            assert!(got.starts_with("HTTP/1.1 200 OK") && got.contains("close this tab"), "{got}");
        });
    }

    #[tokio::test]
    async fn signing_in_renewing_and_signing_out() {
        let _alone = crate::ai::SHARED_STORE_TEST.lock().await;
        // A profile no other test closes.
        let g = 1_000_000;
        *shared().store.lock().unwrap() = Some(Store::for_tests_at(g));
        let service = Service::start().await;
        let auth = service.auth();
        let key = RsaKeypair::random(&mut rand::rng(), 2048).unwrap();
        let number = |m: &russh::keys::ssh_key::Mpint| URL_SAFE_NO_PAD.encode(m.as_positive_bytes().unwrap());
        service.answer(KEYS, 200, json!({"keys": [{"kid": "k1", "kty": "RSA", "alg": "RS256", "use": "sig", "n": number(key.public().n()), "e": number(key.public().e())}]}));
        let claims = |aud: &str, nonce: &str, sub: &str| json!({"iss": ISSUER, "aud": aud, "sub": sub, "nonce": nonce, "exp": store::now() + 3600, "email": "a@example.com"});
        let tokens = |n: u32, id: Option<String>, scope: &str| json!({"access_token": format!("at-{n}"), "refresh_token": format!("rt-{n}"), "id_token": id, "token_type": "Bearer", "expires_in": 3600, "scope": scope});

        // The first sign-in adds a provider.
        let open = |url: &str| {
            let q = query(url);
            assert_eq!(q["client_id"], NEW_CLIENT);
            service.answer(TOKEN, 200, tokens(1, Some(id_token(&key, &claims("oaiapp_1", &q["nonce"], "user-1"))), SCOPES));
            go_back(q["redirect_uri"].clone(), format!("code=c1&state={}&client_id=oaiapp_1", q["state"]));
            Ok(())
        };
        let (id, welcome) = sign_in(&auth, g, None, Route::Direct, open).await.unwrap();
        assert!(welcome);
        let sent = service.last(TOKEN);
        assert_eq!((sent["grant_type"].as_str(), sent["client_id"].as_str(), sent["code"].as_str(), sent["resource"].as_str()), ("authorization_code", "oaiapp_1", "c1", API));
        let row = with_store_at(g, move |s| s.provider(id)).await.unwrap();
        assert_eq!((row.view.kind, row.view.base_url.as_str(), row.view.has_key), (Kind::ChatGpt, API, true));
        assert!(row.key.is_none(), "the tokens aren't an API key");
        assert_eq!(row.view.account.as_ref().unwrap().email.as_deref(), Some("a@example.com"));

        // The token in use is good for an hour: nothing is asked.
        let before = service.asked(TOKEN);
        assert_eq!(*access_token(&auth, g, id, None).await.unwrap(), "at-1");
        assert_eq!(service.asked(TOKEN), before);

        // OpenAI refused it: several requests at once renew it once.
        service.answer(TOKEN, 200, tokens(2, None, SCOPES));
        let refused = Zeroizing::new("at-1".to_string());
        let (a, b, c) = tokio::join!(access_token(&auth, g, id, Some(&refused)), access_token(&auth, g, id, Some(&refused)), access_token(&auth, g, id, Some(&refused)));
        assert_eq!([&**a.as_ref().unwrap(), &**b.as_ref().unwrap(), &**c.as_ref().unwrap()], ["at-2"; 3]);
        assert_eq!(service.asked(TOKEN), before + 1);
        let sent = service.last(TOKEN);
        assert_eq!((sent["grant_type"].as_str(), sent["refresh_token"].as_str()), ("refresh_token", "rt-1"));
        assert!(!sent.contains_key("scope"));
        // The run goes on: its provider is as it was.
        let now = with_store_at(g, move |s| s.provider(id)).await.unwrap();
        assert_eq!(run::provider_changed_for_tests(&row, Some(&now)), Some("consent for the chat's provider was withdrawn"), "none was given yet");
        with_store_at(g, move |s| s.set_consent(id, Some(1))).await.unwrap();
        let now = with_store_at(g, move |s| s.provider(id)).await.unwrap();
        assert_eq!(run::provider_changed_for_tests(&row, Some(&now)), None);

        // About to end, with OpenAI out of reach: the old one still works.
        let soon = move |left: i64| {
            with_store_at(g, move |s| {
                let a = s.chatgpt_account(id)?.unwrap();
                s.set_chatgpt_account(id, &ChatGptAccount { expires_at: store::now() + left, ..a })
            })
        };
        soon(120).await.unwrap();
        service.answer(TOKEN, 503, json!({}));
        assert_eq!(*access_token(&auth, g, id, None).await.unwrap(), "at-2");
        soon(0).await.unwrap();
        let e = access_token(&auth, g, id, None).await.unwrap_err();
        assert!(e.starts_with("[AI] CHATGPT_FAILED") && !e.contains("rt-2"), "{e}");

        // The session is over: signed out here, and the account is remembered.
        service.answer(TOKEN, 400, json!({"error": {"code": "refresh_token_expired", "message": "rt-2 expired"}}));
        assert_eq!(access_token(&auth, g, id, None).await.unwrap_err(), SIGN_IN);
        let now = with_store_at(g, move |s| s.provider(id)).await.unwrap();
        assert!(!now.view.has_key);
        assert_eq!(run::provider_changed_for_tests(&row, Some(&now)), Some("the ChatGPT sign-in ended"));

        // Signing in again keeps the client id. Another account is refused.
        let again = |sub: &'static str| {
            let (service, key, tokens, claims) = (&service, &key, &tokens, &claims);
            move |url: &str| {
                let q = query(url);
                assert_eq!(q["client_id"], "oaiapp_1");
                service.answer(TOKEN, 200, tokens(3, Some(id_token(key, &claims("oaiapp_1", &q["nonce"], sub))), SCOPES));
                go_back(q["redirect_uri"].clone(), format!("code=c2&state={}", q["state"]));
                Ok(())
            }
        };
        assert!(sign_in(&auth, g, Some(id), Route::Direct, again("user-2")).await.unwrap_err().starts_with("[AI] CHATGPT_OTHER_ACCOUNT"));
        assert_eq!(sign_in(&auth, g, Some(id), Route::Direct, again("user-1")).await.unwrap(), (id, false));
        assert_eq!(*access_token(&auth, g, id, None).await.unwrap(), "at-3");

        // An answer signed with another key isn't believed.
        let other = RsaKeypair::random(&mut rand::rng(), 2048).unwrap();
        let forged = |url: &str| {
            let q = query(url);
            service.answer(TOKEN, 200, tokens(9, Some(id_token(&other, &claims("oaiapp_9", &q["nonce"], "user-9"))), SCOPES));
            go_back(q["redirect_uri"].clone(), format!("code=c9&state={}&client_id=oaiapp_9", q["state"]));
            Ok(())
        };
        assert!(sign_in(&auth, g, None, Route::Direct, forged).await.unwrap_err().contains("couldn't be verified"));

        // Signed out: OpenAI is told, and only the account stays.
        service.answer(REVOKE, 200, json!({}));
        assert!(sign_out(Some(&auth), g, id).await.unwrap());
        let sent = service.last(REVOKE);
        assert_eq!((sent["token"].as_str(), sent["token_type_hint"].as_str(), sent["client_id"].as_str()), ("rt-3", "refresh_token", "oaiapp_1"));
        let a = with_store_at(g, move |s| s.chatgpt_account(id)).await.unwrap().unwrap();
        assert!(a.id_token.is_none() && a.access_token.is_none() && a.refresh_token.is_none());
        assert_eq!((a.client_id.as_str(), a.subject.as_str()), ("oaiapp_1", "user-1"));
        assert_eq!(access_token(&auth, g, id, None).await.unwrap_err(), SIGN_IN);
        *shared().store.lock().unwrap() = None;
    }
}
