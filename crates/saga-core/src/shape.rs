//! Generic request shaping applied before provider quirks, and response
//! checks used for combo failover.

use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

use crate::upstream::ProviderKind;

// ── reasoning_content placeholder ───────────────────────────────────────────

/// Kimi and DeepSeek in thinking mode reject a conversation whose earlier
/// assistant turns lack `reasoning_content` (Kimi: only turns with tool
/// calls). Clients rarely send it back, so a one-space placeholder is added.
pub fn inject_reasoning_content(model: &str, body: &mut Value) {
    let lower = model.to_ascii_lowercase();
    let tool_calls_only = if lower.starts_with("kimi-") {
        true
    } else if lower.contains("deepseek") {
        false
    } else {
        return;
    };
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else { return };
    for m in messages.iter_mut() {
        let Some(obj) = m.as_object_mut() else { continue };
        if obj.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        if obj.get("reasoning_content").and_then(Value::as_str).is_some_and(|s| !s.is_empty()) {
            continue;
        }
        let has_tools = obj.get("tool_calls").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
        if tool_calls_only && !has_tools {
            continue;
        }
        obj.insert("reasoning_content".into(), json!(" "));
    }
}

// ── Thinking / reasoning effort ─────────────────────────────────────────────

/// What the client asked for, whatever shape it used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Thinking {
    Off,
    Auto,
    Level(String),
    Budget(u64),
}

fn budget_to_level(budget: u64) -> Option<&'static str> {
    Some(match budget {
        0 => return None,
        1..=768 => "minimal",
        769..=4096 => "low",
        4097..=16384 => "medium",
        16385..=28672 => "high",
        28673..=80384 => "xhigh",
        _ => "max",
    })
}

const LEVELS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

fn effort_to_thinking(effort: &str) -> Thinking {
    match effort.to_ascii_lowercase().as_str() {
        "none" | "off" => Thinking::Off,
        "auto" => Thinking::Auto,
        other => Thinking::Level(other.to_string()),
    }
}

fn budget_thinking(budget: Option<f64>) -> Thinking {
    match budget {
        Some(b) if b > 0.0 => Thinking::Budget(b as u64),
        _ => Thinking::Auto,
    }
}

/// A thinking level written after the model name: `glm-5.2(high)`,
/// `deepseek-v4-pro(off)`, `kimi-k3(8000)`. Returns the bare name and level.
pub fn split_thinking_suffix(model: &str) -> (&str, Option<Thinking>) {
    let trimmed = model.trim_end();
    let Some(open) = trimmed.strip_suffix(')').and_then(|s| s.rfind('(')) else { return (model, None) };
    let raw = trimmed[open + 1..trimmed.len() - 1].trim().to_ascii_lowercase();
    if raw.is_empty() || raw.contains(['(', ')']) {
        return (model, None);
    }
    let base = trimmed[..open].trim_end();
    let t = match raw.as_str() {
        "none" | "off" => Thinking::Off,
        "auto" => Thinking::Auto,
        r if r.bytes().all(|b| b.is_ascii_digit()) => match r.parse() {
            Ok(n) => Thinking::Budget(n),
            Err(_) => return (model, None),
        },
        r if LEVELS.contains(&r) => Thinking::Level(r.to_string()),
        _ => return (model, None),
    };
    (base, Some(t))
}

/// Read the client's thinking request from any of the common shapes.
pub fn extract_thinking(body: &Value) -> Option<Thinking> {
    let s = |ptr: &str| body.pointer(ptr).and_then(Value::as_str).filter(|v| !v.is_empty());
    if let Some(e) = s("/output_config/effort") {
        return Some(effort_to_thinking(e));
    }
    if let Some(e) = s("/reasoning_effort").or_else(|| s("/reasoning/effort")) {
        return Some(effort_to_thinking(e));
    }
    if let Some(t) = body.get("thinking").and_then(Value::as_object) {
        match t.get("type").and_then(Value::as_str) {
            Some("disabled") => return Some(Thinking::Off),
            Some("enabled" | "adaptive") => return Some(budget_thinking(t.get("budget_tokens").and_then(Value::as_f64))),
            _ => {}
        }
    }
    match body.get("enable_thinking").and_then(Value::as_bool) {
        Some(false) => Some(Thinking::Off),
        Some(true) => Some(budget_thinking(body.get("thinking_budget").and_then(Value::as_f64))),
        None => None,
    }
}

