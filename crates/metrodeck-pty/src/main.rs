//! `metrodeck-pty` CLI & persistent session host sidecar binary.

use std::io::Write;
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

use metrodeck_pty::{
    default_socket_path, AttachedEvent, PtyClient, PtyServer, SessionEvent, SpawnRequest,
};

#[derive(Parser, Debug)]
#[command(
    name = "metrodeck-pty",
    version,
    about = "Persistent PTY session host & attach CLI for MetroDeck"
)]
struct Cli {
    /// Override the Unix socket path (or Windows address file).
    #[arg(long, global = true)]
    socket: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run the persistent PTY session host server.
    Serve {
        /// Fork into a detached background session and exit once listening.
        #[arg(long)]
        daemonize: bool,
    },
    /// List active PTY sessions.
    List,
    /// Spawn a new persistent PTY session.
    Spawn {
        /// Deterministic session ID (e.g. ae-demo).
        id: String,
        #[arg(long)]
        cwd: Option<String>,
        #[arg(long, default_value_t = 120)]
        cols: u16,
        #[arg(long, default_value_t = 36)]
        rows: u16,
        /// Command and arguments to execute.
        #[arg(last = true, required = true)]
        argv: Vec<String>,
    },
    /// Capture current VT100 screen contents (plain text by default, or --ansi).
    Capture {
        id: String,
        #[arg(long)]
        ansi: bool,
    },
    /// Attach interactively to a running PTY session (Ctrl-] detaches).
    Attach { id: String },
    /// Kill a running PTY session.
    Kill { id: String },
    /// Shut down the metrodeck-pty sidecar.
    Shutdown,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let sock = cli.socket.unwrap_or_else(default_socket_path);

    match cli.command {
        Commands::Serve { daemonize } => {
            if daemonize {
                let exe = std::env::current_exe()?;
                let mut client = PtyClient::connect_or_spawn(&sock, &exe).await?;
                let (pid, _, count) = client.hello("metrodeck-pty-cli").await?;
                println!(
                    "metrodeck-pty running (pid={pid}, socket={}, sessions={count})",
                    sock.display()
                );
                return Ok(());
            }
            #[cfg(unix)]
            {
                let srv = PtyServer::new();
                srv.serve_unix(&sock).await?;
            }
            #[cfg(not(unix))]
            {
                // Per-launch 256-bit OS CSPRNG token for Windows loopback TCP auth.
                let tok = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
                let srv = PtyServer::with_auth_token(Some(tok));
                let mut rx = srv.shutdown_subscribe();
                let addr = srv.serve_tcp("127.0.0.1:0", Some(&sock)).await?;
                println!("metrodeck-pty listening on {addr}");
                let _ = rx.changed().await;
            }
        }
        Commands::List => {
            let mut client = connect(&sock).await?;
            let sessions = client.list().await?;
            if sessions.is_empty() {
                println!("(no sessions)");
            } else {
                for s in sessions {
                    let state = if s.alive {
                        "alive".to_string()
                    } else {
                        format!("exited({:?})", s.exit_code)
                    };
                    println!(
                        "{}\t{}\t{}x{}\tpid={:?}\tclients={}\tbytes={}\ttitle={:?}",
                        s.id,
                        state,
                        s.cols,
                        s.rows,
                        s.pid,
                        s.attached_clients,
                        s.bytes_out,
                        s.osc_title
                    );
                }
            }
        }
        Commands::Spawn {
            id,
            cwd,
            cols,
            rows,
            argv,
        } => {
            let mut client = connect(&sock).await?;
            let info = client
                .spawn(SpawnRequest {
                    id,
                    argv,
                    cwd,
                    env: Default::default(),
                    cols,
                    rows,
                    scrollback_lines: 4000,
                    replace: false,
                })
                .await?;
            println!("{}", serde_json::to_string_pretty(&info)?);
        }
        Commands::Capture { id, ansi } => {
            let mut client = connect(&sock).await?;
            let cap = client.capture(&id, ansi, 0).await?;
            if ansi {
                if let Some(b64) = cap.ansi_b64 {
                    use base64::Engine;
                    let bytes = base64::engine::general_purpose::STANDARD.decode(b64)?;
                    std::io::stdout().write_all(&bytes)?;
                    std::io::stdout().flush()?;
                }
            } else {
                println!("{}", cap.plain);
            }
        }
        Commands::Attach { id } => {
            let client = connect(&sock).await?;
            let attached = client.attach(&id, true).await?;
            let (mut reader, mut writer) = attached.split();

            // Forward stdin -> PTY (Ctrl-] = 0x1d detaches cleanly).
            let stdin_task = tokio::task::spawn_blocking(move || -> Result<()> {
                let mut stdin = std::io::stdin();
                let mut buf = [0u8; 1024];
                loop {
                    use std::io::Read;
                    let n = stdin.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    if buf[..n].contains(&0x1d) {
                        let _ = tokio::runtime::Handle::current().block_on(writer.detach());
                        break;
                    }
                    if tokio::runtime::Handle::current()
                        .block_on(writer.send_bytes(&buf[..n]))
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(())
            });

            while let Some(ev) = reader.next_event().await? {
                match ev {
                    AttachedEvent::Snapshot { ansi, .. } => {
                        let mut out = std::io::stdout();
                        out.write_all(b"\x1b[2J\x1b[H")?;
                        out.write_all(&ansi)?;
                        out.flush()?;
                    }
                    AttachedEvent::Output(data) => {
                        let mut out = std::io::stdout();
                        out.write_all(&data)?;
                        out.flush()?;
                    }
                    AttachedEvent::SessionEvent(SessionEvent::Exited { exit_code, .. }) => {
                        eprintln!("\r\n[metrodeck-pty: session exited ({exit_code:?})]");
                        break;
                    }
                    AttachedEvent::SessionEvent(_) => {}
                }
            }
            stdin_task.abort();
        }
        Commands::Kill { id } => {
            let mut client = connect(&sock).await?;
            client.kill(&id).await?;
            println!("killed {id}");
        }
        Commands::Shutdown => {
            let mut client = connect(&sock).await?;
            client.shutdown().await?;
            println!("metrodeck-pty shutdown requested");
        }
    }

    Ok(())
}

async fn connect(sock: &PathBuf) -> Result<PtyClient> {
    #[cfg(unix)]
    {
        PtyClient::connect_unix(sock).await
    }
    #[cfg(not(unix))]
    {
        let ep = metrodeck_pty::client::Endpoint::from_socket_path(sock);
        PtyClient::connect(&ep).await
    }
}
