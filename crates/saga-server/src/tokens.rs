//! Access tokens for accounts, renewed with OAuth refresh where configured.
//!
//! An account with a `refresh_token` (CodeBuddy) gets its access token
//! renewed shortly before it expires, or when the gateway answers 401.
//! Renewed tokens are kept in state.sqlite, tied to the refresh token in
//! config.toml they came from; one refresh runs per account at a time.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use saga_config::{Account, Provider};
use saga_core::quirks::codebuddy::{self, REFRESH_EARLY_MS};
use saga_core::time::{now_ms, parse_iso_to_epoch_ms};
use saga_core::CoreError;
use saga_store::OAuthToken;

use crate::proxy::kind_of;
use crate::Shared;

type Key = (String, String);

#[derive(Debug, Clone)]
struct Cred {
    /// The config `refresh_token` this came from; a new one in the config
    /// makes this entry stale.
    seed: String,
    access: Option<String>,
    refresh: String,
    expires_ms: Option<i64>,
}

impl Cred {
    fn fresh(&self, now: i64) -> bool {
        self.access.is_some() && self.expires_ms.is_none_or(|e| e - REFRESH_EARLY_MS > now)
    }
}

#[derive(Default)]
pub struct Tokens {
    cache: Mutex<HashMap<Key, Cred>>,
    locks: Mutex<HashMap<Key, Arc<tokio::sync::Mutex<()>>>>,
}

fn key(provider: &Provider, account: &Account) -> Key {
    (provider.id.clone(), account.name.clone())
}

/// `refresh_token` from config, when this account can be refreshed.
fn seed<'a>(provider: &Provider, account: &'a Account) -> Option<&'a str> {
    kind_of(provider.kind).codebuddy()?;
    account.refresh_token.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

impl Tokens {
    fn lock_for(&self, k: &Key) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|p| p.into_inner());
        locks.entry(k.clone()).or_default().clone()
    }

    fn cached(&self, k: &Key, seed: &str) -> Option<Cred> {
        self.cache.lock().unwrap_or_else(|p| p.into_inner()).get(k).filter(|c| c.seed == seed).cloned()
    }

    /// Drop cached tokens (after the config changed); state.sqlite keeps them.
    pub fn forget_all(&self) {
        self.cache.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }

    fn remember(&self, k: Key, c: Cred) {
        self.cache.lock().unwrap_or_else(|p| p.into_inner()).insert(k, c);
    }
}

/// Current credentials: memory, else state.sqlite, else config.toml.
async fn load(state: &Shared, provider: &Provider, account: &Account, seed: &str) -> Cred {
    let k = key(provider, account);
    if let Some(c) = state.tokens.cached(&k, seed) {
        return c;
    }
    let store = state.store.clone();
    let (p, a, s) = (k.0.clone(), k.1.clone(), seed.to_string());
    let stored = tokio::task::spawn_blocking(move || store.get_token(&p, &a, &s)).await;
    let cred = match stored {
        Ok(Ok(Some(t))) => Cred {
            seed: seed.to_string(),
            access: Some(t.access_token),
            refresh: t.refresh_token,
            expires_ms: t.expires_ms,
        },
        other => {
            if let Ok(Err(e)) = other {
                tracing::warn!(error = %e, "reading stored token failed");
            }
            Cred {
                seed: seed.to_string(),
                access: account.token(),
                refresh: seed.to_string(),
                expires_ms: account.expires_at.as_deref().and_then(parse_iso_to_epoch_ms),
            }
        }
    };
    state.tokens.remember(k, cred.clone());
    cred
}

/// The token to send for this account, renewing it first when it is about
/// to expire. `None` when the account has no usable token.
pub async fn access_token(state: &Shared, provider: &Provider, account: &Account) -> Option<String> {
    let Some(seed) = seed(provider, account) else {
        return account.token();
    };
    let cred = load(state, provider, account, seed).await;
    if cred.fresh(now_ms()) {
        return cred.access;
    }
    match refresh(state, provider, account, cred.access.as_deref()).await {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::warn!(provider = %provider.id, account = %account.name, "token refresh failed: {}", e.message());
            cred.access
        }
    }
}

/// Whether a 401 for this account is worth a refresh-and-retry.
pub fn can_refresh(provider: &Provider, account: &Account) -> bool {
    seed(provider, account).is_some()
}

/// Renew the access token. `stale` is the token that just failed or
/// expired; if another request already replaced it, that result is reused.
pub async fn refresh(
    state: &Shared,
    provider: &Provider,
    account: &Account,
    stale: Option<&str>,
) -> Result<String, CoreError> {
    let Some(seed) = seed(provider, account) else {
        return Err(CoreError::InvalidRequest("account has no refresh_token".into()));
    };
    let k = key(provider, account);
    let lock = state.tokens.lock_for(&k);
    let _guard = lock.lock().await;

    let cred = load(state, provider, account, seed).await;
    if cred.access.as_deref() != stale && cred.fresh(now_ms()) {
        return Ok(cred.access.expect("fresh implies a token"));
    }

    let p = provider;
    let variant = kind_of(p.kind).codebuddy().expect("seed implies CodeBuddy");
    let renewed =
        codebuddy::refresh_token(state.upstream.client(), variant, p.base_url.as_deref(), &cred.refresh).await?;
    let now = now_ms();
    let token = OAuthToken {
        access_token: renewed.access_token.clone(),
        refresh_token: renewed.refresh_token.unwrap_or(cred.refresh),
        expires_ms: renewed.expires_in_s.map(|s| now + s as i64 * 1000),
        updated_ms: now,
    };
    state.tokens.remember(
        k.clone(),
        Cred {
            seed: seed.to_string(),
            access: Some(token.access_token.clone()),
            refresh: token.refresh_token.clone(),
            expires_ms: token.expires_ms,
        },
    );
    // Wait for the write: a rotated refresh token must survive a restart.
    let store = state.store.clone();
    let seed = seed.to_string();
    let (pid, acc) = k;
    let saved = tokio::task::spawn_blocking(move || store.put_token(&pid, &acc, &seed, &token)).await;
    if !matches!(saved, Ok(Ok(()))) {
        tracing::error!(account = %account.name, "renewed token could not be saved; it will be refreshed again after a restart");
    }
    tracing::info!(provider = %p.id, account = %account.name, expires_in_s = ?renewed.expires_in_s, "access token renewed");
    Ok(renewed.access_token)
}