/// How a model family expects thinking on the OpenAI wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    OpenAi,
    DeepSeek,
    Kimi,
    /// GLM / Z.ai.
    Zai,
    MiniMax,
}

struct Family {
    format: Format,
    can_disable: bool,
    /// GLM 5.2+ read `reasoning_effort`; older GLM ignore it.
    effort_supported: bool,
}

fn family(model: &str) -> Family {
    let m = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    let has = |s: &str| m.contains(s);
    let f = |format, can_disable, effort_supported| Family { format, can_disable, effort_supported };
    if has("kimi") || m.starts_with("k3") {
        let fixed = has("k3") || has("for-coding") || (has("k2.7") && has("code"));
        return f(Format::Kimi, !fixed, false);
    }
    if has("glm") {
        let fixed = has("glm-5.3") || has("glm-5.4");
        return f(Format::Zai, !fixed, fixed || has("glm-5.2"));
    }
    if has("deepseek-chat") {
        return f(Format::OpenAi, true, false);
    }
    if has("deepseek") || has("reasoner") || has("mimo") {
        let fixed = has("reasoner") || has("deepseek-r") || has("mimo");
        return f(Format::DeepSeek, !fixed, true);
    }
    if has("minimax") {
        return f(Format::MiniMax, has("minimax-m3"), false);
    }
    f(Format::OpenAi, true, false)
}

/// Effort levels a model accepts where it is known to differ from its
/// family's default.
pub fn known_efforts(kind: ProviderKind, model: &str) -> Option<&'static [&'static str]> {
    const DSV4: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];
    let m = model.to_ascii_lowercase();
    let table: &[(&str, &[&str])] = match kind {
        ProviderKind::CodeBuddyCn => &[
            ("deepseek-v4-pro", &["low", "high", "xhigh"]),
            ("deepseek-v4.1-flash", &["low", "high", "max"]),
            ("glm-5.3", &["low", "high", "max"]),
            ("glm-5.3-flash", &["low", "high", "max"]),
            ("glm-5.2", &["high", "xhigh"]),
            ("kimi-k2.8-preview", &["low", "medium", "high"]),
            ("hy3", &["low", "high"]),
            ("hy4-preview", &["high"]),
        ],
        ProviderKind::CodeBuddyIntl if m.starts_with("deepseek-v4") => return Some(&["low", "high", "xhigh"]),
        _ => &[],
    };
    if let Some((_, levels)) = table.iter().find(|(id, _)| *id == m) {
        return Some(levels);
    }
    if m.contains("deepseek-v4.1-flash-free") {
        return Some(&["low", "high", "max"]);
    }
    if m.contains("deepseek-v4.") {
        return Some(DSV4);
    }
    None
}

fn to_level(t: &Thinking) -> Option<String> {
    match t {
        Thinking::Level(l) => Some(l.clone()),
        Thinking::Budget(b) => Some(budget_to_level(*b).unwrap_or("medium").to_string()),
        Thinking::Auto => Some("auto".into()),
        Thinking::Off => None,
    }
}

