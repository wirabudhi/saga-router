//! CodeBuddy (Tencent) gateway quirks.
//!
//! - Static IDE headers and per-request ids the gateway requires.
//! - Request shape (always streamed; intl wants one leading system message
//!   and typed user content blocks).
//! - Error 6004 ("frequency limit") with a reset time → account cooldown.
//! - CN stream normalization (missing terminal `finish_reason`).
//!
//! The client's system prompt is always forwarded unchanged: Saga Router does
//! not rewrite prompts to get past the provider's filters.

use crate::fallback::MAX_RATE_LIMIT_COOLDOWN_MS;
use crate::time::parse_iso_to_epoch_ms;
use crate::upstream::ByteStream;
use crate::CoreError;
use bytes::Bytes;
use futures::StreamExt;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    /// `codebuddy-cn` → copilot.tencent.com
    Cn,
    /// `codebuddy-intl` → www.codebuddy.ai
    Intl,
}

/// Which CodeBuddy gateway a provider id talks to, if any.
pub fn variant(provider: &str) -> Option<Variant> {
    match provider {
        "codebuddy-cn" => Some(Variant::Cn),
        "codebuddy-intl" => Some(Variant::Intl),
        _ => None,
    }
}

/// Headers sent on every request.
pub fn static_headers(v: Variant) -> [(&'static str, &'static str); 6] {
    let (ua, ide) = match v {
        Variant::Cn => ("CLI/2.108.1 CodeBuddy/2.108.1", "CLI"),
        Variant::Intl => ("IDE/2.108.1 CodeBuddy/2.108.1", "IDE"),
    };
    [
        ("User-Agent", ua),
        ("X-Product", "SaaS"),
        ("X-IDE-Type", ide),
        ("X-IDE-Name", ide),
        ("x-requested-with", "XMLHttpRequest"),
        ("x-codebuddy-request", "1"),
    ]
}

/// Per-request ids the gateway's channel check requires; without them it
/// answers 400 / 11128 "request illegal".
pub fn request_id_headers() -> Vec<(String, String)> {
    let request_id = uuid::Uuid::new_v4().to_string();
    vec![
        ("X-Request-ID".into(), request_id.clone()),
        ("X-Conversation-ID".into(), uuid::Uuid::new_v4().to_string()),
        ("X-Conversation-Request-ID".into(), request_id.clone()),
        ("X-Conversation-Message-ID".into(), request_id),
    ]
}

/// Shape an OpenAI chat body the way the CodeBuddy executors do.
///
/// Both variants: stream is forced (`transport.forceStream`, handled by the
/// pipeline) and reasoning params mirror the official client
/// (`reasoning_effort` none/off is dropped; any other value adds
/// `reasoning_summary: "auto"`).
///
/// Intl only: the gateway rejects the plain OpenAI shape (11101), so all
/// system/developer prompts are merged into one leading system message and
/// string user content becomes typed text blocks.
pub fn shape_body(v: Variant, body: &mut Value) {
    let Some(obj) = body.as_object_mut() else { return };
    obj.insert("stream".into(), Value::Bool(true));

    match obj.get("reasoning_effort").and_then(Value::as_str) {
        Some("none") | Some("off") => {
            obj.remove("reasoning_effort");
        }
        Some(_) => {
            obj.insert("reasoning_summary".into(), json!("auto"));
        }
        None => {}
    }

    if v == Variant::Intl {
        let source = match obj.get("messages") {
            Some(Value::Array(m)) => m.clone(),
            _ => Vec::new(),
        };
        obj.insert("messages".into(), Value::Array(intl_messages(&source)));
    }
}

fn is_system_role(m: &Value) -> bool {
    matches!(m.get("role").and_then(Value::as_str), Some("system") | Some("developer"))
}

