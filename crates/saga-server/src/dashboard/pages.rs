//! Dashboard pages (GET handlers).

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::Extension;
use maud::{html, Markup};

use saga_config::{Account, ComboStrategy, Config, Model, Provider, ProviderKind, Strategy};
use saga_core::time::{now_ms, utc_day};
use saga_store::{Cooldown, UsageRow};

use super::ui::{self, icon, num, render, status_pill, Flash, Page};
use super::{encode, Ctx, FlashQuery, UsageQuery};
use crate::health::ALL_MODELS;
use crate::Shared;

// ── Shared bits ─────────────────────────────────────────────────────────────

fn kind_label(k: ProviderKind) -> &'static str {
    match k {
        ProviderKind::Openai => "OpenAI-compatible",
        ProviderKind::CodebuddyCn => "CodeBuddy CN",
        ProviderKind::CodebuddyIntl => "CodeBuddy Intl",
    }
}

fn kind_value(k: ProviderKind) -> &'static str {
    match k {
        ProviderKind::Openai => "openai",
        ProviderKind::CodebuddyCn => "codebuddy-cn",
        ProviderKind::CodebuddyIntl => "codebuddy-intl",
    }
}

/// How one account stands right now.
struct AccountStatus {
    /// Account-wide rest, if any.
    resting_until: Option<i64>,
    /// Models resting on their own.
    model_rests: Vec<Cooldown>,
    last_error: Option<String>,
    has_token: bool,
}

impl AccountStatus {
    fn of(provider: &Provider, account: &Account, cooldowns: &[Cooldown], now: i64) -> AccountStatus {
        let mine: Vec<&Cooldown> =
            cooldowns.iter().filter(|c| c.provider == provider.id && c.account == account.name && c.until_ms > now).collect();
        let resting_until = mine.iter().filter(|c| c.model == ALL_MODELS).map(|c| c.until_ms).max();
        let model_rests = mine.iter().filter(|c| c.model != ALL_MODELS).map(|c| (*c).clone()).collect();
        let last_error = mine.iter().max_by_key(|c| c.until_ms).and_then(|c| c.last_error.clone());
        let has_token = account.token().is_some() || account.refresh_token.as_deref().is_some_and(|r| !r.trim().is_empty());
        AccountStatus { resting_until, model_rests, last_error, has_token }
    }

    fn ready(&self) -> bool {
        self.has_token && self.resting_until.is_none()
    }

    fn pill(&self, account: &Account, now: i64) -> Markup {
        if !account.enabled {
            status_pill("", "Disabled")
        } else if !self.has_token {
            status_pill("bad", "No token")
        } else if let Some(until) = self.resting_until {
            status_pill("warn", &format!("Resting {}", ui::duration(until - now)))
        } else if !self.model_rests.is_empty() {
            status_pill("info", &format!("{} model(s) resting", self.model_rests.len()))
        } else {
            status_pill("ok", "Ready")
        }
    }
}

fn initials(id: &str) -> String {
    id.chars().filter(|c| c.is_alphanumeric()).take(2).collect::<String>().to_uppercase()
}

fn base_url(ctx: &Ctx) -> String {
    format!("http://{}/v1", if ctx.host.is_empty() { "localhost:20128" } else { &ctx.host })
}

fn today_usage(state: &Shared) -> Vec<UsageRow> {
    state.store.usage_since(&utc_day(now_ms())).unwrap_or_default()
}

// ── Overview ────────────────────────────────────────────────────────────────

