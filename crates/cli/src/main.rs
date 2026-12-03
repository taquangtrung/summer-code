//! The summer-code command-line frontend.
//!
//! A REPL: read a line, run one agent turn, print the model's reply. The journal
//! is a file under `.summer/sessions/`, append-only. A live model needs
//! `ANTHROPIC_API_KEY`; without it the session still starts, and the turn the
//! user attempts is what tells them what to set, rather than the CLI refusing to
//! open at all.
//!
//! `cli` is a harness crate (it opens the journal file and reads config),
//! so it carries the `#![allow(clippy::disallowed_methods)]` exemption.

#![allow(clippy::disallowed_methods)]
// `unsafe_code` is denied workspace-wide, and this crate's one use of it is
// `std::env::set_var`, which edition 2024 made unsafe because another thread may
// be reading the environment concurrently. The REPL sets a variable for the
// session it is about to start, single-threaded, before anything else runs; see
// the `SAFETY` comments at the two call sites in `repl`.
#![allow(unsafe_code)]

mod advisor;
mod assemble;
mod bootstrap;
mod command;
mod config;
mod console;
mod credentials;
mod discovery;
mod flags;
mod keybindings;
mod mcp;
mod mode;
mod notify;
mod permission;
mod platform;
mod policy;
mod print;
mod read_only_gate;
mod repl;
mod rules;
mod subagent;
mod tui;

use std::error::Error;
use std::io::{self, IsTerminal};
use std::sync::Arc;

use crate::assemble::{Assembled, EngineOptions};
use crate::bootstrap::{Bootstrap, Frontend};
use crate::console::Console;
use crate::flags::{Requested, resolve_request, usage_text};
use crate::print::{ExitCode, PrintRequest};

// ========================================================================
// Functions
// ========================================================================

fn main() -> Result<(), Box<dyn Error>> {
    init_tracing();

    // Parsed before anything else reads the environment: a usage error
    // should cost nothing, and in particular should not open a journal or
    // enter a sandbox first. `--help` and `--version` answer here for the
    // same reason.
    let args: Vec<String> = std::env::args().collect();
    let flags = match resolve_request(&args) {
        Ok(Requested::Run(flags)) => *flags,
        Ok(Requested::Help) => {
            println!("{}", usage_text());
            return Ok(());
        }
        Ok(Requested::Version) => {
            println!("summer {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Err(message) => {
            eprintln!("summer: {message}");
            std::process::exit(ExitCode::Usage as i32);
        }
    };
    let print = match PrintRequest::from_args(&args).and_then(PrintRequest::resolve_prompt_if_asked)
    {
        Ok(print) => print,
        Err(message) => {
            eprintln!("summer: {message}");
            std::process::exit(ExitCode::Usage as i32);
        }
    };

    let bootstrap = Bootstrap::load(&flags)?;
    let rt = tokio::runtime::Runtime::new()?;
    // Headless runs answer with a status, so this exits rather than returning:
    // `?` on a `Box<dyn Error>` would collapse every distinct stop reason into
    // rustc's own exit code 1. The interactive paths always yield `Ok`.
    let code = rt.block_on(session(bootstrap, print))?;
    std::process::exit(code as i32);
}

/// Build the engine, then hand it to the frontend the command line chose.
async fn session(
    bootstrap: Bootstrap,
    print: Option<PrintRequest>,
) -> Result<ExitCode, Box<dyn Error>> {
    let Bootstrap { engine, frontend } = bootstrap;
    let options = EngineOptions {
        events: print
            .as_ref()
            .is_some_and(|request| request.format == print::OutputFormat::StreamJson),
        titles: print.is_none(),
    };
    let Assembled {
        mut engine,
        provider_name,
        mut events,
    } = assemble::build(engine, options).await?;

    // Before the banner: a headless run's stdout is its output, and a greeting
    // on the first line breaks every caller parsing it.
    if let Some(request) = print {
        let mut stdout = io::stdout();
        return print::run(&mut engine, request, events.as_mut(), &mut stdout).await;
    }

    let Frontend {
        commands,
        context_window,
        effort,
        keymap,
        mode,
        notify,
        plain,
        policy_text,
        prompt_rx,
        provider_id,
        read_only_gate,
        resume,
        sessions_dir,
        snapshots,
        statusline,
    } = frontend;
    println!(
        "summer-code ready (cwd: {}). Ctrl-D to exit.",
        platform::display_path(engine.cwd())
    );
    if let Some(banner) = mode.banner() {
        println!("{banner}");
    }
    // An interactive session ends when the user ends it, which is success. Only
    // the headless path has a stop reason worth reporting as a status.
    if plain {
        // `-c` on the plain path: fold here, where the engine is in hand. The
        // TUI path folds inside `tui::run`, which also rebuilds the transcript.
        if let Some(path) = &resume {
            match engine.resume(std::fs::File::open(path)?) {
                Ok(count) => println!("continued {} ({count} events)", path.display()),
                Err(error) => eprintln!("summer: could not continue {}: {error}", path.display()),
            }
        }
        let console: Arc<dyn Console> = Arc::new(console::Stdin);
        let mut stdout = io::stdout();
        // The progress line redraws itself in place with `\r` and an ANSI
        // clear, which would corrupt a pipe or a captured log, so it runs only
        // when stdout is a real terminal.
        let live = stdout.is_terminal();
        repl::run(
            &mut engine,
            console.as_ref(),
            &commands,
            &sessions_dir,
            live,
            notify,
            &mut stdout,
        )
        .await?;
    } else {
        // The engine moves into the TUI, which owns the terminal for the
        // session.
        tui::run(
            engine,
            tui::Session {
                commands,
                context_window,
                resume,
                sessions_dir,
                effort,
                keymap,
                mode,
                read_only_gate,
                policy: policy_text,
                prompt_rx: prompt_rx.expect("the TUI path owns the prompt receiver"),
                provider: provider_name.to_string(),
                provider_id,
                snapshots,
                statusline,
                notify,
            },
        )
        .await?;
    }
    Ok(ExitCode::Ok)
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}