fn flatten_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .map(|b| b.get("text").and_then(Value::as_str).unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn intl_messages(source: &[Value]) -> Vec<Value> {
    let system_texts: Vec<String> = source
        .iter()
        .filter(|m| m.is_object() && is_system_role(m))
        .map(|m| flatten_text(m.get("content")))
        .filter(|t| !t.is_empty())
        .collect();
    let system = if system_texts.is_empty() {
        "You are CodeBuddy Code.".to_string()
    } else {
        system_texts.join("\n\n")
    };

    let mut out = vec![json!({ "role": "system", "content": system })];
    for m in source {
        if !m.is_object() || is_system_role(m) {
            continue;
        }
        let mut m = m.clone();
        if m.get("role").and_then(Value::as_str) == Some("user") {
            if let Some(Value::String(text)) = m.get("content").cloned() {
                m["content"] = json!([{ "type": "text", "text": text }]);
            }
        }
        out.push(m);
    }
    out
}

/// A CodeBuddy frequency-limit error (code 6004).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimit {
    pub message: String,
    /// When the quota resets, if the message names a time.
    pub resets_at_ms: Option<i64>,
}

impl RateLimit {
    /// Cooldown for this account: rest until the announced reset, capped at
    /// 30 minutes. `None` when the reset is already past.
    pub fn cooldown_ms(&self, now_ms: i64) -> Option<u64> {
        let reset = self.resets_at_ms?;
        (reset > now_ms).then(|| ((reset - now_ms) as u64).min(MAX_RATE_LIMIT_COOLDOWN_MS))
    }
}

fn limit_text_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)超出频率限制|frequency limit|限额").expect("valid regex"))
}

fn reset_time_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(\d{4}-\d{2}-\d{2})\s+(\d{2}:\d{2}:\d{2})(?:\s*UTC\+?([0-9:]+))?")
            .expect("valid regex")
    })
}

/// Recognize a 6004 / frequency-limit error body, whatever the HTTP status:
/// the gateway reports it as a client error, but it means "this account is
/// out of quota", so it is treated as a 429.
pub fn parse_rate_limit(body_text: &str) -> Option<RateLimit> {
    let data: Value = serde_json::from_str(body_text).ok()?;
    let msg = ["msg", "message"]
        .iter()
        .find_map(|k| data.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))
        .or_else(|| data.pointer("/error/message").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();

    let is_6004 = data.get("code").and_then(Value::as_i64) == Some(6004);
    if !is_6004 && !limit_text_re().is_match(&msg) {
        return None;
    }

    let resets_at_ms = reset_time_re().captures(&msg).and_then(|c| {
        let tz = match c.get(3).map(|m| m.as_str()) {
            None => "+08:00".to_string(),
            Some(t) if t.contains(':') => format!("+{t}"),
            Some(t) => format!("+{t:0>2}:00"),
        };
        parse_iso_to_epoch_ms(&format!("{}T{}{}", &c[1], &c[2], tz))
    });

    Some(RateLimit {
        message: if msg.is_empty() { "CodeBuddy frequency limit (6004)".into() } else { msg },
        resets_at_ms,
    })
}

/// Rate-limit details carried by an upstream error, if it is a 6004.
pub fn rate_limit_from_error(err: &CoreError) -> Option<RateLimit> {
    match err {
        CoreError::Upstream { body: Some(b), .. } => parse_rate_limit(b),
        _ => None,
    }
}

// ── CN stream normalization ─────────────────────────────

/// Line-level state machine for the CN gateway's SSE quirks:
/// `finish_reason: ""` is rewritten to `null`, and when the stream ends with
/// `[DONE]` while choices are still open (no finish_reason seen), a terminal
/// chunk with `stop`/`tool_calls` is synthesized so clients see a clean end.
#[derive(Default)]
pub struct CnStreamNormalizer {
    /// Open choices in first-seen order: (index, tool call seen).
    open: Vec<(u64, bool)>,
    finished: Vec<u64>,
    last_chunk: Option<Value>,
    usage: Option<Value>,
    error_seen: bool,
    done_seen: bool,
}

