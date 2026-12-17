//! Reading OpenAI-style SSE chat streams: fold one into a single JSON
//! completion, or pass one through while noting its token usage.

use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::{Bytes, BytesMut};
use futures::stream::Stream;
use futures::StreamExt;
use serde_json::{json, Map, Value};

use crate::error::CoreError;
use crate::upstream::{extract_message, ByteStream};

/// Token counts reported by the upstream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

impl Usage {
    pub fn from_json(v: &Value) -> Option<Usage> {
        let u = v.get("usage").filter(|u| u.is_object())?;
        Some(Usage {
            prompt_tokens: u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0),
            completion_tokens: u.get("completion_tokens").and_then(Value::as_u64).unwrap_or(0),
        })
    }
}

/// Splits a byte stream into lines without breaking multibyte characters.
#[derive(Default)]
struct Lines {
    buf: BytesMut,
}

impl Lines {
    fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }

    fn next_line(&mut self) -> Option<Bytes> {
        let pos = self.buf.iter().position(|b| *b == b'\n')?;
        let mut line = self.buf.split_to(pos + 1).freeze();
        line.truncate(line.len() - 1);
        if line.last() == Some(&b'\r') {
            line.truncate(line.len() - 1);
        }
        Some(line)
    }

    fn rest(&mut self) -> Option<Bytes> {
        (!self.buf.is_empty()).then(|| self.buf.split().freeze())
    }
}

/// The JSON payload of an SSE `data:` line; `None` for other lines and `[DONE]`.
fn data_json(line: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(line).ok()?;
    let data = text.strip_prefix("data:")?.trim();
    if data.is_empty() || data == "[DONE]" {
        return None;
    }
    serde_json::from_str(data).ok()
}

#[derive(Default)]
struct ToolCall {
    id: Option<String>,
    kind: Option<String>,
    name: String,
    arguments: String,
}

#[derive(Default)]
struct Choice {
    role: Option<String>,
    content: String,
    reasoning: String,
    tool_calls: Vec<(u64, ToolCall)>,
    finish_reason: Option<Value>,
}

#[derive(Default)]
struct Folder {
    id: Option<Value>,
    created: Option<Value>,
    model: Option<Value>,
    system_fingerprint: Option<Value>,
    choices: Vec<(u64, Choice)>,
    usage: Option<Value>,
}