/// Rewrite the client's thinking request (or `intent`, from a model-name
/// suffix) into the shape the model family expects. Requests that ask for
/// nothing are left alone.
pub fn apply_thinking(kind: ProviderKind, model: &str, body: &mut Value, intent: Option<Thinking>) {
    let Some(intent) = intent.or_else(|| extract_thinking(body)) else { return };
    let Some(obj) = body.as_object_mut() else { return };
    for key in ["thinking", "reasoning_effort", "reasoning", "thinkingConfig", "enable_thinking", "thinking_budget", "output_config"] {
        obj.remove(key);
    }
    let fam = family(model);
    let levels = known_efforts(kind, model);
    let supports = |l: &str| levels.is_some_and(|ls| ls.contains(&l));
    let off = intent == Thinking::Off && fam.can_disable;
    // A model that cannot stop thinking gets the lowest effort instead.
    let eff = if intent == Thinking::Off { Thinking::Level("minimal".into()) } else { intent.clone() };
    let level = to_level(&eff);
    let set = |obj: &mut Map<String, Value>, k: &str, v: Value| {
        obj.insert(k.to_string(), v);
    };
    match fam.format {
        Format::OpenAi => {
            if off {
                set(obj, "reasoning_effort", json!("none"));
            } else if let Some(l) = level {
                let l = match l.as_str() {
                    "max" | "ultra" if supports(&l) => l,
                    "ultra" if supports("max") => "max".into(),
                    "max" | "ultra" => "xhigh".into(),
                    _ => l,
                };
                set(obj, "reasoning_effort", json!(l));
            }
        }
        Format::DeepSeek => {
            if off {
                set(obj, "thinking", json!({"type": "disabled"}));
                return;
            }
            // Self-hosted DeepSeek gateways validate an explicit budget.
            let thinking = match (&eff, kind) {
                (Thinking::Budget(b), ProviderKind::OpenAi) if *b > 0 => json!({"type": "enabled", "budget_tokens": b}),
                _ => json!({"type": "enabled"}),
            };
            set(obj, "thinking", thinking);
            let l = level.unwrap_or_default();
            let want = match l.as_str() {
                "xhigh" | "max" => "max",
                "low" | "minimal" if supports("low") => "low",
                _ => "high",
            };
            let want = if want == "max" && levels.is_some() && !supports("max") { "high" } else { want };
            set(obj, "reasoning_effort", json!(want));
        }
        Format::Kimi => {
            if off {
                set(obj, "thinking", json!({"type": "disabled"}));
                return;
            }
            let e = match level.as_deref() {
                Some("auto") => Some("high"),
                Some("minimal") => Some("low"),
                Some("xhigh") => Some("max"),
                Some(l @ ("low" | "medium" | "high" | "max")) => Some(l),
                _ => None,
            };
            if let Some(e) = e {
                set(obj, "reasoning_effort", json!(e));
            }
        }
        Format::Zai => {
            if off {
                set(obj, "enable_thinking", json!(false));
                return;
            }
            set(obj, "thinking", json!({"type": "enabled"}));
            if fam.effort_supported {
                let e = match level.as_deref() {
                    Some("low" | "minimal") => "low",
                    Some("high" | "medium") => "high",
                    _ => "max",
                };
                set(obj, "reasoning_effort", json!(e));
            }
        }
        Format::MiniMax => {
            set(obj, "thinking", json!({"type": if off { "disabled" } else { "adaptive" }}));
        }
    }
}

// ── Small request fixes ─────────────────────────────────────────────────────

/// `stream_options` is only valid on streaming requests.
pub fn drop_stream_options_unless_streaming(body: &mut Value, stream: bool) {
    if !stream {
        if let Some(obj) = body.as_object_mut() {
            obj.remove("stream_options");
        }
    }
}

/// For endpoints without `json_schema` support: put the schema in the system
/// prompt and ask for `json_object` instead.
pub fn json_schema_to_prompt(body: &mut Value) {
    let Some(schema) = body.pointer("/response_format/json_schema/schema").cloned() else { return };
    if body.pointer("/response_format/type").and_then(Value::as_str) != Some("json_schema") {
        return;
    }
    let pretty = serde_json::to_string_pretty(&schema).unwrap_or_default();
    let prompt = format!(
        "You must respond with valid JSON that strictly follows this JSON schema:\n```json\n{pretty}\n```\nRespond ONLY with the JSON object, no other text."
    );
    let obj = body.as_object_mut().expect("checked above");
    let messages = obj.entry("messages").or_insert_with(|| json!([]));
    if let Some(list) = messages.as_array_mut() {
        match list.iter_mut().find(|m| m.get("role").and_then(Value::as_str) == Some("system")) {
            Some(sys) => match sys.get_mut("content") {
                Some(Value::String(s)) => {
                    s.push_str("\n\n");
                    s.push_str(&prompt);
                }
                Some(Value::Array(parts)) => parts.push(json!({"type": "text", "text": format!("\n\n{prompt}")})),
                _ => {}
            },
            None => list.insert(0, json!({"role": "system", "content": prompt})),
        }
    }
    obj.insert("response_format".into(), json!({"type": "json_object"}));
}

// ── Vision ──────────────────────────────────────────────────────────────────