impl CnStreamNormalizer {
    /// Process one line (without its trailing `\n`); returns bytes to emit.
    pub fn process_line(&mut self, line: &str) -> String {
        if self.done_seen {
            return String::new();
        }
        let trimmed = line.trim();
        if trimmed == "event: error" {
            self.error_seen = true;
        }
        let Some(data) = trimmed.strip_prefix("data:").map(str::trim) else {
            return format!("{line}\n");
        };

        if data == "[DONE]" {
            self.done_seen = true;
            let mut out = String::new();
            if !self.error_seen && !self.open.is_empty() {
                let last = self.last_chunk.clone().unwrap_or(Value::Null);
                let choices: Vec<Value> = self
                    .open
                    .iter()
                    .map(|(index, tool)| {
                        json!({
                            "index": index,
                            "delta": {},
                            "finish_reason": if *tool { "tool_calls" } else { "stop" },
                        })
                    })
                    .collect();
                let mut terminal = Map::new();
                terminal.insert("id".into(), last.get("id").cloned().unwrap_or(Value::Null));
                terminal.insert("model".into(), last.get("model").cloned().unwrap_or(Value::Null));
                terminal.insert("created".into(), last.get("created").cloned().unwrap_or(Value::Null));
                terminal.insert("object".into(), json!("chat.completion.chunk"));
                terminal.insert("choices".into(), Value::Array(choices));
                if let Some(u) = &self.usage {
                    terminal.insert("usage".into(), u.clone());
                }
                out.push_str(&format!("data: {}\n\n", Value::Object(terminal)));
            }
            out.push_str("data: [DONE]\n\n");
            return out;
        }

        let Ok(mut chunk) = serde_json::from_str::<Value>(data) else {
            return format!("{line}\n");
        };
        if chunk.get("error").is_some() || chunk.get("type").and_then(Value::as_str) == Some("error") {
            self.error_seen = true;
        }
        if let Some(u) = chunk.get("usage").filter(|u| !u.is_null()) {
            self.usage = Some(u.clone());
        }

        let mut changed = false;
        let mut remember = false;
        if let Some(choices) = chunk.get_mut("choices").and_then(Value::as_array_mut) {
            for (position, choice) in choices.iter_mut().enumerate() {
                if !choice.is_object() {
                    continue;
                }
                let index = choice.get("index").and_then(Value::as_u64).unwrap_or(position as u64);
                if choice.get("finish_reason").and_then(Value::as_str) == Some("") {
                    choice["finish_reason"] = Value::Null;
                    changed = true;
                }
                let finished = choice
                    .get("finish_reason")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
                if finished {
                    if !self.finished.contains(&index) {
                        self.finished.push(index);
                    }
                    self.open.retain(|(i, _)| *i != index);
                } else if choice.get("delta").is_some() && !self.finished.contains(&index) {
                    let has_tool = choice
                        .pointer("/delta/tool_calls")
                        .and_then(Value::as_array)
                        .is_some_and(|a| !a.is_empty());
                    match self.open.iter_mut().find(|(i, _)| *i == index) {
                        Some(entry) => entry.1 = entry.1 || has_tool,
                        None => self.open.push((index, has_tool)),
                    }
                    remember = true;
                }
            }
        }
        if remember {
            self.last_chunk = Some(chunk.clone());
        }
        if changed {
            format!("data: {chunk}\n")
        } else {
            format!("{line}\n")
        }
    }
}

/// Wrap an upstream SSE byte stream with [`CnStreamNormalizer`].
pub fn normalize_cn_stream(upstream: ByteStream) -> ByteStream {
    struct State {
        upstream: ByteStream,
        buffer: Vec<u8>,
        norm: CnStreamNormalizer,
        ended: bool,
    }

    fn drain_lines(state: &mut State, flush: bool) -> String {
        let mut out = String::new();
        while let Some(pos) = state.buffer.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = state.buffer.drain(..=pos).collect();
            let text = String::from_utf8_lossy(&line[..line.len() - 1]);
            out.push_str(&state.norm.process_line(&text));
        }
        if flush && !state.buffer.is_empty() {
            let rest = std::mem::take(&mut state.buffer);
            out.push_str(&state.norm.process_line(&String::from_utf8_lossy(&rest)));
        }
        out
    }

    let state = State { upstream, buffer: Vec::new(), norm: CnStreamNormalizer::default(), ended: false };
    Box::new(Box::pin(futures::stream::unfold(state, |mut state| async move {
        loop {
            if state.ended {
                return None;
            }
            match state.upstream.next().await {
                Some(Ok(bytes)) => {
                    state.buffer.extend_from_slice(&bytes);
                    let out = drain_lines(&mut state, false);
                    if !out.is_empty() {
                        return Some((Ok(Bytes::from(out)), state));
                    }
                }
                Some(Err(e)) => {
                    state.ended = true;
                    return Some((Err(e), state));
                }
                None => {
                    state.ended = true;
                    let out = drain_lines(&mut state, true);
                    if out.is_empty() {
                        return None;
                    }
                    return Some((Ok(Bytes::from(out)), state));
                }
            }
        }
    })))
}

