//! Termux remote desktop streaming process.
// Modified from ndk-vnrit 0.1.29 (Apache-2.0).

mod audio;
mod capture;
mod input;
mod mediacodec;
mod server;
mod telemetry;
mod webrtc;

use anyhow::Result;
use clap::Parser;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

// Force mimalloc to return cached memory to the OS.
unsafe extern "C" {
    fn mi_collect(force: bool) -> ();
}

#[derive(Parser, Clone)]
#[command(version, about = "Stream a Termux X11 desktop over WebRTC")]
struct Args {
    #[arg(long, default_value = ":79")]
    display: String,
    #[arg(long,default_value="60",value_parser=clap::value_parser!(i32).range(1..=60))]
    framerate: i32,
    /// Target H.264 bitrate in kbps
    #[arg(long,default_value="4800",value_parser=clap::value_parser!(i32).range(100..=50000))]
    bitrate: i32,
    #[arg(long, default_value = "")]
    stun: String,
    #[arg(long, default_value = "info")]
    log_level: String,
    #[arg(long)]
    adaptive_bitrate: bool,
}

fn main() -> Result<()> {
    // Help and version probes exit through clap, before worker threads start.
    let args = Args::parse();

    // Build a multi-threaded Tokio runtime with a limited blocking thread pool.
    // Without this cap, each stuck spawn_blocking task (e.g. X11 reply) consumes a blocking thread forever, causing unbounded growth.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .max_blocking_threads(32)
        .enable_all()
        .build()?;
    rt.block_on(async {
        // Init logging from --log-level arg (falls back to RUST_LOG env var).
        // Suppress noisy third-party library warnings (expected behavior, not actionable).
        env_logger::Builder::from_env(
            env_logger::Env::default().default_filter_or(&args.log_level),
        )
        .filter(Some("rtc_ice"), log::LevelFilter::Error)
        .filter(Some("rtc::peer_connection"), log::LevelFilter::Error)
        .filter(
            Some("webrtc::peer_connection::driver"),
            log::LevelFilter::Off,
        )
        .filter(Some("rtc_dtls"), log::LevelFilter::Error)
        .format_timestamp(None)
        .init();

        server::serve(args).await
    })
}
