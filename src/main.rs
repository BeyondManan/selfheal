//! selfheal — harness-native self-healing agent toolkit.
//! The host agent is the LLM; this binary provides deterministic execution,
//! sandboxing, failure analysis, patch validation/memory, and verification.
mod app;
mod cli;
mod harness;
mod healer;
mod mcp;
mod model;
mod sandbox;
mod store;

use clap::Parser;
use std::process::ExitCode;

fn main() -> ExitCode {
    let cli = cli::Cli::parse();
    match cli.sandbox.as_str() {
        "strict" | "basic" => std::env::set_var("SELFHEAL_SANDBOX", &cli.sandbox),
        "auto" => {}
        other => { eprintln!("selfheal: invalid --sandbox '{other}' (want auto|basic|strict)"); return ExitCode::from(model::exit::CONFIG_FAIL as u8); }
    }
    let db_path = store::resolve_db_path(cli.db.as_deref(), cli.workspace.as_deref());
    if let cli::Cmd::Mcp { http, port, token, token_file, allow_origin } = &cli.cmd {
        let mut token = token.clone().or_else(|| std::env::var("SELFHEAL_MCP_TOKEN").ok());
        if token.is_none() {
            if let Some(f) = token_file {
                token = std::fs::read_to_string(f).ok().map(|s| s.trim().to_string());
            }
        }
        if token.as_deref() == Some("") {
            eprintln!("selfheal mcp: empty bearer token refused (pass a real token, --token-file, or omit --token)");
            return ExitCode::from(model::exit::CONFIG_FAIL as u8);
        }
        let res = if *http { mcp::serve_http(&db_path, *port, token.as_deref(), allow_origin) } else { mcp::serve(Some(&db_path)) };
        return match res {
            Ok(()) => ExitCode::from(0),
            Err(e) => { eprintln!("selfheal mcp: {e:#}"); ExitCode::from(model::exit::CONFIG_FAIL as u8) }
        };
    }
    // Completions and plan/export-to-stdout print their own payloads; the
    // store still auto-initialises (single-file SQLite, WAL).
    let is_passthrough = matches!(cli.cmd, cli::Cmd::Completions { .. } | cli::Cmd::Plan { .. } | cli::Cmd::Hook { .. })
        || matches!(&cli.cmd, cli::Cmd::Export { out: None })
        || matches!(&cli.cmd, cli::Cmd::Report { html: true, out: None, .. })
        || matches!(&cli.cmd, cli::Cmd::Harness(h) if matches!(h, cli::HarnessCmd::Catalog { out: None } | cli::HarnessCmd::Matrix { out: None }));
    // Stateless commands must not create/touch the on-disk DB.
    let stateless = matches!(cli.cmd, cli::Cmd::Completions { .. } | cli::Cmd::Schema)
        || matches!(cli.cmd, cli::Cmd::Harness(_));
    let st = match store::Store::open(if stateless { std::path::Path::new(":memory:") } else { &db_path }) {
        Ok(s) => s,
        Err(e) => { eprintln!("selfheal: cannot open database ({e:#}); run `selfheal init` or set --db/SELFHEAL_DB");
                    return ExitCode::from(model::exit::CONFIG_FAIL as u8); }
    };
    match app::dispatch(&cli, &st) {
        Ok(out) => {
            if cli.json && !is_passthrough {
                println!("{}", serde_json::to_string_pretty(&out.0).unwrap_or_else(|_| "null".into()));
            } else if !is_passthrough {
                eprintln!("{}", out.1);
            } else if !matches!(cli.cmd, cli::Cmd::Plan { .. }) {
                eprintln!("{}", out.1);
            }
            ExitCode::from(out.2.max(0).min(255) as u8)
        }
        Err(e) => {
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({"error": format!("{e:#}")})).unwrap_or_default());
            } else {
                eprintln!("error: {e:#}");
            }
            ExitCode::from(model::exit::DOMAIN_FAIL as u8)
        }
    }
}