pub async fn overview(State(state): State<Shared>, Extension(ctx): Extension<Ctx>, Query(q): Query<FlashQuery>) -> Response {
    let cfg = state.config();
    let now = now_ms();
    let cooldowns = state.health.snapshot();
    let today = today_usage(&state);
    let req_today: i64 = today.iter().map(|r| r.requests).sum();
    let err_today: i64 = today.iter().map(|r| r.errors).sum();
    let tok_today: i64 = today.iter().map(|r| r.prompt_tokens + r.completion_tokens).sum();
    let keys = state.store.active_key_count().unwrap_or(0);

    let mut total = 0;
    let mut ready = 0;
    let rows: Vec<(&Provider, usize, usize)> = cfg
        .providers
        .iter()
        .map(|p| {
            let active: Vec<&Account> = p.accounts.iter().filter(|a| a.enabled).collect();
            let r = active.iter().filter(|a| AccountStatus::of(p, a, &cooldowns, now).ready()).count();
            if p.enabled {
                total += active.len();
                ready += r;
            }
            (p, r, active.len())
        })
        .collect();
    let mut resting: Vec<&Cooldown> = cooldowns.iter().filter(|c| c.until_ms > now).collect();
    resting.sort_by_key(|c| c.until_ms);

    let body = html! {
        div.grid.g4 {
            div.card.stat { div.k { "Accounts ready" } div.v { (ready) " / " (total) } div.s { (cfg.providers.len()) " providers" } }
            div.card.stat { div.k { "Requests today" } div.v { (num(req_today)) } div.s { (num(err_today)) " failed (UTC day)" } }
            div.card.stat { div.k { "Tokens today" } div.v { (num(tok_today)) } div.s { "prompt + output" } }
            div.card.stat { div.k { "Active API keys" } div.v { (keys) } div.s { (cfg.combos.len()) " combos" } }
        }
        div.card {
            div.row.between {
                div { h2 { "Endpoint" } p.sub { "Point any OpenAI-compatible client here, with one of your API keys." } }
                a.btn.sm href="/admin/keys" { (icon("key")) "Manage keys" }
            }
            code.codebox { (base_url(&ctx)) }
        }
        div.card {
            div.row.between {
                div { h2 { "Providers" } p.sub { "Accounts that can take a request right now." } }
                a.btn.sm href="/admin/providers" { "All providers" }
            }
            @if rows.is_empty() {
                div.empty { "No providers yet. " a.muted href="/admin/providers" { "Add one" } }
            } @else {
                div.tablewrap { table {
                    thead { tr { th { "Provider" } th { "Type" } th.num { "Models" } th.num { "Ready" } th { "Status" } } }
                    tbody { @for (p, r, n) in &rows {
                        tr {
                            td { a href={ "/admin/providers/" (encode(&p.id)) } { b { (p.id) } } }
                            td.muted { (kind_label(p.kind)) }
                            td.num { (p.models.len()) }
                            td.num { (r) " / " (n) }
                            td {
                                @if !p.enabled { (status_pill("", "Disabled")) }
                                @else if *n == 0 { (status_pill("bad", "No accounts")) }
                                @else if *r == 0 { (status_pill("warn", "All resting")) }
                                @else if r < n { (status_pill("info", "Some resting")) }
                                @else { (status_pill("ok", "Ready")) }
                            }
                        }
                    } }
                } }
            }
        }
        @if !resting.is_empty() {
            div.card {
                h2 { "Resting now" }
                p.sub { "Accounts or models that failed and wait before the next try." }
                div.tablewrap { table {
                    thead { tr { th { "Account" } th { "Model" } th { "Back in" } th { "Last error" } } }
                    tbody { @for c in resting.iter().take(50) {
                        tr {
                            td { a href={ "/admin/providers/" (encode(&c.provider)) } { (c.provider) "/" (c.account) } }
                            td.mono { @if c.model == ALL_MODELS { "all models" } @else { (c.model) } }
                            td { (ui::duration(c.until_ms - now)) }
                            td.small.muted { (c.last_error.as_deref().unwrap_or("").chars().take(140).collect::<String>()) }
                        }
                    } }
                } }
            }
        }
    };
    render(
        Page { ctx: &ctx, active: "overview", title: "Overview", subtitle: "Refreshes every 30 seconds.", flash: q.flash(), refresh: Some(30), actions: None },
        body,
    )
    .into_response()
}

// ── Endpoint & keys ─────────────────────────────────────────────────────────

pub async fn keys(State(state): State<Shared>, Extension(ctx): Extension<Ctx>, Query(q): Query<FlashQuery>) -> Response {
    keys_page(&state, &ctx, q.flash(), None).into_response()
}

