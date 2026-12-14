use axum::{
    Router,
    extract::State,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use clap::Parser;
use std::{net::SocketAddr, time::Duration};
use tokio::{net::TcpListener, sync::watch, time};

/// Prometheus exporter for Solarman loggers.
#[derive(Parser, Debug)]
#[command(version, about)]
struct Args {
    /// Address and port to bind the HTTP metrics server to.
    #[arg(long, env = "HELIOS_LISTEN_ADDR", default_value = "0.0.0.0:9105")]
    listen_addr: SocketAddr,

    /// Interval in seconds between Solarman logger polls.
    #[arg(
        long,
        env = "HELIOS_POLL_INTERVAL_SECS",
        default_value_t = 10,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    poll_interval_secs: u64,
}

#[derive(Clone, Default)]
struct MetricsSnapshot {
    body: String,
    healthy: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args = Args::parse();
    let (tx, rx) = watch::channel(MetricsSnapshot::default());

    let poller_handle = tokio::spawn(poll_loop(tx, Duration::from_secs(args.poll_interval_secs)));

    let app = Router::new()
        .route("/metrics", get(metrics_handler))
        .with_state(rx);

    let listener = TcpListener::bind(args.listen_addr)
        .await
        .unwrap_or_else(|e| panic!("failed to bind {}: {e}", args.listen_addr));

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("HTTP server error");

    poller_handle.abort();
}

async fn poll_loop(tx: watch::Sender<MetricsSnapshot>, poll_interval: Duration) {
    let mut interval = time::interval(poll_interval);
    // Prevent burst catch-up queries on the RS-485 bus if a poll cycle stalls
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);

    loop {
        interval.tick().await;

        let snapshot = match poll_solarman_logger().await {
            Ok(rendered_metrics) => MetricsSnapshot {
                body: rendered_metrics,
                healthy: true,
            },
            Err(_) => MetricsSnapshot {
                body: "# TYPE solarman_up gauge\nsolarman_up 0\n".to_string(),
                healthy: false,
            },
        };

        let _ = tx.send(snapshot);
    }
}

async fn poll_solarman_logger() -> Result<String, std::io::Error> {
    // Solarman V5 TCP + Modbus RTU query goes here
    Ok("# TYPE solarman_up gauge\nsolarman_up 1\n".to_string())
}

async fn metrics_handler(State(rx): State<watch::Receiver<MetricsSnapshot>>) -> impl IntoResponse {
    let snapshot = rx.borrow().clone();
    let status = if snapshot.healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    (
        status,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        snapshot.body,
    )
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