/// Does the request carry images?
pub fn wants_vision(body: &Value) -> bool {
    let Some(messages) = body.get("messages").and_then(Value::as_array) else { return false };
    messages.iter().any(|m| match m.get("content") {
        Some(Value::Array(parts)) => parts.iter().any(|p| {
            matches!(p.get("type").and_then(Value::as_str), Some("image_url" | "image" | "input_image"))
        }),
        Some(Value::String(s)) => s.contains("data:image/"),
        _ => m.get("image_url").is_some() || m.get("image").is_some(),
    })
}

/// Name-based guess that a model reads images (`…-vl`, `glm-4.6v`, `llava` …).
pub fn looks_like_vision_model(model: &str) -> bool {
    static NOT: OnceLock<Regex> = OnceLock::new();
    static YES: OnceLock<Regex> = OnceLock::new();
    let sep = "[-_/:.]";
    let not = NOT.get_or_init(|| {
        Regex::new(&format!(
            "(?i)(^|{sep})(image|img)({sep}|$)|stable-image|gen[0-9]_image|nanobanana|imagine|t2v|i2v|flux|dall|sdxl|diffusion|embed|rerank|guard|moderation|tts|stt|whisper|voice|speech|audio"
        ))
        .expect("valid regex")
    });
    let yes = YES.get_or_init(|| {
        Regex::new(&format!(
            "(?i)(^|{sep})(vision|vl|vlm|multimodal|omni|visual)({sep}|$)|[0-9]\\.[0-9]+v({sep}|$)|(^|{sep})glm-[0-9]+v({sep}|$)|(^|[-_/:.])(llava|pixtral|internvl|cogvlm|minicpm-v|moondream|idefics|fuyu)"
        ))
        .expect("valid regex")
    });
    !not.is_match(model) && yes.is_match(model)
}

/// Does this model read images? Known families first, then the name.
pub fn model_has_vision(model: &str) -> bool {
    let m = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    let has = |s: &str| m.contains(s);
    let known = (has("deepseek-v4.") || has("deepseek-v4-1-flash") || has("deepseek-flash"))
        || (has("kimi") && (has("k3") || has("k2") || has("for-coding")))
        || m.starts_with("k3")
        || has("glm-5.4")
        || has("glm-5.3-flash")
        || (has("minimax") && !has("image") && (has("m3") || has("m2.7") || has("m2.5")))
        || (has("qwen") && ["vl", "omni", "max", "plus", "qwen3.5", "qwen3.6", "qwen3.7"].iter().any(|s| has(s)))
        || has("mimo");
    known || looks_like_vision_model(&m)
}

// ── Empty answers ───────────────────────────────────────────────────────────

