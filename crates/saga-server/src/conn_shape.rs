//! Response shaping for connection objects — port of upstream
//! `toProviderConnectionResponse()` (`src/lib/providerConnectionResponse.js`):
//! strip `apiKey`/`accessToken`/`refreshToken`/`idToken`; for providers whose
//! credential form is `aws`, additionally strip `providerSpecificData.sessionToken`.

use serde_json::{Map, Value};

/// Providers with `credentialForm: "aws"` in the upstream registry
/// (`open-sse/providers/registry/bedrock.js` etc.). M0 hardcodes the set
/// read from the registry; M1 generates it from `nr-providers`.
pub fn uses_aws_credential_form(provider: &str) -> bool {
    matches!(provider, "bedrock" | "bedrock-xai")
}

/// Strip secret fields from a connection object (already row-shaped by
/// `saga_db::Db::provider_connections`).
pub fn to_provider_connection_response(connection: &Value) -> Value {
    let mut obj = match connection {
        Value::Object(o) => o.clone(),
        other => return other.clone(),
    };
    obj.remove("apiKey");
    obj.remove("accessToken");
    obj.remove("refreshToken");
    obj.remove("idToken");

    let provider = obj.get("provider").and_then(Value::as_str).unwrap_or("");
    if uses_aws_credential_form(provider) {
        if let Some(Value::Object(psd)) = obj.get("providerSpecificData").cloned() {
            let mut psd = psd;
            psd.remove("sessionToken");
            obj.insert("providerSpecificData".into(), Value::Object(psd));
        }
    }
    Value::Object(obj)
}

/// `GET /api/providers` enrichment (`src/app/api/providers/route.js:52-76`):
/// compatible-node providers get their display name from the node map when
/// the connection has none. M0 keeps the node-name lookup simple: the map is
/// passed in by the handler (read from `providerNodes`).
pub fn safe_connections(connections: &[Value], node_name_map: &Map<String, Value>) -> Vec<Value> {
    connections
        .iter()
        .map(|c| {
            let provider = c.get("provider").and_then(Value::as_str).unwrap_or("");
            let is_compatible = provider.starts_with("openai-compatible-")
                || provider.starts_with("anthropic-compatible-");
            let name: Value = if is_compatible {
                let from_conn = c.get("name").and_then(Value::as_str).filter(|s| !s.is_empty());
                let from_node = node_name_map.get(provider).and_then(Value::as_str);
                let from_psd = c
                    .get("providerSpecificData")
                    .and_then(|p| p.get("nodeName"))
                    .and_then(Value::as_str);
                Value::String(
                    from_conn
                        .or(from_node)
                        .or(from_psd)
                        .unwrap_or(provider)
                        .to_string(),
                )
            } else {
                // Non-compatible providers keep the raw column value: upstream
                // does `name: c.name`, so a NULL stays `null` (not "").
                c.get("name").cloned().unwrap_or(Value::Null)
            };
            let mut safe = to_provider_connection_response(c);
            if let Value::Object(o) = &mut safe {
                o.insert("name".into(), name);
            }
            safe
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strips_core_secrets() {
        let c = json!({
            "id": "c1", "provider": "openai", "name": "X",
            "apiKey": "sk-x", "accessToken": "at", "refreshToken": "rt",
            "idToken": "it", "isActive": true
        });
        let safe = to_provider_connection_response(&c);
        for k in ["apiKey", "accessToken", "refreshToken", "idToken"] {
            assert!(safe.get(k).is_none(), "{k} must be stripped");
        }
        assert_eq!(safe["id"], json!("c1"));
        assert_eq!(safe["isActive"], json!(true));
    }

    #[test]
    fn aws_form_strips_session_token() {
        let c = json!({
            "provider": "bedrock",
            "providerSpecificData": { "sessionToken": "st", "region": "us-east-1" },
        });
        let safe = to_provider_connection_response(&c);
        assert!(safe["providerSpecificData"].get("sessionToken").is_none());
        assert_eq!(safe["providerSpecificData"]["region"], json!("us-east-1"));
    }

    #[test]
    fn non_aws_keeps_session_token() {
        let c = json!({
            "provider": "openai",
            "providerSpecificData": { "sessionToken": "st" },
        });
        let safe = to_provider_connection_response(&c);
        assert_eq!(safe["providerSpecificData"]["sessionToken"], json!("st"));
    }

    #[test]
    fn compatible_name_enrichment() {
        let mut node_map = Map::new();
        node_map.insert("openai-compatible-abc".into(), json!("My Node"));
        let conns = vec![
            json!({ "provider": "openai-compatible-abc", "name": null, "providerSpecificData": {} }),
            json!({ "provider": "openai-compatible-abc", "name": "Explicit", "providerSpecificData": {} }),
            json!({ "provider": "openai", "name": "Regular" }),
        ];
        let safe = safe_connections(&conns, &node_map);
        assert_eq!(safe[0]["name"], json!("My Node"));
        assert_eq!(safe[1]["name"], json!("Explicit"));
        assert_eq!(safe[2]["name"], json!("Regular"));
    }
}
