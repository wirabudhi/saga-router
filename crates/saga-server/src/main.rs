//! `saga-router` command line.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use saga_config::{Config, Paths};
use saga_core::time::{now_ms, utc_day};
use saga_store::Store;

const HELP: &str = "\
Saga Router: a small OpenAI-compatible LLM gateway.

Usage: saga-router [--config <file>] [command]

Commands:
  serve                     Run the server (default)
  init                      Write a starter config.toml
  check                     Validate config.toml and show what it routes
  keys create <name>        Create a client API key (shown once)
  keys list                 List API keys
  keys revoke <id|name>     Revoke an API key
  usage [days]              Requests and tokens per day (default 7 days)
  import-9router [file] [--force]
                            Import accounts, combos and API keys from a 9router
                            data.sqlite (default ~/.9router/db/data.sqlite)
  healthcheck               Exit 0 if the local server answers /health
  dashboard-password [--clear]
                            Set the /admin dashboard password (builds with
                            the `dashboard` feature only)
  version                   Print the version

Files live in $SAGA_HOME (default ~/.saga-router): config.toml, state.sqlite.
Environment: SAGA_HOME, SAGA_HOST, SAGA_PORT, RUST_LOG.";

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut config_override = None;
    if let Some(i) = args.iter().position(|a| a == "--config" || a == "-c") {
        if i + 1 >= args.len() {
            eprintln!("--config needs a file");
            return ExitCode::from(2);
        }
        config_override = Some(PathBuf::from(args.remove(i + 1)));
        args.remove(i);
    }
    let paths = Paths::resolve(config_override);
    if let Err(e) = ensure_home(&paths.home) {
        eprintln!("error: cannot create {}: {e}", paths.home.display());
        return ExitCode::FAILURE;
    }
    let cmd: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match cmd.as_slice() {
        [] | ["serve"] => serve(&paths),
        ["init"] => init(&paths),
        ["check"] => check(&paths),
        ["keys", "create", name] => keys_create(&paths, name),
        ["keys", "list"] | ["keys"] => keys_list(&paths),
        ["keys", "revoke", id] => keys_revoke(&paths, id),
        ["usage"] => usage(&paths, 7),
        ["usage", days] => match days.parse() {
            Ok(d) => usage(&paths, d),
            Err(_) => Err("usage: days must be a number".into()),
        },
        ["import-9router", rest @ ..] => import(&paths, rest),
        ["healthcheck"] => healthcheck(&paths),
        #[cfg(feature = "dashboard")]
        ["dashboard-password"] => dashboard_password(&paths, false),
        #[cfg(feature = "dashboard")]
        ["dashboard-password", "--clear"] => dashboard_password(&paths, true),
        ["version"] | ["--version"] | ["-V"] => {
            println!("saga-router {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ["help"] | ["--help"] | ["-h"] => {
            println!("{HELP}");
            Ok(())
        }
        _ => {
            eprintln!("{HELP}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

type Res = Result<(), Box<dyn std::error::Error>>;

/// Create the home folder owner-only (it holds tokens and key hashes).
/// An existing folder is left as it is.
fn ensure_home(home: &std::path::Path) -> std::io::Result<()> {
    if home.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(home)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn load_config(paths: &Paths) -> Result<Config, Box<dyn std::error::Error>> {
    if !paths.config.exists() {
        return Err(format!(
            "{} not found. Run `saga-router init` or `saga-router import-9router` first.",
            paths.config.display()
        )
        .into());
    }
    warn_if_readable_by_others(&paths.config);
    let mut cfg = Config::load(&paths.config)?;
    if let Ok(host) = std::env::var("SAGA_HOST") {
        cfg.server.host = host;
    }
    if let Ok(port) = std::env::var("SAGA_PORT") {
        cfg.server.port = port.parse().map_err(|_| format!("SAGA_PORT is not a port: {port:?}"))?;
    }
    cfg.validate()?;
    Ok(cfg)
}

fn warn_if_readable_by_others(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.permissions().mode() & 0o077 != 0 {
                eprintln!(
                    "warning: {} holds secrets but other users can read it; run: chmod 600 {}",
                    path.display(),
                    path.display()
                );
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn open_store(paths: &Paths) -> Result<Store, Box<dyn std::error::Error>> {
    Ok(Store::open(&paths.state)?)
}

fn write_secret_file(path: &std::path::Path, text: &str) -> Res {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    saga_store::restrict_permissions(&tmp);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn serve(paths: &Paths) -> Res {
    let cfg = load_config(paths)?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .init();
    let threads = cfg.server.worker_threads.unwrap_or(2).max(1);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .max_blocking_threads(4)
        .enable_all()
        .build()?;
    let store = Arc::new(open_store(paths)?);
    rt.block_on(async move {
        let state = saga_server::AppState::with_config_path(cfg, store, Some(paths.config.clone()))?;
        saga_server::serve(state).await
    })
}

/// Set (or with `clear`, remove) the dashboard password. Read from stdin,
/// without echo on a terminal.
#[cfg(feature = "dashboard")]
fn dashboard_password(paths: &Paths, clear: bool) -> Res {
    use saga_server::dashboard::{hash_password, PASSWORD_SETTING};
    let store = open_store(paths)?;
    if clear {
        store.delete_setting(PASSWORD_SETTING)?;
        println!("Dashboard password removed. The dashboard now opens only on a loopback address.");
        return Ok(());
    }
    let first = read_secret("New dashboard password: ")?;
    if first.chars().count() < 10 {
        return Err("use at least 10 characters".into());
    }
    if std::io::IsTerminal::is_terminal(&std::io::stdin()) && read_secret("Again: ")? != first {
        return Err("the two passwords differ".into());
    }
    store.put_setting(PASSWORD_SETTING, &hash_password(&first)?)?;
    println!("Dashboard password set. Sign in at http://<host>:<port>/admin");
    Ok(())
}

#[cfg(feature = "dashboard")]
fn read_secret(prompt: &str) -> Result<String, Box<dyn std::error::Error>> {
    use std::io::{BufRead, IsTerminal, Write};
    let tty = std::io::stdin().is_terminal();
    if tty {
        eprint!("{prompt}");
        std::io::stderr().flush()?;
        #[cfg(unix)]
        let _ = std::process::Command::new("stty").arg("-echo").stdin(std::process::Stdio::inherit()).status();
    }
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    if tty {
        #[cfg(unix)]
        let _ = std::process::Command::new("stty").arg("echo").stdin(std::process::Stdio::inherit()).status();
        eprintln!();
    }
    read?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// For container health checks (the image has no curl): GET /health on the
/// configured port over plain TCP.
fn healthcheck(paths: &Paths) -> Res {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    let cfg = load_config(paths)?;
    let host = cfg.server.host.trim_start_matches('[').trim_end_matches(']');
    let ip: std::net::IpAddr = match host.parse::<std::net::IpAddr>() {
        Ok(ip) if ip.is_unspecified() && ip.is_ipv4() => [127, 0, 0, 1].into(),
        Ok(ip) if ip.is_unspecified() => std::net::Ipv6Addr::LOCALHOST.into(),
        Ok(ip) => ip,
        Err(_) => [127, 0, 0, 1].into(),
    };
    let addr = SocketAddr::new(ip, cfg.server.port);
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut buf = [0u8; 64];
    let n = stream.read(&mut buf)?;
    let head = String::from_utf8_lossy(&buf[..n]);
    if head.starts_with("HTTP/1.1 200") {
        Ok(())
    } else {
        Err(format!("unhealthy: {}", head.lines().next().unwrap_or("no answer")).into())
    }
}

fn init(paths: &Paths) -> Res {
    if paths.config.exists() {
        return Err(format!("{} already exists", paths.config.display()).into());
    }
    write_secret_file(&paths.config, saga_config::EXAMPLE)?;
    open_store(paths)?;
    println!("Wrote {}", paths.config.display());
    println!("Next: add providers there, then `saga-router keys create <name>` and `saga-router`.");
    Ok(())
}

fn check(paths: &Paths) -> Res {
    let cfg = load_config(paths)?;
    println!("{} is valid.", paths.config.display());
    println!("Listening on {}:{} (API key {})", cfg.server.host, cfg.server.port,
        if cfg.server.require_api_key { "required" } else { "NOT required" });
    for p in &cfg.providers {
        let with_token = p.accounts.iter().filter(|a| a.enabled && a.token().is_some()).count();
        println!(
            "  provider {:<12} {:?}, {} model(s), {}/{} account(s) ready{}",
            p.id, p.kind, p.models.len(), with_token, p.accounts.len(),
            if p.enabled { "" } else { " [disabled]" }
        );
    }
    for c in &cfg.combos {
        println!("  combo    {:<12} {}", c.name, c.models.join(" → "));
    }
    let store = open_store(paths)?;
    let now = now_ms();
    for p in &cfg.providers {
        for a in &p.accounts {
            let Some(seed) = a.refresh_token.as_deref() else { continue };
            let (source, expires) = match store.get_token(&p.id, &a.name, seed)? {
                Some(t) => ("renewed", t.expires_ms),
                None => ("from config", a.expires_at.as_deref().and_then(saga_core::time::parse_iso_to_epoch_ms)),
            };
            let when = match expires {
                Some(e) if e > now => format!("expires in {} min", (e - now) / 60_000),
                Some(_) => "expired, renewed on next use".to_string(),
                None => "expiry unknown, renewed on 401".to_string(),
            };
            println!("  token    {}/{}: {source}, {when}", p.id, a.name);
        }
    }
    let resting: Vec<_> = store.load_cooldowns(now)?.into_iter().filter(|c| c.until_ms > now).collect();
    for c in resting {
        println!(
            "  resting  {}/{} ({}) for {}s: {}",
            c.provider, c.account, c.model, (c.until_ms - now) / 1000,
            c.last_error.unwrap_or_default()
        );
    }
    println!("Active API keys: {}", store.active_key_count()?);
    Ok(())
}

fn keys_create(paths: &Paths, name: &str) -> Res {
    let (key, secret) = open_store(paths)?.create_key(name, now_ms())?;
    println!("Created key {} ({}). Copy it now; it is not shown again:\n\n{secret}\n", key.id, key.name);
    Ok(())
}

fn keys_list(paths: &Paths) -> Res {
    let keys = open_store(paths)?.list_keys()?;
    if keys.is_empty() {
        println!("No API keys. Create one: saga-router keys create <name>");
    }
    for k in keys {
        let state = match k.revoked_ms {
            Some(t) => format!("revoked {}", utc_day(t)),
            None => match k.last_used_ms {
                Some(t) => format!("last used {}", utc_day(t)),
                None => "never used".into(),
            },
        };
        println!("{}  {:<20} {:<22} created {}  {}", k.id, k.name, k.hint, utc_day(k.created_ms), state);
    }
    Ok(())
}

fn keys_revoke(paths: &Paths, id: &str) -> Res {
    match open_store(paths)?.revoke_key(id, now_ms())? {
        0 => Err(format!("no active key with id or name {id:?}").into()),
        n => {
            println!("Revoked {n} key(s). A running server refuses them immediately.");
            Ok(())
        }
    }
}

fn usage(paths: &Paths, days: i64) -> Res {
    let since = utc_day(now_ms() - days.max(1) * 86_400_000 + 86_400_000);
    let rows = open_store(paths)?.usage_since(&since)?;
    if rows.is_empty() {
        println!("No requests since {since}.");
        return Ok(());
    }
    let names: Vec<String> = rows.iter().map(|r| format!("{}/{} · {}", r.provider, r.account, r.model)).collect();
    let w = names.iter().map(|n| n.chars().count()).max().unwrap_or(0).max(24);
    println!("{:<10}  {:<w$} {:>8} {:>6} {:>12} {:>12}", "day", "provider/account · model", "requests", "errors", "prompt tok", "output tok");
    for (r, name) in rows.iter().zip(&names) {
        let pad = w - name.chars().count();
        println!(
            "{:<10}  {name}{:pad$} {:>8} {:>6} {:>12} {:>12}",
            r.day, "", r.requests, r.errors, r.prompt_tokens, r.completion_tokens
        );
    }
    Ok(())
}

fn import(paths: &Paths, args: &[&str]) -> Res {
    let force = args.contains(&"--force");
    let source = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
            home.join(".9router").join("db").join("data.sqlite")
        });
    let existing = if paths.config.exists() {
        if !force {
            return Err(format!(
                "{} already exists. Re-run with --force to replace its providers and combos (a .bak copy is kept).",
                paths.config.display()
            )
            .into());
        }
        Some(Config::load(&paths.config)?)
    } else {
        None
    };
    let store = open_store(paths)?;
    let (mut cfg, report) = saga_server::import::import(&source, &store, now_ms())?;
    if let Some(old) = existing {
        cfg.server = old.server;
        let backup = paths.config.with_extension("toml.bak");
        std::fs::copy(&paths.config, &backup)?;
        saga_store::restrict_permissions(&backup);
        println!("Backed up the old config to {}", backup.display());
    }
    let text = format!(
        "# Imported from {} on {}.\n# Holds account tokens: keep this file private (chmod 600).\n\n{}",
        source.display(),
        utc_day(now_ms()),
        cfg.to_toml()
    );
    write_secret_file(&paths.config, &text)?;
    println!("Wrote {}\n\n{report}", paths.config.display());
    println!("Clients keep using the same API keys and model names (e.g. \"cbcn/glm-5.2\", combo names).");
    Ok(())
}