impl Folder {
    fn add(&mut self, chunk: &Value) -> Result<(), CoreError> {
        if let Some(err) = chunk.get("error") {
            let message = extract_message(chunk)
                .or_else(|| err.as_str().map(str::to_string))
                .unwrap_or_else(|| "upstream stream error".into());
            let status = err.get("code").and_then(Value::as_u64).filter(|c| (400..600).contains(c));
            return Err(CoreError::upstream(status.unwrap_or(502) as u16, message, Some(chunk.to_string())));
        }
        for (slot, key) in [
            (&mut self.id, "id"),
            (&mut self.created, "created"),
            (&mut self.model, "model"),
            (&mut self.system_fingerprint, "system_fingerprint"),
        ] {
            if slot.is_none() {
                *slot = chunk.get(key).filter(|v| !v.is_null()).cloned();
            }
        }
        if let Some(u) = chunk.get("usage").filter(|u| u.is_object()) {
            self.usage = Some(u.clone());
        }
        for c in chunk.get("choices").and_then(Value::as_array).into_iter().flatten() {
            let index = c.get("index").and_then(Value::as_u64).unwrap_or(0);
            let choice = match self.choices.iter().position(|(i, _)| *i == index) {
                Some(p) => &mut self.choices[p].1,
                None => {
                    self.choices.push((index, Choice::default()));
                    &mut self.choices.last_mut().unwrap().1
                }
            };
            if let Some(fr) = c.get("finish_reason").filter(|f| f.as_str().is_some_and(|s| !s.is_empty())) {
                choice.finish_reason = Some(fr.clone());
            }
            let Some(delta) = c.get("delta").or_else(|| c.get("message")) else { continue };
            if let Some(r) = delta.get("role").and_then(Value::as_str) {
                choice.role = Some(r.to_string());
            }
            if let Some(s) = delta.get("content").and_then(Value::as_str) {
                choice.content.push_str(s);
            }
            for key in ["reasoning_content", "reasoning"] {
                if let Some(s) = delta.get(key).and_then(Value::as_str) {
                    choice.reasoning.push_str(s);
                }
            }
            for tc in delta.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
                let ti = tc.get("index").and_then(Value::as_u64).unwrap_or(choice.tool_calls.len() as u64);
                let call = match choice.tool_calls.iter().position(|(i, _)| *i == ti) {
                    Some(p) => &mut choice.tool_calls[p].1,
                    None => {
                        choice.tool_calls.push((ti, ToolCall::default()));
                        &mut choice.tool_calls.last_mut().unwrap().1
                    }
                };
                if let Some(id) = tc.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    call.id = Some(id.to_string());
                }
                if let Some(k) = tc.get("type").and_then(Value::as_str) {
                    call.kind = Some(k.to_string());
                }
                if let Some(f) = tc.get("function") {
                    if let Some(n) = f.get("name").and_then(Value::as_str) {
                        call.name.push_str(n);
                    }
                    if let Some(a) = f.get("arguments").and_then(Value::as_str) {
                        call.arguments.push_str(a);
                    }
                }
            }
        }
        Ok(())
    }

    fn finish(mut self, fallback_model: &str) -> Value {
        self.choices.sort_by_key(|(i, _)| *i);
        let choices: Vec<Value> = self
            .choices
            .into_iter()
            .map(|(index, c)| {
                let mut message = Map::new();
                message.insert("role".into(), json!(c.role.unwrap_or_else(|| "assistant".into())));
                let has_tools = !c.tool_calls.is_empty();
                message.insert(
                    "content".into(),
                    if c.content.is_empty() && has_tools { Value::Null } else { json!(c.content) },
                );
                if !c.reasoning.is_empty() {
                    message.insert("reasoning_content".into(), json!(c.reasoning));
                }
                if has_tools {
                    let mut calls = c.tool_calls;
                    calls.sort_by_key(|(i, _)| *i);
                    let calls: Vec<Value> = calls
                        .into_iter()
                        .map(|(_, t)| {
                            json!({
                                "id": t.id.unwrap_or_default(),
                                "type": t.kind.unwrap_or_else(|| "function".into()),
                                "function": { "name": t.name, "arguments": t.arguments },
                            })
                        })
                        .collect();
                    message.insert("tool_calls".into(), Value::Array(calls));
                }
                let finish = c.finish_reason.unwrap_or_else(|| {
                    json!(if has_tools { "tool_calls" } else { "stop" })
                });
                json!({ "index": index, "message": message, "finish_reason": finish })
            })
            .collect();
        let mut out = Map::new();
        out.insert("id".into(), self.id.unwrap_or_else(|| json!(format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()))));
        out.insert("object".into(), json!("chat.completion"));
        out.insert("created".into(), self.created.unwrap_or_else(|| json!(crate::time::now_ms() / 1000)));
        out.insert("model".into(), self.model.unwrap_or_else(|| json!(fallback_model)));
        if let Some(fp) = self.system_fingerprint {
            out.insert("system_fingerprint".into(), fp);
        }
        out.insert("choices".into(), Value::Array(choices));
        if let Some(u) = self.usage {
            out.insert("usage".into(), u);
        }
        Value::Object(out)
    }
}

/// Read a whole streamed chat answer and return it as one `chat.completion`.
///
/// A body that turns out to be plain JSON (some gateways ignore `stream`) is
/// returned as is. An `error` event inside the stream becomes an error.
pub async fn fold_to_completion(mut body: ByteStream, fallback_model: &str) -> Result<Value, CoreError> {
    let mut lines = Lines::default();
    let mut folder = Folder::default();
    let mut raw = Vec::new();
    let mut saw_data = false;
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        if !saw_data && raw.len() < 4 * 1024 * 1024 {
            raw.extend_from_slice(&chunk);
        }
        lines.push(&chunk);
        while let Some(line) = lines.next_line() {
            if line.starts_with(b"data:") {
                saw_data = true;
            }
            if let Some(v) = data_json(&line) {
                folder.add(&v)?;
            }
        }
    }
    if let Some(line) = lines.rest() {
        if let Some(v) = data_json(&line) {
            saw_data = true;
            folder.add(&v)?;
        }
    }
    if !saw_data {
        let v: Value = serde_json::from_slice(&raw)
            .map_err(|_| CoreError::Protocol("upstream sent neither SSE nor JSON".into()))?;
        if v.get("error").is_some() {
            folder.add(&v)?;
        }
        return Ok(v);
    }
    Ok(folder.finish(fallback_model))
}

/// Pass a stream through unchanged; when it ends (or is dropped because the
/// client went away) call `on_end` with the last usage seen, if any.
pub fn tap_usage<F>(body: ByteStream, on_end: F) -> ByteStream
where
    F: FnOnce(Option<Usage>) + Send + 'static,
{
    Box::new(UsageTap { inner: body, lines: Lines::default(), usage: None, on_end: Some(Box::new(on_end)) })
}

struct UsageTap {
    inner: ByteStream,
    lines: Lines,
    usage: Option<Usage>,
    on_end: Option<Box<dyn FnOnce(Option<Usage>) + Send>>,
}

