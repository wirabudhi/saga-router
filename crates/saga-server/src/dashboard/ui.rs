//! Layout, styles and small view helpers for the dashboard.

use maud::{html, Markup, PreEscaped, DOCTYPE};

use super::Ctx;

/// Stylesheet served at `/admin/assets/app.css`. Warm, light look with an
/// orange accent; no web fonts, no icon fonts.
pub const CSS: &str = r#"
:root{
  --brand:#e56a4a;--brand-hover:#c24a2f;--brand-soft:#fff2ed;--brand-ring:rgba(229,106,74,.18);
  --bg:#fdfaf6;--bg-alt:#f7f3ee;--surface:#fff;--surface-2:rgba(15,23,42,.055);
  --sidebar:rgba(244,241,236,.85);--border:rgba(15,23,42,.09);--border-soft:rgba(15,23,42,.05);
  --text:#0a0a0a;--muted:#6b7280;--subtle:#9ca3af;
  --ok:#047857;--ok-bg:#ecfdf5;--warn:#b45309;--warn-bg:#fffbeb;--bad:#b91c1c;--bad-bg:#fef2f2;--info:#1d4ed8;--info-bg:#eff6ff;
  --r:12px;--r-lg:22px;--shadow:0 1px 2px rgba(0,0,0,.04);--shadow-warm:0 2px 12px -2px rgba(229,106,74,.18);
  --shadow-elev:0 12px 28px -4px rgba(15,23,42,.08);
  color-scheme:light;
}
@media (prefers-color-scheme:dark){:root{
  --brand-soft:rgba(229,106,74,.14);--bg:#141210;--bg-alt:#1b1916;--surface:#1f1c19;--surface-2:rgba(255,255,255,.06);
  --sidebar:rgba(27,25,22,.9);--border:rgba(255,255,255,.09);--border-soft:rgba(255,255,255,.05);
  --text:#f5f2ee;--muted:#a8a29e;--subtle:#78716c;
  --ok:#34d399;--ok-bg:rgba(52,211,153,.1);--warn:#fbbf24;--warn-bg:rgba(251,191,36,.1);--bad:#f87171;--bad-bg:rgba(248,113,113,.1);
  --info:#93c5fd;--info-bg:rgba(147,197,253,.1);color-scheme:dark;
}}
*{box-sizing:border-box}
html,body{margin:0;background:var(--bg);color:var(--text);
  font:14px/1.5 ui-sans-serif,system-ui,-apple-system,"Segoe UI",Roboto,"Helvetica Neue",Arial,sans-serif}
a{color:inherit;text-decoration:none}
code,.mono{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:12.5px}
.app{display:flex;min-height:100vh}
.side{width:248px;flex:none;background:var(--sidebar);border-right:1px solid var(--border);
  backdrop-filter:blur(12px);padding:20px 14px;display:flex;flex-direction:column;gap:4px;position:sticky;top:0;height:100vh}
.brand{display:flex;align-items:center;gap:10px;padding:4px 10px 18px}
.logo{width:34px;height:34px;border-radius:10px;background:var(--brand);color:#fff;display:grid;place-items:center;
  box-shadow:var(--shadow-warm);font-weight:700}
