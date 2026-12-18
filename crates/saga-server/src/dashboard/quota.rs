//! Quota tracker: CodeBuddy credit packs per account, fetched on demand and
//! kept for a few minutes.

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Extension;
use futures::StreamExt;
use maud::html;

use saga_config::{Account, Provider};
use saga_core::quirks::codebuddy::{self, CreditPack};
use saga_core::time::now_ms;

use super::ui::{self, icon, num, render, status_pill, Page};
use super::{encode, Ctx, FlashQuery};
use crate::proxy::kind_of;
use crate::{tokens, Shared};

/// How long a fetched snapshot is reused.
const FRESH_MS: i64 = 10 * 60 * 1000;
/// Accounts asked at the same time.
const PARALLEL: usize = 6;

#[derive(Clone)]
pub struct Row {
    pub provider: String,
    pub account: String,
    pub result: Result<Vec<CreditPack>, String>,
}

#[derive(Clone)]
pub struct Snapshot {
    pub fetched_ms: i64,
    pub rows: Vec<Row>,
}

/// One account's packs; renews an expired OAuth token once.
async fn one(state: &Shared, p: &Provider, a: &Account) -> Result<Vec<CreditPack>, String> {
    let variant = kind_of(p.kind).codebuddy().ok_or("not a CodeBuddy provider")?;
    let token = tokens::access_token(state, p, a).await.ok_or("no token")?;
    let client = state.upstream.client();
    match codebuddy::fetch_credit_packs(client, variant, p.base_url.as_deref(), &token).await {
        Err(e) if e.status() == 401 && tokens::can_refresh(p, a) => {
            let fresh = tokens::refresh(state, p, a, Some(&token)).await.map_err(|e| e.message().to_string())?;
            codebuddy::fetch_credit_packs(client, variant, p.base_url.as_deref(), &fresh)
                .await
                .map_err(|e| e.message().to_string())
        }
        other => other.map_err(|e| e.message().to_string()),
    }
}

/// Ask every enabled CodeBuddy account, in config order.
pub async fn collect(state: &Shared) -> Snapshot {
    let cfg = state.config();
    let jobs: Vec<(usize, usize)> = cfg
        .providers
        .iter()
        .enumerate()
        .filter(|(_, p)| p.enabled && kind_of(p.kind).codebuddy().is_some())
        .flat_map(|(pi, p)| p.accounts.iter().enumerate().filter(|(_, a)| a.enabled).map(move |(ai, _)| (pi, ai)))
        .collect();
    let mut rows: Vec<(usize, Row)> = futures::stream::iter(jobs.into_iter().enumerate())
        .map(|(order, (pi, ai))| {
            let (state, cfg) = (state.clone(), cfg.clone());
            async move {
                let (p, a) = (&cfg.providers[pi], &cfg.providers[pi].accounts[ai]);
                let result = one(&state, p, a).await;
                if let Err(e) = &result {
                    tracing::warn!(provider = %p.id, account = %a.name, "quota check failed: {e}");
                }
                (order, Row { provider: p.id.clone(), account: a.name.clone(), result })
            }
        })
        .buffer_unordered(PARALLEL)
        .collect()
        .await;
    rows.sort_by_key(|(o, _)| *o);
    Snapshot { fetched_ms: now_ms(), rows: rows.into_iter().map(|(_, r)| r).collect() }
}

/// The cached snapshot, fetched again when stale. Concurrent page loads
/// share one fetch.
async fn snapshot(state: &Shared) -> Snapshot {
    let mut cache = state.dashboard.quota.lock().await;
    match cache.as_ref() {
        Some(s) if now_ms() - s.fetched_ms < FRESH_MS => s.clone(),
        _ => {
            let s = collect(state).await;
            *cache = Some(s.clone());
            s
        }
    }
}

pub async fn refresh(State(state): State<Shared>) -> Response {
    *state.dashboard.quota.lock().await = None;
    Redirect::to("/admin/quota").into_response()
}

fn credits(n: f64) -> String {
    if (n - n.round()).abs() < 0.005 {
        num(n.round() as i64)
    } else {
        format!("{}.{:02}", num(n.trunc() as i64), ((n.fract().abs()) * 100.0).round() as i64 % 100)
    }
}