impl UsageTap {
    fn observe(&mut self, chunk: &[u8]) {
        self.lines.push(chunk);
        while let Some(line) = self.lines.next_line() {
            // Cheap pre-check: only parse lines that can carry usage.
            if line.windows(7).any(|w| w == b"\"usage\"") {
                if let Some(u) = data_json(&line).as_ref().and_then(Usage::from_json) {
                    self.usage = Some(u);
                }
            }
        }
    }

    fn end(&mut self) {
        if let Some(f) = self.on_end.take() {
            f(self.usage);
        }
    }
}

impl Stream for UsageTap {
    type Item = Result<Bytes, CoreError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let polled = Pin::new(&mut self.inner).poll_next(cx);
        match &polled {
            Poll::Ready(Some(Ok(chunk))) => {
                let chunk = chunk.clone();
                self.observe(&chunk);
            }
            Poll::Ready(None) => self.end(),
            _ => {}
        }
        polled
    }
}

impl Drop for UsageTap {
    fn drop(&mut self) {
        self.end();
    }
}

// ── Peek: did a stream produce anything? ────────────────────────────────────

/// How long to wait for the first content before committing to a stream.
pub const PEEK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(45);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeekOutcome {
    /// Text or a tool call arrived (or the deadline passed): send it.
    Content,
    /// The stream ended without content; `finish_reason` if one was sent.
    Empty(Option<String>),
}

/// A chunk counts as content if it carries answer text or a tool call.
/// Role-only frames and reasoning do not.
fn line_has_content(v: &Value, finish: &mut Option<String>) -> bool {
    let mut content = false;
    for c in v.get("choices").and_then(Value::as_array).into_iter().flatten() {
        if let Some(fr) = c.get("finish_reason").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            *finish = Some(fr.to_string());
        }
        let Some(d) = c.get("delta").or_else(|| c.get("message")) else { continue };
        content |= match d.get("content") {
            Some(Value::String(s)) => !s.is_empty(),
            Some(Value::Array(a)) => !a.is_empty(),
            _ => false,
        };
        content |= d.get("tool_calls").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
        content |= d.get("output_text").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    }
    content
}

/// Read a stream until it shows content, ends, or `deadline` passes. Returns
/// the verdict and a stream that replays everything read, then the rest.
pub async fn peek_for_content(mut body: ByteStream, deadline: std::time::Duration) -> (PeekOutcome, ByteStream) {
    let mut head: Vec<Result<Bytes, CoreError>> = Vec::new();
    let mut lines = Lines::default();
    let mut finish = None;
    let started = tokio::time::Instant::now();
    let outcome = loop {
        let left = deadline.saturating_sub(started.elapsed());
        let next = match tokio::time::timeout(left, body.next()).await {
            Err(_) => break PeekOutcome::Content, // deadline: commit, as upstream does
            Ok(n) => n,
        };
        match next {
            None => {
                if let Some(rest) = lines.rest() {
                    if data_json(&rest).is_some_and(|v| line_has_content(&v, &mut finish)) {
                        break PeekOutcome::Content;
                    }
                }
                break PeekOutcome::Empty(finish.clone());
            }
            Some(Err(e)) => {
                head.push(Err(e));
                break PeekOutcome::Empty(finish.clone());
            }
            Some(Ok(chunk)) => {
                lines.push(&chunk);
                head.push(Ok(chunk));
                let mut saw = false;
                while let Some(line) = lines.next_line() {
                    if let Some(v) = data_json(&line) {
                        saw |= line_has_content(&v, &mut finish);
                    }
                }
                if saw {
                    break PeekOutcome::Content;
                }
            }
        }
    };
    let replay: ByteStream = Box::new(futures::stream::iter(head).chain(body));
    (outcome, replay)
}