/// A 200 completion that carries nothing usable (no text, tool call or
/// reasoning, and no normal finish).
pub fn is_zero_content(completion: &Value) -> bool {
    let Some(choices) = completion.get("choices").and_then(Value::as_array) else { return false };
    let Some(choice) = choices.first() else { return true };
    let msg = choice.get("message").or_else(|| choice.get("delta"));
    let has_content = match msg.and_then(|m| m.get("content")) {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        _ => false,
    };
    let has_tools = msg
        .and_then(|m| m.get("tool_calls"))
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
        || msg.and_then(|m| m.get("function_call")).is_some_and(|f| !f.is_null());
    let has_reasoning = msg
        .and_then(|m| m.get("reasoning_content"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let normal_finish = matches!(
        choice.get("finish_reason").and_then(Value::as_str),
        Some("stop" | "length" | "tool_calls" | "function_call")
    );
    !has_content && !has_tools && !has_reasoning && !normal_finish
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasoning_placeholder_rules() {
        let mut b = json!({"messages": [
            {"role": "user", "content": "x"},
            {"role": "assistant", "content": "a"},
            {"role": "assistant", "content": null, "tool_calls": [{"id": "t"}]},
            {"role": "assistant", "content": "b", "reasoning_content": "kept"}
        ]});
        let mut kimi = b.clone();
        inject_reasoning_content("kimi-k2.7", &mut kimi);
        assert!(kimi["messages"][1].get("reasoning_content").is_none());
        assert_eq!(kimi["messages"][2]["reasoning_content"], " ");
        inject_reasoning_content("deepseek-v4-pro", &mut b);
        assert!(b["messages"][0].get("reasoning_content").is_none());
        assert_eq!(b["messages"][1]["reasoning_content"], " ");
        assert_eq!(b["messages"][3]["reasoning_content"], "kept");
        let mut glm = json!({"messages": [{"role": "assistant", "content": "a"}]});
        inject_reasoning_content("glm-5.2", &mut glm);
        assert!(glm["messages"][0].get("reasoning_content").is_none());
    }

    fn shaped(kind: ProviderKind, model: &str, body: Value) -> Value {
        let (base, intent) = split_thinking_suffix(model);
        let mut b = body;
        apply_thinking(kind, base, &mut b, intent);
        b
    }

    #[test]
    fn openai_family_effort() {
        let o = ProviderKind::OpenAi;
        let cases = [
            (json!({"reasoning_effort": "off"}), json!("none")),
            (json!({"reasoning_effort": "minimal"}), json!("minimal")),
            (json!({"reasoning_effort": "auto"}), json!("auto")),
            (json!({"reasoning_effort": "max"}), json!("xhigh")),
            (json!({"reasoning": {"effort": "low"}}), json!("low")),
            (json!({"thinking": {"type": "enabled", "budget_tokens": 10000}}), json!("medium")),
            (json!({"thinking": {"type": "adaptive"}}), json!("auto")),
            (json!({"enable_thinking": false}), json!("none")),
            (json!({"enable_thinking": true, "thinking_budget": 2000}), json!("low")),
        ];
        for (body, want) in cases {
            let before = body.clone();
            let b = shaped(o, "gpt-x", body);
            assert_eq!(b["reasoning_effort"], want, "{before}");
            assert!(b.get("thinking").is_none() && b.get("enable_thinking").is_none() && b.get("reasoning").is_none());
        }
        assert!(shaped(o, "gpt-x", json!({"temperature": 1})).get("reasoning_effort").is_none(), "no intent, no change");
        assert_eq!(shaped(o, "gpt-x(high)", json!({}))["reasoning_effort"], "high");
    }

    #[test]
    fn family_formats() {
        let cn = ProviderKind::CodeBuddyCn;
        let o = ProviderKind::OpenAi;
        // DeepSeek: thinking object + collapsed effort, honouring declared levels.
        let b = shaped(o, "deepseek-v4-pro", json!({"reasoning_effort": "medium"}));
        assert_eq!((b["thinking"]["type"].as_str(), b["reasoning_effort"].as_str()), (Some("enabled"), Some("high")));
        assert_eq!(shaped(o, "deepseek-v4-pro", json!({"reasoning_effort": "xhigh"}))["reasoning_effort"], "max");
        assert_eq!(shaped(cn, "deepseek-v4.1-flash", json!({"reasoning_effort": "low"}))["reasoning_effort"], "low");
        assert_eq!(shaped(cn, "deepseek-v4-pro", json!({"reasoning_effort": "max"}))["reasoning_effort"], "high");
        assert_eq!(shaped(o, "deepseek-v4-pro", json!({"reasoning_effort": "none"}))["thinking"]["type"], "disabled");
        assert_eq!(shaped(o, "deepseek-v4-pro(20000)", json!({}))["thinking"]["budget_tokens"], 20000);
        assert!(shaped(cn, "deepseek-v4-pro(20000)", json!({}))["thinking"].get("budget_tokens").is_none());
        // Kimi.
        assert_eq!(shaped(o, "kimi-k2.6", json!({"reasoning_effort": "xhigh"}))["reasoning_effort"], "max");
        assert_eq!(shaped(o, "kimi-k2.6", json!({"reasoning_effort": "none"}))["thinking"]["type"], "disabled");
        assert_eq!(shaped(o, "kimi-k3-1", json!({"reasoning_effort": "none"}))["reasoning_effort"], "low", "K3 cannot disable");
        // GLM.
        let b = shaped(cn, "glm-5.2", json!({"reasoning_effort": "medium"}));
        assert_eq!((b["thinking"]["type"].as_str(), b["reasoning_effort"].as_str()), (Some("enabled"), Some("high")));
        assert!(shaped(cn, "glm-5.1", json!({"reasoning_effort": "high"})).get("reasoning_effort").is_none());
        assert_eq!(shaped(cn, "glm-5.1", json!({"reasoning_effort": "off"}))["enable_thinking"], false);
        assert_eq!(shaped(cn, "glm-5.3", json!({"reasoning_effort": "off"}))["reasoning_effort"], "low", "5.3 cannot disable");
        // MiniMax.
        assert_eq!(shaped(cn, "minimax-m3", json!({"reasoning_effort": "off"}))["thinking"]["type"], "disabled");
        assert_eq!(shaped(cn, "minimax-m2.7", json!({"reasoning_effort": "off"}))["thinking"]["type"], "adaptive");
    }

    #[test]
    fn suffix_parsing() {
        assert_eq!(split_thinking_suffix("cbcn/glm-5.2(high)"), ("cbcn/glm-5.2", Some(Thinking::Level("high".into()))));
        assert_eq!(split_thinking_suffix("m(off)"), ("m", Some(Thinking::Off)));
        assert_eq!(split_thinking_suffix("m(8000)"), ("m", Some(Thinking::Budget(8000))));
        assert_eq!(split_thinking_suffix("m(beta)"), ("m(beta)", None));
        assert_eq!(split_thinking_suffix("plain"), ("plain", None));
    }

    #[test]
    fn efforts_table() {
        assert_eq!(known_efforts(ProviderKind::CodeBuddyCn, "glm-5.2"), Some(&["high", "xhigh"][..]));
        assert_eq!(known_efforts(ProviderKind::CodeBuddyIntl, "deepseek-v4-pro"), Some(&["low", "high", "xhigh"][..]));
        assert!(known_efforts(ProviderKind::OpenAi, "deepseek-v4.2").unwrap().contains(&"max"));
        assert_eq!(known_efforts(ProviderKind::OpenAi, "gpt-x"), None);
    }

    #[test]
    fn stream_options_and_json_schema() {
        let mut b = json!({"stream_options": {"include_usage": true}});
        drop_stream_options_unless_streaming(&mut b, true);
        assert!(b.get("stream_options").is_some());
        drop_stream_options_unless_streaming(&mut b, false);
        assert!(b.get("stream_options").is_none());

        let mut b = json!({"messages": [{"role": "user", "content": "q"}],
            "response_format": {"type": "json_schema", "json_schema": {"schema": {"type": "object"}}}});
        json_schema_to_prompt(&mut b);
        assert_eq!(b["response_format"], json!({"type": "json_object"}));
        assert_eq!(b["messages"][0]["role"], "system");
        assert!(b["messages"][0]["content"].as_str().unwrap().contains("\"type\": \"object\""));
        let mut b = json!({"messages": [{"role": "system", "content": "S"}],
            "response_format": {"type": "json_schema", "json_schema": {"schema": {}}}});
        json_schema_to_prompt(&mut b);
        assert!(b["messages"][0]["content"].as_str().unwrap().starts_with("S\n\n"));
    }

    #[test]
    fn vision_detection() {
        assert!(wants_vision(&json!({"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "x"}}]}]})));
        assert!(!wants_vision(&json!({"messages": [{"role": "user", "content": "hi"}]})));
        for yes in ["qwen2.5-vl-72b", "glm-4.6v", "glm-5v-turbo", "llava-13b", "gpt-4-vision"] {
            assert!(looks_like_vision_model(yes), "{yes}");
        }
        for no in ["glm-5.2", "deepseek-v4-pro", "flux-vision", "text-embed-vl"] {
            assert!(!looks_like_vision_model(no), "{no}");
        }
        for yes in ["cbcn/deepseek-v4.1-flash", "kimi-k3-1", "glm-5.3-flash", "minimax-m3", "qwen3.6-plus", "x/llava"] {
            assert!(model_has_vision(yes), "{yes}");
        }
        for no in ["glm-5.2", "deepseek-v4-pro", "hy3", "minimax-image-01"] {
            assert!(!model_has_vision(no), "{no}");
        }
    }

    #[test]
    fn zero_content() {
        assert!(is_zero_content(&json!({"choices": []})));
        assert!(is_zero_content(&json!({"choices": [{"message": {"content": ""}, "finish_reason": null}]})));
        assert!(!is_zero_content(&json!({"choices": [{"message": {"content": ""}, "finish_reason": "stop"}]})));
        assert!(!is_zero_content(&json!({"choices": [{"message": {"content": "hi"}}]})));
        assert!(!is_zero_content(&json!({"choices": [{"message": {"tool_calls": [{}]}}]})));
        assert!(!is_zero_content(&json!({"object": "list"})));
    }
}