pub async fn page(State(state): State<Shared>, Extension(ctx): Extension<Ctx>, Query(q): Query<FlashQuery>) -> Response {
    let any_codebuddy = state.config().providers.iter().any(|p| kind_of(p.kind).codebuddy().is_some());
    let snap = if any_codebuddy { Some(snapshot(&state).await) } else { None };
    let now = now_ms();

    let body = match &snap {
        None => html! {
            div.card { div.empty { "No CodeBuddy providers. The quota tracker reads CodeBuddy credit packs; other providers do not report credits." } }
        },
        Some(s) => {
            let ok: Vec<&Row> = s.rows.iter().filter(|r| r.result.is_ok()).collect();
            let packs = || ok.iter().flat_map(|r| r.result.as_ref().map(|p| p.as_slice()).unwrap_or(&[]));
            let total: f64 = packs().map(|p| p.total).sum();
            let left: f64 = packs().map(|p| (p.total - p.used).max(0.0)).sum();
            let next_reset = packs().filter(|p| p.recurring).filter_map(|p| p.resets_at_ms).filter(|t| *t > now).min();
            let next_expiry = packs().filter(|p| !p.recurring && p.total > p.used).filter_map(|p| p.resets_at_ms).filter(|t| *t > now).min();
            html! {
                div.grid.g4 {
                    div.card.stat { div.k { "Credits left" } div.v { (credits(left)) } div.s { "of " (credits(total)) } }
                    div.card.stat { div.k { "Accounts checked" } div.v { (ok.len()) " / " (s.rows.len()) } div.s { (s.rows.len() - ok.len()) " failed" } }
                    div.card.stat { div.k { "Next refill" } div.v { @if let Some(t) = next_reset { (ui::duration(t - now)) } @else { "–" } } div.s { "monthly packs" } }
                    div.card.stat { div.k { "Next bonus expiry" } div.v { @if let Some(t) = next_expiry { (ui::duration(t - now)) } @else { "–" } } div.s { "unused bonus credits" } }
                }
                div.card {
                    div.row.between {
                        div { h2 { "Accounts" } p.sub { "Updated " (ui::ago(s.fetched_ms, now)) ". Kept for 10 minutes." } }
                        form.inline method="post" action="/admin/quota/refresh" { button.btn.sm type="submit" { (icon("refresh")) "Refresh now" } }
                    }
                    div.tablewrap { table {
                        thead { tr { th { "Account" } th { "Pack" } th { "Used" } th.num { "Left" } th { "Resets / expires" } } }
                        tbody { @for r in &s.rows {
                            @match &r.result {
                                Err(e) => tr {
                                    td { a href={ "/admin/providers/" (encode(&r.provider)) } { (r.provider) "/" b { (r.account) } } }
                                    td colspan="4" { (status_pill("bad", "Error")) " " span.small.muted { (e.chars().take(120).collect::<String>()) } }
                                },
                                Ok(packs) if packs.is_empty() => tr {
                                    td { (r.provider) "/" b { (r.account) } }
                                    td colspan="4" { span.muted { "No credit packs." } }
                                },
                                Ok(packs) => { @for (i, p) in packs.iter().enumerate() {
                                    tr.sub[i > 0] {
                                        td { @if i == 0 { a href={ "/admin/providers/" (encode(&r.provider)) } { (r.provider) "/" b { (r.account) } } } }
                                        td { span.pill.brand[p.recurring] { (p.label) } }
                                        td {
                                            progress.quota.low[p.total > 0.0 && (p.total - p.used) / p.total < 0.15] value=(p.used.min(p.total)) max=(p.total.max(1.0)) {}
                                            div.small.muted { (credits(p.used)) " / " (credits(p.total)) }
                                        }
                                        td.num { b { (credits((p.total - p.used).max(0.0))) } }
                                        td.small {
                                            @match p.resets_at_ms {
                                                Some(t) if t > now => { @if p.recurring { "Resets in " } @else { "Expires in " } (ui::duration(t - now)) }
                                                Some(_) => span.muted { "ended" },
                                                None => span.muted { "–" },
                                            }
                                        }
                                    }
                                } },
                            }
                        } }
                    } }
                }
            }
        }
    };
    render(
        Page {
            ctx: &ctx,
            active: "quota",
            title: "Quota Tracker",
            subtitle: "CodeBuddy credit packs per account.",
            flash: q.flash(),
            refresh: None,
            actions: None,
        },
        body,
    )
    .into_response()
}