/// Empty answers with this finish reason are final (a content filter would
/// block the next model too).
pub fn is_no_retry_finish(finish: Option<&str>) -> bool {
    finish.is_some_and(|f| f.eq_ignore_ascii_case("content_filter"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn stream_of(parts: &[&str]) -> ByteStream {
        let items: Vec<Result<Bytes, CoreError>> =
            parts.iter().map(|p| Ok(Bytes::copy_from_slice(p.as_bytes()))).collect();
        Box::new(futures::stream::iter(items))
    }

    #[tokio::test]
    async fn folds_text_reasoning_and_usage() {
        let body = stream_of(&[
            "data: {\"id\":\"c1\",\"created\":5,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"hm\"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hel\"}}]}\n",
            "\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n",
        ]);
        let v = fold_to_completion(body, "x").await.unwrap();
        assert_eq!(v["object"], "chat.completion");
        assert_eq!(v["id"], "c1");
        assert_eq!(v["model"], "m");
        assert_eq!(v["choices"][0]["message"]["content"], "Hello");
        assert_eq!(v["choices"][0]["message"]["reasoning_content"], "hm");
        assert_eq!(v["choices"][0]["finish_reason"], "stop");
        assert_eq!(v["usage"]["completion_tokens"], 2);
    }

    #[tokio::test]
    async fn folds_tool_calls_split_across_chunks() {
        let body = stream_of(&[
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"t1\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"pa\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"th\\\":1}\"}}]}}]}\n\n",
            "data: [DONE]\n\n",
        ]);
        let v = fold_to_completion(body, "fallback").await.unwrap();
        let msg = &v["choices"][0]["message"];
        assert_eq!(msg["content"], Value::Null);
        assert_eq!(msg["tool_calls"][0]["id"], "t1");
        assert_eq!(msg["tool_calls"][0]["function"]["name"], "read");
        assert_eq!(msg["tool_calls"][0]["function"]["arguments"], "{\"path\":1}");
        assert_eq!(v["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(v["model"], "fallback");
    }

    #[tokio::test]
    async fn multibyte_text_split_mid_character_survives() {
        let line = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"héllo 你好\"}}]}\n\n";
        let bytes = line.as_bytes();
        let cut = line.find('你').unwrap() + 1; // inside the 3-byte char
        let items: Vec<Result<Bytes, CoreError>> = vec![
            Ok(Bytes::copy_from_slice(&bytes[..cut])),
            Ok(Bytes::copy_from_slice(&bytes[cut..])),
        ];
        let v = fold_to_completion(Box::new(futures::stream::iter(items)), "m").await.unwrap();
        assert_eq!(v["choices"][0]["message"]["content"], "héllo 你好");
    }

    #[tokio::test]
    async fn error_event_becomes_error() {
        let body = stream_of(&["data: {\"error\":{\"message\":\"boom\",\"code\":429}}\n\n"]);
        let err = fold_to_completion(body, "m").await.unwrap_err();
        assert_eq!(err.status(), 429);
        assert_eq!(err.message(), "boom");
    }

    #[tokio::test]
    async fn plain_json_body_is_returned_as_is() {
        let body = stream_of(&["{\"id\":\"j\",\"object\":\"chat.completion\",\"choices\":[]}"]);
        let v = fold_to_completion(body, "m").await.unwrap();
        assert_eq!(v["id"], "j");
    }

    #[tokio::test]
    async fn tap_passes_bytes_and_reports_usage() {
        let seen = Arc::new(Mutex::new(None));
        let s2 = seen.clone();
        let parts = [
            "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":1}}\n\ndata: [DONE]\n\n",
        ];
        let tapped = tap_usage(stream_of(&parts), move |u| *s2.lock().unwrap() = Some(u));
        let out: Vec<Bytes> = tapped.map(|r| r.unwrap()).collect().await;
        assert_eq!(out.concat(), parts.concat().as_bytes());
        assert_eq!(
            *seen.lock().unwrap(),
            Some(Some(Usage { prompt_tokens: 7, completion_tokens: 1 }))
        );
    }

    #[tokio::test]
    async fn peek_replays_everything_after_content() {
        let parts = [
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hm\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n",
            "data: [DONE]\n\n",
        ];
        let (outcome, replay) = peek_for_content(stream_of(&parts), PEEK_DEADLINE).await;
        assert_eq!(outcome, PeekOutcome::Content);
        let out: Vec<Bytes> = replay.map(|r| r.unwrap()).collect().await;
        assert_eq!(out.concat(), parts.concat().as_bytes());
    }

    #[tokio::test]
    async fn peek_flags_empty_streams_and_their_finish() {
        let parts = [
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"x\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"content_filter\"}]}\n\ndata: [DONE]\n\n",
        ];
        let (outcome, _) = peek_for_content(stream_of(&parts), PEEK_DEADLINE).await;
        assert_eq!(outcome, PeekOutcome::Empty(Some("content_filter".into())));
        assert!(is_no_retry_finish(Some("content_filter")));
        assert!(!is_no_retry_finish(Some("stop")));
        let (outcome, _) = peek_for_content(stream_of(&["data: [DONE]\n\n"]), PEEK_DEADLINE).await;
        assert_eq!(outcome, PeekOutcome::Empty(None));
    }

    #[tokio::test]
    async fn peek_commits_at_the_deadline() {
        let slow: ByteStream = Box::new(futures::stream::pending());
        let (outcome, _) = peek_for_content(slow, std::time::Duration::from_millis(20)).await;
        assert_eq!(outcome, PeekOutcome::Content);
    }

    #[tokio::test]
    async fn tap_reports_when_client_drops_early() {
        let seen = Arc::new(Mutex::new(false));
        let s2 = seen.clone();
        let mut tapped = tap_usage(stream_of(&["data: {}\n\n", "data: {}\n\n"]), move |_| *s2.lock().unwrap() = true);
        let _ = tapped.next().await;
        drop(tapped);
        assert!(*seen.lock().unwrap());
    }
}