.brand b{display:block;font-size:15px}.brand small{color:var(--muted);font-size:12px}
.nav a{display:flex;align-items:center;gap:10px;padding:9px 12px;border-radius:10px;color:var(--muted);font-weight:500}
.nav a:hover{background:var(--surface-2);color:var(--text)}
.nav a.on{background:var(--surface);color:var(--brand);box-shadow:var(--shadow);border:1px solid var(--border-soft)}
.side .foot{margin-top:auto;display:flex;flex-direction:column;gap:6px}
.ico{width:18px;height:18px;flex:none;stroke:currentColor;fill:none;stroke-width:1.8;stroke-linecap:round;stroke-linejoin:round}
main{flex:1;min-width:0;padding:28px 36px 60px;max-width:1240px}
.head{display:flex;align-items:flex-end;justify-content:space-between;gap:16px;margin-bottom:22px}
.head h1{margin:0;font-size:24px;letter-spacing:-.01em}.head p{margin:4px 0 0;color:var(--muted)}
.grid{display:grid;gap:16px}
.g4{grid-template-columns:repeat(auto-fit,minmax(170px,1fr))}
.g3{grid-template-columns:repeat(auto-fill,minmax(300px,1fr))}
.card{background:var(--surface);border:1px solid var(--border);border-radius:var(--r-lg);padding:20px;box-shadow:var(--shadow)}
.card h2{margin:0 0 4px;font-size:16px}.card .sub{color:var(--muted);margin:0 0 14px;font-size:13px}
.card+.card,.grid+.card,.card+.grid{margin-top:16px}
.grid>.card{margin-top:0}
.stat .k{color:var(--muted);font-size:12.5px;font-weight:500}.stat .v{font-size:26px;font-weight:650;margin-top:4px;letter-spacing:-.02em}
.stat .s{color:var(--subtle);font-size:12px}
.row{display:flex;align-items:center;gap:10px;flex-wrap:wrap}.between{justify-content:space-between}
.pill{display:inline-flex;align-items:center;gap:5px;padding:2px 9px;border-radius:99px;font-size:12px;font-weight:550;
  background:var(--surface-2);color:var(--muted);white-space:nowrap}
.pill.ok{background:var(--ok-bg);color:var(--ok)}.pill.warn{background:var(--warn-bg);color:var(--warn)}
.pill.bad{background:var(--bad-bg);color:var(--bad)}.pill.info{background:var(--info-bg);color:var(--info)}
.pill.brand{background:var(--brand-soft);color:var(--brand)}
.dot{width:7px;height:7px;border-radius:50%;background:currentColor}
table{width:100%;border-collapse:collapse}
th{text-align:left;font-size:12px;color:var(--muted);font-weight:550;padding:8px 10px;border-bottom:1px solid var(--border)}
td{padding:10px;border-bottom:1px solid var(--border-soft);vertical-align:middle}
tr:last-child td{border-bottom:0}.num{text-align:right;font-variant-numeric:tabular-nums}
.tablewrap{overflow-x:auto;margin:0 -10px}
.btn{display:inline-flex;align-items:center;gap:7px;border:1px solid var(--border);background:var(--surface);color:var(--text);
  padding:8px 14px;border-radius:10px;font:inherit;font-weight:550;cursor:pointer;line-height:1.2}