/// `created`: a key just made, shown once.
pub fn keys_page(state: &Shared, ctx: &Ctx, flash: Option<Flash>, created: Option<(String, String)>) -> Markup {
    let now = now_ms();
    let mut keys = state.store.list_keys().unwrap_or_default();
    keys.sort_by_key(|k| (k.revoked_ms.is_some(), std::cmp::Reverse(k.created_ms)));
    let url = base_url(ctx);
    let required = state.config().server.require_api_key;
    let body = html! {
        @if let Some((name, secret)) = &created {
            div.card {
                h2 { "Key " (name) " created" }
                p.sub { "Copy it now. It is stored only as a hash and will not be shown again." }
                code.secret { (secret) }
            }
        }
        div.card {
            h2 { "Endpoint" }
            p.sub {
                "Base URL for clients. "
                @if required { "Every request needs an API key (Authorization: Bearer …)." } @else { "API keys are not required on this server." }
            }
            code.codebox { (url) }
            details {
                summary { "Example request" }
                code.codebox {
                    "curl " (url) "/chat/completions \\\n  -H \"Authorization: Bearer $SAGA_KEY\" \\\n  -H \"Content-Type: application/json\" \\\n  -d '{\"model\":\"<combo or provider/model>\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}]}'"
                }
            }
        }
        div.card {
            div.row.between {
                div { h2 { "API keys" } p.sub { "Keys your clients use to call Saga Router." } }
                button.btn.primary popovertarget="new-key" { (icon("plus")) "New key" }
            }
            @if keys.is_empty() {
                div.empty { "No keys yet." }
            } @else {
                div.tablewrap { table {
                    thead { tr { th { "Name" } th { "Key" } th { "Created" } th { "Last used" } th { "Status" } th {} } }
                    tbody { @for k in &keys {
                        tr {
                            td { b { (k.name) } }
                            td.mono.muted { (k.hint) }
                            td.small { (ui::datetime(k.created_ms)) }
                            td.small { @if let Some(u) = k.last_used_ms { (ui::ago(u, now)) } @else { span.muted { "never" } } }
                            td { @if k.revoked_ms.is_some() { (status_pill("", "Revoked")) } @else { (status_pill("ok", "Active")) } }
                            td.num { @if k.revoked_ms.is_none() {
                                form.inline method="post" action={ "/admin/keys/" (encode(&k.id)) "/revoke" } {
                                    button.btn.sm.danger type="submit" { "Revoke" }
                                }
                            } }
                        }
                    } }
                } }
            }
        }
        div #new-key popover {
            h3 { "New API key" }
            form method="post" action="/admin/keys" {
                div.field { label for="kname" { "Name" } input #kname type="text" name="name" required maxlength="64" placeholder="laptop, omp, teammate…"; }
                div.row { button.btn.primary type="submit" { "Create key" } button.btn type="button" popovertarget="new-key" popovertargetaction="hide" { "Cancel" } }
            }
        }
    };
    render(Page { ctx, active: "keys", title: "Endpoint & Key", subtitle: "", flash, refresh: None, actions: None }, body)
}

// ── Providers ───────────────────────────────────────────────────────────────