// ── OAuth token refresh ─────────────────────────────────────────────────────

/// Refresh this long before the access token expires.
pub const REFRESH_EARLY_MS: i64 = 5 * 60 * 1000;

/// A fresh access token from the refresh endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshedToken {
    pub access_token: String,
    /// Present when the gateway rotated the refresh token.
    pub refresh_token: Option<String>,
    pub expires_in_s: Option<u64>,
}

/// `scheme://host[:port]` of a URL.
fn origin_of(url: &str) -> Option<&str> {
    let scheme_end = url.find("://")? + 3;
    let host_end = url[scheme_end..].find('/').map(|i| scheme_end + i).unwrap_or(url.len());
    (host_end > scheme_end).then(|| &url[..host_end])
}

/// Refresh endpoint for a provider whose chat base URL is `base_url`
/// (default: the variant's own gateway).
pub fn refresh_url(v: Variant, base_url: Option<&str>) -> String {
    let default = match v {
        Variant::Cn => "https://copilot.tencent.com",
        Variant::Intl => "https://www.codebuddy.ai",
    };
    let origin = base_url.and_then(origin_of).unwrap_or(default);
    format!("{origin}/v2/plugin/auth/token/refresh")
}

/// Exchange a refresh token for a new access token. The refresh token goes
/// in the `X-Refresh-Token` header; the answer is `{code: 0, data: {...}}`.
pub async fn refresh_token(
    client: &reqwest::Client,
    v: Variant,
    base_url: Option<&str>,
    refresh_token: &str,
) -> Result<RefreshedToken, CoreError> {
    let url = refresh_url(v, base_url);
    let domain = origin_of(&url).and_then(|o| o.split("://").nth(1)).unwrap_or("").to_string();
    let user_agent = match v {
        Variant::Cn => "CLI/2.63.2 CodeBuddy/2.63.2",
        Variant::Intl => "IDE/2.63.2 CodeBuddy/2.63.2",
    };
    let resp = client
        .post(&url)
        .timeout(std::time::Duration::from_secs(30))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("User-Agent", user_agent)
        .header("X-Requested-With", "XMLHttpRequest")
        .header("X-Domain", domain)
        .header("X-Refresh-Token", refresh_token)
        .header("X-Auth-Refresh-Source", "plugin")
        .header("X-Product", "SaaS")
        .body("{}")
        .send()
        .await
        .map_err(|e| CoreError::Transport(format!("token refresh: {e}")))?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(CoreError::upstream(status, format!("token refresh failed with HTTP {status}"), None));
    }
    let v: Value = serde_json::from_str(&text)
        .map_err(|_| CoreError::Protocol("token refresh: response is not JSON".into()))?;
    let code = v.get("code").and_then(Value::as_i64).unwrap_or(-1);
    let data = v.get("data").unwrap_or(&Value::Null);
    let access = data.get("accessToken").and_then(Value::as_str).filter(|s| !s.is_empty());
    match access {
        Some(access) if code == 0 => Ok(RefreshedToken {
            access_token: access.to_string(),
            refresh_token: data
                .get("refreshToken")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            expires_in_s: data.get("expiresIn").and_then(Value::as_u64),
        }),
        // Never echo the body: it may contain token material.
        _ => Err(CoreError::upstream(
            401,
            format!(
                "token refresh rejected (code {code}): {}",
                v.get("msg").and_then(Value::as_str).unwrap_or("no token returned")
            ),
            None,
        )),
    }
}

// ── Credit quota ────────────────────────────────────────────────────────────

