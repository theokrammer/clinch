use clap::Parser;
use clinch_cli::{run_cli, Cli};

#[cfg(unix)]
extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
}

fn main() -> anyhow::Result<()> {
    #[cfg(unix)]
    unsafe {
        // Restore default SIGPIPE handling (SIG_DFL = 0) so piping output (e.g. `clinch review | head`) exits cleanly.
        signal(13, 0);
    }
    tracing_subscriber::fmt::init();
    let cli = Cli::parse();
    if let Err(err) = run_cli(cli) {
        if err
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe)
        {
            return Ok(());
        }
        return Err(err);
    }
    Ok(())
}