fn models_text(models: &[Model]) -> String {
    models
        .iter()
        .map(|m| match m {
            Model::Name(n) => n.clone(),
            Model::Mapped { id, upstream } => format!("{id} = {upstream}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Provider fields, for the add and edit forms.
fn provider_fields(p: Option<&Provider>) -> Markup {
    let kind = p.map_or(ProviderKind::Openai, |p| p.kind);
    let rr = p.is_some_and(|p| p.strategy == Strategy::RoundRobin);
    html! {
        div.cols {
            div.field {
                label for="ptype" { "Type" }
                select #ptype name="kind" {
                    @for k in [ProviderKind::Openai, ProviderKind::CodebuddyIntl, ProviderKind::CodebuddyCn] {
                        option value=(kind_value(k)) selected[k == kind] { (kind_label(k)) }
                    }
                }
            }
            div.field {
                label for="pstrat" { "Account order" }
                select #pstrat name="strategy" {
                    option value="priority" selected[!rr] { "Priority (lowest first)" }
                    option value="round-robin" selected[rr] { "Round-robin" }
                }
            }
        }
        div.field {
            label for="purl" { "Base URL" }
            input #purl type="text" name="base_url" value=(p.and_then(|p| p.base_url.clone()).unwrap_or_default()) placeholder="https://api.example.com/v1";
            div.hint { "Required for OpenAI-compatible providers. CodeBuddy uses its own when blank." }
        }
        div.field {
            label for="pmodels" { "Models" }
            textarea #pmodels name="models" placeholder="model-a\nfast = model-a-turbo" { (p.map(|p| models_text(&p.models)).unwrap_or_default()) }
            div.hint { "One per line. " code { "name = upstream-name" } " exposes a model under another name." }
        }
        div.field {
            label for="palias" { "Aliases" }
            input #palias type="text" name="aliases" value=(p.map(|p| p.aliases.join(", ")).unwrap_or_default()) placeholder="optional, comma separated";
            div.hint { "Other prefixes clients may use, e.g. " code { "cb/model" } "." }
        }
        div.field { label.check { input type="checkbox" name="enabled" value="1" checked[p.is_none_or(|p| p.enabled)]; "Enabled" } }
    }
}

pub async fn providers(State(state): State<Shared>, Extension(ctx): Extension<Ctx>, Query(q): Query<FlashQuery>) -> Response {
    let cfg = state.config();
    let now = now_ms();
    let cooldowns = state.health.snapshot();
    let body = html! {
        @if cfg.providers.is_empty() {
            div.card { div.empty { "No providers yet. Add the first one." } }
        } @else {
            div.grid.g3 { @for p in &cfg.providers {
                @let active: Vec<&Account> = p.accounts.iter().filter(|a| a.enabled).collect();
                @let ready = active.iter().filter(|a| AccountStatus::of(p, a, &cooldowns, now).ready()).count();
                a.card.pcard href={ "/admin/providers/" (encode(&p.id)) } {
                    div.top {
                        div.avatar { (initials(&p.id)) }
                        div { b { (p.id) } div.small.muted { (kind_label(p.kind)) } }
                        div.right { @if p.enabled { (status_pill("ok", "On")) } @else { (status_pill("", "Off")) } }
                    }
                    div.row.small.muted { span { (p.models.len()) " models" } span { "·" } span { (ready) " / " (active.len()) " accounts ready" } }
                    @if !p.models.is_empty() {
                        div.chips { @for m in p.models.iter().take(6) { span.chip { (m.id()) } } @if p.models.len() > 6 { span.chip { "+" (p.models.len() - 6) } } }
                    }
                }
            } }
        }
        div #new-provider popover {
            h3 { "Add provider" }
            form method="post" action="/admin/providers" {
                div.field {
                    label for="pid" { "ID" }
                    input #pid type="text" name="id" required pattern="[A-Za-z0-9._-]+" placeholder="river, cbai…";
                    div.hint { "Clients call " code { "<id>/<model>" } ". Letters, digits, '.', '-', '_'. Cannot be changed later." }
                }
                (provider_fields(None))
                div.row { button.btn.primary type="submit" { "Add provider" } button.btn type="button" popovertarget="new-provider" popovertargetaction="hide" { "Cancel" } }
            }
        }
    };
    let actions = html! { button.btn.primary popovertarget="new-provider" { (icon("plus")) "Add provider" } };
    render(
        Page {
            ctx: &ctx,
            active: "providers",
            title: "Providers",
            subtitle: "Upstreams Saga Router forwards to, each with its accounts.",
            flash: q.flash(),
            refresh: None,
            actions: Some(actions),
        },
        body,
    )
    .into_response()
}

fn auth_summary(a: &Account) -> Markup {
    html! {
        div.chips {
            @if a.api_key.as_deref().is_some_and(|k| !k.trim().is_empty()) { span.chip { "key stored" } }
            @if let Some(env) = &a.api_key_env {
                @if std::env::var(env).is_ok_and(|v| !v.trim().is_empty()) { span.chip { "env " (env) } }
                @else { span.chip.bad { "env " (env) " not set" } }
            }
            @if a.refresh_token.as_deref().is_some_and(|k| !k.trim().is_empty()) { span.chip { "auto refresh" } }
        }
    }
}

fn account_fields(f: &str, a: Option<&Account>, oauth: bool) -> Markup {
    let editing = a.is_some();
    let keep = if editing { "Leave blank to keep the current one." } else { "" };
    html! {
        div.field {
            label for={ (f) "-key" } { "API key / access token" }
            input id={ (f) "-key" } type="password" name="api_key" autocomplete="off" placeholder=(if editing { "••••••••  (unchanged)" } else { "paste the key" });
            div.hint { "Write-only: it is never shown again. " (keep) }
        }
        @if editing && a.is_some_and(|a| a.api_key.is_some()) {
            div.field { label.check { input type="checkbox" name="clear_key" value="1"; "Remove the stored key" } }
        }
        div.cols {
            div.field {
                label for={ (f) "-env" } { "Or read it from env" }
                input id={ (f) "-env" } type="text" name="api_key_env" value=(a.and_then(|a| a.api_key_env.clone()).unwrap_or_default()) placeholder="RIVER_KEY_1";
            }
            div.field {
                label for={ (f) "-prio" } { "Priority" }
                input id={ (f) "-prio" } type="number" name="priority" value=(a.map_or(0, |a| a.priority)) step="1";
                div.hint { "Lower is tried first." }
            }
        }
        @if oauth {
            div.field {
                label for={ (f) "-rt" } { "Refresh token" }
                input id={ (f) "-rt" } type="password" name="refresh_token" autocomplete="off" placeholder=(if editing { "••••••••  (unchanged)" } else { "optional" });
                div.hint { "With it, the access token is renewed automatically. " (keep) }
            }
        }
        div.field { label.check { input type="checkbox" name="enabled" value="1" checked[a.is_none_or(|a| a.enabled)]; "Enabled" } }
    }
}

pub async fn provider(
    State(state): State<Shared>,
    Extension(ctx): Extension<Ctx>,
    Path(id): Path<String>,
    Query(q): Query<FlashQuery>,
) -> Response {
    let cfg = state.config();
    let Some(p) = cfg.providers.iter().find(|p| p.id == id) else {
        return super::back("/admin/providers", Err(format!("No provider {id:?}.")));
    };
    let now = now_ms();
    let cooldowns = state.health.snapshot();
    let oauth = p.kind != ProviderKind::Openai;
    let pid = encode(&p.id);
    let body = html! {
        div.card {
            div.row.between {
                div { h2 { "Accounts" } p.sub { "Tried " @if p.strategy == Strategy::RoundRobin { "in turn (round-robin)" } @else { "by priority" } "; a failing account rests and the next one takes over." } }
                button.btn.primary popovertarget="new-account" { (icon("plus")) "Add account" }
            }
            @if p.accounts.is_empty() {
                div.empty { "No accounts yet." }
            } @else {
                div.tablewrap { table {
                    thead { tr { th { "Account" } th { "Credentials" } th.num { "Priority" } th { "Status" } th {} } }
                    tbody { @for (i, a) in p.accounts.iter().enumerate() {
                        @let st = AccountStatus::of(p, a, &cooldowns, now);
                        @let aid = encode(&a.name);
                        tr {
                            td { b { (a.name) } @if let Some(e) = &st.last_error { div.small.muted { (e.chars().take(90).collect::<String>()) } } }
                            td { (auth_summary(a)) }
                            td.num { (a.priority) }
                            td { (st.pill(a, now)) }
                            td.num {
                                div.row {
                                    @if st.resting_until.is_some() || !st.model_rests.is_empty() {
                                        form.inline method="post" action={ "/admin/providers/" (pid) "/accounts/" (aid) "/reset" } {
                                            button.btn.sm type="submit" title="Clear cooldowns" { (icon("refresh")) }
                                        }
                                    }
                                    button.btn.sm popovertarget={ "acc-" (i) } { (icon("edit")) "Edit" }
                                }
                                div id={ "acc-" (i) } popover {
                                    h3 { "Edit " (a.name) }
                                    form method="post" action={ "/admin/providers/" (pid) "/accounts/" (aid) } {
                                        (account_fields(&format!("acc-{i}-f"), Some(a), oauth))
                                        div.row { button.btn.primary type="submit" { "Save" } button.btn type="button" popovertarget={ "acc-" (i) } popovertargetaction="hide" { "Cancel" } }
                                    }
                                    form method="post" action={ "/admin/providers/" (pid) "/accounts/" (aid) "/delete" } {
                                        hr;
                                        div.row {
                                            label.check { input type="checkbox" name="confirm" value="1" required; "Delete this account" }
                                            button.btn.sm.danger.right type="submit" { (icon("trash")) "Delete" }
                                        }
                                    }
                                }
                            }
                        }
                    } }
                } }
            }
        }
        div.card {
            h2 { "Settings" }
            p.sub { "Saving rewrites config.toml (comments are not kept; the previous file stays as config.toml.bak) and applies at once." }
            form method="post" action={ "/admin/providers/" (pid) } {
                (provider_fields(Some(p)))
                button.btn.primary type="submit" { "Save provider" }
            }
        }
        div.card {
            h2 { "Delete provider" }
            p.sub { "Removes it and its accounts from config.toml. Combos that name it stop using it." }
            form method="post" action={ "/admin/providers/" (pid) "/delete" } {
                div.row {
                    label.check { input type="checkbox" name="confirm" value="1" required; "I want to delete " (p.id) }
                    button.btn.danger type="submit" { (icon("trash")) "Delete" }
                }
            }
        }
        div #new-account popover {
            h3 { "Add account to " (p.id) }
            form method="post" action={ "/admin/providers/" (pid) "/accounts" } {
                div.field { label for="new-acc-name" { "Name" } input #new-acc-name type="text" name="name" required placeholder="main, Key 2…"; }
                (account_fields("new-acc", None, oauth))
                div.row { button.btn.primary type="submit" { "Add account" } button.btn type="button" popovertarget="new-account" popovertargetaction="hide" { "Cancel" } }
            }
        }
    };
    let actions = html! { a.btn href="/admin/providers" { (icon("back")) "Providers" } };
    let subtitle = format!("{} · {} models · clients call {}/<model>", kind_label(p.kind), p.models.len(), p.id);
    render(
        Page { ctx: &ctx, active: "providers", title: &p.id, subtitle: &subtitle, flash: q.flash(), refresh: None, actions: Some(actions) },
        body,
    )
    .into_response()
}

// ── Combos ──────────────────────────────────────────────────────────────────

fn combo_form(id: &str, c: Option<&saga_config::Combo>) -> Markup {
    let rr = c.is_some_and(|c| c.strategy == ComboStrategy::RoundRobin);
    html! {
        div id=(id) popover {
            h3 { @if let Some(c) = c { "Edit " (c.name) } @else { "New combo" } }
            form method="post" action="/admin/combos" {
                input type="hidden" name="original" value=(c.map(|c| c.name.clone()).unwrap_or_default());
                div.field { label for={ (id) "-name" } { "Name" } input id={ (id) "-name" } type="text" name="name" required value=(c.map(|c| c.name.clone()).unwrap_or_default()) placeholder="smart"; div.hint { "Clients use this as the model name." } }
                div.field {
                    label for={ (id) "-models" } { "Models, in order" }
                    textarea id={ (id) "-models" } name="models" required placeholder="cbai/deepseek-v4.1-flash\nriver-ai/GLM-5.3(high)" { (c.map(|c| c.models.join("\n")).unwrap_or_default()) }
                    div.hint { "One per line: " code { "provider/model" } ", a bare model name, or with a thinking level like " code { "(high)" } "." }
                }
                div.cols {
                    div.field {
                        label for={ (id) "-strat" } { "Strategy" }
                        select id={ (id) "-strat" } name="strategy" {
                            option value="fallback" selected[!rr] { "Fallback (always start at the top)" }
                            option value="round-robin" selected[rr] { "Round-robin (take turns)" }
                        }
                    }
                    div.field { label for={ (id) "-sticky" } { "Sticky limit" } input id={ (id) "-sticky" } type="number" name="sticky_limit" min="1" value=(c.and_then(|c| c.sticky_limit).map(|s| s.to_string()).unwrap_or_default()) placeholder="1"; div.hint { "Round-robin: requests per model before moving on." } }
                }
                div.row { button.btn.primary type="submit" { "Save combo" } button.btn type="button" popovertarget=(id) popovertargetaction="hide" { "Cancel" } }
            }
        }
    }
}

pub async fn combos(State(state): State<Shared>, Extension(ctx): Extension<Ctx>, Query(q): Query<FlashQuery>) -> Response {
    let cfg: std::sync::Arc<Config> = state.config();
    let body = html! {
        @if cfg.combos.is_empty() {
            div.card { div.empty { "No combos yet. A combo is a model name that tries several models in turn." } }
        } @else {
            div.grid.g3 { @for (i, c) in cfg.combos.iter().enumerate() {
                div.card.pcard {
                    div.top {
                        div.avatar { (icon("layers")) }
                        div { b { (c.name) } div.small.muted {
                            @if c.strategy == ComboStrategy::RoundRobin { "Round-robin" @if let Some(s) = c.sticky_limit { " · sticky " (s) } } @else { "Fallback" }
                        } }
                    }
                    ol.small {
                        @for m in &c.models {
                            @let (base, _) = saga_core::shape::split_thinking_suffix(m);
                            @let found = !cfg.resolve_entry(base).is_empty();
                            li { span.chip.bad[!found] title=(if found { "" } else { "Not served by any enabled provider" }) { (m) } }
                        }
                    }
                    div.row {
                        button.btn.sm popovertarget={ "combo-" (i) } { (icon("edit")) "Edit" }
                        form.inline.right method="post" action={ "/admin/combos/" (encode(&c.name)) "/delete" } {
                            button.btn.sm.danger type="submit" { (icon("trash")) }
                        }
                    }
                    (combo_form(&format!("combo-{i}"), Some(c)))
                }
            } }
        }
        (combo_form("new-combo", None))
    };
    let actions = html! { button.btn.primary popovertarget="new-combo" { (icon("plus")) "New combo" } };
    render(
        Page {
            ctx: &ctx,
            active: "combos",
            title: "Combos",
            subtitle: "One model name that falls back across several models.",
            flash: q.flash(),
            refresh: None,
            actions: Some(actions),
        },
        body,
    )
    .into_response()
}

// ── Usage ───────────────────────────────────────────────────────────────────

#[derive(Default, Clone, Copy)]
struct Sum {
    requests: i64,
    errors: i64,
    prompt: i64,
    output: i64,
}

impl Sum {
    fn add(&mut self, r: &UsageRow) {
        self.requests += r.requests;
        self.errors += r.errors;
        self.prompt += r.prompt_tokens;
        self.output += r.completion_tokens;
    }
}

/// Bar chart of requests per day (failed part in red). Built from numbers only.
fn chart(days: &[(String, Sum)]) -> String {
    let (w, h, pad_l, pad_b) = (760.0_f64, 200.0_f64, 44.0_f64, 24.0_f64);
    let max = days.iter().map(|(_, s)| s.requests).max().unwrap_or(0).max(1) as f64;
    let n = days.len().max(1) as f64;
    let slot = (w - pad_l) / n;
    let bw = (slot * 0.62).max(2.0);
    let plot_h = h - pad_b - 8.0;
    let mut svg = format!(r#"<svg class="chart" viewBox="0 0 {w} {h}" width="100%" role="img" aria-label="Requests per day">"#);
    for i in 0..=2 {
        let v = max * i as f64 / 2.0;
        let y = 8.0 + plot_h - plot_h * i as f64 / 2.0;
        svg += &format!(r#"<line x1="{pad_l}" x2="{w}" y1="{y:.1}" y2="{y:.1}"/><text x="{:.1}" y="{:.1}" text-anchor="end">{}</text>"#, pad_l - 6.0, y + 4.0, num(v.round() as i64));
    }
    let every = (days.len() / 10).max(1);
    for (i, (day, s)) in days.iter().enumerate() {
        let x = pad_l + slot * i as f64 + (slot - bw) / 2.0;
        let bh = plot_h * s.requests as f64 / max;
        let eh = plot_h * s.errors as f64 / max;
        let y = 8.0 + plot_h - bh;
        svg += &format!(r#"<rect class="b" x="{x:.1}" y="{y:.1}" width="{bw:.1}" height="{bh:.1}" rx="3"><title>{day}: {} requests, {} failed</title></rect>"#, s.requests, s.errors);
        if eh > 0.0 {
            svg += &format!(r#"<rect class="e" x="{x:.1}" y="{:.1}" width="{bw:.1}" height="{eh:.1}" rx="2"/>"#, 8.0 + plot_h - eh);
        }
        if i % every == 0 {
            svg += &format!(r#"<text x="{:.1}" y="{:.1}" text-anchor="middle">{}</text>"#, x + bw / 2.0, h - 6.0, &day[5..]);
        }
    }
    svg + "</svg>"
}

pub async fn usage(State(state): State<Shared>, Extension(ctx): Extension<Ctx>, Query(q): Query<UsageQuery>) -> Response {
    let days = q.days.unwrap_or(7).clamp(1, 90);
    let now = now_ms();
    let since = utc_day(now - (days - 1) * 86_400_000);
    let rows = state.store.usage_since(&since).unwrap_or_default();

    let mut per_day: BTreeMap<String, Sum> = (0..days).map(|i| (utc_day(now - (days - 1 - i) * 86_400_000), Sum::default())).collect();
    let mut per_model: BTreeMap<(String, String), Sum> = BTreeMap::new();
    let mut per_account: BTreeMap<(String, String), Sum> = BTreeMap::new();
    let mut total = Sum::default();
    for r in &rows {
        per_day.entry(r.day.clone()).or_default().add(r);
        per_model.entry((r.provider.clone(), r.model.clone())).or_default().add(r);
        per_account.entry((r.provider.clone(), r.account.clone())).or_default().add(r);
        total.add(r);
    }
    let per_day: Vec<(String, Sum)> = per_day.into_iter().collect();
    let mut models: Vec<_> = per_model.into_iter().collect();
    models.sort_by_key(|(_, s)| std::cmp::Reverse(s.requests));
    let mut accounts: Vec<_> = per_account.into_iter().collect();
    accounts.sort_by_key(|(_, s)| std::cmp::Reverse(s.requests));

    let table = |title: &str, first: &str, items: &[((String, String), Sum)], sep: &str| {
        html! {
            div.card {
                h2 { (title) }
                @if items.is_empty() { div.empty { "Nothing yet." } } @else {
                    div.tablewrap { table {
                        thead { tr { th { (first) } th.num { "Requests" } th.num { "Failed" } th.num { "Prompt tokens" } th.num { "Output tokens" } } }
                        tbody { @for ((a, b), s) in items {
                            tr { td.mono { (a) (sep) (b) } td.num { (num(s.requests)) } td.num { (num(s.errors)) } td.num { (num(s.prompt)) } td.num { (num(s.output)) } }
                        } }
                    } }
                }
            }
        }
    };
    let body = html! {
        div.grid.g4 {
            div.card.stat { div.k { "Requests" } div.v { (num(total.requests)) } div.s { "last " (days) " days" } }
            div.card.stat { div.k { "Failed" } div.v { (num(total.errors)) } div.s {
                @if total.requests > 0 { (format!("{:.1}", total.errors as f64 * 100.0 / total.requests as f64)) "% of attempts" } @else { "–" }
            } }
            div.card.stat { div.k { "Prompt tokens" } div.v { (num(total.prompt)) } }
            div.card.stat { div.k { "Output tokens" } div.v { (num(total.output)) } }
        }
        div.card {
            div.row.between {
                div { h2 { "Requests per day" } p.sub { "Attempts per upstream call (UTC days); a fallback counts once per account tried." } }
                div.row { @for d in [1, 7, 30, 90] {
                    a.btn.sm.primary[d == days] href={ "/admin/usage?days=" (d) } { @if d == 1 { "Today" } @else { (d) "d" } }
                } }
            }
            (ui::raw(chart(&per_day)))
        }
        (table("By model", "Provider / model", &models, "/"))
        (table("By account", "Provider / account", &accounts, "/"))
    };
    render(Page { ctx: &ctx, active: "usage", title: "Usage", subtitle: "", flash: None, refresh: None, actions: None }, body).into_response()
}

// ── Sign in ─────────────────────────────────────────────────────────────────

pub fn login(error: Option<&str>) -> Markup {
    ui::bare(
        "Sign in",
        html! {
            div.card {
                div.brand { div.logo { "S" } div { b { "Saga Router" } small { "Dashboard" } } }
                @if let Some(e) = error { div.flash.bad { (e) } }
                form method="post" action="/admin/login" {
                    div.field { label for="pw" { "Password" } input #pw type="password" name="password" required autofocus autocomplete="current-password"; }
                    button.btn.primary type="submit" { (icon("lock")) "Sign in" }
                }
                p.small.muted { "Forgot it? On the server run " code { "saga-router dashboard-password" } "." }
            }
        },
    )
}