/// One credit package of an account.
#[derive(Debug, Clone, PartialEq)]
pub struct CreditPack {
    /// `Monthly`, `Weekly 2`, `Bonus Pack 1`, …
    pub label: String,
    pub used: f64,
    pub total: f64,
    /// Next refill (recurring packs) or expiry (bonus packs).
    pub resets_at_ms: Option<i64>,
    /// Refills every cycle; otherwise a one-off bonus that expires.
    pub recurring: bool,
}

/// Billing endpoint for a provider whose chat base URL is `base_url`.
pub fn usage_url(v: Variant, base_url: Option<&str>) -> String {
    let default = match v {
        Variant::Cn => "https://copilot.tencent.com",
        Variant::Intl => "https://www.codebuddy.ai",
    };
    let origin = base_url.and_then(origin_of).unwrap_or(default);
    format!("{origin}/v2/billing/meter/get-user-resource")
}

/// A billing time: epoch seconds or milliseconds (number or digits), or a
/// date-time string. Strings without a zone are China time (UTC+8).
fn billing_time_ms(v: &Value) -> Option<i64> {
    let from_number = |n: f64| Some(if n < 1e12 { (n * 1000.0) as i64 } else { n as i64 });
    match v {
        Value::Number(n) => n.as_f64().and_then(from_number),
        Value::String(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => s.parse::<f64>().ok().and_then(from_number),
        Value::String(s) => {
            let t = s.trim();
            let zoned = t.len() > 19 && (t.ends_with('Z') || t.ends_with('z') || t[19..].contains(['+', '-']));
            let ms = parse_iso_to_epoch_ms(t)?;
            Some(if zoned { ms } else { ms - 8 * 3_600_000 })
        }
        _ => None,
    }
}

/// `*Precise` string when present, else the plain number.
fn amount(pack: &Value, precise: &str, plain: &str) -> f64 {
    let as_f64 = |v: &Value| match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    };
    pack.get(precise).and_then(as_f64).or_else(|| pack.get(plain).and_then(as_f64)).unwrap_or(0.0)
}

/// Credit packs from a `get-user-resource` answer. Refill packs (their
/// cycle ends more than two days before the resource expires) report the
/// current cycle; bonus packs report their lifetime balance.
pub fn parse_credit_packs(body: &Value) -> Result<Vec<CreditPack>, String> {
    let code = body.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code != 0 {
        return Err(format!("quota API answered code {code}"));
    }
    let accounts = body
        .pointer("/data/Response/Data/Accounts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    const REFILL_GAP_MS: i64 = 2 * 86_400_000;
    let cycle_end = |a: &Value| a.get("CycleEndTime").and_then(billing_time_ms);
    let is_refill = |a: &Value| match (cycle_end(a), a.get("DeductionEndTime").and_then(billing_time_ms)) {
        (Some(ce), Some(de)) => de - ce > REFILL_GAP_MS,
        _ => false,
    };
    let by_end = |a: &Value| cycle_end(a).unwrap_or(i64::MAX);
    let mut refills: Vec<&Value> = accounts.iter().filter(|a| is_refill(a)).collect();
    let mut bonuses: Vec<&Value> = accounts.iter().filter(|a| !is_refill(a)).collect();
    refills.sort_by_key(|a| by_end(a));
    bonuses.sort_by_key(|a| by_end(a));

    let mut packs = Vec::new();
    let mut seen: std::collections::HashMap<&str, u32> = Default::default();
    for a in refills {
        let days = match (a.get("CycleStartTime").and_then(billing_time_ms), cycle_end(a)) {
            (Some(s), Some(e)) => (e - s) as f64 / 86_400_000.0,
            _ => 30.0,
        };
        let base = if days <= 1.5 { "Daily" } else if days <= 10.0 { "Weekly" } else { "Monthly" };
        let n = seen.entry(base).or_default();
        *n += 1;
        packs.push(CreditPack {
            label: if *n == 1 { base.to_string() } else { format!("{base} {n}") },
            used: amount(a, "CycleCapacityUsedPrecise", "CycleCapacityUsed"),
            total: amount(a, "CycleCapacitySizePrecise", "CycleCapacitySize"),
            resets_at_ms: cycle_end(a),
            recurring: true,
        });
    }
    for (i, a) in bonuses.into_iter().enumerate() {
        packs.push(CreditPack {
            label: format!("Bonus Pack {}", i + 1),
            used: amount(a, "CapacityUsedPrecise", "CapacityUsed"),
            total: amount(a, "CapacitySizePrecise", "CapacitySize"),
            resets_at_ms: cycle_end(a),
            recurring: false,
        });
    }
    Ok(packs)
}

/// Ask the billing endpoint for an account's credit packs.
pub async fn fetch_credit_packs(
    client: &reqwest::Client,
    v: Variant,
    base_url: Option<&str>,
    token: &str,
) -> Result<Vec<CreditPack>, CoreError> {
    let mut req = client
        .post(usage_url(v, base_url))
        .timeout(std::time::Duration::from_secs(25))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .bearer_auth(token)
        .body("{}");
    for (k, val) in static_headers(v) {
        req = req.header(k, val);
    }
    let resp = req.send().await.map_err(|e| CoreError::Transport(format!("quota: {e}")))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        // The body is not echoed: keep error text free of account data.
        return Err(CoreError::upstream(status, format!("quota API answered HTTP {status}"), None));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|_| CoreError::Protocol("quota API: response is not JSON".into()))?;
    parse_credit_packs(&body).map_err(CoreError::Protocol)
}