.btn:hover{background:var(--bg-alt)}
.btn.primary{background:var(--brand);border-color:var(--brand);color:#fff;box-shadow:var(--shadow-warm)}
.btn.primary:hover{background:var(--brand-hover)}
.btn.danger{color:var(--bad)}.btn.sm{padding:5px 10px;font-size:12.5px;border-radius:8px}
.btn.ghost{border-color:transparent;background:transparent;color:var(--muted)}.btn.ghost:hover{background:var(--surface-2);color:var(--text)}
form.inline{display:inline}
label{display:block;font-size:12.5px;font-weight:550;color:var(--muted);margin:0 0 5px}
.field{margin-bottom:14px}.hint{color:var(--subtle);font-size:12px;margin-top:4px}
input[type=text],input[type=password],input[type=number],input[type=url],select,textarea{width:100%;font:inherit;color:var(--text);
  background:var(--surface);border:1px solid var(--border);border-radius:10px;padding:9px 11px;outline:none}
textarea{min-height:120px;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:12.5px;resize:vertical}
input:focus,select:focus,textarea:focus{border-color:var(--brand);box-shadow:0 0 0 3px var(--brand-ring)}
.check{display:flex;align-items:center;gap:8px;font-weight:500;color:var(--text);font-size:13.5px}
.cols{display:grid;grid-template-columns:1fr 1fr;gap:0 14px}
.flash{padding:11px 14px;border-radius:12px;margin-bottom:16px;font-weight:500;border:1px solid transparent}
.flash.ok{background:var(--ok-bg);color:var(--ok);border-color:color-mix(in srgb,var(--ok) 20%,transparent)}
.flash.bad{background:var(--bad-bg);color:var(--bad);border-color:color-mix(in srgb,var(--bad) 20%,transparent)}
.secret{display:block;padding:12px;background:var(--bg-alt);border:1px dashed var(--brand);border-radius:10px;
  word-break:break-all;user-select:all;margin:8px 0}
.codebox{display:block;padding:12px 14px;background:var(--bg-alt);border-radius:10px;white-space:pre-wrap;word-break:break-all;user-select:all}
[popover]{border:1px solid var(--border);border-radius:var(--r-lg);padding:22px;background:var(--surface);color:var(--text);
  box-shadow:var(--shadow-elev);width:min(560px,92vw);max-height:88vh;overflow:auto}
[popover]::backdrop{background:rgba(15,23,42,.35);backdrop-filter:blur(2px)}
[popover] h3{margin:0 0 14px;font-size:17px}
.chips{display:flex;flex-wrap:wrap;gap:6px}
.chip{padding:3px 9px;border-radius:8px;background:var(--surface-2);font-size:12.5px}
.chip.bad{background:var(--bad-bg);color:var(--bad)}
.muted{color:var(--muted)}.small{font-size:12.5px}.right{margin-left:auto}
.empty{padding:28px;text-align:center;color:var(--muted)}
.pcard{display:flex;flex-direction:column;gap:12px;transition:box-shadow .15s,transform .15s}
.pcard:hover{box-shadow:var(--shadow-elev);transform:translateY(-1px)}
.pcard .top{display:flex;align-items:center;gap:12px}
.avatar{width:40px;height:40px;border-radius:12px;display:grid;place-items:center;font-weight:700;color:#fff;background:var(--brand);flex:none}
.bar{height:6px;border-radius:99px;background:var(--surface-2);overflow:hidden}
.chart text{fill:var(--muted);font-size:11px}.chart .b{fill:var(--brand)}.chart .e{fill:var(--bad)}
.chart line{stroke:var(--border)}
progress.quota{appearance:none;-webkit-appearance:none;width:100%;min-width:140px;height:7px;border:0;border-radius:99px;
  background:var(--surface-2);overflow:hidden;display:block;margin:2px 0 3px}
progress.quota::-webkit-progress-bar{background:var(--surface-2);border-radius:99px}
progress.quota::-webkit-progress-value{background:var(--brand);border-radius:99px}
progress.quota::-moz-progress-bar{background:var(--brand);border-radius:99px}
progress.quota.low::-webkit-progress-value{background:var(--bad)}
progress.quota.low::-moz-progress-bar{background:var(--bad)}
tr.sub td{border-top:0;padding-top:2px}
details summary{cursor:pointer;color:var(--muted);font-size:12.5px}
.login{min-height:100vh;display:grid;place-items:center;padding:20px}
.login .card{width:min(380px,100%)}
@media (max-width:860px){.app{flex-direction:column}.side{width:auto;height:auto;position:static;flex-direction:row;flex-wrap:wrap;padding:12px}
  .brand{padding:4px 10px}.side .foot{margin:0;flex-direction:row}.nav{display:flex;flex-wrap:wrap;gap:4px}main{padding:20px 16px}.cols{grid-template-columns:1fr}}
"#;

/// Stylesheet URL; changes whenever the stylesheet does, so caches never serve an old one.
fn css_href() -> String {
    let h = CSS.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    format!("/admin/assets/app.css?v={:x}", h & 0xffff_ffff)
}

/// Inline SVG icon (stroke style).
pub fn icon(name: &str) -> Markup {
    let d = match name {
        "home" => "M3 10.5 12 3l9 7.5V21a1 1 0 0 1-1 1h-5v-7h-6v7H4a1 1 0 0 1-1-1z",
        "key" => "M15.5 7.5a3.5 3.5 0 1 1-3.4 4.3L4 20v-3h3v-3h3l1.6-1.6A3.5 3.5 0 0 1 15.5 7.5zM17 9h.01",
        "server" => "M4 4h16v6H4zM4 14h16v6H4zM8 7h.01M8 17h.01",
        "layers" => "m12 3 9 5-9 5-9-5zM3 13l9 5 9-5",
        "chart" => "M4 20V10M10 20V4M16 20v-7M22 20H2",
        "logout" => "M15 4h4a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1h-4M10 17l5-5-5-5M15 12H3",
        "plus" => "M12 5v14M5 12h14",
        "trash" => "M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3",
        "refresh" => "M20 12a8 8 0 1 1-2.3-5.7L20 8M20 3v5h-5",
        "edit" => "M4 20h4L19 9l-4-4L4 16zM13.5 6.5l4 4",
        "back" => "M15 18l-6-6 6-6",
        "gauge" => "M12 14l4-4M3.5 18a9 9 0 1 1 17 0z",
        "lock" => "M6 11h12v10H6zM8 11V7a4 4 0 0 1 8 0v4",
        _ => "M12 12h.01",
    };
    html! { svg.ico viewBox="0 0 24 24" aria-hidden="true" { path d=(d) {} } }
}

pub enum Flash {
    Ok(String),
    Bad(String),
}

pub struct Page<'a> {
    pub ctx: &'a Ctx,
    pub active: &'a str,
    pub title: &'a str,
    pub subtitle: &'a str,
    pub flash: Option<Flash>,
    /// Reload the page every N seconds.
    pub refresh: Option<u32>,
    /// Buttons on the right of the title.
    pub actions: Option<Markup>,
}

const NAV: &[(&str, &str, &str, &str)] = &[
    ("overview", "/admin", "Overview", "home"),
    ("keys", "/admin/keys", "Endpoint & Key", "key"),
    ("providers", "/admin/providers", "Providers", "server"),
    ("combos", "/admin/combos", "Combos", "layers"),
    ("usage", "/admin/usage", "Usage", "chart"),
    ("quota", "/admin/quota", "Quota Tracker", "gauge"),
];

pub fn render(p: Page<'_>, body: Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                meta name="referrer" content="same-origin";
                @if let Some(s) = p.refresh { meta http-equiv="refresh" content=(s); }
                title { (p.title) " · Saga Router" }
                link rel="stylesheet" href=(css_href());
            }
            body {
                div.app {
                    aside.side {
                        div.brand {
                            div.logo { "S" }
                            div { b { "Saga Router" } small { "v" (env!("CARGO_PKG_VERSION")) } }
                        }
                        nav.nav {
                            @for (id, href, label, ic) in NAV {
                                a.on[*id == p.active] href=(href) { (icon(ic)) (label) }
                            }
                        }
                        div.foot {
                            @if p.ctx.login {
                                form.inline method="post" action="/admin/logout" {
                                    button.btn.ghost type="submit" { (icon("logout")) "Sign out" }
                                }
                            } @else {
                                span.pill.info title="No password set: open to this computer only" { (icon("lock")) "Local only" }
                            }
                        }
                    }
                    main {
                        div.head {
                            div { h1 { (p.title) } @if !p.subtitle.is_empty() { p { (p.subtitle) } } }
                            @if let Some(a) = &p.actions { div.row { (a) } }
                        }
                        @match &p.flash {
                            Some(Flash::Ok(m)) => div.flash.ok { (m) },
                            Some(Flash::Bad(m)) => div.flash.bad { (m) },
                            None => {},
                        }
                        (body)
                    }
                }
            }
        }
    }
}

/// A bare page (login, notices) without the sidebar.
pub fn bare(title: &str, body: Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) " · Saga Router" }
                link rel="stylesheet" href=(css_href());
            }
            body { div.login { (body) } }
        }
    }
}

pub fn status_pill(kind: &str, text: &str) -> Markup {
    html! { span class={ "pill " (kind) } { span.dot {} (text) } }
}

/// `1234567` → `1,234,567`.
pub fn num(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

/// Short human duration: `45s`, `12m`, `3h 5m`, `2d 4h`.
pub fn duration(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d {}h", s / 86_400, s % 86_400 / 3600),
    }
}

/// `YYYY-MM-DD HH:MM` (UTC).
pub fn datetime(ms: i64) -> String {
    let day = saga_core::time::utc_day(ms);
    let in_day = ms.rem_euclid(86_400_000) / 60_000;
    format!("{day} {:02}:{:02}", in_day / 60, in_day % 60)
}

pub fn ago(ms: i64, now: i64) -> String {
    format!("{} ago", duration(now - ms))
}

/// Raw SVG markup (already built from numbers only).
pub fn raw(s: String) -> PreEscaped<String> {
    PreEscaped(s)
}