#[cfg(test)]
mod tests {

    #[test]
    fn credit_packs_split_refill_and_bonus() {
        let body = json!({"code": 0, "data": {"Response": {"Data": {"Accounts": [
            {"CapacitySize": 1000, "CapacityUsed": 10,
             "CycleCapacitySizePrecise": "500.00", "CycleCapacityUsedPrecise": "6.54",
             "CycleStartTime": "2026-12-01 00:00:00", "CycleEndTime": "2026-12-31 23:59:59",
             "DeductionEndTime": 1830297600000_i64},
            {"CapacitySizePrecise": "250", "CapacityUsedPrecise": "100.5",
             "CycleStartTime": "2026-12-10 00:00:00", "CycleEndTime": "2027-01-10 00:00:00",
             "DeductionEndTime": "1799510400000"},
            {"CapacitySize": 50, "CapacityUsed": 0,
             "CycleStartTime": "2026-12-01 00:00:00", "CycleEndTime": "2026-12-20 00:00:00",
             "DeductionEndTime": "2026-12-20 00:00:00"}
        ]}}}});
        let packs = parse_credit_packs(&body).unwrap();
        let labels: Vec<_> = packs.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels, ["Monthly", "Bonus Pack 1", "Bonus Pack 2"]);
        assert_eq!((packs[0].used, packs[0].total, packs[0].recurring), (6.54, 500.0, true));
        assert_eq!((packs[1].used, packs[1].total, packs[1].recurring), (0.0, 50.0, false));
        assert_eq!((packs[2].used, packs[2].total), (100.5, 250.0));
        // 2026-12-31 23:59:59 China time = 15:59:59 UTC.
        assert_eq!(packs[0].resets_at_ms, parse_iso_to_epoch_ms("2026-12-31T15:59:59Z"));
        assert!(parse_credit_packs(&json!({"code": 11, "msg": "x"})).is_err());
        assert_eq!(parse_credit_packs(&json!({"code": 0, "data": {}})).unwrap(), vec![]);
        assert_eq!(usage_url(Variant::Cn, None), "https://copilot.tencent.com/v2/billing/meter/get-user-resource");
    }

    #[test]
    fn refresh_urls() {
        use super::{refresh_url, Variant};
        assert_eq!(refresh_url(Variant::Cn, None), "https://copilot.tencent.com/v2/plugin/auth/token/refresh");
        assert_eq!(refresh_url(Variant::Intl, None), "https://www.codebuddy.ai/v2/plugin/auth/token/refresh");
        assert_eq!(
            refresh_url(Variant::Cn, Some("http://127.0.0.1:9000/v2")),
            "http://127.0.0.1:9000/v2/plugin/auth/token/refresh"
        );
        assert_eq!(refresh_url(Variant::Cn, Some("garbage")), "https://copilot.tencent.com/v2/plugin/auth/token/refresh");
    }

    use super::*;

    #[test]
    fn variants() {
        assert_eq!(variant("codebuddy-cn"), Some(Variant::Cn));
        assert_eq!(variant("codebuddy-intl"), Some(Variant::Intl));
        assert_eq!(variant("openai"), None);
    }

    #[test]
    fn static_headers_differ_per_variant() {
        assert_eq!(static_headers(Variant::Cn)[0].1, "CLI/2.108.1 CodeBuddy/2.108.1");
        assert_eq!(static_headers(Variant::Intl)[2], ("X-IDE-Type", "IDE"));
    }

    #[test]
    fn request_ids_share_the_request_id() {
        let h = request_id_headers();
        assert_eq!(h[0].1, h[2].1);
        assert_eq!(h[0].1, h[3].1);
        assert_ne!(h[0].1, h[1].1);
    }

    #[test]
    fn reasoning_none_is_dropped_and_effort_adds_summary() {
        let mut b = json!({"messages": [], "reasoning_effort": "none", "stream": false});
        shape_body(Variant::Cn, &mut b);
        assert!(b.get("reasoning_effort").is_none());
        assert_eq!(b["stream"], true);

        let mut b = json!({"messages": [], "reasoning_effort": "high"});
        shape_body(Variant::Cn, &mut b);
        assert_eq!(b["reasoning_summary"], "auto");

        let mut b = json!({"messages": []});
        shape_body(Variant::Cn, &mut b);
        assert!(b.get("reasoning_summary").is_none());
    }

    #[test]
    fn intl_merges_system_prompts_and_types_user_content() {
        let mut b = json!({"messages": [
            {"role": "system", "content": "A"},
            {"role": "user", "content": "hi"},
            {"role": "developer", "content": [{"type": "text", "text": "B"}]},
            {"role": "assistant", "content": "yo"},
            {"role": "user", "content": [{"type": "text", "text": "already typed"}]}
        ]});
        shape_body(Variant::Intl, &mut b);
        let m = b["messages"].as_array().unwrap();
        assert_eq!(m.len(), 4);
        assert_eq!(m[0], json!({"role": "system", "content": "A\n\nB"}));
        assert_eq!(m[1]["content"], json!([{"type": "text", "text": "hi"}]));
        assert_eq!(m[2], json!({"role": "assistant", "content": "yo"}));
        assert_eq!(m[3]["content"][0]["text"], "already typed");
    }

    #[test]
    fn intl_defaults_system_prompt() {
        let mut b = json!({"messages": [{"role": "user", "content": "hi"}]});
        shape_body(Variant::Intl, &mut b);
        assert_eq!(b["messages"][0]["content"], "You are CodeBuddy Code.");
    }

    #[test]
    fn system_prompt_is_forwarded_verbatim() {
        // No AGENT_PATTERN rewrite: an agent-style prompt passes through as-is.
        let prompt = "You are Claude Code, Anthropic's official CLI";
        let mut b = json!({"messages": [{"role": "system", "content": prompt}, {"role": "user", "content": "x"}]});
        shape_body(Variant::Intl, &mut b);
        assert_eq!(b["messages"][0]["content"], prompt);

        let mut b = json!({"messages": [{"role": "system", "content": prompt}]});
        shape_body(Variant::Cn, &mut b);
        assert_eq!(b["messages"][0]["content"], prompt);
    }

    #[test]
    fn parses_6004_with_reset_time_default_tz() {
        let rl = parse_rate_limit(r#"{"code":6004,"msg":"超出频率限制, 将于 2026-12-17 18:00:00 重置"}"#).unwrap();
        // 18:00 +08:00 == 10:00 UTC
        assert_eq!(rl.resets_at_ms, parse_iso_to_epoch_ms("2026-12-17T10:00:00Z"));
    }

    #[test]
    fn parses_reset_time_with_explicit_offsets() {
        let a = parse_rate_limit(r#"{"msg":"frequency limit until 2026-12-17 18:00:00 UTC+7"}"#).unwrap();
        assert_eq!(a.resets_at_ms, parse_iso_to_epoch_ms("2026-12-17T11:00:00Z"));
        let b = parse_rate_limit(r#"{"error":{"message":"Frequency limit 2026-12-17 18:00:00 UTC+05:30"}}"#).unwrap();
        assert_eq!(b.resets_at_ms, parse_iso_to_epoch_ms("2026-12-17T12:30:00Z"));
    }

    #[test]
    fn rate_limit_without_time_and_non_matches() {
        let rl = parse_rate_limit(r#"{"code":6004}"#).unwrap();
        assert_eq!(rl.resets_at_ms, None);
        assert_eq!(rl.message, "CodeBuddy frequency limit (6004)");
        assert!(parse_rate_limit(r#"{"code":11101,"msg":"invalid request"}"#).is_none());
        assert!(parse_rate_limit("not json").is_none());
    }

    #[test]
    fn cooldown_is_capped_and_ignores_past_resets() {
        let rl = RateLimit { message: String::new(), resets_at_ms: Some(10_000) };
        assert_eq!(rl.cooldown_ms(4_000), Some(6_000));
        assert_eq!(rl.cooldown_ms(20_000), None);
        let far = RateLimit { message: String::new(), resets_at_ms: Some(i64::MAX / 2) };
        assert_eq!(far.cooldown_ms(0), Some(MAX_RATE_LIMIT_COOLDOWN_MS));
    }

    fn run(lines: &[&str]) -> String {
        let mut n = CnStreamNormalizer::default();
        lines.iter().map(|l| n.process_line(l)).collect()
    }

    #[test]
    fn cn_stream_rewrites_empty_finish_reason() {
        let out = run(&[r#"data: {"id":"1","choices":[{"index":0,"delta":{"content":"hi"},"finish_reason":""}]}"#]);
        assert!(out.contains(r#""finish_reason":null"#), "{out}");
    }

    #[test]
    fn cn_stream_synthesizes_terminal_chunk_for_open_choices() {
        let out = run(&[
            r#"data: {"id":"c1","model":"glm","created":7,"choices":[{"index":0,"delta":{"tool_calls":[{"id":"t"}]}}]}"#,
            "",
            r#"data: {"id":"c1","choices":[],"usage":{"total_tokens":3}}"#,
            "data: [DONE]",
            r#"data: {"ignored":"after done"}"#,
        ]);
        let terminal = out
            .lines()
            .find(|l| l.contains("chat.completion.chunk"))
            .expect("terminal chunk");
        let v: Value = serde_json::from_str(terminal.trim_start_matches("data: ")).unwrap();
        assert_eq!(v["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(v["id"], "c1");
        assert_eq!(v["usage"]["total_tokens"], 3);
        assert!(out.ends_with("data: [DONE]\n\n"));
        assert!(!out.contains("after done"));
    }

    #[test]
    fn cn_stream_no_terminal_when_finished_or_errored() {
        let finished = run(&[
            r#"data: {"choices":[{"index":0,"delta":{"content":"a"}}]}"#,
            r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
            "data: [DONE]",
        ]);
        assert!(!finished.contains("chat.completion.chunk"));

        let errored = run(&[
            r#"data: {"choices":[{"index":0,"delta":{"content":"a"}}]}"#,
            "event: error",
            "data: [DONE]",
        ]);
        assert!(!errored.contains("chat.completion.chunk"));
    }

    #[tokio::test]
    async fn cn_stream_wrapper_handles_split_chunks() {
        let parts: Vec<Result<Bytes, CoreError>> = vec![
            Ok(Bytes::from_static(b"data: {\"choices\":[{\"index\":0,\"del")),
            Ok(Bytes::from_static(b"ta\":{\"content\":\"\xe4\xbd")),
            Ok(Bytes::from_static(b"\xa0\"},\"finish_reason\":\"\"}]}\n\ndata: [DONE]")),
        ];
        let stream: ByteStream = Box::new(futures::stream::iter(parts));
        let out: Vec<u8> = normalize_cn_stream(stream)
            .map(|r| r.unwrap().to_vec())
            .concat()
            .await;
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("你"), "multibyte char survives splits: {text}");
        assert!(text.contains(r#""finish_reason":null"#));
        assert!(text.contains("\"finish_reason\":\"stop\""), "terminal synthesized: {text}");
        assert!(text.ends_with("data: [DONE]\n\n"));
    }
}
